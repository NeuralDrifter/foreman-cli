// In-process file tools.
//
// These are implemented entirely in Rust with std::fs — they spawn no process and
// open no socket. That is the point: in No-Shell mode `run_command` is withdrawn
// from the tool list altogether, so the agent has no mechanism to reach the
// network rather than a filter standing between it and one. A guarantee by
// absence of mechanism is checkable by reading this code.
// ---------------------------------------------------------------------------

use std::path::{Component, Path, PathBuf};

const MAX_LIST_ENTRIES: usize = 500;
const MAX_SEARCH_RESULTS: usize = 200;

/// Whether a tool accepts model-supplied filesystem paths. Every such tool must
/// pass through `confine_tool_args` before dispatch.
pub(crate) fn tool_uses_filesystem(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_files"
            | "search_files"
            | "write_file"
            | "edit_file"
            | "copy_lines"
            | "delete_lines"
            | "move_path"
            | "create_directory"
    )
}

/// Resolve every path in a file-tool call against the opened project and reject
/// anything outside it. The returned arguments contain absolute, normalized
/// paths, so validation and use operate on the same value.
pub(crate) fn confine_tool_args(
    name: &str,
    args: &serde_json::Value,
    project_root: &Path,
) -> Result<serde_json::Value, String> {
    if !args.is_object() {
        return Err("tool arguments must be a JSON object".to_string());
    }
    let mut confined = args.clone();
    match name {
        "read_file" | "list_files" | "write_file" | "edit_file" | "delete_lines"
        | "create_directory" => confine_argument(&mut confined, "path", project_root, true)?,
        "search_files" => {
            if confined.get("path").is_some() {
                confine_argument(&mut confined, "path", project_root, true)?;
            } else if let Some(object) = confined.as_object_mut() {
                object.insert(
                    "path".to_string(),
                    serde_json::Value::String(project_root.to_string_lossy().into_owned()),
                );
            }
        }
        "copy_lines" => {
            confine_argument(&mut confined, "source", project_root, true)?;
            confine_argument(&mut confined, "dest", project_root, true)?;
        }
        "move_path" => {
            confine_argument(&mut confined, "from", project_root, true)?;
            confine_argument(&mut confined, "to", project_root, true)?;
        }
        _ => return Err(format!("'{name}' is not a filesystem tool")),
    }
    Ok(confined)
}

fn confine_argument(
    args: &mut serde_json::Value,
    field: &str,
    project_root: &Path,
    required: bool,
) -> Result<(), String> {
    let Some(value) = args.get(field).and_then(serde_json::Value::as_str) else {
        return if required {
            Err(format!("Error: '{field}' is required"))
        } else {
            Ok(())
        };
    };
    let resolved = confined_path(project_root, value)?;
    let object = args
        .as_object_mut()
        .ok_or_else(|| "tool arguments must be a JSON object".to_string())?;
    object.insert(
        field.to_string(),
        serde_json::Value::String(resolved.to_string_lossy().into_owned()),
    );
    Ok(())
}

fn confined_path(project_root: &Path, supplied: &str) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(project_root)
        .map_err(|error| format!("Could not resolve the project root: {error}"))?;
    let supplied = Path::new(supplied);
    let candidate = if supplied.is_absolute() {
        supplied.to_path_buf()
    } else {
        root.join(supplied)
    };
    let normalized = normalize_path(&candidate)?;
    if !normalized.starts_with(&root) {
        return Err(format!(
            "REFUSED: '{}' is outside the opened project '{}'. Agent file tools are workspace-confined.",
            supplied.display(),
            root.display()
        ));
    }

    if normalized.exists() {
        let resolved = std::fs::canonicalize(&normalized)
            .map_err(|error| format!("Could not resolve '{}': {error}", supplied.display()))?;
        if !resolved.starts_with(&root) {
            return Err(format!(
                "REFUSED: '{}' resolves outside the opened project '{}'.",
                supplied.display(),
                root.display()
            ));
        }
        return Ok(resolved);
    }

    let mut existing = normalized.as_path();
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| format!("Could not find a safe parent for '{}'.", supplied.display()))?;
    }
    let resolved_parent = std::fs::canonicalize(existing)
        .map_err(|error| format!("Could not resolve '{}': {error}", existing.display()))?;
    if !resolved_parent.starts_with(&root) {
        return Err(format!(
            "REFUSED: '{}' has a parent outside the opened project '{}'.",
            supplied.display(),
            root.display()
        ));
    }
    Ok(normalized)
}

fn normalize_path(path: &Path) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(format!(
                        "Path '{}' escapes its filesystem root.",
                        path.display()
                    ));
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str())
            }
        }
    }
    Ok(normalized)
}

pub(crate) fn tool_list_files(args: &serde_json::Value) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    let recursive = args
        .get("recursive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut stack = vec![std::path::PathBuf::from(path)];

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                if count == 0 {
                    return format!("Error reading '{}': {}", dir.display(), e);
                }
                continue;
            }
        };
        for entry in entries.flatten() {
            if count >= MAX_LIST_ENTRIES {
                truncated = true;
                break;
            }
            let p = entry.path();
            let is_dir = p.is_dir();
            let suffix = if is_dir {
                "\\".to_string()
            } else {
                format!(
                    " ({} bytes)",
                    entry.metadata().map(|m| m.len()).unwrap_or(0)
                )
            };
            out.push_str(&format!("{}{}\n", p.display(), suffix));
            count += 1;
            if recursive && is_dir {
                stack.push(p);
            }
        }
        if truncated {
            break;
        }
    }

    if count == 0 {
        return format!("No entries under '{}'", path);
    }
    if truncated {
        out.push_str(&format!("...[truncated at {} entries]\n", MAX_LIST_ENTRIES));
    }
    out
}

/// Patterns to search for: either `"pattern": "x"` or `"pattern": ["x", "y"]`.
///
/// Multi-pattern exists because searching for several names at once is the
/// common case when tracing what a module depends on. Without it a model shells
/// out to Select-String/grep — which costs a round trip, and is impossible at all
/// in No-Shell mode, leaving agents with no way to search for more than one thing.
pub(crate) fn search_needles(args: &serde_json::Value) -> Vec<String> {
    match args.get("pattern") {
        Some(serde_json::Value::String(s)) => vec![s.to_lowercase()],
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase())
            .collect(),
        _ => Vec::new(),
    }
}

/// Append this file's matching lines to `out`; true means the result limit was
/// hit and the caller should stop walking.
fn search_in_file(
    p: &std::path::Path,
    needles: &[String],
    out: &mut String,
    hits: &mut usize,
) -> bool {
    let Ok(content) = std::fs::read_to_string(p) else {
        return false;
    };
    for (i, line) in content.lines().enumerate() {
        let lowered = line.to_lowercase();
        if needles.iter().any(|n| lowered.contains(n)) {
            out.push_str(&format!("{}:{}: {}\n", p.display(), i + 1, line.trim()));
            *hits += 1;
            if *hits >= MAX_SEARCH_RESULTS {
                return true;
            }
        }
    }
    false
}

pub(crate) fn tool_search_files(args: &serde_json::Value) -> String {
    let needles = search_needles(args);
    if needles.is_empty() {
        return "Error: 'pattern' is required (a string, or an array of strings to find any of)"
            .to_string();
    }
    let root = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let extension = args.get("extension").and_then(|v| v.as_str());

    // A silent nothing here once cost a whole campaign: searches scoped to a
    // file path returned "No matches" for symbols that plainly existed, and the
    // model spent rounds concluding the tool was flaky. Name the real problem.
    let root_path = std::path::PathBuf::from(root);
    if !root_path.exists() {
        return format!(
            "Error: path '{}' does not exist. Check the spelling, or omit 'path' to search the current directory.",
            root
        );
    }

    let mut out = String::new();
    let mut hits = 0usize;
    let mut truncated = false;

    if root_path.is_file() {
        truncated = search_in_file(&root_path, &needles, &mut out, &mut hits);
    } else {
        let mut stack = vec![root_path];
        'walk: while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if !matches!(
                        name,
                        ".git" | "target" | "node_modules" | ".venv" | "dist" | "build"
                    ) {
                        stack.push(p);
                    }
                    continue;
                }
                if let Some(ext) = extension {
                    let want = ext.trim_start_matches('.').to_lowercase();
                    let got = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_lowercase();
                    if want != got {
                        continue;
                    }
                }
                if search_in_file(&p, &needles, &mut out, &mut hits) {
                    truncated = true;
                    break 'walk;
                }
            }
        }
    }

    if truncated {
        out.push_str(&format!(
            "...[truncated at {} matches]\n",
            MAX_SEARCH_RESULTS
        ));
        return out;
    }
    if hits == 0 {
        // '|' in a single pattern is almost always an attempted regex OR, and a
        // literal miss teaches nothing unless it says so.
        let pipe_hint = if needles.len() == 1 && needles[0].contains('|') {
            " Note: patterns are literal substrings, not regex — '|' does not mean OR. \
             Pass an array of strings to match any of several patterns."
        } else {
            ""
        };
        format!(
            "No matches for [{}] under '{}'.{}",
            needles.join(", "),
            root,
            pipe_hint
        )
    } else {
        out
    }
}

