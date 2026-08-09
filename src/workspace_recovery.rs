use crate::project::{EditorDocument, ProjectWorkspace};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

const RECOVERY_VERSION: u32 = 1;
const MAX_RECOVERY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RECOVERED_DOCUMENTS: usize = 32;

#[derive(Deserialize, Serialize)]
struct RecoveryFile {
    version: u32,
    current_directory: PathBuf,
    active_document: Option<usize>,
    documents: Vec<RecoveredDocument>,
}

#[derive(Deserialize, Serialize)]
struct RecoveredDocument {
    path: PathBuf,
    content: String,
    last_saved_content: String,
    line_ending: String,
    cursor_line: usize,
    cursor_column: usize,
    scroll_line: usize,
}

pub(crate) fn load(workspace: &mut ProjectWorkspace) -> Result<bool, String> {
    let path = recovery_path(&workspace.root)?;
    let legacy = legacy_recovery_path(&workspace.root)?;
    load_from_candidates(workspace, &path, &legacy)
}

fn load_from_candidates(
    workspace: &mut ProjectWorkspace,
    current: &Path,
    legacy: &Path,
) -> Result<bool, String> {
    if current.exists() {
        load_from(workspace, current)
    } else {
        load_from(workspace, legacy)
    }
}

fn load_from(workspace: &mut ProjectWorkspace, path: &Path) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("Could not inspect editor recovery: {error}"))?;
    if metadata.len() > MAX_RECOVERY_BYTES {
        return Err("Editor recovery was ignored because it exceeds 4 MiB.".to_string());
    }
    let bytes =
        std::fs::read(path).map_err(|error| format!("Could not read editor recovery: {error}"))?;
    let recovery: RecoveryFile = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Editor recovery is invalid: {error}"))?;
    validate_recovery(&recovery)?;

    let current_directory =
        resolve_relative_directory(&workspace.root, &recovery.current_directory)?;
    let mut documents = Vec::with_capacity(recovery.documents.len());
    for recovered in recovery.documents {
        let path = resolve_relative_file(&workspace.root, &recovered.path)?;
        documents.push(EditorDocument::recover(
            path,
            recovered.content,
            recovered.last_saved_content,
            recovered.line_ending,
            recovered.cursor_line,
            recovered.cursor_column,
            recovered.scroll_line,
        ));
    }
    workspace.current_dir = current_directory;
    workspace.documents = documents;
    workspace.active_document = recovery
        .active_document
        .filter(|index| *index < workspace.documents.len());
    workspace.refresh()?;
    workspace.status = format!("Recovered {} editor tab(s).", workspace.documents.len());
    Ok(true)
}

pub(crate) fn save(workspace: &ProjectWorkspace) -> Result<(), String> {
    let path = recovery_path(&workspace.root)?;
    save_to(workspace, &path)
}

fn save_to(workspace: &ProjectWorkspace, path: &Path) -> Result<(), String> {
    let recovery = snapshot(workspace)?;
    let bytes = serde_json::to_vec(&recovery)
        .map_err(|error| format!("Could not encode editor recovery: {error}"))?;
    if bytes.len() as u64 > MAX_RECOVERY_BYTES {
        return Err("Editor recovery exceeds the 4 MiB safety limit.".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "Recovery path has no parent.".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create editor recovery directory: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("Could not write editor recovery: {error}"))?;
    if path.exists() {
        std::fs::remove_file(path)
            .map_err(|error| format!("Could not replace editor recovery: {error}"))?;
    }
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("Could not finalize editor recovery: {error}"))
}

