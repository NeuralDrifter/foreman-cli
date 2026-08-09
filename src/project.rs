use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;
use std::path::{Path, PathBuf};

const MAX_EDITOR_BYTES: u64 = 1024 * 1024;
const MAX_UNDO_STATES: usize = 200;
const MAX_UNDO_BYTES: usize = 8 * 1024 * 1024;
const HIDDEN_DIRECTORIES: [&str; 2] = [".git", "target"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceFocus {
    Chat,
    ProjectExplorer,
    Editor,
    Review,
}

impl WorkspaceFocus {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Chat => Self::ProjectExplorer,
            Self::ProjectExplorer => Self::Editor,
            Self::Editor => Self::Chat,
            Self::Review => Self::Chat,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProjectEntry {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
}

#[derive(Clone, Debug)]
struct EditorSnapshot {
    lines: Vec<String>,
    cursor_line: usize,
    cursor_column: usize,
    scroll_line: usize,
}

impl EditorSnapshot {
    fn byte_size(&self) -> usize {
        self.lines.iter().map(String::len).sum()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct EditorDocument {
    pub(crate) path: PathBuf,
    pub(crate) lines: Vec<String>,
    pub(crate) cursor_line: usize,
    pub(crate) cursor_column: usize,
    pub(crate) scroll_line: usize,
    pub(crate) is_dirty: bool,
    line_ending: String,
    pub(crate) last_saved_content: String,
    undo_stack: Vec<EditorSnapshot>,
    redo_stack: Vec<EditorSnapshot>,
    undo_bytes: usize,
    redo_bytes: usize,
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
            line_ending: line_ending.to_string(),
            last_saved_content: content,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            redo_bytes: 0,
        })
    }

    pub(crate) fn recover(
        path: PathBuf,
        content: String,
        last_saved_content: String,
        line_ending: String,
        cursor_line: usize,
        cursor_column: usize,
        scroll_line: usize,
    ) -> Self {
        let normalized = content.replace("\r\n", "\n");
        let mut lines = normalized
            .split('\n')
            .map(str::to_string)
            .collect::<Vec<_>>();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let cursor_line = cursor_line.min(lines.len().saturating_sub(1));
        let cursor_column = cursor_column.min(lines[cursor_line].chars().count());
        let is_dirty = content != last_saved_content;
        Self {
            path,
            lines,
            cursor_line,
            cursor_column,
            scroll_line: scroll_line.min(cursor_line),
            is_dirty,
            line_ending: if line_ending == "\r\n" { "\r\n" } else { "\n" }.to_string(),
            last_saved_content,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_bytes: 0,
            redo_bytes: 0,
        }
    }

    pub(crate) fn line_ending(&self) -> &str {
        &self.line_ending
    }

    pub(crate) fn content(&self) -> String {
        self.lines.join(&self.line_ending)
    }

    pub(crate) fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub(crate) fn handle_key(&mut self, key: &KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('z') => self.undo(),
                KeyCode::Char('y') => self.redo(),
                _ => {}
            }
            return;
        }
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
        self.record_edit();
        let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
        self.lines[self.cursor_line].insert(byte_index, character);
        self.cursor_column += 1;
        self.is_dirty = true;
    }

    fn insert_newline(&mut self) {
        self.record_edit();
        let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
        let next_line = self.lines[self.cursor_line].split_off(byte_index);
        self.cursor_line += 1;
        self.lines.insert(self.cursor_line, next_line);
        self.cursor_column = 0;
        self.is_dirty = true;
    }

    fn backspace(&mut self) {
        if self.cursor_column > 0 {
            self.record_edit();
            let line = &mut self.lines[self.cursor_line];
            let start = byte_index_at(line, self.cursor_column - 1);
            let end = byte_index_at(line, self.cursor_column);
            line.replace_range(start..end, "");
            self.cursor_column -= 1;
            self.is_dirty = true;
        } else if self.cursor_line > 0 {
            self.record_edit();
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
            self.record_edit();
            let line = &mut self.lines[self.cursor_line];
            let start = byte_index_at(line, self.cursor_column);
            let end = byte_index_at(line, self.cursor_column + 1);
            line.replace_range(start..end, "");
            self.is_dirty = true;
        } else if self.cursor_line + 1 < self.lines.len() {
            self.record_edit();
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

    fn snapshot(&self) -> EditorSnapshot {
        EditorSnapshot {
            lines: self.lines.clone(),
            cursor_line: self.cursor_line,
            cursor_column: self.cursor_column,
            scroll_line: self.scroll_line,
        }
    }

    fn record_edit(&mut self) {
        let snapshot = self.snapshot();
        self.undo_bytes += snapshot.byte_size();
        self.undo_stack.push(snapshot);
        while self.undo_stack.len() > MAX_UNDO_STATES || self.undo_bytes > MAX_UNDO_BYTES {
            let removed = self.undo_stack.remove(0);
            self.undo_bytes = self.undo_bytes.saturating_sub(removed.byte_size());
        }
        self.redo_stack.clear();
        self.redo_bytes = 0;
    }

    fn restore(&mut self, snapshot: EditorSnapshot) {
        self.lines = snapshot.lines;
        self.cursor_line = snapshot.cursor_line;
        self.cursor_column = snapshot.cursor_column;
        self.scroll_line = snapshot.scroll_line;
        self.is_dirty = self.content() != self.last_saved_content;
    }

    pub(crate) fn undo(&mut self) {
        let Some(previous) = self.undo_stack.pop() else {
            return;
        };
        self.undo_bytes = self.undo_bytes.saturating_sub(previous.byte_size());
        let current = self.snapshot();
        self.redo_bytes += current.byte_size();
        self.redo_stack.push(current);
        self.restore(previous);
    }

    pub(crate) fn redo(&mut self) {
        let Some(next) = self.redo_stack.pop() else {
            return;
        };
        self.redo_bytes = self.redo_bytes.saturating_sub(next.byte_size());
        let current = self.snapshot();
        self.undo_bytes += current.byte_size();
        self.undo_stack.push(current);
        self.restore(next);
    }

    pub(crate) fn find_next(&mut self, query: &str, reverse: bool) -> bool {
        let matches = self.matches(query);
        if matches.is_empty() {
            return false;
        }
        let current = (self.cursor_line, self.cursor_column);
        let found = if reverse {
            matches.iter().rev().find(|position| **position < current)
        } else {
            matches.iter().find(|position| **position > current)
        }
        .copied()
        .unwrap_or_else(|| {
            if reverse {
                *matches.last().unwrap()
            } else {
                matches[0]
            }
        });
        self.cursor_line = found.0;
        self.cursor_column = found.1;
        true
    }

    pub(crate) fn replace_all(&mut self, query: &str, replacement: &str) -> usize {
        if query.is_empty() {
            return 0;
        }
        let count = self
            .lines
            .iter()
            .map(|line| line.matches(query).count())
            .sum();
        if count == 0 {
            return 0;
        }
        self.record_edit();
        for line in &mut self.lines {
            *line = line.replace(query, replacement);
        }
        self.cursor_column = self.cursor_column.min(self.current_line_length());
        self.is_dirty = true;
        count
    }

    pub(crate) fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.record_edit();
        for character in text.chars() {
            if character == '\n' {
                let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
                let suffix = self.lines[self.cursor_line].split_off(byte_index);
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, suffix);
                self.cursor_column = 0;
            } else {
                let byte_index = byte_index_at(&self.lines[self.cursor_line], self.cursor_column);
                self.lines[self.cursor_line].insert(byte_index, character);
                self.cursor_column += 1;
            }
        }
        self.is_dirty = true;
    }

    pub(crate) fn replace_word_prefix(&mut self, text: &str) {
        let before_cursor = self.lines[self.cursor_line]
            .chars()
            .take(self.cursor_column)
            .collect::<String>();
        let prefix_length = before_cursor
            .chars()
            .rev()
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .count();
        if prefix_length == 0 {
            self.insert_text(text);
            return;
        }
        self.record_edit();
        let line = &mut self.lines[self.cursor_line];
        let start = byte_index_at(line, self.cursor_column - prefix_length);
        let end = byte_index_at(line, self.cursor_column);
        line.replace_range(start..end, text);
        self.cursor_column = self.cursor_column - prefix_length + text.chars().count();
        self.is_dirty = true;
    }

    pub(crate) fn jump_to_line(&mut self, one_based_line: usize) {
        self.cursor_line = one_based_line
            .saturating_sub(1)
            .min(self.lines.len().saturating_sub(1));
        self.cursor_column = self.cursor_column.min(self.current_line_length());
        self.scroll_line = self.cursor_line.saturating_sub(2);
    }

    fn matches(&self, query: &str) -> Vec<(usize, usize)> {
        if query.is_empty() {
            return Vec::new();
        }
        self.lines
            .iter()
            .enumerate()
            .flat_map(|(line_index, line)| {
                line.match_indices(query)
                    .map(move |(byte_index, _)| (line_index, line[..byte_index].chars().count()))
            })
            .collect()
    }
}