/// Read a file into the model-facing output, honoring `start_line`/`end_line`
/// and the read-before-write tracker.
///
/// The single most important rule here: only the lines that actually reach the
/// model count as "read". Output over `TOOL_OUTPUT_LIMIT` is truncated *below*
/// this function by the the agent loop, so claiming those lines were read would
/// let a whole-file write proceed on a partial view. Hence `note_read` is called
/// only when the produced output is within the limit.
pub(crate) fn tool_read_file(
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };

    match std::fs::read_to_string(path) {
        Ok(content) => {
            let start_line = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            let end_line = args
                .get("end_line")
                .and_then(|v| v.as_u64())
                .unwrap_or(usize::MAX as u64) as usize;

            let lines: Vec<&str> = content.lines().collect();
            let total_lines = lines.len();
            let start_idx = start_line.saturating_sub(1).min(total_lines);
            let end_idx = end_line.min(total_lines);

            let mut chunk_output = String::new();
            if start_idx < end_idx {
                for (i, line) in lines[start_idx..end_idx].iter().enumerate() {
                    chunk_output.push_str(&format!("{}: {}\n", start_idx + i + 1, line));
                }
            }

            let mut tool_output = format!(
                "File: {} ({} lines total)\nShowing lines {} to {}:\n{}",
                path,
                total_lines,
                start_idx + 1,
                end_idx,
                chunk_output
            );

            // Only count lines that actually reached the model. Output over the
            // limit is truncated below, so claiming those lines were read would
            // let a whole-file write proceed on a partial view.
            if tool_output.len() <= TOOL_OUTPUT_LIMIT && start_idx < end_idx {
                if let Ok(mut guard) = tracker.lock() {
                    guard.note_read(path, &content, start_idx + 1, end_idx);
                }
            } else if tool_output.len() > TOOL_OUTPUT_LIMIT {
                tool_output.push_str(
                    "\n[NOTE: this output exceeds the size limit and was cut short, so these lines do NOT \
                     count as read. Re-read in smaller ranges using start_line and end_line.]",
                );
            }

            tool_output
        }
        Err(e) => format!("Error: {}", e),
    }
}

// ---------------------------------------------------------------------------
// Edit safety protocol.
//
// Born from a real incident: a whole-file write of a 2,396-line source file was
// generated by a model that hit its output-token limit mid-string. The truncated
// half was saved faithfully, deleting the rest of the file, and there was no
// commit to recover from. Four independent defences, because any one of them can
// be wrong:
//
//   1. Read-before-write. A file cannot be altered until it has been read, and a
//      whole-file replace additionally requires that EVERY line has been read.
//   2. Staleness detection. The content hash at read time must still match, so a
//      write cannot clobber a change made by someone else in the meantime.
//   3. Truncation detection. A replacement that loses a large share of the file,
//      or that leaves delimiters unbalanced when the original was balanced, is
//      refused. This is what actually catches a cut-off generation.
//   4. Automatic backups. Every mutation copies the previous content aside first,
//      so recovery never depends on the model having behaved.
//
// Note on defence 1: in the original incident the model *had* read the whole
// file, in seven chunks. Read-gating is good hygiene but it would not have
// prevented that loss — defences 3 and 4 are the ones that would.
// ---------------------------------------------------------------------------

pub(crate) const TOOL_OUTPUT_LIMIT: usize = 40000;
/// Refuse a whole-file replace that drops at least this fraction of the bytes.
const SHRINK_REFUSE_RATIO: f64 = 0.5;
/// ...or that drops at least this many lines.
const SHRINK_REFUSE_LINES: usize = 50;

#[derive(Default)]
pub(crate) struct FileTracker {
    pub(crate) reads: std::collections::HashMap<String, FileReadRecord>,
}

pub(crate) struct FileReadRecord {
    hash: u64,
    line_count: usize,
    /// Inclusive 1-indexed line ranges seen so far, merged and sorted.
    covered: Vec<(usize, usize)>,
}

fn content_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Key files by canonical path where possible so `.\src\main.rs` and an absolute
/// path are recognized as the same file.
pub(crate) fn tracker_key(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_else(|_| path.to_lowercase())
}