fn snapshot(workspace: &ProjectWorkspace) -> Result<RecoveryFile, String> {
    let current_directory = relative_path(&workspace.root, &workspace.current_dir)?;
    let documents = workspace
        .documents
        .iter()
        .take(MAX_RECOVERED_DOCUMENTS)
        .map(|document| {
            Ok(RecoveredDocument {
                path: relative_path(&workspace.root, &document.path)?,
                content: document.content(),
                last_saved_content: document.last_saved_content.clone(),
                line_ending: document.line_ending().to_string(),
                cursor_line: document.cursor_line,
                cursor_column: document.cursor_column,
                scroll_line: document.scroll_line,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(RecoveryFile {
        version: RECOVERY_VERSION,
        current_directory,
        active_document: workspace
            .active_document
            .filter(|index| *index < documents.len()),
        documents,
    })
}

fn validate_recovery(recovery: &RecoveryFile) -> Result<(), String> {
    if recovery.version != RECOVERY_VERSION {
        return Err(format!(
            "Unsupported editor recovery version {}.",
            recovery.version
        ));
    }
    if recovery.documents.len() > MAX_RECOVERED_DOCUMENTS {
        return Err("Editor recovery contains too many documents.".to_string());
    }
    validate_relative_path(&recovery.current_directory)?;
    for document in &recovery.documents {
        validate_relative_path(&document.path)?;
    }
    Ok(())
}

fn recovery_path(root: &Path) -> Result<PathBuf, String> {
    let directory = crate::app_paths::data_subdirectory("workspaces")
        .ok_or_else(|| "Home directory is unavailable.".to_string())?;
    recovery_path_in(root, &directory)
}

fn legacy_recovery_path(root: &Path) -> Result<PathBuf, String> {
    let directory = crate::app_paths::legacy_data_subdirectory("workspaces")
        .ok_or_else(|| "Home directory is unavailable.".to_string())?;
    recovery_path_in(root, &directory)
}

fn recovery_path_in(root: &Path, directory: &Path) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(root)
        .map_err(|error| format!("Could not resolve project root: {error}"))?;
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    Ok(directory.join(format!("{:x}.json", digest)))
}

fn relative_path(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| format!("'{}' is outside the project root.", path.display()))?;
    validate_relative_path(relative)?;
    Ok(relative.to_path_buf())
}

fn validate_relative_path(path: &Path) -> Result<(), String> {
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "Recovery path '{}' is not project-relative.",
            path.display()
        ));
    }
    Ok(())
}

fn resolve_relative_directory(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative_path(relative)?;
    let path = std::fs::canonicalize(root.join(relative)).map_err(|error| {
        format!(
            "Could not restore directory '{}': {error}",
            relative.display()
        )
    })?;
    if path.is_dir() && path.starts_with(root) {
        Ok(path)
    } else {
        Err(format!(
            "Recovered directory '{}' is invalid.",
            relative.display()
        ))
    }
}

fn resolve_relative_file(root: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative_path(relative)?;
    let path = std::fs::canonicalize(root.join(relative))
        .map_err(|error| format!("Could not restore file '{}': {error}", relative.display()))?;
    if path.is_file() && path.starts_with(root) {
        Ok(path)
    } else {
        Err(format!(
            "Recovered file '{}' is invalid.",
            relative.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn recovery_rejects_parent_paths() {
        assert!(validate_relative_path(Path::new("../outside.rs")).is_err());
        assert!(validate_relative_path(Path::new("src/main.rs")).is_ok());
    }

    #[test]
    fn recovery_rejects_excessive_documents() {
        let recovery = RecoveryFile {
            version: RECOVERY_VERSION,
            current_directory: PathBuf::new(),
            active_document: None,
            documents: (0..=MAX_RECOVERED_DOCUMENTS)
                .map(|_| RecoveredDocument {
                    path: PathBuf::from("src/main.rs"),
                    content: String::new(),
                    last_saved_content: String::new(),
                    line_ending: "\n".to_string(),
                    cursor_line: 0,
                    cursor_column: 0,
                    scroll_line: 0,
                })
                .collect(),
        };
        assert!(validate_recovery(&recovery).is_err());
    }

    #[test]
    fn recovery_round_trip_restores_unsaved_content_and_cursor() {
        let root =
            std::env::temp_dir().join(format!("foreman_cli_recovery_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        let recovery_path = root.join("recovery.json");
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "main.rs")
            .unwrap();
        workspace.open_selected();
        workspace
            .active_document_mut()
            .unwrap()
            .handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        save_to(&workspace, &recovery_path).unwrap();

        let mut restored = ProjectWorkspace::open(root.clone()).unwrap();
        assert!(load_from(&mut restored, &recovery_path).unwrap());
        assert_eq!(
            restored.active_document().unwrap().content(),
            "!fn main() {}"
        );
        assert!(restored.active_document().unwrap().is_dirty);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_recovery_is_used_when_current_recovery_is_absent() {
        let root = std::env::temp_dir().join(format!(
            "foreman_cli_legacy_recovery_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("notes.txt"), "saved").unwrap();
        let current = root.join("current.json");
        let legacy = root.join("legacy.json");
        let mut source = ProjectWorkspace::open(root.clone()).unwrap();
        source.selected = source
            .entries
            .iter()
            .position(|entry| entry.name == "notes.txt")
            .unwrap();
        source.open_selected();
        source
            .active_document_mut()
            .unwrap()
            .insert_text("unsaved ");
        save_to(&source, &legacy).unwrap();

        let mut restored = ProjectWorkspace::open(root.clone()).unwrap();
        assert!(load_from_candidates(&mut restored, &current, &legacy).unwrap());
        assert_eq!(
            restored.active_document().unwrap().content(),
            "unsaved saved"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