#[derive(Debug)]
pub(crate) struct ProjectWorkspace {
    pub(crate) is_visible: bool,
    pub(crate) root: PathBuf,
    pub(crate) current_dir: PathBuf,
    pub(crate) entries: Vec<ProjectEntry>,
    pub(crate) selected: usize,
    pub(crate) documents: Vec<EditorDocument>,
    pub(crate) active_document: Option<usize>,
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
            documents: Vec::new(),
            active_document: None,
            focus: WorkspaceFocus::Chat,
            status: "Tab: pane | Enter: open | Ctrl+S: save | Ctrl+D: changes".to_string(),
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
        self.open_file_path(resolved);
    }

    pub(crate) fn open_file_path(&mut self, path: PathBuf) {
        let resolved = match confined_path(&self.root, &path) {
            Ok(path) if path.is_file() => path,
            Ok(_) => {
                self.status = format!("'{}' is not a file.", path.display());
                return;
            }
            Err(error) => {
                self.status = error;
                return;
            }
        };
        if let Some(index) = self
            .documents
            .iter()
            .position(|document| document.path == resolved)
        {
            self.active_document = Some(index);
            self.focus = WorkspaceFocus::Editor;
            self.status = format!("Selected {}", self.documents[index].file_name());
            return;
        }
        match EditorDocument::open(resolved) {
            Ok(document) => {
                self.status = format!("Opened {}", document.file_name());
                self.documents.push(document);
                self.active_document = Some(self.documents.len() - 1);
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
        let root = self.root.clone();
        let Some(document) = self.active_document_mut() else {
            self.status = "No file is open.".to_string();
            return;
        };
        if let Err(error) = confined_path(&root, &document.path) {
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

    pub(crate) fn active_document(&self) -> Option<&EditorDocument> {
        self.active_document
            .and_then(|index| self.documents.get(index))
    }

    pub(crate) fn active_document_mut(&mut self) -> Option<&mut EditorDocument> {
        self.active_document
            .and_then(|index| self.documents.get_mut(index))
    }

    pub(crate) fn select_next_document(&mut self, reverse: bool) {
        if self.documents.is_empty() {
            return;
        }
        let current = self.active_document.unwrap_or(0);
        self.active_document = Some(if reverse {
            current.checked_sub(1).unwrap_or(self.documents.len() - 1)
        } else {
            (current + 1) % self.documents.len()
        });
    }

    pub(crate) fn close_active_document(&mut self) -> Result<(), String> {
        let Some(index) = self.active_document else {
            return Ok(());
        };
        if self.documents[index].is_dirty {
            return Err(format!(
                "{} has unsaved changes.",
                self.documents[index].file_name()
            ));
        }
        self.documents.remove(index);
        self.active_document = if self.documents.is_empty() {
            None
        } else {
            Some(index.min(self.documents.len() - 1))
        };
        Ok(())
    }

    pub(crate) fn force_close_active_document(&mut self) {
        let Some(index) = self.active_document else {
            return;
        };
        self.documents.remove(index);
        self.active_document = if self.documents.is_empty() {
            None
        } else {
            Some(index.min(self.documents.len() - 1))
        };
    }

    pub(crate) fn has_unsaved_documents(&self) -> bool {
        self.documents.iter().any(|document| document.is_dirty)
    }

    pub(crate) fn create_file(&mut self, name: &str) -> Result<(), String> {
        validate_entry_name(name)?;
        let path = self.current_dir.join(name);
        ensure_confined_parent(&self.root, &path)?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("Could not create '{}': {error}", path.display()))?;
        self.refresh()?;
        self.selected = self
            .entries
            .iter()
            .position(|entry| entry.path == path)
            .unwrap_or(self.selected);
        self.open_selected();
        Ok(())
    }

    pub(crate) fn selected_name(&self) -> Option<&str> {
        self.entries
            .get(self.selected)
            .map(|entry| entry.name.as_str())
    }

    pub(crate) fn rename_selected(&mut self, new_name: &str) -> Result<(), String> {
        validate_entry_name(new_name)?;
        let entry = self
            .entries
            .get(self.selected)
            .cloned()
            .ok_or_else(|| "No project entry is selected.".to_string())?;
        let source = confined_path(&self.root, &entry.path)?;
        let target = self.current_dir.join(new_name);
        ensure_confined_parent(&self.root, &target)?;
        if target.exists() {
            return Err(format!("'{}' already exists.", target.display()));
        }
        std::fs::rename(&source, &target).map_err(|error| {
            format!(
                "Could not rename '{}' to '{}': {error}",
                source.display(),
                target.display()
            )
        })?;
        for document in &mut self.documents {
            if document.path == source {
                document.path = target.clone();
            } else if entry.is_dir
                && document.path.starts_with(&source)
                && let Ok(relative) = document.path.strip_prefix(&source)
            {
                document.path = target.join(relative);
            }
        }
        self.refresh()?;
        self.selected = self
            .entries
            .iter()
            .position(|candidate| candidate.path == target)
            .unwrap_or(self.selected);
        self.status = format!("Renamed {} to {new_name}", entry.name);
        Ok(())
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

fn ensure_confined_parent(root: &Path, candidate: &Path) -> Result<(), String> {
    let parent = candidate
        .parent()
        .ok_or_else(|| format!("'{}' has no parent directory.", candidate.display()))?;
    confined_path(root, parent).map(|_| ())
}

fn validate_entry_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    let is_reserved = matches!(trimmed, "" | "." | "..");
    let has_separator = trimmed.contains(['/', '\\']);
    let has_control = trimmed.chars().any(char::is_control);
    if is_reserved || has_separator || has_control || Path::new(trimmed).is_absolute() {
        return Err(
            "Use a single file name without path separators or control characters.".to_string(),
        );
    }
    Ok(())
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
            "foreman_cli_project_workspace_{}_{}",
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
        let editor = workspace.active_document_mut().unwrap();
        editor.cursor_line = 1;
        editor.cursor_column = 1;
        editor.handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));

        workspace.save_editor();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "alpha\r\nβ!eta\r\n"
        );
        assert!(!workspace.active_document().unwrap().is_dirty);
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

        assert!(workspace.active_document().is_none());
        assert!(workspace.status.contains("binary"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dirty_document_stays_open_when_another_tab_is_opened() {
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
            .active_document_mut()
            .unwrap()
            .handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        workspace.focus = WorkspaceFocus::ProjectExplorer;
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "second.txt")
            .unwrap();

        workspace.open_selected();

        assert_eq!(
            workspace.active_document().unwrap().file_name(),
            "second.txt"
        );
        assert_eq!(workspace.documents.len(), 2);
        assert!(
            workspace
                .documents
                .iter()
                .any(|document| document.file_name() == "first.txt" && document.is_dirty)
        );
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
            .active_document_mut()
            .unwrap()
            .handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        std::fs::write(&path, "external change").unwrap();

        workspace.save_editor();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "external change");
        assert!(workspace.active_document().unwrap().is_dirty);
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
        assert_eq!(workspace.active_document().unwrap().file_name(), "open.txt");

        workspace.toggle_visibility();

        assert!(workspace.is_visible);
        assert_eq!(workspace.focus, WorkspaceFocus::ProjectExplorer);
        assert_eq!(workspace.active_document().unwrap().file_name(), "open.txt");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn undo_and_redo_restore_unicode_edits() {
        let path = test_project().join("undo.txt");
        std::fs::write(&path, "βeta").unwrap();
        let mut document = EditorDocument::open(path.clone()).unwrap();
        document.cursor_column = 1;

        document.handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        assert_eq!(document.content(), "β!eta");
        document.undo();
        assert_eq!(document.content(), "βeta");
        document.redo();
        assert_eq!(document.content(), "β!eta");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn find_wraps_and_replace_all_is_undoable() {
        let path = test_project().join("search.txt");
        std::fs::write(&path, "one two one").unwrap();
        let mut document = EditorDocument::open(path.clone()).unwrap();

        assert!(document.find_next("one", false));
        assert_eq!(document.cursor_column, 8);
        assert_eq!(document.replace_all("one", "three"), 2);
        assert_eq!(document.content(), "three two three");
        document.undo();
        assert_eq!(document.content(), "one two one");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn create_and_rename_reject_path_escape_and_keep_open_tab() {
        let root = test_project();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();

        assert!(workspace.create_file("../escape.txt").is_err());
        workspace.create_file("draft.rs").unwrap();
        assert_eq!(workspace.active_document().unwrap().file_name(), "draft.rs");
        workspace.rename_selected("final.rs").unwrap();

        assert!(root.join("final.rs").is_file());
        assert_eq!(workspace.active_document().unwrap().file_name(), "final.rs");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn opening_the_same_file_reuses_its_tab() {
        let root = test_project();
        std::fs::write(root.join("same.txt"), "content").unwrap();
        let mut workspace = ProjectWorkspace::open(root.clone()).unwrap();
        workspace.selected = workspace
            .entries
            .iter()
            .position(|entry| entry.name == "same.txt")
            .unwrap();

        workspace.open_selected();
        workspace.open_selected();

        assert_eq!(workspace.documents.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completion_prefix_replacement_is_undoable() {
        let path = test_project().join("completion.rs");
        std::fs::write(&path, "pri").unwrap();
        let mut document = EditorDocument::open(path.clone()).unwrap();
        document.cursor_column = 3;

        document.replace_word_prefix("println");
        assert_eq!(document.content(), "println");
        document.undo();
        assert_eq!(document.content(), "pri");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn undo_history_has_a_memory_budget() {
        let path = test_project().join("large.txt");
        std::fs::write(&path, "x".repeat(MAX_EDITOR_BYTES as usize - 16)).unwrap();
        let mut document = EditorDocument::open(path.clone()).unwrap();

        for _ in 0..12 {
            document.handle_key(&KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        }

        assert!(document.undo_bytes <= MAX_UNDO_BYTES);
        assert!(document.undo_stack.len() < 12);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