pub(crate) fn merge_range(covered: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start > end {
        return;
    }
    covered.push((start, end));
    covered.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(covered.len());
    for &(s, e) in covered.iter() {
        match merged.last_mut() {
            Some(last) if s <= last.1.saturating_add(1) => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    *covered = merged;
}

pub(crate) fn missing_ranges(rec: &FileReadRecord) -> Vec<(usize, usize)> {
    let mut gaps = Vec::new();
    let mut next = 1usize;
    for &(s, e) in &rec.covered {
        if s > next {
            gaps.push((next, s - 1));
        }
        next = next.max(e + 1);
    }
    if next <= rec.line_count {
        gaps.push((next, rec.line_count));
    }
    gaps
}

impl FileTracker {
    pub(crate) fn note_read(&mut self, path: &str, content: &str, start: usize, end: usize) {
        let key = tracker_key(path);
        let hash = content_hash(content);
        let line_count = content.lines().count();
        let entry = self.reads.entry(key).or_insert_with(|| FileReadRecord {
            hash,
            line_count,
            covered: Vec::new(),
        });
        // A changed file invalidates everything read before.
        if entry.hash != hash {
            entry.hash = hash;
            entry.line_count = line_count;
            entry.covered.clear();
        }
        merge_range(&mut entry.covered, start, end);
    }

    /// Shared preconditions for altering an existing file.
    pub(crate) fn check_seen(
        &self,
        path: &str,
        current: &str,
        whole_file: bool,
    ) -> Result<(), String> {
        let Some(rec) = self.reads.get(&tracker_key(path)) else {
            return Err(format!(
                "REFUSED: '{}' has not been read in this session, so it cannot be altered yet. \
                 Call read_file on it first. This exists so an edit is never written blind.",
                path
            ));
        };
        if rec.hash != content_hash(current) {
            return Err(format!(
                "REFUSED: '{}' has changed since you read it, so your view of it is stale. \
                 Read it again before altering it, then reapply your change to the current content.",
                path
            ));
        }
        if whole_file {
            let gaps = missing_ranges(rec);
            if !gaps.is_empty() {
                let shown: Vec<String> = gaps
                    .iter()
                    .take(6)
                    .map(|(s, e)| format!("{}-{}", s, e))
                    .collect();
                return Err(format!(
                    "REFUSED: replacing all of '{}' requires having read all {} of its lines, and these are unread: {}{}. \
                     Either read the missing ranges first, or make a targeted change with edit_file instead — \
                     which is preferable, because replacing a whole file means regenerating every line and risks losing \
                     the parts you did not mean to touch.",
                    path,
                    rec.line_count,
                    shown.join(", "),
                    if gaps.len() > 6 { ", ..." } else { "" }
                ));
            }
        }
        Ok(())
    }

    /// Like check_seen, but for one specific line range: the file must be
    /// current AND lines start..=end must have been read this session. Exists
    /// for the line-range tools, where a number given blind cuts the wrong
    /// code without anything looking amiss.
    pub(crate) fn check_range_seen(
        &self,
        path: &str,
        current: &str,
        start: usize,
        end: usize,
    ) -> Result<(), String> {
        self.check_seen(path, current, false)?;
        let rec = self.reads.get(&tracker_key(path)).unwrap();
        // Covered ranges are merged, so containment in a single interval is the
        // complete test.
        if rec.covered.iter().any(|&(s, e)| s <= start && end <= e) {
            Ok(())
        } else {
            Err(format!(
                "REFUSED: lines {}-{} of '{}' have not all been read in this session, so they cannot be \
                 copied or deleted by line number — operating on unread lines cuts blind. \
                 Call read_file on that range first.",
                start, end, path
            ))
        }
    }
}

/// Net open-minus-close counts for the three bracket kinds.
fn delimiter_balance(s: &str) -> (i64, i64, i64) {
    let mut b = (0i64, 0i64, 0i64);
    for c in s.chars() {
        match c {
            '{' => b.0 += 1,
            '}' => b.0 -= 1,
            '(' => b.1 += 1,
            ')' => b.1 -= 1,
            '[' => b.2 += 1,
            ']' => b.2 -= 1,
            _ => {}
        }
    }
    b
}

/// Does replacing `old` with `new` look like a cut-off generation rather than an
/// intentional edit? Returns a reason when it does.
pub(crate) fn looks_truncated(old: &str, new: &str) -> Option<String> {
    let old_lines = old.lines().count();
    let new_lines = new.lines().count();
    let lost_lines = old_lines.saturating_sub(new_lines);
    let lost_ratio = if old.is_empty() {
        0.0
    } else {
        1.0 - (new.len() as f64 / old.len() as f64)
    };

    if lost_lines >= SHRINK_REFUSE_LINES || lost_ratio >= SHRINK_REFUSE_RATIO {
        return Some(format!(
            "it would shrink the file from {} lines ({} bytes) to {} lines ({} bytes), losing {} lines",
            old_lines,
            old.len(),
            new_lines,
            new.len(),
            lost_lines
        ));
    }

    let ob = delimiter_balance(old);
    let nb = delimiter_balance(new);
    if ob == (0, 0, 0) && nb != (0, 0, 0) {
        return Some(format!(
            "the original had balanced brackets but the replacement does not \
             (net braces {}, parens {}, square {}), which is the signature of output that was cut off mid-generation",
            nb.0, nb.1, nb.2
        ));
    }
    None
}

/// Copy current content aside before a mutation. Best effort: a failed backup
/// must not block the edit, but it is reported.
fn backup_file(path: &str, content: &str) -> Option<std::path::PathBuf> {
    let dir = crate::app_paths::data_subdirectory("backups")?;
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let dest = dir.join(format!("{}_{}", stamp, name));
    std::fs::write(&dest, content).ok()?;
    Some(dest)
}

/// Back up `path`'s current content and return the note describing the result:
/// where the backup went, or a warning when none could be written.
fn backup_and_note(path: &str, content: &str) -> String {
    match backup_file(path, content) {
        Some(dest) => format!(" Previous content backed up to {}.", dest.display()),
        None => " WARNING: could not write a backup of the previous content.".to_string(),
    }
}

pub(crate) fn tool_write_file(
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let existing = std::fs::read_to_string(path).ok();

    let mut note = String::new();
    if let Some(old) = &existing {
        {
            let guard = tracker.lock().unwrap();
            if let Err(e) = guard.check_seen(path, old, true) {
                return e;
            }
        }
        if let Some(reason) = looks_truncated(old, content) {
            return format!(
                "REFUSED: this replacement of '{}' looks incomplete — {}. Nothing was written. \
                 If you are making a small change, use edit_file, which replaces an exact snippet and cannot \
                 drop the rest of the file. If the shrink is genuinely intended, say so to the user and let them \
                 confirm rather than retrying this call.",
                path, reason
            );
        }
        note = backup_and_note(path, old);
    }

    match std::fs::write(path, content) {
        Ok(()) => {
            // The file on disk is now what the model just produced, and it produced
            // all of it, so record it as fully read to keep follow-up edits working.
            if let Ok(mut guard) = tracker.lock() {
                let lines = content.lines().count();
                guard.note_read(path, content, 1, lines.max(1));
            }
            format!("Wrote {} bytes to {}.{}", content.len(), path, note)
        }
        Err(e) => format!("Error writing '{}': {}", path, e),
    }
}

/// Read the single-edit form (`old_string`/`new_string`) or the batch form
/// (`edits: [{old_string, new_string}, ...]`) into one list.
pub(crate) fn parse_edits(args: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
    if let Some(arr) = args.get("edits").and_then(|v| v.as_array()) {
        if arr.is_empty() {
            return Err("'edits' must not be empty.".to_string());
        }
        let mut out = Vec::with_capacity(arr.len());
        for (i, e) in arr.iter().enumerate() {
            let Some(old) = e.get("old_string").and_then(|v| v.as_str()) else {
                return Err(format!(
                    "edit {} of {} is missing 'old_string'.",
                    i + 1,
                    arr.len()
                ));
            };
            let new = e.get("new_string").and_then(|v| v.as_str()).unwrap_or("");
            out.push((old.to_string(), new.to_string()));
        }
        Ok(out)
    } else if let Some(old) = args.get("old_string").and_then(|v| v.as_str()) {
        let new = args
            .get("new_string")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        Ok(vec![(old.to_string(), new.to_string())])
    } else {
        Err("'old_string' (or an 'edits' array) is required.".to_string())
    }
}

/// Rewrite a snippet's line endings to match the convention `buf` actually uses.
///
/// Line endings are not semantic content and a model cannot see them: `read_file`
/// renders a `\r` invisibly, so an LF snippet matched against a CRLF file fails
/// for no visible reason. Observed in the wild: a shell command rewrote a source
/// file from LF to CRLF, after which every multi-line edit failed and the model
/// retried the identical edit four times, reading output that looked correct each
/// time. Translating instead of refusing removes a whole class of unfixable loop.
fn retarget_line_endings(buf: &str, snippet: &str) -> Option<String> {
    let buf_is_crlf = buf.contains("\r\n");
    let snippet_is_crlf = snippet.contains("\r\n");
    if buf_is_crlf == snippet_is_crlf {
        return None;
    }
    Some(if buf_is_crlf {
        snippet.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        snippet.replace("\r\n", "\n")
    })
}

/// True when the two texts differ only in whitespace. Used to explain a miss the
/// model would otherwise be unable to see.
fn same_ignoring_whitespace(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// Does `old` appear in `buf` if trailing whitespace per line is ignored? Only
/// used for diagnostics — never to decide what gets written.
fn matches_but_for_whitespace(buf: &str, old: &str) -> bool {
    if old.trim().is_empty() {
        return false;
    }
    let window = old.lines().count().max(1);
    let lines: Vec<&str> = buf.lines().collect();
    if window > lines.len() {
        return false;
    }
    (0..=lines.len() - window)
        .any(|i| same_ignoring_whitespace(&lines[i..i + window].join("\n"), old))
}

/// Longest prefix of `old` (in bytes, always on a char boundary) that appears
/// anywhere in `buf`. Substring-ness of prefixes is monotonic — if a prefix is
/// absent, every longer prefix is too — so binary search over the length works.
fn longest_found_prefix(buf: &str, old: &str) -> usize {
    let ends: Vec<usize> = old
        .char_indices()
        .skip(1)
        .map(|(i, _)| i)
        .chain([old.len()])
        .collect();
    let mut best = 0usize;
    let (mut lo, mut hi) = (0isize, ends.len() as isize - 1);
    while lo <= hi {
        let mid = (lo + hi) / 2;
        if buf.contains(&old[..ends[mid as usize]]) {
            best = ends[mid as usize];
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    best
}

/// Diagnostic for a failed exact match: locate the longest prefix of `old` that
/// really is in `buf` and show, debug-escaped, how the file and the snippet each
/// continue from there. Exists because a snippet with its backslashes in the
/// wrong order was refused five times running — the model could only re-guess
/// the invisible difference until an error message showed the actual bytes.
/// Sound wherever the prefix occurs: maximality means no occurrence continues
/// matching any further. Only used for diagnostics — never to decide a match.
fn divergence_hint(buf: &str, old: &str) -> String {
    const MIN_ANCHOR: usize = 8; // bytes; shorter anchors are coincidence, not context
    const CONTEXT: usize = 24; // chars of matched tail shown to re-anchor the reader
    const SHOW: usize = 32; // chars of each continuation shown
    let plen = longest_found_prefix(buf, old);
    if plen < MIN_ANCHOR || plen >= old.len() {
        return String::new();
    }
    let prefix = &old[..plen];
    let Some(pos) = buf.find(prefix) else {
        return String::new();
    };
    let tail_start = prefix
        .char_indices()
        .rev()
        .map(|(i, _)| i)
        .nth(CONTEXT.saturating_sub(1))
        .unwrap_or(0);
    let file_next: String = buf[pos + plen..].chars().take(SHOW).collect();
    let snip_next: String = old[plen..].chars().take(SHOW).collect();
    format!(
        " The snippet matches the file up to {:?} and then diverges: the file continues {:?} but the \
         snippet continues {:?} (both shown escaped, so every backslash is a real backslash).",
        &prefix[tail_start..],
        file_next,
        snip_next
    )
}

/// Apply replacements in order, each required to match exactly once at the moment
/// it is applied. Pure: returns the new content plus how many edits needed their
/// line endings retargeted, or an error naming which edit failed — so the caller
/// writes nothing unless every edit succeeded.
///
/// All-or-nothing matters more in a batch than in a single edit: a partially
/// applied batch would leave the file in a state neither the model nor the user
/// asked for, and the model would have to work out which half landed.
pub(crate) fn apply_replacements(
    content: &str,
    edits: &[(String, String)],
) -> Result<(String, usize), String> {
    let mut buf = content.to_string();
    let mut retargeted = 0usize;

    for (i, (old, new)) in edits.iter().enumerate() {
        let where_ = if edits.len() == 1 {
            String::new()
        } else {
            format!(" (edit {} of {})", i + 1, edits.len())
        };
        if old.is_empty() {
            return Err(format!(
                "'old_string' must not be empty{}. To create a file, use write_file.",
                where_
            ));
        }
        if old == new {
            return Err(format!(
                "'old_string' and 'new_string' are identical{}; nothing to do.",
                where_
            ));
        }

        // Prefer an exact match; fall back to the file's own line-ending style.
        let (needle, replacement, translated) = match buf.matches(old.as_str()).count() {
            1 => (old.clone(), new.clone(), false),
            0 => match retarget_line_endings(&buf, old) {
                Some(alt) if buf.matches(alt.as_str()).count() == 1 => {
                    let new_alt = retarget_line_endings(&buf, new).unwrap_or_else(|| new.clone());
                    (alt, new_alt, true)
                }
                _ => {
                    let hint = if matches_but_for_whitespace(&buf, old) {
                        " The same text IS present but differs in whitespace — check for trailing spaces, tabs \
                         vs spaces, or a blank line that is not actually empty. Reading the file will not show \
                         these; copy the snippet from a narrower read, or use write_file for the whole region."
                            .to_string()
                    } else {
                        divergence_hint(&buf, old)
                    };
                    return Err(format!(
                        "'old_string' was not found{}. Nothing was written. Read the relevant lines again and copy \
                         the snippet exactly, including indentation and line breaks. In a batch, each edit is \
                         matched against the text as left by the edits before it.{}",
                        where_, hint
                    ));
                }
            },
            n => {
                return Err(format!(
                    "'old_string' appears {} times{}, so the intended location is ambiguous. Nothing was written. \
                     Extend the snippet with surrounding lines until it identifies exactly one place.",
                    n, where_
                ));
            }
        };

        if translated {
            retargeted += 1;
        }
        buf = buf.replacen(needle.as_str(), replacement.as_str(), 1);
    }
    Ok((buf, retargeted))
}

pub(crate) fn tool_edit_file(
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    let edits = match parse_edits(args) {
        Ok(e) => e,
        Err(e) => return format!("Error: {}", e),
    };

    let current = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => return format!("Error reading '{}': {}", path, e),
    };

    {
        let guard = tracker.lock().unwrap();
        if let Err(e) = guard.check_seen(path, &current, false) {
            return e;
        }
    }

    let (updated, retargeted) = match apply_replacements(&current, &edits) {
        Ok(u) => u,
        Err(e) => {
            return format!(
                "REFUSED in '{}': {} No part of the batch was applied.",
                path, e
            );
        }
    };
    let note = backup_and_note(path, &current);

    match std::fs::write(path, &updated) {
        Ok(()) => {
            if let Ok(mut guard) = tracker.lock() {
                let lines = updated.lines().count();
                guard.note_read(path, &updated, 1, lines.max(1));
            }
            let before = current.lines().count();
            let after = updated.lines().count();
            // Say so when endings were translated: the file's convention differs
            // from what was sent, which usually means something rewrote the file
            // through a shell and the model's picture of it is subtly wrong.
            let ending_note = if retargeted > 0 {
                format!(
                    " NOTE: {} of your snippets used different line endings from this file (it uses {}); \
                     they were matched against the file's own convention. Something has probably rewritten \
                     this file through the shell — prefer read_file/write_file/edit_file for source files.",
                    retargeted,
                    if current.contains("\r\n") {
                        "CRLF"
                    } else {
                        "LF"
                    }
                )
            } else {
                String::new()
            };
            format!(
                "Edited {}: applied {} edit{} ({} lines -> {} lines).{}{}",
                path,
                edits.len(),
                if edits.len() == 1 { "" } else { "s" },
                before,
                after,
                note,
                ending_note
            )
        }
        Err(e) => format!("Error writing '{}': {}", path, e),
    }
}

/// A file's lines plus what is needed to reassemble it byte-faithfully: the
/// line-ending convention and whether the file ends with a newline. The
/// line-range tools exist to replace shell splicing, so they must never be the
/// thing that introduces line-ending drift.
struct FileLines {
    lines: Vec<String>,
    crlf: bool,
    trailing_newline: bool,
}

fn split_file_lines(content: &str) -> FileLines {
    FileLines {
        lines: content.lines().map(|l| l.to_string()).collect(),
        crlf: content.contains("\r\n"),
        trailing_newline: content.ends_with('\n'),
    }
}

fn join_file_lines(f: &FileLines) -> String {
    let term = if f.crlf { "\r\n" } else { "\n" };
    let mut out = f.lines.join(term);
    if f.trailing_newline && !f.lines.is_empty() {
        out.push_str(term);
    }
    out
}

/// Does the file use both conventions? Such a file has no single convention to
/// preserve, so rejoining necessarily normalises every line — a whole-file byte
/// change from a request about a few lines. The caller says so rather than
/// letting it happen silently, matching what edit_file already does when it
/// retargets a snippet's endings.
fn has_mixed_endings(s: &str) -> bool {
    let crlf = s.matches("\r\n").count();
    crlf > 0 && s.matches('\n').count() > crlf
}

fn normalisation_note(original: &str) -> &'static str {
    if has_mixed_endings(original) {
        " NOTE: this file contained mixed line endings (both CRLF and bare LF); every line now ends \
         CRLF, so lines outside your range changed bytes too. Something has probably rewritten this \
         file through the shell."
    } else {
        ""
    }
}

/// Parse `start_line`/`end_line` (1-based, inclusive) and validate them against
/// the file's real extent, which the error states so the model can correct
/// without another probing round.
fn parse_line_range(
    args: &serde_json::Value,
    line_count: usize,
    path: &str,
) -> Result<(usize, usize), String> {
    let start = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let end = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    if start < 1 || end < start || end > line_count {
        return Err(format!(
            "Error: invalid range {}-{} for '{}', which has {} lines. start_line and end_line are \
             1-based and inclusive, with start_line <= end_line <= the line count.",
            start, end, path, line_count
        ));
    }
    Ok((start, end))
}

pub(crate) fn tool_copy_lines(
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    let (Some(source), Some(dest)) = (
        args.get("source").and_then(|v| v.as_str()),
        args.get("dest").and_then(|v| v.as_str()),
    ) else {
        return "Error: 'source' and 'dest' are required".to_string();
    };
    // Copying a block into the file it came from would make the success
    // message's promise false: the source WOULD change, and every line after an
    // insertion point shifts, so the remembered numbers for the paired
    // delete_lines now name different code. Nothing downstream would catch it —
    // the write marks the new content fully read, so the staleness and coverage
    // gates pass on the way to cutting the wrong lines.
    if tracker_key(source) == tracker_key(dest) {
        return format!(
            "Error: 'source' and 'dest' are the same file ('{}'). copy_lines moves a block BETWEEN files; \
             copying within one file would shift the very line numbers you would then pass to delete_lines. \
             To duplicate a block in place, use edit_file.",
            source
        );
    }
    let src_content = match std::fs::read_to_string(source) {
        Ok(c) => c,
        Err(e) => return format!("Error reading '{}': {}", source, e),
    };
    let src = split_file_lines(&src_content);
    let (start, end) = match parse_line_range(args, src.lines.len(), source) {
        Ok(r) => r,
        Err(e) => return e,
    };
    {
        let guard = tracker.lock().unwrap();
        if let Err(e) = guard.check_range_seen(source, &src_content, start, end) {
            return e;
        }
    }

    let dest_existing = std::fs::read_to_string(dest).ok();
    let mut note = String::new();
    let mut out_file = match &dest_existing {
        Some(old) => {
            {
                let guard = tracker.lock().unwrap();
                if let Err(e) = guard.check_seen(dest, old, false) {
                    return e;
                }
            }
            note = backup_and_note(dest, old);
            split_file_lines(old)
        }
        // A new destination inherits the source's conventions.
        None => FileLines {
            lines: Vec::new(),
            crlf: src.crlf,
            trailing_newline: true,
        },
    };

    let explicit_dest_line = args.get("dest_line").and_then(|v| v.as_u64());
    let mut insert_at = match explicit_dest_line {
        Some(n) => {
            let n = n as usize;
            if n < 1 || n > out_file.lines.len() + 1 {
                return format!(
                    "Error: dest_line {} is out of range for '{}', which has {} lines. It is 1-based and \
                     the block is inserted BEFORE that line; omit dest_line to append at the end.",
                    n,
                    dest,
                    out_file.lines.len()
                );
            }
            n - 1
        }
        None => out_file.lines.len(),
    };

    // Appending would otherwise glue the block to whatever the file ended with,
    // leaving a seam the caller has to notice and repair after every single
    // move. An explicit dest_line is an exact instruction, so it is never
    // padded — that would shift the position the caller chose.
    let separated =
        explicit_dest_line.is_none() && out_file.lines.last().is_some_and(|l| !l.trim().is_empty());
    if separated {
        out_file.lines.push(String::new());
        insert_at += 1;
    }

    let block = src.lines[start - 1..end].to_vec();
    let copied = block.len();
    out_file.lines.splice(insert_at..insert_at, block);
    let new_content = join_file_lines(&out_file);
    match std::fs::write(dest, &new_content) {
        Ok(()) => {
            if let Ok(mut guard) = tracker.lock() {
                let lines = new_content.lines().count();
                guard.note_read(dest, &new_content, 1, lines.max(1));
            }
            format!(
                "Copied lines {}-{} of {} ({} lines) into {} at line {} ({} lines there now). \
                 The source is unchanged — after verifying the copy, remove the block there with delete_lines.{}{}{}",
                start,
                end,
                source,
                copied,
                dest,
                insert_at + 1,
                out_file.lines.len(),
                if separated {
                    " A blank line was added to separate it from the preceding content."
                } else {
                    ""
                },
                note,
                dest_existing
                    .as_deref()
                    .map(normalisation_note)
                    .unwrap_or("")
            )
        }
        Err(e) => format!("Error writing '{}': {}", dest, e),
    }
}

pub(crate) fn tool_delete_lines(
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => return format!("Error reading '{}': {}", path, e),
    };
    let mut f = split_file_lines(&content);
    let (start, end) = match parse_line_range(args, f.lines.len(), path) {
        Ok(r) => r,
        Err(e) => return e,
    };
    {
        let guard = tracker.lock().unwrap();
        if let Err(e) = guard.check_range_seen(path, &content, start, end) {
            return e;
        }
    }
    let note = backup_and_note(path, &content);
    f.lines.drain(start - 1..end);
    let new_content = join_file_lines(&f);
    match std::fs::write(path, &new_content) {
        Ok(()) => {
            if let Ok(mut guard) = tracker.lock() {
                let lines = new_content.lines().count();
                guard.note_read(path, &new_content, 1, lines.max(1));
            }
            format!(
                "Deleted lines {}-{} of {} ({} lines removed; {} remain).{}{}",
                start,
                end,
                path,
                end - start + 1,
                f.lines.len(),
                note,
                normalisation_note(&content)
            )
        }
        Err(e) => format!("Error writing '{}': {}", path, e),
    }
}

pub(crate) fn tool_move_path(args: &serde_json::Value) -> String {
    let (Some(from), Some(to)) = (
        args.get("from").and_then(|v| v.as_str()),
        args.get("to").and_then(|v| v.as_str()),
    ) else {
        return "Error: 'from' and 'to' are required".to_string();
    };
    if std::path::Path::new(to).exists() {
        return format!("Error: '{}' already exists; refusing to overwrite", to);
    }
    // A move loses the original location, so keep a copy of file contents.
    if let Ok(content) = std::fs::read_to_string(from) {
        backup_file(from, &content);
    }
    match std::fs::rename(from, to) {
        Ok(()) => format!("Moved '{}' to '{}'", from, to),
        Err(e) => format!("Error moving '{}' to '{}': {}", from, to, e),
    }
}

pub(crate) fn tool_create_directory(args: &serde_json::Value) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    match std::fs::create_dir_all(path) {
        Ok(()) => format!("Created directory '{}'", path),
        Err(e) => format!("Error creating '{}': {}", path, e),
    }
}

/// Tools that change the filesystem, and so route through the approval popup.
pub(crate) fn tool_mutates_filesystem(name: &str) -> bool {
    matches!(
        name,
        "write_file"
            | "edit_file"
            | "copy_lines"
            | "delete_lines"
            | "move_path"
            | "create_directory"
    )
}

/// Run the std::fs tool the model asked for, delegating by tool name. Shared by
/// the auto-approve and human-approval paths so the name->function map lives in
/// exactly one place — here, with the tools it dispatches.
pub(crate) fn tool_dispatch_mutating(
    name: &str,
    args: &serde_json::Value,
    tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
) -> String {
    match name {
        "write_file" => tool_write_file(args, tracker),
        "edit_file" => tool_edit_file(args, tracker),
        "copy_lines" => tool_copy_lines(args, tracker),
        "delete_lines" => tool_delete_lines(args, tracker),
        "move_path" => tool_move_path(args),
        _ => tool_create_directory(args),
    }
}

/// A one-line description of what a mutating tool call would change, for the
/// approval prompt. A batch is summarised by its edit count, because the user
/// approves every change in it and the count is the point.
pub(crate) fn tool_summarize_mutation(name: &str, args: &serde_json::Value) -> String {
    match name {
        "write_file" => format!(
            "write_file: {} ({} bytes, WHOLE FILE)",
            args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
            args.get("content")
                .and_then(|v| v.as_str())
                .map(|c| c.len())
                .unwrap_or(0)
        ),
        "edit_file" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
            match parse_edits(args) {
                Ok(edits) if edits.len() == 1 => format!(
                    "edit_file: {} (replace {} bytes with {} bytes)",
                    path,
                    edits[0].0.len(),
                    edits[0].1.len()
                ),
                Ok(edits) => {
                    let old: usize = edits.iter().map(|(o, _)| o.len()).sum();
                    let new: usize = edits.iter().map(|(_, n)| n.len()).sum();
                    format!(
                        "edit_file: {} ({} edits, replace {} bytes with {} bytes)",
                        path,
                        edits.len(),
                        old,
                        new
                    )
                }
                Err(e) => format!("edit_file: {} (malformed: {})", path, e),
            }
        }
        "copy_lines" => format!(
            "copy_lines: {} lines {}-{} -> {}",
            args.get("source").and_then(|v| v.as_str()).unwrap_or("?"),
            args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(0),
            args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(0),
            args.get("dest").and_then(|v| v.as_str()).unwrap_or("?")
        ),
        "delete_lines" => format!(
            "delete_lines: {} lines {}-{}",
            args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
            args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(0),
            args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(0)
        ),
        "move_path" => format!(
            "move_path: {} -> {}",
            args.get("from").and_then(|v| v.as_str()).unwrap_or("?"),
            args.get("to").and_then(|v| v.as_str()).unwrap_or("?")
        ),
        _ => format!(
            "create_directory: {}",
            args.get("path").and_then(|v| v.as_str()).unwrap_or("?")
        ),
    }
}

