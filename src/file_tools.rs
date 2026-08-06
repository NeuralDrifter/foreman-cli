// In-process file tools.
//
// These are implemented entirely in Rust with std::fs — they spawn no process and
// open no socket. That is the point: in No-Shell mode `run_command` is withdrawn
// from the tool list altogether, so the agent has no mechanism to reach the
// network rather than a filter standing between it and one. A guarantee by
// absence of mechanism is checkable by reading this code.
// ---------------------------------------------------------------------------

const MAX_LIST_ENTRIES: usize = 500;
const MAX_SEARCH_RESULTS: usize = 200;

pub(crate) fn tool_list_files(args: &serde_json::Value) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    let recursive = args.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);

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
                format!(" ({} bytes)", entry.metadata().map(|m| m.len()).unwrap_or(0))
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
fn search_in_file(p: &std::path::Path, needles: &[String], out: &mut String, hits: &mut usize) -> bool {
    let Ok(content) = std::fs::read_to_string(p) else { return false };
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
        return "Error: 'pattern' is required (a string, or an array of strings to find any of)".to_string();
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
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if !matches!(name, ".git" | "target" | "node_modules" | ".venv" | "dist" | "build") {
                        stack.push(p);
                    }
                    continue;
                }
                if let Some(ext) = extension {
                    let want = ext.trim_start_matches('.').to_lowercase();
                    let got = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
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
        out.push_str(&format!("...[truncated at {} matches]\n", MAX_SEARCH_RESULTS));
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
        format!("No matches for [{}] under '{}'.{}", needles.join(", "), root, pipe_hint)
    } else {
        out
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
    pub(crate) fn check_seen(&self, path: &str, current: &str, whole_file: bool) -> Result<(), String> {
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
                let shown: Vec<String> = gaps.iter().take(6).map(|(s, e)| format!("{}-{}", s, e)).collect();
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
    pub(crate) fn check_range_seen(&self, path: &str, current: &str, start: usize, end: usize) -> Result<(), String> {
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
            old_lines, old.len(), new_lines, new.len(), lost_lines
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
    let dir = dirs::home_dir()?.join(".fugue").join("backups");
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

pub(crate) fn tool_write_file(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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
        match backup_file(path, old) {
            Some(p) => note = format!(" Previous content backed up to {}.", p.display()),
            None => note = " WARNING: could not write a backup of the previous content.".to_string(),
        }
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
                return Err(format!("edit {} of {} is missing 'old_string'.", i + 1, arr.len()));
            };
            let new = e.get("new_string").and_then(|v| v.as_str()).unwrap_or("");
            out.push((old.to_string(), new.to_string()));
        }
        Ok(out)
    } else if let Some(old) = args.get("old_string").and_then(|v| v.as_str()) {
        let new = args.get("new_string").and_then(|v| v.as_str()).unwrap_or("");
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
    (0..=lines.len() - window).any(|i| same_ignoring_whitespace(&lines[i..i + window].join("\n"), old))
}

/// Longest prefix of `old` (in bytes, always on a char boundary) that appears
/// anywhere in `buf`. Substring-ness of prefixes is monotonic — if a prefix is
/// absent, every longer prefix is too — so binary search over the length works.
fn longest_found_prefix(buf: &str, old: &str) -> usize {
    let ends: Vec<usize> = old.char_indices().skip(1).map(|(i, _)| i).chain([old.len()]).collect();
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
    let Some(pos) = buf.find(prefix) else { return String::new() };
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
pub(crate) fn apply_replacements(content: &str, edits: &[(String, String)]) -> Result<(String, usize), String> {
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
                ))
            }
        };

        if translated {
            retargeted += 1;
        }
        buf = buf.replacen(needle.as_str(), replacement.as_str(), 1);
    }
    Ok((buf, retargeted))
}

pub(crate) fn tool_edit_file(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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
        Err(e) => return format!("REFUSED in '{}': {} No part of the batch was applied.", path, e),
    };
    let note = match backup_file(path, &current) {
        Some(p) => format!(" Previous content backed up to {}.", p.display()),
        None => " WARNING: could not write a backup of the previous content.".to_string(),
    };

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
                    if current.contains("\r\n") { "CRLF" } else { "LF" }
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
fn parse_line_range(args: &serde_json::Value, line_count: usize, path: &str) -> Result<(usize, usize), String> {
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

pub(crate) fn tool_copy_lines(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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
            match backup_file(dest, old) {
                Some(p) => note = format!(" Previous content backed up to {}.", p.display()),
                None => note = " WARNING: could not write a backup of the previous content.".to_string(),
            }
            split_file_lines(old)
        }
        // A new destination inherits the source's conventions.
        None => FileLines { lines: Vec::new(), crlf: src.crlf, trailing_newline: true },
    };

    let insert_at = match args.get("dest_line").and_then(|v| v.as_u64()) {
        Some(n) => {
            let n = n as usize;
            if n < 1 || n > out_file.lines.len() + 1 {
                return format!(
                    "Error: dest_line {} is out of range for '{}', which has {} lines. It is 1-based and \
                     the block is inserted BEFORE that line; omit dest_line to append at the end.",
                    n, dest, out_file.lines.len()
                );
            }
            n - 1
        }
        None => out_file.lines.len(),
    };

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
                 The source is unchanged — after verifying the copy, remove the block there with delete_lines.{}{}",
                start,
                end,
                source,
                copied,
                dest,
                insert_at + 1,
                out_file.lines.len(),
                note,
                dest_existing.as_deref().map(normalisation_note).unwrap_or("")
            )
        }
        Err(e) => format!("Error writing '{}': {}", dest, e),
    }
}

pub(crate) fn tool_delete_lines(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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
    let note = match backup_file(path, &content) {
        Some(p) => format!(" Previous content backed up to {}.", p.display()),
        None => " WARNING: could not write a backup of the previous content.".to_string(),
    };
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
        "write_file" | "edit_file" | "copy_lines" | "delete_lines" | "move_path" | "create_directory"
    )
}
