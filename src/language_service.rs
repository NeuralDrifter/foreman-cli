use crate::project::EditorDocument;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use url::Url;

const COMPLETION_REQUEST_START: u64 = 100;
const MAX_LSP_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct CompletionItem {
    pub(crate) label: String,
    pub(crate) insert_text: String,
    pub(crate) detail: String,
    pub(crate) replaces_prefix: bool,
}

#[derive(Debug, Default)]
pub(crate) struct CompletionMenu {
    pub(crate) items: Vec<CompletionItem>,
    pub(crate) selected: usize,
}

impl CompletionMenu {
    pub(crate) fn set_items(&mut self, items: Vec<CompletionItem>) {
        self.items = items;
        self.selected = 0;
    }

    pub(crate) fn close(&mut self) {
        self.items.clear();
        self.selected = 0;
    }

    pub(crate) fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn select_next(&mut self) {
        self.selected = (self.selected + 1).min(self.items.len().saturating_sub(1));
    }

    pub(crate) fn selected_item(&self) -> Option<CompletionItem> {
        self.items.get(self.selected).cloned()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Diagnostic {
    pub(crate) line: usize,
    pub(crate) message: String,
    pub(crate) severity: u64,
}

pub(crate) enum LanguageEvent {
    Status(String),
    Completions(Vec<CompletionItem>),
    Diagnostics {
        path: PathBuf,
        items: Vec<Diagnostic>,
    },
}

pub(crate) struct LanguageService {
    child: Option<Child>,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    events: mpsc::Receiver<LanguageEvent>,
    request_id: AtomicU64,
    opened_documents: HashSet<PathBuf>,
    versions: HashMap<PathBuf, i32>,
    initialized: bool,
    pub(crate) status: String,
}

impl LanguageService {
    pub(crate) fn start(root: &Path) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        let mut service = Self {
            child: None,
            stdin: None,
            events: event_rx,
            request_id: AtomicU64::new(COMPLETION_REQUEST_START),
            opened_documents: HashSet::new(),
            versions: HashMap::new(),
            initialized: false,
            status: "rust-analyzer unavailable; local completion remains active.".to_string(),
        };
        let mut child = match Command::new("rust-analyzer")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                service.status = format!(
                    "rust-analyzer unavailable ({error}); local completion remains active."
                );
                return service;
            }
        };
        let Some(stdin) = child.stdin.take() else {
            service.status =
                "rust-analyzer started without stdin; local completion remains active.".to_string();
            let _ = child.kill();
            return service;
        };
        let Some(stdout) = child.stdout.take() else {
            service.status =
                "rust-analyzer started without stdout; local completion remains active."
                    .to_string();
            let _ = child.kill();
            return service;
        };
        let stdin = Arc::new(Mutex::new(stdin));
        std::thread::spawn(move || read_messages(stdout, event_tx));
        service.child = Some(child);
        service.stdin = Some(stdin);
        service.status = "rust-analyzer starting...".to_string();
        let root_uri = file_uri(root);
        let initialize = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "completion": { "completionItem": { "snippetSupport": false } },
                        "publishDiagnostics": {}
                    }
                }
            }
        });
        if let Err(error) = service.send(&initialize) {
            service.status = error;
        }
        service
    }

    pub(crate) fn try_event(&mut self) -> Option<LanguageEvent> {
        self.events.try_recv().ok()
    }

    pub(crate) fn finish_initialize(&mut self) {
        if self
            .send(&json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }))
            .is_ok()
        {
            self.initialized = true;
        }
    }

    pub(crate) fn sync_document(&mut self, document: &EditorDocument) {
        if !is_rust(document) || !self.initialized {
            return;
        }
        let path = document.path.clone();
        let version = self.versions.entry(path.clone()).or_insert(0);
        *version += 1;
        let method = if self.opened_documents.insert(path.clone()) {
            "textDocument/didOpen"
        } else {
            "textDocument/didChange"
        };
        let params = if method.ends_with("didOpen") {
            json!({ "textDocument": {
                "uri": file_uri(&path), "languageId": "rust", "version": *version,
                "text": document.content()
            }})
        } else {
            json!({ "textDocument": { "uri": file_uri(&path), "version": *version },
                "contentChanges": [{ "text": document.content() }] })
        };
        let _ = self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    pub(crate) fn request_completion(&mut self, document: &EditorDocument) -> Result<(), String> {
        if !is_rust(document) || !self.initialized {
            return Err("Rust language service is unavailable for this file.".to_string());
        }
        self.sync_document(document);
        let request_id = self.request_id.fetch_add(1, Ordering::Relaxed);
        self.send(&json!({
            "jsonrpc": "2.0", "id": request_id, "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": file_uri(&document.path) },
                "position": {
                    "line": document.cursor_line,
                    "character": lsp_character(document)
                }
            }
        }))
    }

    fn send(&self, message: &Value) -> Result<(), String> {
        let Some(stdin) = &self.stdin else {
            return Err("Language service is not connected.".to_string());
        };
        let payload = serde_json::to_vec(message)
            .map_err(|error| format!("Could not encode LSP message: {error}"))?;
        let mut stdin = stdin
            .lock()
            .map_err(|_| "Language-service input lock failed.".to_string())?;
        write!(stdin, "Content-Length: {}\r\n\r\n", payload.len())
            .and_then(|_| stdin.write_all(&payload))
            .and_then(|_| stdin.flush())
            .map_err(|error| format!("Could not send to rust-analyzer: {error}"))
    }
}