#[cfg(test)]
mod workspace_confinement_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn workspace() -> PathBuf {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "foreman_cli_tool_workspace_{}_{}",
            std::process::id(),
            sequence
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn every_file_tool_is_classified_for_confinement() {
        for name in [
            "read_file",
            "list_files",
            "search_files",
            "write_file",
            "edit_file",
            "copy_lines",
            "delete_lines",
            "move_path",
            "create_directory",
        ] {
            assert!(tool_uses_filesystem(name), "{name} bypasses confinement");
        }
        assert!(!tool_uses_filesystem("run_command"));
    }

    #[test]
    fn relative_paths_resolve_inside_the_workspace() {
        let root = workspace();
        let args = serde_json::json!({ "path": "src/new.rs", "content": "" });

        let confined = confine_tool_args("write_file", &args, &root).unwrap();

        assert_eq!(
            confined["path"].as_str().map(PathBuf::from),
            Some(std::fs::canonicalize(&root).unwrap().join("src/new.rs"))
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parent_and_absolute_paths_outside_the_workspace_are_refused() {
        let root = workspace();
        let outside = root.parent().unwrap().join("outside.txt");
        for path in ["../outside.txt".to_string(), outside.display().to_string()] {
            let args = serde_json::json!({ "path": path });
            assert!(confine_tool_args("read_file", &args, &root).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_path_in_copy_and_move_calls_is_confined() {
        let root = workspace();
        let outside = root.parent().unwrap().join("outside.txt");
        let copy = serde_json::json!({
            "source": "inside.txt",
            "dest": outside.display().to_string()
        });
        let move_call = serde_json::json!({
            "from": outside.display().to_string(),
            "to": "inside.txt"
        });

        assert!(confine_tool_args("copy_lines", &copy, &root).is_err());
        assert!(confine_tool_args("move_path", &move_call, &root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod line_range_tests {
    use super::*;
    use crate::policy::ShellPolicy;
    use crate::tools::get_tools;

    fn arc_tracker() -> std::sync::Arc<std::sync::Mutex<FileTracker>> {
        std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default()))
    }

    /// Write a file, then mark it fully read in the tracker — the state a model
    /// is in after an honest read_file.
    fn write_and_read(
        dir: &std::path::Path,
        name: &str,
        content: &str,
        t: &std::sync::Arc<std::sync::Mutex<FileTracker>>,
    ) -> String {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        let path = p.to_string_lossy().to_string();
        t.lock()
            .unwrap()
            .note_read(&path, content, 1, content.lines().count().max(1));
        path
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_block_moves_between_files_without_being_retyped() {
        let dir = temp("foreman_cli_lines_move_test");
        let t = arc_tracker();
        let src = write_and_read(
            &dir,
            "src.rs",
            "line one\nline two\nline three\nline four\nline five\n",
            &t,
        );
        let dest = dir.join("dest.rs").to_string_lossy().to_string();

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 2, "end_line": 4, "dest": dest}),
            &t,
        );
        assert!(out.starts_with("Copied"), "{out}");
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            "line two\nline three\nline four\n"
        );

        let out = tool_delete_lines(
            &serde_json::json!({"path": src, "start_line": 2, "end_line": 4}),
            &t,
        );
        assert!(out.starts_with("Deleted"), "{out}");
        assert!(
            out.contains("backed up"),
            "deletion must be recoverable: {out}"
        );
        assert_eq!(
            std::fs::read_to_string(&src).unwrap(),
            "line one\nline five\n"
        );
    }

    /// The copied block adopts the destination's line-ending convention, so a
    /// move between an LF file and a CRLF file cannot produce a mixed file.
    #[test]
    fn copied_lines_adopt_the_destinations_line_endings() {
        let dir = temp("foreman_cli_lines_crlf_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "alpha\nbeta\n", &t);
        let dest = write_and_read(&dir, "dest.rs", "one\r\ntwo\r\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 2, "dest": dest, "dest_line": 2}),
            &t,
        );
        assert!(out.starts_with("Copied"), "{out}");
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            "one\r\nalpha\r\nbeta\r\ntwo\r\n"
        );
    }

    /// Deleting from a CRLF file keeps it CRLF — the drift that once made every
    /// subsequent exact-match edit fail invisibly.
    #[test]
    fn deletion_preserves_the_files_line_endings() {
        let dir = temp("foreman_cli_lines_delete_crlf_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\r\nc\r\nd\r\n", &t);

        let out = tool_delete_lines(
            &serde_json::json!({"path": p, "start_line": 2, "end_line": 3}),
            &t,
        );
        assert!(out.starts_with("Deleted"), "{out}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nd\r\n");
    }

    /// Read-before-cut: a range that was never read cannot be copied or
    /// deleted. Line numbers given blind move the wrong code silently.
    #[test]
    fn an_unread_range_cannot_be_relocated() {
        let dir = temp("foreman_cli_lines_unread_test");
        let t = arc_tracker();
        let p = dir.join("f.rs");
        std::fs::write(&p, "a\nb\nc\n").unwrap();
        let path = p.to_string_lossy().to_string();
        // Only line 1 was read; lines 2-3 are unseen.
        t.lock().unwrap().note_read(&path, "a\nb\nc\n", 1, 1);

        let dest = dir.join("d.rs").to_string_lossy().to_string();
        let out = tool_copy_lines(
            &serde_json::json!({"source": path, "start_line": 2, "end_line": 3, "dest": dest}),
            &t,
        );
        assert!(out.starts_with("REFUSED"), "{out}");
        assert!(out.contains("read"), "must say how to proceed: {out}");

        let out = tool_delete_lines(
            &serde_json::json!({"path": path, "start_line": 2, "end_line": 3}),
            &t,
        );
        assert!(out.starts_with("REFUSED"), "{out}");
    }

    /// A stale view refuses, same as edit_file: line numbers into a file that
    /// changed since the read would cut the wrong lines.
    #[test]
    fn a_stale_view_refuses_line_operations() {
        let dir = temp("foreman_cli_lines_stale_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\nc\n", &t);
        std::fs::write(&p, "a\nCHANGED\nc\n").unwrap();

        let out = tool_delete_lines(
            &serde_json::json!({"path": p, "start_line": 2, "end_line": 2}),
            &t,
        );
        assert!(out.starts_with("REFUSED"), "{out}");
        assert!(out.contains("stale") || out.contains("changed"), "{out}");
    }

    #[test]
    fn nonsense_ranges_are_refused_with_the_files_real_extent() {
        let dir = temp("foreman_cli_lines_range_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\nc\n", &t);
        let dest = dir.join("d.rs").to_string_lossy().to_string();

        for bad in [
            serde_json::json!({"source": p, "start_line": 0, "end_line": 2, "dest": dest}),
            serde_json::json!({"source": p, "start_line": 3, "end_line": 2, "dest": dest}),
            serde_json::json!({"source": p, "start_line": 1, "end_line": 99, "dest": dest}),
        ] {
            let out = tool_copy_lines(&bad, &t);
            assert!(out.starts_with("Error"), "{out}");
            assert!(
                out.contains("3 lines"),
                "must state the file's real extent: {out}"
            );
        }
    }

    /// Copying a block into the file it came from is refused. The success
    /// message promises "the source is unchanged", and the paired delete_lines
    /// step depends on that: insert above the block and every later line shifts,
    /// so the model's remembered numbers now name the wrong code. Nothing would
    /// catch it either — the write marks the new content fully read, so the
    /// staleness and coverage gates both pass on the way to deleting the wrong
    /// lines. Duplicating inside one file is edit_file's job.
    #[test]
    fn copying_a_block_into_its_own_file_is_refused() {
        let dir = temp("foreman_cli_lines_selfcopy_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\nc\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": p, "start_line": 1, "end_line": 2, "dest": p, "dest_line": 1}),
            &t,
        );
        assert!(out.starts_with("Error"), "{out}");
        assert!(out.contains("same file"), "must name the reason: {out}");
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "a\nb\nc\n",
            "nothing written"
        );
    }

    /// The same file named two ways is still the same file.
    #[test]
    fn self_copy_is_caught_through_a_different_spelling() {
        let dir = temp("foreman_cli_lines_selfcopy_alias_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\n", &t);
        let alias = dir.join(".").join("f.rs").to_string_lossy().to_string();

        let out = tool_copy_lines(
            &serde_json::json!({"source": p, "start_line": 1, "end_line": 1, "dest": alias}),
            &t,
        );
        assert!(out.starts_with("Error"), "{out}");
        assert!(out.contains("same file"), "{out}");
    }

    /// A file with both conventions has no single convention to preserve, so
    /// rejoining normalises every line — a whole-file byte change from a
    /// one-line request. edit_file already discloses ending retargeting; these
    /// tools must be equally honest rather than silently rewriting the rest.
    /// The asserted phrase must not appear in the temp path, or the test passes
    /// on its own directory name and can never fail.
    const NORMALISE_NOTE: &str = "mixed line endings";

    #[test]
    fn normalising_a_file_of_both_conventions_is_disclosed() {
        let dir = temp("foreman_cli_lines_bothconv_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\nc\r\nd\r\n", &t);
        assert!(
            !p.contains(NORMALISE_NOTE),
            "path must not satisfy the assertion: {p}"
        );

        let out = tool_delete_lines(
            &serde_json::json!({"path": p, "start_line": 2, "end_line": 2}),
            &t,
        );
        assert!(out.starts_with("Deleted"), "{out}");
        assert!(
            out.contains(NORMALISE_NOTE),
            "must disclose the whole-file normalisation: {out}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nc\r\nd\r\n");
    }

    /// ...and a file with one consistent convention gets no such note, so the
    /// warning stays meaningful.
    #[test]
    fn a_consistent_file_gets_no_normalisation_note() {
        let dir = temp("foreman_cli_lines_uniform_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\r\nc\r\n", &t);

        let out = tool_delete_lines(
            &serde_json::json!({"path": p, "start_line": 2, "end_line": 2}),
            &t,
        );
        assert!(
            !out.contains(NORMALISE_NOTE),
            "no note when there is nothing to disclose: {out}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nc\r\n");
    }

    /// Appending a block to a non-empty file separates it with one blank line.
    /// Without this the block is glued to the previous line, and a whole
    /// campaign's worth of appends each needed a follow-up edit to repair the
    /// seam — six for six, every one of them noticed and fixed by hand.
    #[test]
    fn an_appended_block_is_separated_from_what_it_follows() {
        let dir = temp("foreman_cli_lines_seam_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "fn moved() {}\n", &t);
        let dest = write_and_read(&dir, "dest.rs", "fn existing() {}\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": dest}),
            &t,
        );
        assert!(out.starts_with("Copied"), "{out}");
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            "fn existing() {}\n\nfn moved() {}\n",
            "one blank line between the old tail and the new block"
        );
        assert!(
            out.contains("blank line"),
            "the added separator must be stated: {out}"
        );
    }

    /// ...but not a second one when the file already ends blank, and not at the
    /// top of a file that had no content to separate from.
    #[test]
    fn no_separator_is_added_where_there_is_nothing_to_separate() {
        let dir = temp("foreman_cli_lines_noseam_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "moved\n", &t);

        let fresh = dir.join("fresh.rs").to_string_lossy().to_string();
        tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": fresh}),
            &t,
        );
        assert_eq!(
            std::fs::read_to_string(&fresh).unwrap(),
            "moved\n",
            "no leading blank in a new file"
        );

        let padded = write_and_read(&dir, "padded.rs", "existing\n\n", &t);
        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": padded}),
            &t,
        );
        assert_eq!(
            std::fs::read_to_string(&padded).unwrap(),
            "existing\n\nmoved\n",
            "no double blank"
        );
        assert!(
            !out.contains("blank line"),
            "nothing was added, so say nothing: {out}"
        );
    }

    /// An explicit dest_line is an exact instruction; inserting a separator
    /// there would shift the very position the caller chose.
    #[test]
    fn an_explicit_destination_line_is_placed_exactly() {
        let dir = temp("foreman_cli_lines_exact_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "inserted\n", &t);
        let dest = write_and_read(&dir, "dest.rs", "one\ntwo\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": dest, "dest_line": 2}),
            &t,
        );
        assert_eq!(
            std::fs::read_to_string(&dest).unwrap(),
            "one\ninserted\ntwo\n"
        );
        assert!(
            !out.contains("blank line"),
            "exact placement is not padded: {out}"
        );
    }

    /// Both tools remain available in an interactive No-Shell session and use
    /// the normal mutation approval gate.
    #[test]
    fn line_tools_are_offered_without_a_shell_and_gated_like_writes() {
        let names: Vec<String> = get_tools(ShellPolicy::NoShell, 0)
            .into_iter()
            .map(|t| t.function.name)
            .collect();
        assert!(names.contains(&"copy_lines".to_string()));
        assert!(names.contains(&"delete_lines".to_string()));
        assert!(
            tool_mutates_filesystem("copy_lines"),
            "copy_lines writes the destination"
        );
        assert!(tool_mutates_filesystem("delete_lines"));
    }

    /// A read_file slice returns exactly the requested lines, 1-indexed, and
    /// marks only that range as read in the tracker — the slice, not the whole
    /// file.
    #[test]
    fn read_file_returns_the_requested_slice_and_counts_only_it_as_read() {
        let dir = temp("foreman_cli_read_file_slice");
        let t = arc_tracker();
        let p = dir.join("f.rs");
        std::fs::write(&p, "a\nb\nc\nd\ne\n").unwrap();
        let path = p.to_string_lossy().to_string();

        let out = tool_read_file(
            &serde_json::json!({"path": path, "start_line": 2, "end_line": 4}),
            &t,
        );
        assert!(
            out.contains("(5 lines total)"),
            "must report total lines: {out}"
        );
        assert!(out.contains("Showing lines 2 to 4:"), "header: {out}");
        assert!(out.contains("2: b"), "line 2: {out}");
        assert!(out.contains("3: c"), "line 3: {out}");
        assert!(out.contains("4: d"), "line 4: {out}");
        assert!(!out.contains("1: a"), "must not include line 1: {out}");

        // A slice of lines 2-4 must not satisfy the whole-file read gate: a
        // whole-file replace would still be refused as covering unread lines.
        let whole_file = tool_write_file(
            &serde_json::json!({"path": path, "content": "replacement\n"}),
            &t,
        );
        assert!(
            whole_file.starts_with("REFUSED"),
            "partial read must not permit a whole-file replace: {whole_file}"
        );
    }
}

