use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_EDITOR_BYTES: u64 = 1024 * 1024;
const HIDDEN_DIRECTORIES: [&str; 2] = [".git", "target"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceFocus {
    Chat,
    ProjectExplorer,
    Editor,
}

impl WorkspaceFocus {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Chat => Self::ProjectExplorer,
            Self::ProjectExplorer => Self::Editor,
            Self::Editor => Self::Chat,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProjectEntry {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
}

#[derive(Debug)]
pub(crate) struct EditorDocument {
    pub(crate) path: PathBuf,
    pub(crate) lines: Vec<String>,
    pub(crate) cursor_line: usize,
    pub(crate) cursor_column: usize,
    pub(crate) scroll_line: usize,
    pub(crate) is_dirty: bool,
    line_ending: &'static str,
    last_saved_content: String,
}

impl EditorDocument {
    fn open(path: PathBuf) -> Result<Self, String> {
        let metadata = std::fs::metadata(&path)
            .map_err(|error| format!("Could not inspect '{}': {error}", path.display()))?;
        if metadata.len() > MAX_EDITOR_BYTES {
            return Err(format!(
                "'{}' is too large for the built-in editor (limit: 1 MiB).",
                path.display()
            ));
        }
        let content = std::fs::read_to_string(&path)
            .map_err(|_| format!("'{}' is not a UTF-8 text file.", path.display()))?;
        if content.contains('\0') {
            return Err(format!("'{}' appears to be a binary file.", path.display()));
        }
        let line_ending = if content.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let normalized = content.replace("\r\n", "\n");
        let mut lines = normalized
            .split('\n')
            .map(str::to_string)
            .collect::<Vec<_>>();
        if lines.is_empty() {
            lines.push(String::new());
        }
        Ok(Self {
            path,
            lines,
            cursor_line: 0,
            cursor_column: 0,
            scroll_line: 0,
            is_dirty: false,
            line_ending,
            last_saved_content: content,
        })
    }

    pub(crate) fn content(&self) -> String {
        self.lines.join(self.line_ending)
    }

    pub(crate) fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub(crate) fn handle_key(&mut self, key: &KeyEvent) {
        match key.code {
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert_character(character);
            }
            KeyCode::Enter => self.insert_newline(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Up => self.move_vertical(-1),
            KeyCode::Down => self.move_vertical(1),
            KeyCode::Home => self.cursor_column = 0,
            KeyCode::End => self.cursor_column = self.current_line_length(),
            KeyCode::PageUp => self.move_vertical(-10),
            KeyCode::PageDown => self.move_vertical(10),
            _ => {}
        }
    }

    fn insert_character(&mut self, character: char) {
        let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
        self.lines[self.cursor_line].insert(byte_index, character);
        self.cursor_column += 1;
        self.is_dirty = true;
    }

    fn insert_newline(&mut self) {
        let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
        let next_line = self.lines[self.cursor_line].split_off(byte_index);
        self.cursor_line += 1;
        self.lines.insert(self.cursor_line, next_line);
        self.cursor_column = 0;
        self.is_dirty = true;
    }

    fn backspace(&mut self) {
        if self.cursor_column > 0 {
            let line = &mut self.lines[self.cursor_line];
            let start = byte_index_at(line, self.cursor_column - 1);
            let end = byte_index_at(line, self.cursor_column);
            line.replace_range(start..end, "");
            self.cursor_column -= 1;
            self.is_dirty = true;
        } else if self.cursor_line > 0 {
            let current = self.lines.remove(self.cursor_line);
            self.cursor_line -= 1;
            self.cursor_column = self.current_line_length();
            self.lines[self.cursor_line].push_str(&current);
            self.is_dirty = true;
        }
    }

    fn delete(&mut self) {
        let line_length = self.current_line_length();
        if self.cursor_column < line_length {
            let line = &mut self.lines[self.cursor_line];
            let start = byte_index_at(line, self.cursor_column);
            let end = byte_index_at(line, self.cursor_column + 1);
            line.replace_range(start..end, "");
            self.is_dirty = true;
        } else if self.cursor_line + 1 < self.lines.len() {
            let next = self.lines.remove(self.cursor_line + 1);
            self.lines[self.cursor_line].push_str(&next);
            self.is_dirty = true;
        }
    }

    fn move_left(&mut self) {
        if self.cursor_column > 0 {
            self.cursor_column -= 1;
        } else if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.cursor_column = self.current_line_length();
        }
    }

    fn move_right(&mut self) {
        if self.cursor_column < self.current_line_length() {
            self.cursor_column += 1;
        } else if self.cursor_line + 1 < self.lines.len() {
            self.cursor_line += 1;
            self.cursor_column = 0;
        }
    }

    fn move_vertical(&mut self, amount: isize) {
        self.cursor_line = self
            .cursor_line
            .saturating_add_signed(amount)
            .min(self.lines.len().saturating_sub(1));
        self.cursor_column = self.cursor_column.min(self.current_line_length());
    }

    fn current_line_length(&self) -> usize {
        self.lines[self.cursor_line].chars().count()
    }
}

#[derive(Debug)]
pub(crate) struct ProjectWorkspace {
    pub(crate) is_visible: bool,
    pub(crate) root: PathBuf,
    pub(crate) current_dir: PathBuf,
    pub(crate) entries: Vec<ProjectEntry>,
    pub(crate) selected: usize,
    pub(crate) editor: Option<EditorDocument>,
    pub(crate) focus: WorkspaceFocus,
    pub(crate) status: String,
}

impl ProjectWorkspace {
    pub(crate) fn open(root: PathBuf) -> Result<Self, String> {
        let root = std::fs::canonicalize(&root)
            .map_err(|error| format!("Could not open project '{}': {error}", root.display()))?;
        if !root.is_dir() {
            return Err(format!(
                "Project root '{}' is not a directory.",
                root.display()
            ));
        }
        let mut workspace = Self {
            is_visible: true,
            current_dir: root.clone(),
            root,
            entries: Vec::new(),
            selected: 0,
            editor: None,
            focus: WorkspaceFocus::Chat,
            status: "Tab: change pane | Enter: open | Ctrl+S: save".to_string(),
        };
        workspace.refresh()?;
        Ok(workspace)
    }

    pub(crate) fn relative_directory(&self) -> String {
        self.current_dir
            .strip_prefix(&self.root)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| format!("{}\\{}", self.root_name(), path.display()))
            .unwrap_or_else(|| self.root_name())
    }

    pub(crate) fn toggle_visibility(&mut self) {
        self.is_visible = !self.is_visible;
        self.focus = if self.is_visible {
            WorkspaceFocus::ProjectExplorer
        } else {
            WorkspaceFocus::Chat
        };
    }

    pub(crate) fn root_name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    pub(crate) fn refresh(&mut self) -> Result<(), String> {
        let read_dir = std::fs::read_dir(&self.current_dir)
            .map_err(|error| format!("Could not read '{}': {error}", self.current_dir.display()))?;
        let mut entries = Vec::new();
        for entry in read_dir {
            let entry = entry.map_err(|error| format!("Could not read project entry: {error}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let is_dir = path.is_dir();
            if is_dir && HIDDEN_DIRECTORIES.contains(&name.as_str()) {
                continue;
            }
            entries.push(ProjectEntry { name, path, is_dir });
        }
        entries.sort_by(|left, right| {
            right
                .is_dir
                .cmp(&left.is_dir)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        self.entries = entries;
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
        Ok(())
    }

    pub(crate) fn select_previous(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn select_next(&mut self) {
        self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1));
    }

    pub(crate) fn open_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            self.status = "This directory is empty.".to_string();
            return;
        };
        let resolved = match confined_path(&self.root, &entry.path) {
            Ok(path) => path,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        if entry.is_dir {
            self.current_dir = resolved;
            self.selected = 0;
            if let Err(error) = self.refresh() {
                self.status = error;
            }
            return;
        }
        if self
            .editor
            .as_ref()
            .is_some_and(|document| document.is_dirty)
        {
            self.status =
                "Save the current file with Ctrl+S before opening another file.".to_string();
            self.focus = WorkspaceFocus::Editor;
            return;
        }
        match EditorDocument::open(resolved) {
            Ok(document) => {
                self.status = format!("Opened {}", document.file_name());
                self.editor = Some(document);
                self.focus = WorkspaceFocus::Editor;
            }
            Err(error) => self.status = error,
        }
    }

    pub(crate) fn go_to_parent(&mut self) {
        if self.current_dir == self.root {
            self.status = "Already at the project root.".to_string();
            return;
        }
        let Some(parent) = self.current_dir.parent() else {
            return;
        };
        match confined_path(&self.root, parent) {
            Ok(path) => {
                self.current_dir = path;
                self.selected = 0;
                if let Err(error) = self.refresh() {
                    self.status = error;
                }
            }
            Err(error) => self.status = error,
        }
    }

    pub(crate) fn save_editor(&mut self) {
        let Some(document) = self.editor.as_mut() else {
            self.status = "No file is open.".to_string();
            return;
        };
        if let Err(error) = confined_path(&self.root, &document.path) {
            self.status = error;
            return;
        }
        match std::fs::read_to_string(&document.path) {
            Ok(on_disk) if on_disk != document.last_saved_content => {
                self.status = format!(
                    "Refused to save {} because it changed on disk after being opened.",
                    document.file_name()
                );
                return;
            }
            Ok(_) => {}
            Err(error) => {
                self.status = format!("Could not re-read '{}': {error}", document.path.display());
                return;
            }
        }
        let content = document.content();
        let result = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&document.path)
            .and_then(|mut file| {
                file.write_all(content.as_bytes())?;
                file.sync_all()
            });
        match result {
            Ok(()) => {
                document.is_dirty = false;
                document.last_saved_content = content;
                self.status = format!("Saved {}", document.file_name());
            }
            Err(error) => {
                self.status = format!("Could not save '{}': {error}", document.path.display());
            }
        }
    }
}

fn confined_path(root: &Path, candidate: &Path) -> Result<PathBuf, String> {
    let resolved = std::fs::canonicalize(candidate)
        .map_err(|error| format!("Could not resolve '{}': {error}", candidate.display()))?;
    if resolved.starts_with(root) {
        Ok(resolved)
    } else {
        Err(format!(
            "Refused to open '{}' because it is outside the project root.",
            candidate.display()
        ))
    }
}

fn byte_index_at(value: &str, character_index: usize) -> usize {
    value
        .char_indices()
        .nth(character_index)
        .map(|(index, _)| index)
        .unwrap_or(value.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn test_project() -> PathBuf {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "fugue_project_workspace_{}_{}",
            std::process::id(),
            sequence
        ));
        std::fs::create_dir_all(&root).expect("test project should be created");
        root
    }

    #[test]
    fn explorer_is_confined_to_project_root() {
        let root = test_project();
        let mut workspace = ProjectWorkspace::open(root.clone()).expect("project should open");

        workspace.go_to_parent();

        assert_eq!(workspace.current_dir, std::fs::canonicalize(&root).unwrap());
        assert!(workspace.status.contains("project root"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn editor_preserves_crlf_and_supports_unicode_edits() {
        let root = test_project();
        let path = root.join("notes.txt");
        std::fs::write(&path, "alpha\r\nβeta\r\n").unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "notes.txt")
            .unwrap();
        workspace.open_selected();
        let editor = workspace.editor.as_mut().unwrap();
        editor.cursor_line = 1;
        editor.cursor_column = 1;
        editor.handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));

        workspace.save_editor();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "alpha\r\nβ!eta\r\n"
        );
        assert!(!workspace.editor.as_ref().unwrap().is_dirty);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn binary_files_are_not_opened_as_text() {
        let root = test_project();
        let path = root.join("image.bin");
        std::fs::write(&path, [0, 1, 2, 3]).unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "image.bin")
            .unwrap();

        workspace.open_selected();

        assert!(workspace.editor.is_none());
        assert!(workspace.status.contains("binary"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dirty_document_must_be_saved_before_opening_another_file() {
        let root = test_project();
        std::fs::write(root.join("first.txt"), "first").unwrap();
        std::fs::write(root.join("second.txt"), "second").unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "first.txt")
            .unwrap();
        workspace.open_selected();
        workspace
            .editor
            .as_mut()
            .unwrap()
            .handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        workspace.focus = WorkspaceFocus::ProjectExplorer;
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "second.txt")
            .unwrap();

        workspace.open_selected();

        assert_eq!(workspace.editor.as_ref().unwrap().file_name(), "first.txt");
        assert!(workspace.status.contains("Ctrl+S"));
        assert_eq!(workspace.focus, WorkspaceFocus::Editor);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn editor_refuses_to_overwrite_a_file_changed_on_disk() {
        let root = test_project();
        let path = root.join("shared.txt");
        std::fs::write(&path, "original").unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "shared.txt")
            .unwrap();
        workspace.open_selected();
        workspace
            .editor
            .as_mut()
            .unwrap()
            .handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        std::fs::write(&path, "external change").unwrap();

        workspace.save_editor();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "external change");
        assert!(workspace.editor.as_ref().unwrap().is_dirty);
        assert!(workspace.status.contains("changed on disk"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn visibility_toggle_preserves_editor_state_and_moves_focus_safely() {
        let root = test_project();
        std::fs::write(root.join("open.txt"), "content").unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "open.txt")
            .unwrap();
        workspace.open_selected();

        workspace.toggle_visibility();

        assert!(!workspace.is_visible);
        assert_eq!(workspace.focus, WorkspaceFocus::Chat);
        assert_eq!(workspace.editor.as_ref().unwrap().file_name(), "open.txt");

        workspace.toggle_visibility();

        assert!(workspace.is_visible);
        assert_eq!(workspace.focus, WorkspaceFocus::ProjectExplorer);
        assert_eq!(workspace.editor.as_ref().unwrap().file_name(), "open.txt");
        std::fs::remove_dir_all(root).unwrap();
    }
}