impl Drop for LanguageService {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub(crate) fn local_completions(document: &EditorDocument) -> Vec<CompletionItem> {
    let prefix = word_prefix(document);
    if prefix.is_empty() {
        return Vec::new();
    }
    let mut words = document
        .lines
        .iter()
        .flat_map(|line| {
            line.split(|character: char| !character.is_alphanumeric() && character != '_')
        })
        .filter(|word| word.starts_with(&prefix) && *word != prefix && word.len() > prefix.len())
        .map(str::to_string)
        .collect::<Vec<_>>();
    words.sort();
    words.dedup();
    words.truncate(20);
    words
        .into_iter()
        .map(|word| CompletionItem {
            insert_text: word[prefix.len()..].to_string(),
            label: word,
            detail: "local buffer".to_string(),
            replaces_prefix: false,
        })
        .collect()
}

fn word_prefix(document: &EditorDocument) -> String {
    let before = document.lines[document.cursor_line]
        .chars()
        .take(document.cursor_column)
        .collect::<String>();
    before
        .chars()
        .rev()
        .take_while(|character| character.is_alphanumeric() || *character == '_')
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

fn is_rust(document: &EditorDocument) -> bool {
    document
        .path
        .extension()
        .is_some_and(|extension| extension == "rs")
}

fn lsp_character(document: &EditorDocument) -> usize {
    document.lines[document.cursor_line]
        .chars()
        .take(document.cursor_column)
        .map(char::len_utf16)
        .sum()
}

fn file_uri(path: &Path) -> String {
    Url::from_file_path(path)
        .map(|url| url.to_string())
        .unwrap_or_default()
}

fn read_messages(stdout: impl Read, events: mpsc::Sender<LanguageEvent>) {
    let mut reader = BufReader::new(stdout);
    while let Ok(message) = read_message(&mut reader) {
        let Some(message) = message else {
            break;
        };
        if let Some(event) = parse_event(&message)
            && events.send(event).is_err()
        {
            break;
        }
    }
}

fn read_message(reader: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut content_length = None;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            return Ok(None);
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        if let Some(length) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = length.trim().parse::<usize>().ok();
        }
    }
    let Some(length) = content_length else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing Content-Length",
        ));
    };
    if length > MAX_LSP_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "LSP message exceeds the 8 MiB limit",
        ));
    }
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map(Some)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn parse_event(message: &Value) -> Option<LanguageEvent> {
    if message
        .get("id")
        .and_then(Value::as_u64)
        .is_some_and(|id| id >= COMPLETION_REQUEST_START)
    {
        return Some(LanguageEvent::Completions(parse_completions(
            message.get("result"),
        )));
    }
    if message.get("id").and_then(Value::as_u64) == Some(1) {
        if let Some(error) = message.pointer("/error/message").and_then(Value::as_str) {
            return Some(LanguageEvent::Status(format!(
                "rust-analyzer initialization failed: {error}; local completion remains active."
            )));
        }
        return Some(LanguageEvent::Status(
            "rust-analyzer ready | Ctrl+Space: complete".to_string(),
        ));
    }
    if message.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics") {
        let params = message.get("params")?;
        let uri = Url::parse(params.get("uri")?.as_str()?).ok()?;
        let path = uri.to_file_path().ok()?;
        let items = params
            .get("diagnostics")?
            .as_array()?
            .iter()
            .filter_map(|diagnostic| {
                Some(Diagnostic {
                    line: diagnostic.pointer("/range/start/line")?.as_u64()? as usize + 1,
                    message: diagnostic.get("message")?.as_str()?.to_string(),
                    severity: diagnostic
                        .get("severity")
                        .and_then(Value::as_u64)
                        .unwrap_or(3),
                })
            })
            .collect();
        return Some(LanguageEvent::Diagnostics { path, items });
    }
    None
}

fn parse_completions(result: Option<&Value>) -> Vec<CompletionItem> {
    let items = result
        .and_then(|value| value.as_array().or_else(|| value.get("items")?.as_array()))
        .cloned()
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            let insert_text = item
                .get("insertText")
                .and_then(Value::as_str)
                .unwrap_or(&label)
                .to_string();
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(CompletionItem {
                label,
                insert_text,
                detail,
                replaces_prefix: true,
            })
        })
        .take(50)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_content_length_framing() {
        let payload = br#"{"jsonrpc":"2.0","id":1,"result":null}"#;
        let framed = format!(
            "Content-Length: {}\r\n\r\n{}",
            payload.len(),
            String::from_utf8_lossy(payload)
        );
        let value = read_message(&mut Cursor::new(framed)).unwrap().unwrap();
        assert_eq!(value["id"], 1);
    }

    #[test]
    fn parses_completion_arrays_and_lists() {
        let array = json!({ "result": [{ "label": "alpha", "insertText": "a" }] });
        assert_eq!(parse_completions(array.get("result")).len(), 1);
        let list = json!({ "result": { "items": [{ "label": "beta" }] } });
        assert_eq!(parse_completions(list.get("result"))[0].insert_text, "beta");
    }

    #[test]
    fn lsp_positions_count_utf16_code_units() {
        let mut document = EditorDocument::recover(
            PathBuf::from("main.rs"),
            "a😀b".to_string(),
            "a😀b".to_string(),
            "\n".to_string(),
            0,
            2,
            0,
        );
        document.cursor_column = 2;
        assert_eq!(lsp_character(&document), 3);
    }

    #[test]
    fn installed_rust_analyzer_completes_initialization() {
        let available = Command::new("rust-analyzer")
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success());
        if !available {
            return;
        }
        let mut service = LanguageService::start(Path::new(env!("CARGO_MANIFEST_DIR")));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if let Some(LanguageEvent::Status(status)) = service.try_event() {
                assert!(status.starts_with("rust-analyzer ready"), "{status}");
                service.finish_initialize();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("rust-analyzer did not answer initialize within 15 seconds");
    }
}