#[cfg(test)]
mod edit_safety_tests {
    use super::*;

    fn tracker() -> FileTracker {
        FileTracker::default()
    }

    /// Reconstruct the shape of the real incident: a 2,396-line file whose
    /// replacement was cut off just past the halfway point.
    fn big_file(lines: usize) -> String {
        let mut s = String::from("fn main() {\n");
        for i in 0..lines {
            s.push_str(&format!("    let x{} = {};\n", i, i));
        }
        s.push_str("}\n");
        s
    }

    #[test]
    fn unread_file_cannot_be_altered() {
        let t = tracker();
        let err = t
            .check_seen("some/file.rs", "content\n", false)
            .unwrap_err();
        assert!(err.contains("has not been read"), "{err}");
    }

    #[test]
    fn partial_read_blocks_whole_file_replace_but_allows_targeted_edit() {
        let content = big_file(100);
        let mut t = tracker();
        t.note_read("f.rs", &content, 1, 40);

        let err = t.check_seen("f.rs", &content, true).unwrap_err();
        assert!(err.contains("requires having read all"), "{err}");
        // A surgical edit only needs a current, non-stale view.
        assert!(t.check_seen("f.rs", &content, false).is_ok());
    }

    #[test]
    fn chunked_reads_add_up_to_full_coverage() {
        let content = big_file(100);
        let total = content.lines().count();
        let mut t = tracker();
        for start in (1..=total).step_by(25) {
            t.note_read("f.rs", &content, start, (start + 24).min(total));
        }
        assert!(
            t.check_seen("f.rs", &content, true).is_ok(),
            "seven-chunk style reads should satisfy the whole-file gate"
        );
    }

    #[test]
    fn changed_file_invalidates_earlier_reads() {
        let before = big_file(100);
        let after = big_file(101);
        let mut t = tracker();
        t.note_read("f.rs", &before, 1, before.lines().count());
        assert!(t.check_seen("f.rs", &before, true).is_ok());

        let err = t.check_seen("f.rs", &after, true).unwrap_err();
        assert!(err.contains("changed since you read it"), "{err}");
    }

    #[test]
    fn truncated_replacement_is_detected_by_size() {
        let old = big_file(2394);
        let new: String = old.lines().take(1418).collect::<Vec<_>>().join("\n");
        let reason = looks_truncated(&old, &new).expect("a halved file must be refused");
        assert!(reason.contains("losing"), "{reason}");
    }

    #[test]
    fn truncated_replacement_is_detected_by_unbalanced_brackets() {
        // Small enough to pass the size heuristic, but structurally cut off.
        let old = "fn a() {\n    ok();\n}\n";
        let new = "fn a() {\n    ok();\n    more();\n    and_more();\n";
        let reason = looks_truncated(old, new).expect("unbalanced braces must be refused");
        assert!(reason.contains("balanced brackets"), "{reason}");
    }

    #[test]
    fn ordinary_edits_are_not_mistaken_for_truncation() {
        let old = big_file(100);
        let new = old.replace("let x5 = 5;", "let x5 = 500;");
        assert!(looks_truncated(&old, &new).is_none());

        // Deleting a handful of lines is normal work.
        let trimmed: String = old
            .lines()
            .take(old.lines().count() - 5)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n}\n";
        assert!(looks_truncated(&old, &trimmed).is_none());
    }

    #[test]
    fn growing_a_file_is_always_fine() {
        let old = big_file(10);
        let new = big_file(400);
        assert!(looks_truncated(&old, &new).is_none());
    }

    #[test]
    fn coverage_gaps_are_reported_precisely() {
        let content = big_file(100);
        let total = content.lines().count();
        let mut t = tracker();
        t.note_read("f.rs", &content, 1, 10);
        t.note_read("f.rs", &content, 30, total);
        let rec = t.reads.get(&tracker_key("f.rs")).unwrap();
        assert_eq!(missing_ranges(rec), vec![(11, 29)]);
    }

    #[test]
    fn adjacent_ranges_merge() {
        let mut covered = Vec::new();
        merge_range(&mut covered, 1, 10);
        merge_range(&mut covered, 11, 20);
        assert_eq!(covered, vec![(1, 20)]);
    }
}

#[cfg(test)]
mod multi_pattern_search_tests {
    use super::*;
    use crate::policy::ShellPolicy;
    use crate::tools::get_tools;

    #[test]
    fn accepts_a_single_pattern_or_an_array() {
        assert_eq!(
            search_needles(&serde_json::json!({"pattern": "Foo"})),
            vec!["foo"]
        );
        assert_eq!(
            search_needles(&serde_json::json!({"pattern": ["Foo", "BAR"]})),
            vec!["foo", "bar"]
        );
        assert!(search_needles(&serde_json::json!({})).is_empty());
        assert!(search_needles(&serde_json::json!({"pattern": []})).is_empty());
    }

    /// Multi-pattern is what let the model stop shelling out to Select-String —
    /// which it could not do at all in No-Shell mode.
    #[test]
    fn search_is_available_without_a_shell() {
        let names: Vec<String> = get_tools(ShellPolicy::NoShell, 0)
            .into_iter()
            .map(|t| t.function.name)
            .collect();
        assert!(names.contains(&"search_files".to_string()));
        assert!(!names.contains(&"run_command".to_string()));
    }

    /// Regression: a refactor campaign scoped searches to 'src/main.rs' and every
    /// one came back "No matches" — read_dir on a file fails, and the failure was
    /// silently swallowed. The model concluded the tool was flaky and rechecked
    /// the same symbols five separate times. A file path must search that file.
    #[test]
    fn a_file_path_is_searched_as_that_file() {
        let dir = std::env::temp_dir().join("foreman_cli_search_file_root_test");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("needle.rs");
        std::fs::write(&file, "fn unrelated() {}\nfn wanted_symbol() {}\n").unwrap();

        let out = tool_search_files(&serde_json::json!({
            "pattern": "wanted_symbol",
            "path": file.to_string_lossy(),
        }));
        assert!(out.contains("wanted_symbol"), "must find the match: {out}");
        assert!(out.contains(":2:"), "must report the line number: {out}");
    }

    /// A path that does not exist is an error, not a truthful-looking "No
    /// matches" — silence here sends the model hunting for a search-tool bug.
    #[test]
    fn a_missing_path_is_an_error_not_an_empty_result() {
        let out = tool_search_files(&serde_json::json!({
            "pattern": "anything",
            "path": "definitely/not/a/real/path",
        }));
        assert!(out.starts_with("Error"), "must refuse loudly: {out}");
        assert!(out.contains("does not exist"), "{out}");
    }

    /// The description must say patterns are literal and that a file path is a
    /// valid search root, so the model does not have to learn either by failing.
    #[test]
    fn search_description_teaches_literal_patterns_and_file_roots() {
        let desc = get_tools(ShellPolicy::NoShell, 0)
            .into_iter()
            .find(|t| t.function.name == "search_files")
            .expect("search_files is always offered")
            .function
            .description;
        assert!(
            desc.contains("LITERAL"),
            "must warn patterns are not regex: {desc}"
        );
        assert!(
            desc.contains("single file"),
            "must offer file paths as roots: {desc}"
        );
    }

    /// Regression: the model passed "fn alpha|fn beta" expecting regex
    /// alternation, got "No matches", and concluded multi-pattern search was
    /// broken. The miss message must teach that patterns are literal and that an
    /// array is how you match any-of.
    #[test]
    fn a_pipe_pattern_miss_explains_literal_matching() {
        let dir = std::env::temp_dir().join("foreman_cli_search_pipe_hint_test");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("code.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();

        let out = tool_search_files(&serde_json::json!({
            "pattern": "fn alpha|fn beta",
            "path": dir.to_string_lossy(),
        }));
        assert!(out.contains("No matches"), "{out}");
        assert!(
            out.contains("literal"),
            "must say matching is literal: {out}"
        );
        assert!(out.contains("array"), "must point at the array form: {out}");
    }
}

#[cfg(test)]
mod batch_edit_tests {
    use super::*;

    fn edits(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(o, n)| (o.to_string(), n.to_string()))
            .collect()
    }

    #[test]
    fn single_edit_still_works() {
        let (out, retargeted) =
            apply_replacements("hello world", &edits(&[("world", "there")])).unwrap();
        assert_eq!(out, "hello there");
        assert_eq!(retargeted, 0);
    }

    /// The case the campaign hit over and over: several private fields in one file.
    #[test]
    fn several_edits_apply_in_one_pass() {
        let src = "struct A { x: u8, y: u8, z: u8 }";
        let (out, _) = apply_replacements(
            src,
            &edits(&[
                ("x: u8", "pub x: u8"),
                ("y: u8", "pub y: u8"),
                ("z: u8", "pub z: u8"),
            ]),
        )
        .unwrap();
        assert_eq!(out, "struct A { pub x: u8, pub y: u8, pub z: u8 }");
    }

    /// All-or-nothing: a bad edit anywhere in the batch discards the whole thing,
    /// so the file never lands in a half-applied state.
    #[test]
    fn one_bad_edit_discards_the_whole_batch() {
        let src = "alpha beta gamma";
        let err = apply_replacements(
            src,
            &edits(&[("alpha", "ALPHA"), ("nonexistent", "x"), ("gamma", "GAMMA")]),
        )
        .unwrap_err();
        assert!(
            err.contains("edit 2 of 3"),
            "must name the failing edit: {err}"
        );
        assert!(err.contains("not found"), "{err}");
    }

    #[test]
    fn ambiguous_edit_is_refused_with_its_position() {
        let err = apply_replacements("dup dup", &edits(&[("dup", "one")])).unwrap_err();
        assert!(err.contains("appears 2 times"), "{err}");
    }

    /// Each edit sees the text left by the previous ones, so an edit can target
    /// something an earlier edit created.
    #[test]
    fn later_edits_see_earlier_results() {
        let (out, _) = apply_replacements("a", &edits(&[("a", "b"), ("b", "c")])).unwrap();
        assert_eq!(out, "c");
    }

    /// Regression: a shell command rewrote a source file LF -> CRLF, after which
    /// every multi-line edit failed. `\r` is invisible in read_file output, so the
    /// model retried the identical edit four times and had to be stopped by hand.
    /// A snippet that matches once under the file's own convention now applies.
    #[test]
    fn lf_snippet_applies_to_a_crlf_file() {
        let file = "mod domain;\r\n\r\nuse crate::domain::*;\r\nuse std::io;\r\n";
        let (out, retargeted) = apply_replacements(
            file,
            &edits(&[(
                "mod domain;\n\nuse crate::domain::*;",
                "mod domain;\nmod tools;\n\nuse crate::domain::*;",
            )]),
        )
        .unwrap();
        assert_eq!(retargeted, 1, "should report that endings were retargeted");
        assert!(out.contains("mod tools;"), "the edit landed: {out:?}");
        assert!(
            !out.contains('\n') || out.contains("\r\n"),
            "file stays CRLF: {out:?}"
        );
        assert!(
            !out.replace("\r\n", "").contains('\n'),
            "no stray bare LF introduced: {out:?}"
        );
    }

    /// And the reverse, so a CRLF snippet works against an LF file.
    #[test]
    fn crlf_snippet_applies_to_an_lf_file() {
        let (out, retargeted) =
            apply_replacements("a\nb\n", &edits(&[("a\r\nb", "a\r\nX\r\nb")])).unwrap();
        assert_eq!(retargeted, 1);
        assert_eq!(out, "a\nX\nb\n");
    }

    /// A genuine miss must stay a miss — translation must not invent matches.
    #[test]
    fn line_ending_tolerance_does_not_invent_matches() {
        let err =
            apply_replacements("a\r\nb\r\n", &edits(&[("totally\nabsent", "x")])).unwrap_err();
        assert!(err.contains("not found"), "{err}");
    }

    /// Whitespace-only differences are diagnosed rather than silently accepted,
    /// because they are equally invisible to the model but not safe to guess at.
    #[test]
    fn whitespace_near_miss_is_explained() {
        let err = apply_replacements(
            "let x = 1;\n    \nlet y = 2;\n",
            &edits(&[("let x = 1;\n\nlet y = 2;", "z")]),
        )
        .unwrap_err();
        assert!(
            err.contains("differs in whitespace"),
            "must explain the invisible difference: {err}"
        );
    }

    #[test]
    fn both_argument_forms_parse() {
        let single = serde_json::json!({"path": "f", "old_string": "a", "new_string": "b"});
        assert_eq!(parse_edits(&single).unwrap(), edits(&[("a", "b")]));

        let batch = serde_json::json!({
            "path": "f",
            "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}]
        });
        assert_eq!(
            parse_edits(&batch).unwrap(),
            edits(&[("a", "b"), ("c", "d")])
        );

        assert!(parse_edits(&serde_json::json!({"path": "f"})).is_err());
        assert!(parse_edits(&serde_json::json!({"path": "f", "edits": []})).is_err());
    }

    /// Regression: a snippet whose backslashes were transcribed in the wrong
    /// order (`\.\src` for `.\src`) was refused five times in a row, because the
    /// refusal never said WHERE the mismatch began. The model re-guessed the
    /// escaping each round instead of being shown the file's actual bytes. The
    /// error must now pinpoint the divergence, debug-escaped so backslashes and
    /// other invisibles are unambiguous.
    #[test]
    fn a_near_miss_shows_where_the_snippet_diverges() {
        let src = "/// Key files by canonical path so `.\\src\\main.rs` stays stable\nfn f() {}\n";
        let err = apply_replacements(
            src,
            &edits(&[(
                "/// Key files by canonical path so `\\.\\src\\main.rs` stays stable",
                "x",
            )]),
        )
        .unwrap_err();
        assert!(err.contains("diverges"), "must locate the mismatch: {err}");
        assert!(err.contains("the file continues"), "{err}");
        assert!(
            err.contains(".\\\\src\\\\main"),
            "must show the file's continuation debug-escaped: {err}"
        );
    }

    /// A snippet that shares nothing with the file gets the plain refusal — the
    /// divergence hint only appears when there is a real anchor to report.
    #[test]
    fn a_total_miss_stays_terse() {
        let err = apply_replacements("alpha beta\n", &edits(&[("zzz qqq", "x")])).unwrap_err();
        assert!(err.contains("not found"), "{err}");
        assert!(
            !err.contains("diverges"),
            "no divergence noise on a total miss: {err}"
        );
    }
}
