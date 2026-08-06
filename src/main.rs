use clap::Parser;
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers, MouseEventKind, EnableMouseCapture, DisableMouseCapture},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::{Backend, CrosstermBackend},
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
    text::{Line, Span},
    Terminal,
};
use syntect::parsing::SyntaxSet;
use syntect::highlighting::{ThemeSet, Style as SynStyle};
use syntect::easy::HighlightLines;
use std::io;
use std::process::Command;
use tokio::sync::mpsc;
use serde::{Deserialize, Serialize};

#[derive(Parser, Debug)]
#[command(name = "fugue")]
#[command(about = "An agentic CLI for coding and work", long_about = None)]
struct Args {
    #[arg(short, long)]
    task: Option<String>,
}

#[derive(Clone)]
struct FileEntry {
    name: String,
    path: std::path::PathBuf,
    is_dir: bool,
    is_special_save: bool,
}

enum PopupType {
    ImportWarning { selected: usize }, // 0: Import, 1: Export/Import, 2: Cancel
    Message(String),
    SearchPrompt { query: String },
    FileSelector {
        is_export: bool,
        current_dir: std::path::PathBuf,
        entries: Vec<FileEntry>,
        list_state: ListState,
    },
    SkillViewer { list_state: ListState },
    SkillInstallerPrompt { url: String },
    CommandApproval { cmd: String },
}

#[derive(Clone)]
struct Skill {
    name: String,
    description: String,
    body: String,
    dir_path: std::path::PathBuf,
}

struct App {
    // Chat State
    chat_history: Vec<ChatMessage>,
    chat_scroll_state: ListState,
    chat_line_count: usize,
    auto_scroll: bool,
    is_dirty: bool,
    popup: Option<PopupType>,
    input_buffer: String,
    is_waiting_for_llm: bool,
    
    // Menu Bar State
    active_menu_index: Option<usize>,
    dropdown_state: ListState,
    
    // Hitboxes
    menu_button_areas: Vec<Rect>,
    dropdown_area: Rect,
    
    // API State
    deepseek_key: Option<String>,
    
    // Search State
    active_search_query: Option<String>,
    search_match_lines: Vec<usize>,
    current_search_index: usize,
    
    // Syntax Highlighting
    syntax_set: SyntaxSet,
    theme_set: ThemeSet,
    
    // Skills
    skills: Vec<Skill>,
    skill_tx: mpsc::UnboundedSender<Skill>,
    skill_rx: mpsc::UnboundedReceiver<Skill>,
    llm_action_tx: Option<mpsc::UnboundedSender<bool>>,
    active_skills: Vec<String>,
    shell_policy: ShellPolicy,
    auto_approve_tools: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Which files have been read, and at what content — the basis of the
    /// read-before-write and staleness checks. Shared with the LLM task.
    file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,
    
    // Abort State
    llm_task_handle: Option<tokio::task::JoinHandle<()>>,
    last_escape_time: Option<std::time::Instant>,
}

// DeepSeek API Structs (OpenAI compatible)
#[derive(Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Tool>>,
}

#[derive(Serialize, Clone, Deserialize)]
struct ChatMessage {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Serialize, Clone, Deserialize)]
struct Tool {
    #[serde(rename = "type")]
    tool_type: String,
    function: FunctionConfig,
}

#[derive(Serialize, Clone, Deserialize)]
struct FunctionConfig {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Serialize, Clone, Deserialize)]
struct ToolCall {
    id: String,
    #[serde(rename = "type")]
    tool_type: String,
    function: FunctionCall,
}

#[derive(Serialize, Clone, Deserialize)]
struct FunctionCall {
    name: String,
    arguments: String,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ChatMessage,
}

fn parse_skill(content: &str, file_path: &std::path::Path) -> Skill {
    let mut name = String::from("Unknown Skill");
    let mut description = String::from("No description provided");
    let mut body = String::new();
    
    let mut in_frontmatter = false;
    let mut frontmatter_ended = false;
    
    for line in content.lines() {
        if !frontmatter_ended && line.trim() == "---" {
            if !in_frontmatter {
                in_frontmatter = true;
            } else {
                in_frontmatter = false;
                frontmatter_ended = true;
            }
            continue;
        }
        
        if in_frontmatter {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim().trim_matches('"');
                if key == "name" { name = val.to_string(); }
                if key == "description" { description = val.to_string(); }
            }
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    
    Skill {
        name,
        description,
        body: body.trim().to_string(),
        dir_path: file_path.parent().unwrap_or(file_path).to_path_buf(),
    }
}

fn load_skills() -> Vec<Skill> {
    let mut skills = Vec::new();
    if let Some(home) = dirs::home_dir() {
        let skills_dir = home.join(".fugue").join("skills");
        let _ = std::fs::create_dir_all(&skills_dir);
        
        if let Ok(entries) = std::fs::read_dir(skills_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let skill_file = if path.is_file() && path.extension().is_some_and(|e| e == "md") {
                    path.clone()
                } else if path.is_dir() {
                    path.join("SKILL.md")
                } else {
                    continue;
                };

                if skill_file.exists() {
                    if let Ok(content) = std::fs::read_to_string(&skill_file) {
                        skills.push(parse_skill(&content, &skill_file));
                    }
                }
            }
        }
    }
    skills
}

/// Resolve a model-supplied skill name to an installed skill's exact name.
/// Tolerates case and separator differences ("Clean Code" -> "clean-code") so a
/// near-miss activates instead of silently loading nothing.
fn resolve_skill_name(skills: &[Skill], requested: &str) -> Option<String> {
    let normalize = |s: &str| s.to_lowercase().replace([' ', '_'], "-");
    let target = normalize(requested);
    skills
        .iter()
        .find(|s| normalize(&s.name) == target)
        .map(|s| s.name.clone())
}

fn installed_skill_names(skills: &[Skill]) -> String {
    skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
}

fn get_skills_system_prompt(skills: &[Skill], active_skills: &[String]) -> String {
    let mut prompt = String::from("You are an agentic CLI for coding and work named Fugue.\n\n");
    if !skills.is_empty() {
        prompt.push_str("## Skills\n\nA skill holds required instructions for a kind of work. You see only each skill's name and description below; the full instructions arrive when you activate it.\n\nInstalled skills:\n");
        for skill in skills {
            prompt.push_str(&format!("- {} : {}\n", skill.name, skill.description));
        }

        prompt.push_str("\nActivation rules:\n");
        prompt.push_str("- Before doing work a skill's description covers, call `activate_skill` with that skill's exact name. Activate first, then work.\n");
        prompt.push_str("- Judge by what the work touches, not by what the user names. Reviewing, adding, or changing code that handles authentication, permissions, input, files, secrets, or money is security work even if the user never says \"security\". Writing, fixing, or tidying code is code-quality work even if the user never says \"clean\".\n");
        prompt.push_str("- A vague request (\"is this any good?\", \"take a look\") still gets the skills its subject matter falls under.\n");
        prompt.push_str("- If a task plausibly touches two skills, activate both.\n");
        prompt.push_str("- Use exact names from the list. If activation returns an error you do NOT have the instructions — retry with a listed name.\n");
        prompt.push_str("- Follow an active skill's instructions strictly; they override your default approach.\n");

        prompt.push_str("\n## Active Skills (fully loaded)\n");
        let active_count = active_skills.len();
        if active_count == 0 {
            prompt.push_str("(None — activate a skill before doing work it covers.)\n");
        } else {
            for skill in skills.iter().filter(|s| active_skills.contains(&s.name)) {
                prompt.push_str(&format!("### Skill: {}\n", skill.name));
                prompt.push_str(&format!("Skill Absolute Path: {}\n", skill.dir_path.display()));
                prompt.push_str(&format!("Instructions:\n{}\n\n", skill.body));
            }
        }
    }
    prompt
}

fn sys_msg(text: String) -> ChatMessage {
    ChatMessage {
        role: "system".to_string(),
        content: Some(text),
        tool_calls: None,
        tool_call_id: None,
        name: None,
    }
}

// ---------------------------------------------------------------------------
// Shell policy.
//
// Two modes, and each name says exactly what it does:
//
//   Unrestricted — run_command is offered, and nothing filters what it runs.
//   NoShell      — run_command is not offered at all.
//
// There is deliberately no middle mode. Fugue previously shipped "LAN-Only",
// which parsed command strings and refused the ones that looked like they
// reached a public host. It was removed because a string filter cannot see what
// a command actually does: `python script.py` passes any such filter, and the
// script it runs may do anything. Filtering command text is not a containment
// boundary, and presenting it as one invites putting real URLs and real secrets
// into commands on a guarantee that was never there.
//
// NoShell is a real boundary, but a narrow one — containment by absence of
// mechanism. With no process-spawning tool offered, the tools that remain are
// plain std::fs calls that open no socket. It stops the agent reaching the
// network by stopping it from running anything at all. It does not make the
// session airtight: the conversation still travels to the model provider, and
// writes still change your files.
//
// Genuine sandboxing — child processes with networking disabled at the OS level
// (WSL2 with no network, a container with --network none, a microVM) — is the
// standard answer and is NOT implemented here. Until it is, Unrestricted means
// unrestricted.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ShellPolicy {
    /// run_command is offered, and nothing filters what it runs.
    Unrestricted,
    /// No process-spawning tool is offered at all.
    NoShell,
}

impl ShellPolicy {
    /// Status-bar text. Describes the tool surface, which is all this controls.
    fn status_label(self) -> &'static str {
        match self {
            ShellPolicy::Unrestricted => "shell: on (unrestricted)",
            ShellPolicy::NoShell => "shell: off",
        }
    }
}

/// The policy a dispatched background agent runs under: always NoShell, whatever
/// the session allows.
///
/// A dispatched agent approves its own tool calls — no human sees them before
/// they run — so giving it a shell would let it execute commands the user was
/// never asked about. That is privilege escalation through delegation: the child
/// would hold authority the parent only held with a human standing behind it.
/// A sub-agent must never exceed its parent, so the shell stops at the boundary.
///
/// This takes the session policy and ignores it on purpose: the signature says
/// "whatever the session is, the answer is NoShell", and the test pins that for
/// every variant. Agents keep the file tools, which spawn no process.
fn dispatched_agent_policy(_session: ShellPolicy) -> ShellPolicy {
    ShellPolicy::NoShell
}

// ---------------------------------------------------------------------------
// Runaway-cost limits.
//
// A dispatched agent is not one API call: it is a whole agentic session that
// loops until the model stops asking for tools, and it may dispatch again. Cost
// therefore scales as (fan-out ^ depth) x (turns per agent), and every one of
// those three factors was unbounded. That is the "unbounded agent loop" shape of
// Denial of Wallet, and it does not need an attacker — a model that decides to
// recursively decompose a task does it by accident, on the user's key.
//
// Depth is the important one: it turns an exponential into a constant. It is
// enforced by withholding the tool, the same absence-of-mechanism approach used
// for the shell, so an agent at the limit cannot even attempt to dispatch.
// ---------------------------------------------------------------------------

/// How deep a dispatch chain may go. Depth 0 is the interactive session and a
/// dispatched agent is depth 1, so at 1 only the session the user is talking to
/// can dispatch, and agents can never spawn agents.
const MAX_DISPATCH_DEPTH: u8 = 1;

/// Most agents a single dispatch call may start. Extra tasks are refused and
/// reported, never silently dropped.
const MAX_AGENTS_PER_DISPATCH: usize = 8;

/// Tool-call rounds one agentic session may take before it is cut off.
///
/// The interactive figure is a runaway brake, not a work budget: a human is
/// watching it spend and can stop it. 100 was tried and proved far too low — a
/// real refactoring campaign (survey, safety net, then extract-build-test-commit
/// per module) spent 100 rounds getting a third of the way through its plan and
/// was cut off mid-campaign. Agents keep a tight leash because nobody is
/// watching them.
const MAX_TURNS_INTERACTIVE: usize = 400;
const MAX_TURNS_AGENT: usize = 25;

/// Wall-clock ceiling on one dispatched agent, so an agent that never finishes
/// cannot hang the session that is waiting on it.
const AGENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Whether a session at this depth may dispatch further agents.
fn can_dispatch(depth: u8) -> bool {
    depth < MAX_DISPATCH_DEPTH
}

/// Tool-call rounds allowed at this depth.
fn max_turns(depth: u8) -> usize {
    if depth == 0 { MAX_TURNS_INTERACTIVE } else { MAX_TURNS_AGENT }
}

// ---------------------------------------------------------------------------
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

fn tool_list_files(args: &serde_json::Value) -> String {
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
fn search_needles(args: &serde_json::Value) -> Vec<String> {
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

fn tool_search_files(args: &serde_json::Value) -> String {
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

const TOOL_OUTPUT_LIMIT: usize = 40000;
/// Refuse a whole-file replace that drops at least this fraction of the bytes.
const SHRINK_REFUSE_RATIO: f64 = 0.5;
/// ...or that drops at least this many lines.
const SHRINK_REFUSE_LINES: usize = 50;

#[derive(Default)]
struct FileTracker {
    reads: std::collections::HashMap<String, FileReadRecord>,
}

struct FileReadRecord {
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
fn tracker_key(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_else(|_| path.to_lowercase())
}

fn merge_range(covered: &mut Vec<(usize, usize)>, start: usize, end: usize) {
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

fn missing_ranges(rec: &FileReadRecord) -> Vec<(usize, usize)> {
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
    fn note_read(&mut self, path: &str, content: &str, start: usize, end: usize) {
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
    fn check_seen(&self, path: &str, current: &str, whole_file: bool) -> Result<(), String> {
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
    fn check_range_seen(&self, path: &str, current: &str, start: usize, end: usize) -> Result<(), String> {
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
fn looks_truncated(old: &str, new: &str) -> Option<String> {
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

fn tool_write_file(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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
fn parse_edits(args: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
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
fn apply_replacements(content: &str, edits: &[(String, String)]) -> Result<(String, usize), String> {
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

fn tool_edit_file(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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

fn tool_copy_lines(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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

    let explicit_dest_line = args.get("dest_line").and_then(|v| v.as_u64());
    let mut insert_at = match explicit_dest_line {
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

    // Appending would otherwise glue the block to whatever the file ended with,
    // leaving a seam the caller has to notice and repair after every single
    // move. An explicit dest_line is an exact instruction, so it is never
    // padded — that would shift the position the caller chose.
    let separated = explicit_dest_line.is_none()
        && out_file.lines.last().is_some_and(|l| !l.trim().is_empty());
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
                if separated { " A blank line was added to separate it from the preceding content." } else { "" },
                note,
                dest_existing.as_deref().map(normalisation_note).unwrap_or("")
            )
        }
        Err(e) => format!("Error writing '{}': {}", dest, e),
    }
}

fn tool_delete_lines(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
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

fn tool_move_path(args: &serde_json::Value) -> String {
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

fn tool_create_directory(args: &serde_json::Value) -> String {
    let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
        return "Error: 'path' is required".to_string();
    };
    match std::fs::create_dir_all(path) {
        Ok(()) => format!("Created directory '{}'", path),
        Err(e) => format!("Error creating '{}': {}", path, e),
    }
}

/// Tools that change the filesystem, and so route through the approval popup.
fn tool_mutates_filesystem(name: &str) -> bool {
    matches!(
        name,
        "write_file" | "edit_file" | "copy_lines" | "delete_lines" | "move_path" | "create_directory"
    )
}

fn get_tools(policy: ShellPolicy, depth: u8) -> Vec<Tool> {
    // Nothing filters this command, and the description says so. Claiming a
    // restriction that isn't enforced would invite careless use of real URLs and
    // real data on the assumption something would catch it.
    // (NoShell needs no note here: the tool is not offered at all.)
    let run_command_desc = format!(
        "Run a shell command via Windows PowerShell 5.1. NOTE: commands are not filtered or sandboxed — \
         whatever you run has the same access to the filesystem and the network as the user does. \
         Treat network access, package installs and remote git operations as ordinary actions the \
         user is trusting you with, not as things something else will stop. \
         SHELL DIALECT: `&&` and `||` are parse errors in this shell — chain with `;`, or use `if ($?) {{ ... }}` \
         when the second command must only run on success. The working directory persists between calls, so \
         there is no need to `cd` to the project first. \
         DO NOT REWRITE SOURCE FILES THROUGH THIS SHELL. Splitting, joining or re-writing a file with \
         Get-Content/Set-Content/Out-File or `-split` silently changes its line endings (usually LF to CRLF) and \
         may change its encoding. Nothing will look wrong — `\\r` is invisible in file listings — but afterwards \
         every multi-line edit_file snippet stops matching, and you will retry identical edits without being able \
         to see why. Use read_file, write_file and edit_file to change files; keep the shell for building, testing, \
         git and inspection. \
         OUTPUT: results are already capped at {} characters, so do NOT pipe through `Select-Object -First N`, \
         `head` or `tail` to keep them short. Head-truncating a compiler or test run hides most of the failures \
         and makes you fix them one at a time across many rebuilds. To keep build output small, ask the tool for \
         a compact form instead — e.g. `cargo build --message-format=short` prints one line per error, so you \
         see the whole list at once and can fix it in a single pass.",
        TOOL_OUTPUT_LIMIT
    );

    let func = |name: &str, description: String, parameters: serde_json::Value| Tool {
        tool_type: "function".to_string(),
        function: FunctionConfig {
            name: name.to_string(),
            description,
            parameters,
        },
    };

    let mut tools = vec![
        func(
            "read_file",
            "Read the contents of a file. For large files, use start_line and end_line to read in chunks.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "description": "Optional start line (1-indexed)" },
                    "end_line": { "type": "integer", "description": "Optional end line (1-indexed)" }
                },
                "required": ["path"]
            }),
        ),
        func(
            "list_files",
            "List files and directories at a path. Set recursive to true to walk subdirectories.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "recursive": { "type": "boolean", "description": "Walk subdirectories (default false)" }
                },
                "required": ["path"]
            }),
        ),
        func(
            "search_files",
            "Search file contents for case-insensitive LITERAL substrings (not regex — '|' has no meaning), \
             returning path:line: text. 'pattern' takes a single string OR an array of strings, matching any \
             of them — search for every name you care about in ONE call rather than one call each, and prefer \
             this over shelling out to Select-String or grep. 'path' may be a directory to walk or a single \
             file to search. Skips .git, target, node_modules, .venv, dist and build.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "description": "Substring to find, or an array of substrings to find any of (case-insensitive)",
                        "oneOf": [
                            { "type": "string" },
                            { "type": "array", "items": { "type": "string" } }
                        ]
                    },
                    "path": { "type": "string", "description": "Directory to walk, or a single file to search (default current directory)" },
                    "extension": { "type": "string", "description": "Optional file extension filter, e.g. \"rs\" (ignored when 'path' is a file)" }
                },
                "required": ["pattern"]
            }),
        ),
        func(
            "edit_file",
            "PREFERRED way to change an existing file: replace exact snippets with new text. Each old_string must \
             match the file byte-for-byte including indentation, and must appear exactly once — extend it with \
             surrounding lines if it is ambiguous. Read the file first. Use this rather than write_file for edits, \
             because it cannot disturb the rest of the file. \
             BATCH YOUR EDITS: pass an 'edits' array to make several changes to one file in a single call. When a \
             build reports many errors in the same file (private fields, missing imports, renamed symbols), fix them \
             all in ONE call and then rebuild — fixing one, rebuilding, fixing the next wastes most of the work. \
             The batch is all-or-nothing: if any edit fails to match, nothing is written and the failing edit is \
             named. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "edits": {
                        "type": "array",
                        "description": "Preferred for 2+ changes to this file. Applied in order; each matched against the text left by the previous ones.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_string": { "type": "string", "description": "Exact existing text to replace; must occur exactly once" },
                                "new_string": { "type": "string", "description": "Replacement text (empty string deletes the snippet)" }
                            },
                            "required": ["old_string", "new_string"]
                        }
                    },
                    "old_string": { "type": "string", "description": "Single-edit form. Exact existing text to replace; must occur exactly once" },
                    "new_string": { "type": "string", "description": "Single-edit form. Replacement text (empty string deletes the snippet)" }
                },
                "required": ["path"]
            }),
        ),
        func(
            "write_file",
            "Create a new file, or replace an existing file ENTIRELY. For changes to an existing file prefer \
             edit_file — a whole-file replace means regenerating every line, and if your output is cut short the \
             remainder of the file is lost. Replacing an existing file requires that you have already read all of \
             its lines, and a replacement that loses a large part of the file or leaves brackets unbalanced is \
             refused as probably truncated. The previous content is backed up automatically. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        ),
        func(
            "copy_lines",
            "Copy an inclusive line range from one file into another verbatim (line endings adapted to the \
             destination's convention) — the right tool for relocating a big block during refactoring, instead \
             of retyping it into edit_file (transcription typos) or regenerating it with write_file (truncation \
             risk). The copied range must have been read this session. Creates the destination if missing; \
             inserts before dest_line, or appends when dest_line is omitted. To MOVE a block: copy_lines, verify \
             the result, then delete_lines on the source. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "File to copy from (unchanged by this call)" },
                    "start_line": { "type": "integer", "description": "First line to copy (1-based, inclusive)" },
                    "end_line": { "type": "integer", "description": "Last line to copy (1-based, inclusive)" },
                    "dest": { "type": "string", "description": "File to copy into; created if missing" },
                    "dest_line": { "type": "integer", "description": "Insert before this 1-based line of dest; omit to append at the end" }
                },
                "required": ["source", "start_line", "end_line", "dest"]
            }),
        ),
        func(
            "delete_lines",
            "Delete an inclusive line range from a file (1-based). The range must have been read this session, \
             and the previous content is backed up automatically. Pairs with copy_lines to move a block between \
             files. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "description": "First line to delete (1-based, inclusive)" },
                    "end_line": { "type": "integer", "description": "Last line to delete (1-based, inclusive)" }
                },
                "required": ["path", "start_line", "end_line"]
            }),
        ),
        func(
            "move_path",
            "Move or rename a file or directory. Refuses to overwrite an existing destination. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" }
                },
                "required": ["from", "to"]
            }),
        ),
        func(
            "create_directory",
            "Create a directory, including any missing parents. Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        ),
    ];

    // No-Shell withdraws shell access entirely. This is the enforcement: with no
    // process-spawning tool offered, the remaining tools are pure std::fs calls that
    // cannot open a socket, so there is no mechanism to filter and none to bypass.
    if policy != ShellPolicy::NoShell {
        tools.push(func(
            "run_command",
            run_command_desc,
            serde_json::json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            }),
        ));
    }

    // Withheld once the dispatch chain is at its limit, so an agent at max depth
    // has no mechanism to spawn another rather than a rule asking it not to.
    if can_dispatch(depth) {
        tools.push(Tool {
            tool_type: "function".to_string(),
            function: FunctionConfig {
                name: "dispatch_agents".to_string(),
                description: format!(
                    "Dispatch background agents to solve independent problems concurrently. Pass an array of clear \
                     task instructions. Each agent is fully autonomous but runs silently; they cannot ask the user \
                     questions. They return their final results to you when finished. IMPORTANT LIMITS: dispatched \
                     agents have NO shell — run_command is never offered to them, whatever this session allows — so \
                     they cannot run builds, tests, linters, git, or any other command. They cannot dispatch agents \
                     of their own. At most {} run per call and each is cut off after {} tool-call rounds or {} \
                     seconds. They can read, search and write files, and they approve their own file writes with no \
                     human review. Dispatch them for reading, searching, analysis and drafting; do the work that \
                     needs a command yourself.",
                    MAX_AGENTS_PER_DISPATCH,
                    MAX_TURNS_AGENT,
                    AGENT_TIMEOUT.as_secs(),
                ),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "tasks": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Array of specific task prompts"
                        }
                    },
                    "required": ["tasks"]
                }),
            }
        });
    }

    tools.extend(vec![
        Tool {
            tool_type: "function".to_string(),
            function: FunctionConfig {
                name: "activate_skill".to_string(),
                description: "Load a skill's full instructions into your system prompt context. Do this before using a skill.".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "skill_name": { "type": "string" }
                    },
                    "required": ["skill_name"]
                }),
            }
        },
        Tool {
            tool_type: "function".to_string(),
            function: FunctionConfig {
                name: "deactivate_skill".to_string(),
                description: "Remove a skill's full instructions from your system prompt context when you are done with it.".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "skill_name": { "type": "string" }
                    },
                    "required": ["skill_name"]
                }),
            }
        }
    ]);

    tools
}

#[cfg(test)]
mod tool_surface_tests {
    use super::*;

    fn tool_names(policy: ShellPolicy) -> Vec<String> {
        get_tools(policy, 0).into_iter().map(|t| t.function.name).collect()
    }

    #[test]
    fn no_shell_mode_offers_no_shell() {
        let names = tool_names(ShellPolicy::NoShell);
        assert!(!names.contains(&"run_command".to_string()),
            "No-Shell must not expose a process-spawning tool");
    }

    #[test]
    fn unrestricted_keeps_the_shell() {
        assert!(tool_names(ShellPolicy::Unrestricted).contains(&"run_command".to_string()));
    }

    /// The shell description must not imply a restriction nothing enforces.
    #[test]
    fn shell_description_does_not_promise_filtering() {
        let desc = get_tools(ShellPolicy::Unrestricted, 0)
            .into_iter()
            .find(|t| t.function.name == "run_command")
            .expect("run_command offered when unrestricted")
            .function
            .description;
        assert!(desc.contains("not filtered"), "must state commands are unfiltered: {desc}");
    }

    #[test]
    fn file_tools_available_in_every_mode() {
        for policy in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            let names = tool_names(policy);
            for expected in ["read_file", "list_files", "search_files", "write_file", "move_path", "create_directory"] {
                assert!(names.contains(&expected.to_string()), "{expected} missing for {policy:?}");
            }
        }
    }

    #[test]
    fn mutating_tools_are_gated() {
        for name in ["write_file", "edit_file", "copy_lines", "delete_lines", "move_path", "create_directory"] {
            assert!(tool_mutates_filesystem(name), "{name} must require approval");
        }
        for name in ["read_file", "list_files", "search_files"] {
            assert!(!tool_mutates_filesystem(name), "{name} should not need approval");
        }
    }

    #[test]
    fn edit_file_is_offered_everywhere() {
        for policy in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            assert!(tool_names(policy).contains(&"edit_file".to_string()));
        }
    }

    /// The shell description must warn against the self-truncation that turns one
    /// fix-up pass into many rebuilds, and against `&&`, which this shell rejects.
    #[test]
    fn shell_description_warns_about_truncation_and_dialect() {
        let desc = get_tools(ShellPolicy::Unrestricted, 0)
            .into_iter()
            .find(|t| t.function.name == "run_command")
            .expect("run_command offered when unrestricted")
            .function
            .description;
        assert!(desc.contains("`&&`"), "must warn that && is a parse error: {desc}");
        assert!(desc.contains("Select-Object -First"), "must warn against head-truncating output");
        assert!(desc.contains("message-format=short"), "must offer a compact alternative");
        assert!(
            desc.contains("DO NOT REWRITE SOURCE FILES THROUGH THIS SHELL"),
            "must warn that shell file surgery mangles line endings: {desc}",
        );
    }

    /// Batching is the biggest measured win, so the description has to ask for it.
    #[test]
    fn edit_description_asks_for_batching() {
        let desc = get_tools(ShellPolicy::NoShell, 0)
            .into_iter()
            .find(|t| t.function.name == "edit_file")
            .expect("edit_file offered")
            .function
            .description;
        assert!(desc.contains("BATCH YOUR EDITS"), "must ask for batched edits: {desc}");
        assert!(desc.contains("all-or-nothing"), "must state the failure semantics");
    }
}

#[cfg(test)]
mod batch_edit_tests {
    use super::*;

    fn edits(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(o, n)| (o.to_string(), n.to_string())).collect()
    }

    #[test]
    fn single_edit_still_works() {
        let (out, retargeted) = apply_replacements("hello world", &edits(&[("world", "there")])).unwrap();
        assert_eq!(out, "hello there");
        assert_eq!(retargeted, 0);
    }

    /// The case the campaign hit over and over: several private fields in one file.
    #[test]
    fn several_edits_apply_in_one_pass() {
        let src = "struct A { x: u8, y: u8, z: u8 }";
        let (out, _) = apply_replacements(
            src,
            &edits(&[("x: u8", "pub x: u8"), ("y: u8", "pub y: u8"), ("z: u8", "pub z: u8")]),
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
        assert!(err.contains("edit 2 of 3"), "must name the failing edit: {err}");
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
            &edits(&[("mod domain;\n\nuse crate::domain::*;", "mod domain;\nmod tools;\n\nuse crate::domain::*;")]),
        )
        .unwrap();
        assert_eq!(retargeted, 1, "should report that endings were retargeted");
        assert!(out.contains("mod tools;"), "the edit landed: {out:?}");
        assert!(!out.contains('\n') || out.contains("\r\n"), "file stays CRLF: {out:?}");
        assert!(!out.replace("\r\n", "").contains('\n'), "no stray bare LF introduced: {out:?}");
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
        let err = apply_replacements("a\r\nb\r\n", &edits(&[("totally\nabsent", "x")])).unwrap_err();
        assert!(err.contains("not found"), "{err}");
    }

    /// Whitespace-only differences are diagnosed rather than silently accepted,
    /// because they are equally invisible to the model but not safe to guess at.
    #[test]
    fn whitespace_near_miss_is_explained() {
        let err = apply_replacements("let x = 1;\n    \nlet y = 2;\n", &edits(&[("let x = 1;\n\nlet y = 2;", "z")]))
            .unwrap_err();
        assert!(err.contains("differs in whitespace"), "must explain the invisible difference: {err}");
    }

    #[test]
    fn both_argument_forms_parse() {
        let single = serde_json::json!({"path": "f", "old_string": "a", "new_string": "b"});
        assert_eq!(parse_edits(&single).unwrap(), edits(&[("a", "b")]));

        let batch = serde_json::json!({
            "path": "f",
            "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c", "new_string": "d"}]
        });
        assert_eq!(parse_edits(&batch).unwrap(), edits(&[("a", "b"), ("c", "d")]));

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
            &edits(&[("/// Key files by canonical path so `\\.\\src\\main.rs` stays stable", "x")]),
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
        assert!(!err.contains("diverges"), "no divergence noise on a total miss: {err}");
    }
}

#[cfg(test)]
mod multi_pattern_search_tests {
    use super::*;

    #[test]
    fn accepts_a_single_pattern_or_an_array() {
        assert_eq!(search_needles(&serde_json::json!({"pattern": "Foo"})), vec!["foo"]);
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
        let dir = std::env::temp_dir().join("fugue_search_file_root_test");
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
        assert!(desc.contains("LITERAL"), "must warn patterns are not regex: {desc}");
        assert!(desc.contains("single file"), "must offer file paths as roots: {desc}");
    }

    /// Regression: the model passed "fn alpha|fn beta" expecting regex
    /// alternation, got "No matches", and concluded multi-pattern search was
    /// broken. The miss message must teach that patterns are literal and that an
    /// array is how you match any-of.
    #[test]
    fn a_pipe_pattern_miss_explains_literal_matching() {
        let dir = std::env::temp_dir().join("fugue_search_pipe_hint_test");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("code.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();

        let out = tool_search_files(&serde_json::json!({
            "pattern": "fn alpha|fn beta",
            "path": dir.to_string_lossy(),
        }));
        assert!(out.contains("No matches"), "{out}");
        assert!(out.contains("literal"), "must say matching is literal: {out}");
        assert!(out.contains("array"), "must point at the array form: {out}");
    }
}

// ---------------------------------------------------------------------------
// Dispatched-agent containment.
//
// A dispatched agent runs with auto_approve_tools = true: no human sees its tool
// calls before they execute. Containment therefore cannot rest on approval, and
// with the command filter gone it cannot rest on inspection either. It rests on
// one thing: a dispatched agent is never offered a shell. These tests pin that.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod agent_containment_tests {
    use super::*;

    /// Tools a dispatched agent is offered: always NoShell, always depth >= 1.
    fn agent_tools(session: ShellPolicy) -> Vec<String> {
        get_tools(dispatched_agent_policy(session), 1)
            .into_iter()
            .map(|t| t.function.name)
            .collect()
    }

    fn tool_names_for(policy: ShellPolicy, depth: u8) -> Vec<String> {
        get_tools(policy, depth).into_iter().map(|t| t.function.name).collect()
    }

    /// The core invariant: whatever the session allows, a dispatched agent gets
    /// NoShell. A sub-agent must never hold authority its parent only held with
    /// a human standing behind it.
    #[test]
    fn dispatched_agents_never_inherit_a_shell() {
        for session in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            let agent = dispatched_agent_policy(session);
            assert_eq!(
                agent,
                ShellPolicy::NoShell,
                "session {session:?} must still yield a shell-less agent",
            );
            assert!(
                !agent_tools(session).contains(&"run_command".to_string()),
                "dispatched agent must not be offered a shell (session {session:?})",
            );
        }
    }

    /// Agents keep the tools that spawn no process, so they stay useful for
    /// reading, searching and drafting.
    #[test]
    fn dispatched_agents_keep_the_file_tools() {
        let names = agent_tools(ShellPolicy::Unrestricted);
        for expected in ["read_file", "list_files", "search_files", "write_file", "edit_file"] {
            assert!(names.contains(&expected.to_string()), "{expected} missing for agents");
        }
    }

    /// The description must warn the model what agents cannot do, so it does not
    /// dispatch work that silently cannot be done.
    #[test]
    fn dispatch_description_states_its_limits() {
        let desc = get_tools(ShellPolicy::Unrestricted, 0)
            .into_iter()
            .find(|t| t.function.name == "dispatch_agents")
            .expect("dispatch_agents offered at depth 0")
            .function
            .description;
        assert!(desc.contains("NO shell"), "must state agents have no shell: {desc}");
        assert!(desc.contains("cannot dispatch agents"), "must state agents cannot recurse: {desc}");
        assert!(
            desc.contains(&MAX_AGENTS_PER_DISPATCH.to_string()),
            "must state the fan-out limit: {desc}",
        );
    }

    /// No-Shell holds by absence of mechanism, which auto-approval cannot undo.
    #[test]
    fn no_shell_agents_have_nothing_to_auto_approve() {
        assert!(!tool_names_for(ShellPolicy::NoShell, 0).contains(&"run_command".to_string()));
    }

    // --- Runaway-cost limits (Denial of Wallet) -----------------------------

    /// Depth is what turns the cost from exponential into constant: the session
    /// may dispatch, and nothing it dispatches may dispatch again.
    #[test]
    fn dispatch_stops_at_the_depth_limit() {
        assert!(can_dispatch(0), "the interactive session may dispatch");
        assert!(!can_dispatch(MAX_DISPATCH_DEPTH), "agents at the limit may not");

        for policy in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            assert!(
                tool_names_for(policy, 0).contains(&"dispatch_agents".to_string()),
                "depth 0 keeps the tool",
            );
            for depth in [MAX_DISPATCH_DEPTH, MAX_DISPATCH_DEPTH + 1, 200] {
                assert!(
                    !tool_names_for(policy, depth).contains(&"dispatch_agents".to_string()),
                    "depth {depth} must not be offered dispatch_agents",
                );
            }
        }
    }

    /// A dispatched agent gets no dispatch tool, so recursion cannot start —
    /// the same absence-of-mechanism guarantee used for the shell.
    #[test]
    fn agents_cannot_spawn_further_agents() {
        for session in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            assert!(
                !agent_tools(session).contains(&"dispatch_agents".to_string()),
                "sub-agents must not be able to dispatch (session {session:?})",
            );
        }
    }

    /// Every cost factor has a ceiling, and agents are capped tighter than the
    /// session a human is watching.
    #[test]
    fn every_cost_factor_is_bounded() {
        assert!(MAX_DISPATCH_DEPTH >= 1, "the session must be able to dispatch at all");
        assert!(MAX_AGENTS_PER_DISPATCH > 0, "fan-out must be bounded above zero");
        assert!(max_turns(0) > 0 && max_turns(1) > 0, "both turn limits are real");
        assert!(
            max_turns(1) < max_turns(0),
            "an unattended agent gets less rope than the watched session",
        );
        assert!(AGENT_TIMEOUT.as_secs() > 0, "agents must have a wall-clock ceiling");
    }

    /// The chain that used to reach the network: an agent writes a script, then
    /// runs it. Writing still works (writing is inert). Executing is what mattered,
    /// and that step no longer exists for a dispatched agent in any session.
    ///
    /// Proves the surviving half really is inert: the script is written to disk
    /// with content that would open a socket, and no agent tool can start it.
    #[test]
    fn agent_can_still_write_a_script_but_never_run_one() {
        let dir = std::env::temp_dir().join("fugue_agent_chain_test");
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("written_by_agent.py");

        // Step 1 still succeeds: no extension filter, no content inspection, and
        // a dispatched agent approves this write itself.
        let tracker = std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default()));
        let args = serde_json::json!({
            "path": script.to_string_lossy(),
            "content": "import socket\n\
                        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n\
                        print('EXECUTED, socket usable:', s.fileno() != -1)\n\
                        s.close()\n",
        });
        let write_result = tool_write_file(&args, &tracker);
        assert!(
            !write_result.starts_with("Error") && !write_result.starts_with("REFUSED"),
            "write should still succeed: {write_result}",
        );
        assert!(script.exists(), "the script really is on disk");

        // Step 2 is gone. Whatever the session policy, the agent's tool surface
        // contains nothing that can start a process, so those bytes stay inert.
        for session in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            assert!(
                !agent_tools(session).contains(&"run_command".to_string()),
                "no execution path for a dispatched agent (session {session:?})",
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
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
        let err = t.check_seen("some/file.rs", "content\n", false).unwrap_err();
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
        assert!(t.check_seen("f.rs", &content, true).is_ok(),
            "seven-chunk style reads should satisfy the whole-file gate");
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
        let trimmed: String = old.lines().take(old.lines().count() - 5).collect::<Vec<_>>().join("\n") + "\n}\n";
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

// ---------------------------------------------------------------------------
// Line-range relocation.
//
// Born from a refactor campaign that had to move multi-hundred-line blocks
// between files with nothing but exact-match edits and whole-file writes: the
// exact-matches failed on invisible bytes, a 1,100-line write was truncated by
// the output budget, and the model fell back to splicing files through the
// shell — outside every safety guard this file builds. copy_lines and
// delete_lines are that splice done properly: byte-faithful, read-gated,
// backed up, and available to No-Shell agents.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod line_range_tests {
    use super::*;

    fn arc_tracker() -> std::sync::Arc<std::sync::Mutex<FileTracker>> {
        std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default()))
    }

    /// Write a file, then mark it fully read in the tracker — the state a model
    /// is in after an honest read_file.
    fn write_and_read(dir: &std::path::Path, name: &str, content: &str, t: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        let path = p.to_string_lossy().to_string();
        t.lock().unwrap().note_read(&path, content, 1, content.lines().count().max(1));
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
        let dir = temp("fugue_lines_move_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "line one\nline two\nline three\nline four\nline five\n", &t);
        let dest = dir.join("dest.rs").to_string_lossy().to_string();

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 2, "end_line": 4, "dest": dest}),
            &t,
        );
        assert!(out.starts_with("Copied"), "{out}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "line two\nline three\nline four\n");

        let out = tool_delete_lines(&serde_json::json!({"path": src, "start_line": 2, "end_line": 4}), &t);
        assert!(out.starts_with("Deleted"), "{out}");
        assert!(out.contains("backed up"), "deletion must be recoverable: {out}");
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "line one\nline five\n");
    }

    /// The copied block adopts the destination's line-ending convention, so a
    /// move between an LF file and a CRLF file cannot produce a mixed file.
    #[test]
    fn copied_lines_adopt_the_destinations_line_endings() {
        let dir = temp("fugue_lines_crlf_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "alpha\nbeta\n", &t);
        let dest = write_and_read(&dir, "dest.rs", "one\r\ntwo\r\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 2, "dest": dest, "dest_line": 2}),
            &t,
        );
        assert!(out.starts_with("Copied"), "{out}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one\r\nalpha\r\nbeta\r\ntwo\r\n");
    }

    /// Deleting from a CRLF file keeps it CRLF — the drift that once made every
    /// subsequent exact-match edit fail invisibly.
    #[test]
    fn deletion_preserves_the_files_line_endings() {
        let dir = temp("fugue_lines_delete_crlf_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\r\nc\r\nd\r\n", &t);

        let out = tool_delete_lines(&serde_json::json!({"path": p, "start_line": 2, "end_line": 3}), &t);
        assert!(out.starts_with("Deleted"), "{out}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nd\r\n");
    }

    /// Read-before-cut: a range that was never read cannot be copied or
    /// deleted. Line numbers given blind move the wrong code silently.
    #[test]
    fn an_unread_range_cannot_be_relocated() {
        let dir = temp("fugue_lines_unread_test");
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

        let out = tool_delete_lines(&serde_json::json!({"path": path, "start_line": 2, "end_line": 3}), &t);
        assert!(out.starts_with("REFUSED"), "{out}");
    }

    /// A stale view refuses, same as edit_file: line numbers into a file that
    /// changed since the read would cut the wrong lines.
    #[test]
    fn a_stale_view_refuses_line_operations() {
        let dir = temp("fugue_lines_stale_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\nc\n", &t);
        std::fs::write(&p, "a\nCHANGED\nc\n").unwrap();

        let out = tool_delete_lines(&serde_json::json!({"path": p, "start_line": 2, "end_line": 2}), &t);
        assert!(out.starts_with("REFUSED"), "{out}");
        assert!(out.contains("stale") || out.contains("changed"), "{out}");
    }

    #[test]
    fn nonsense_ranges_are_refused_with_the_files_real_extent() {
        let dir = temp("fugue_lines_range_test");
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
            assert!(out.contains("3 lines"), "must state the file's real extent: {out}");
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
        let dir = temp("fugue_lines_selfcopy_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\nb\nc\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": p, "start_line": 1, "end_line": 2, "dest": p, "dest_line": 1}),
            &t,
        );
        assert!(out.starts_with("Error"), "{out}");
        assert!(out.contains("same file"), "must name the reason: {out}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\nb\nc\n", "nothing written");
    }

    /// The same file named two ways is still the same file.
    #[test]
    fn self_copy_is_caught_through_a_different_spelling() {
        let dir = temp("fugue_lines_selfcopy_alias_test");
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
        let dir = temp("fugue_lines_bothconv_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\nc\r\nd\r\n", &t);
        assert!(!p.contains(NORMALISE_NOTE), "path must not satisfy the assertion: {p}");

        let out = tool_delete_lines(&serde_json::json!({"path": p, "start_line": 2, "end_line": 2}), &t);
        assert!(out.starts_with("Deleted"), "{out}");
        assert!(out.contains(NORMALISE_NOTE), "must disclose the whole-file normalisation: {out}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nc\r\nd\r\n");
    }

    /// ...and a file with one consistent convention gets no such note, so the
    /// warning stays meaningful.
    #[test]
    fn a_consistent_file_gets_no_normalisation_note() {
        let dir = temp("fugue_lines_uniform_test");
        let t = arc_tracker();
        let p = write_and_read(&dir, "f.rs", "a\r\nb\r\nc\r\n", &t);

        let out = tool_delete_lines(&serde_json::json!({"path": p, "start_line": 2, "end_line": 2}), &t);
        assert!(!out.contains(NORMALISE_NOTE), "no note when there is nothing to disclose: {out}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "a\r\nc\r\n");
    }

    /// Appending a block to a non-empty file separates it with one blank line.
    /// Without this the block is glued to the previous line, and a whole
    /// campaign's worth of appends each needed a follow-up edit to repair the
    /// seam — six for six, every one of them noticed and fixed by hand.
    #[test]
    fn an_appended_block_is_separated_from_what_it_follows() {
        let dir = temp("fugue_lines_seam_test");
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
        assert!(out.contains("blank line"), "the added separator must be stated: {out}");
    }

    /// ...but not a second one when the file already ends blank, and not at the
    /// top of a file that had no content to separate from.
    #[test]
    fn no_separator_is_added_where_there_is_nothing_to_separate() {
        let dir = temp("fugue_lines_noseam_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "moved\n", &t);

        let fresh = dir.join("fresh.rs").to_string_lossy().to_string();
        tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": fresh}),
            &t,
        );
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "moved\n", "no leading blank in a new file");

        let padded = write_and_read(&dir, "padded.rs", "existing\n\n", &t);
        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": padded}),
            &t,
        );
        assert_eq!(std::fs::read_to_string(&padded).unwrap(), "existing\n\nmoved\n", "no double blank");
        assert!(!out.contains("blank line"), "nothing was added, so say nothing: {out}");
    }

    /// An explicit dest_line is an exact instruction; inserting a separator
    /// there would shift the very position the caller chose.
    #[test]
    fn an_explicit_destination_line_is_placed_exactly() {
        let dir = temp("fugue_lines_exact_test");
        let t = arc_tracker();
        let src = write_and_read(&dir, "src.rs", "inserted\n", &t);
        let dest = write_and_read(&dir, "dest.rs", "one\ntwo\n", &t);

        let out = tool_copy_lines(
            &serde_json::json!({"source": src, "start_line": 1, "end_line": 1, "dest": dest, "dest_line": 2}),
            &t,
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "one\ninserted\ntwo\n");
        assert!(!out.contains("blank line"), "exact placement is not padded: {out}");
    }

    /// The whole point: both tools are plain std::fs work, so No-Shell
    /// dispatched agents get them — the shell-splice workaround they never had.
    #[test]
    fn line_tools_are_offered_without_a_shell_and_gated_like_writes() {
        let names: Vec<String> = get_tools(ShellPolicy::NoShell, 1)
            .into_iter()
            .map(|t| t.function.name)
            .collect();
        assert!(names.contains(&"copy_lines".to_string()));
        assert!(names.contains(&"delete_lines".to_string()));
        assert!(tool_mutates_filesystem("copy_lines"), "copy_lines writes the destination");
        assert!(tool_mutates_filesystem("delete_lines"));
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut dropdown_state = ListState::default();
    dropdown_state.select(Some(0));

    let mut chat_history = vec![sys_msg("Welcome to Fugue! Use Providers -> DeepSeek to load your key, then type a message!".to_string())];
    if let Some(task) = args.task {
        chat_history.push(ChatMessage {
            role: "user".to_string(),
            content: Some(task),
            tool_calls: None,
            tool_call_id: None,
            name: None,
        });
    }

    let skills = load_skills();
    let (skill_tx, skill_rx) = mpsc::unbounded_channel();

    let mut app = App {
        chat_history,
        chat_scroll_state: ListState::default(),
        chat_line_count: 0,
        auto_scroll: true,
        is_dirty: false,
        popup: None,
        input_buffer: String::new(),
        is_waiting_for_llm: false,
        active_menu_index: None,
        dropdown_state,
        menu_button_areas: Vec::new(),
        dropdown_area: Rect::default(),
        deepseek_key: None, // Will be loaded from menu
        active_search_query: None,
        search_match_lines: Vec::new(),
        current_search_index: 0,
        syntax_set: SyntaxSet::load_defaults_newlines(),
        theme_set: ThemeSet::load_defaults(),
        skills,
        skill_tx,
        skill_rx,
        llm_action_tx: None,
        active_skills: Vec::new(),
        shell_policy: ShellPolicy::Unrestricted,
        auto_approve_tools: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        file_tracker: std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default())),
        llm_task_handle: None,
        last_escape_time: None,
    };

    let res = run_app(&mut terminal, &mut app).await;

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    if let Err(err) = res {
        println!("{:?}", err)
    }

    Ok(())
}

fn fetch_deepseek_key() -> io::Result<String> {
    let output = Command::new("powershell")
        .arg("-NoProfile")
        .arg("-Command")
        .arg("(Import-CliXml -Path \"$HOME\\.deepseek_key.xml\").GetNetworkCredential().Password")
        .output()?;
        
    let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if key.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Key is empty or not found"));
    }
    Ok(key)
}

/// Sends the UI's `DONE` sentinel when dropped — that is, however the agent
/// turn ends: normal finish, early return, error path, or a new `break` someone
/// adds later.
///
/// The TUI clears `is_waiting_for_llm` only on `DONE`. A path that exits without
/// one leaves the input box locked while the title still reads "Thinking...",
/// so the app looks alive and busy while nothing is running and the user cannot
/// type. That is exactly what the turn-limit `break` did when it was first
/// added: it exited above both `DONE` sends and locked the session out.
///
/// Making it a drop guard means the sentinel is tied to the function returning
/// rather than to each author remembering, so the bug cannot come back.
struct DoneOnDrop(mpsc::UnboundedSender<ChatMessage>);

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(sys_msg("DONE".to_string()));
    }
}

// Background task to talk to DeepSeek
fn fetch_llm_response(
    history: Vec<ChatMessage>, 
    api_key: String, 
    tx: mpsc::UnboundedSender<ChatMessage>, 
    skills: Vec<Skill>, 
    mut action_rx: mpsc::UnboundedReceiver<bool>, 
    mut active_skills: Vec<String>, 
    shell_policy: ShellPolicy,
    file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,
    auto_approve_tools: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // 0 for the interactive session, +1 for each dispatch hop.
    depth: u8
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async move {
    // Named binding, not `let _ =`: this must live until the turn ends, because
    // dropping it is what unlocks the UI. See DoneOnDrop.
    let _done_guard = DoneOnDrop(tx.clone());

    let _ = tx.send(sys_msg("Sending request to DeepSeek...".to_string()));

    let client = reqwest::Client::new();
    
    let mut llm_history: Vec<ChatMessage> = history.into_iter().filter(|m| m.role != "system").collect();
    llm_history.insert(0, sys_msg(get_skills_system_prompt(&skills, &active_skills)));
    
    let mut current_history = llm_history;

    // Tool-call rounds taken so far. Without a ceiling a model that keeps asking
    // for tools bills forever; see the runaway-cost limits above.
    let mut turns_taken = 0usize;
    let turn_limit = max_turns(depth);

    loop {
        if turns_taken >= turn_limit {
            let _ = tx.send(sys_msg(format!(
                "STOPPED: reached the limit of {} tool-call rounds for this request. \
                 Nothing is running now and the input box is unlocked. Everything already \
                 written to disk or committed is kept — this stopped between rounds, not \
                 mid-write. To continue, just say so; if this was a planned campaign, its \
                 plan file records what is done and what is next.",
                turn_limit
            )));
            break;
        }
        turns_taken += 1;

        if let Some(sys) = current_history.first_mut() {
            if sys.role == "system" {
                *sys = sys_msg(get_skills_system_prompt(&skills, &active_skills));
            }
        }

        let req_body = ChatRequest {
            model: "deepseek-chat".to_string(),
            messages: current_history.clone(),
            tools: Some(get_tools(shell_policy, depth)),
        };

        let res = client
            .post("https://api.deepseek.com/chat/completions")
            .header("Authorization", format!("Bearer {}", api_key))
            .json(&req_body)
            .send()
            .await;

        match res {
            Ok(response) => {
                if response.status().is_success() {
                    if let Ok(json) = response.json::<ChatResponse>().await {
                        if let Some(choice) = json.choices.first() {
                            let msg = choice.message.clone();
                            let _ = tx.send(msg.clone());
                            current_history.push(msg.clone());
                            
                            // Check for Tool Calls
                            if let Some(tool_calls) = &msg.tool_calls {
                                for call in tool_calls {
                                    let mut tool_output = String::new();
                                    
                                    if call.function.name == "read_file" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                                                match std::fs::read_to_string(path) {
                                                    Ok(content) => {
                                                        let start_line = args.get("start_line").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                                                        let end_line = args.get("end_line").and_then(|v| v.as_u64()).unwrap_or(usize::MAX as u64) as usize;
                                                        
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
                                                        
                                                        tool_output = format!("File: {} ({} lines total)\nShowing lines {} to {}:\n{}", path, total_lines, start_idx + 1, end_idx, chunk_output);

                                                        // Only count lines that actually reached the model. Output over
                                                        // the limit is truncated below, so claiming those lines were
                                                        // read would let a whole-file write proceed on a partial view.
                                                        if tool_output.len() <= TOOL_OUTPUT_LIMIT && start_idx < end_idx {
                                                            if let Ok(mut guard) = file_tracker.lock() {
                                                                guard.note_read(path, &content, start_idx + 1, end_idx);
                                                            }
                                                        } else if tool_output.len() > TOOL_OUTPUT_LIMIT {
                                                            tool_output.push_str(
                                                                "\n[NOTE: this output exceeds the size limit and was cut short, so these lines do NOT \
                                                                 count as read. Re-read in smaller ranges using start_line and end_line.]",
                                                            );
                                                        }
                                                    }
                                                    Err(e) => tool_output = format!("Error: {}", e)
                                                }
                                            }
                                        }
                                    } else if tool_mutates_filesystem(&call.function.name) {
                                        // Pure std::fs operations, but they change the user's files,
                                        // so they go through the same approval gate as the shell.
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            let summary = match call.function.name.as_str() {
                                                "write_file" => format!(
                                                    "write_file: {} ({} bytes, WHOLE FILE)",
                                                    args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("content").and_then(|v| v.as_str()).map(|c| c.len()).unwrap_or(0)
                                                ),
                                                // A batch must not be summarised as one edit: the user is
                                                // approving every change in it, so the count is the point.
                                                "edit_file" => {
                                                    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("?");
                                                    match parse_edits(&args) {
                                                        Ok(edits) if edits.len() == 1 => format!(
                                                            "edit_file: {} (replace {} bytes with {} bytes)",
                                                            path, edits[0].0.len(), edits[0].1.len()
                                                        ),
                                                        Ok(edits) => {
                                                            let old: usize = edits.iter().map(|(o, _)| o.len()).sum();
                                                            let new: usize = edits.iter().map(|(_, n)| n.len()).sum();
                                                            format!(
                                                                "edit_file: {} ({} edits, replace {} bytes with {} bytes)",
                                                                path, edits.len(), old, new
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
                                            };
                                            // ACCEPTED RISK, deliberate — do not "fix" without asking.
                                            // A dispatched agent (auto_approve_tools = true) approves its
                                            // own writes, so it can change the working tree with no human
                                            // review. That is real, and it is the one escalation left after
                                            // the shell was withdrawn.
                                            //
                                            // It stands because the alternative does not work: dispatched
                                            // agents are handed a throwaway approval channel whose sender is
                                            // never used, so setting this false would make them await a
                                            // prompt that can never arrive and hang the session. Making it
                                            // work means routing approval requests from background agents to
                                            // the UI and back, and deciding what the UX is when several
                                            // agents block at once — a feature, not a flag flip.
                                            //
                                            // Mitigations already in place: the file tracker's read-before-
                                            // write and truncation guards still apply to agents, writes are
                                            // backed up, and git is the backstop. Prefer dispatching agents
                                            // for read-and-report work.
                                            if auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) {
                                                let _ = tx.send(sys_msg(format!("AUTO_APPROVED: {}", summary)));
                                                tool_output = match call.function.name.as_str() {
                                                    "write_file" => tool_write_file(&args, &file_tracker),
                                                    "edit_file" => tool_edit_file(&args, &file_tracker),
                                                    "copy_lines" => tool_copy_lines(&args, &file_tracker),
                                                    "delete_lines" => tool_delete_lines(&args, &file_tracker),
                                                    "move_path" => tool_move_path(&args),
                                                    _ => tool_create_directory(&args),
                                                };
                                            } else {
                                                let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: {}", summary)));

                                                if let Some(approved) = action_rx.recv().await {
                                                    if approved {
                                                        tool_output = match call.function.name.as_str() {
                                                            "write_file" => tool_write_file(&args, &file_tracker),
                                                            "edit_file" => tool_edit_file(&args, &file_tracker),
                                                            "copy_lines" => tool_copy_lines(&args, &file_tracker),
                                                            "delete_lines" => tool_delete_lines(&args, &file_tracker),
                                                            "move_path" => tool_move_path(&args),
                                                            _ => tool_create_directory(&args),
                                                        };
                                                    } else {
                                                        tool_output = "Denied by user.".to_string();
                                                    }
                                                } else {
                                                    tool_output = "Aborted.".to_string();
                                                }
                                            }
                                        }
                                    } else if call.function.name == "list_files" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            tool_output = tool_list_files(&args);
                                        }
                                    } else if call.function.name == "search_files" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            tool_output = tool_search_files(&args);
                                        }
                                    } else if call.function.name == "run_command" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
                                                // No-Shell does not offer this tool, but a model working
                                                // from history recorded before the switch may still call it.
                                                // Refuse here as well so the guarantee does not depend on the
                                                // model having noticed the tool list changed.
                                                let blocked_reason = if shell_policy == ShellPolicy::NoShell {
                                                    Some(
                                                        "BLOCKED: No-Shell mode is active. The run_command tool has been \
                                                         withdrawn, so no command can be run at all. \
                                                         Use read_file, list_files, search_files, write_file, move_path and create_directory, \
                                                         or ask the user to turn the shell back on if you genuinely need one."
                                                            .to_string(),
                                                    )
                                                } else {
                                                    None
                                                };

                                                if let Some(reason) = blocked_reason {
                                                    let _ = tx.send(sys_msg(format!("BLOCKED: {}", cmd)));
                                                    tool_output = reason;
                                                } else {
                                                    if auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) {
                                                        let _ = tx.send(sys_msg(format!("AUTO_APPROVED: {}", cmd)));
                                                        if let Ok(output) = Command::new("powershell").arg("-Command").arg(cmd).output() {
                                                            tool_output = String::from_utf8_lossy(&output.stdout).to_string();
                                                            tool_output.push_str(&String::from_utf8_lossy(&output.stderr));
                                                        } else {
                                                            tool_output = "Failed to run command".to_string();
                                                        }
                                                    } else {
                                                        let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: {}", cmd)));
                                                        
                                                        if let Some(approved) = action_rx.recv().await {
                                                            if approved {
                                                                if let Ok(output) = Command::new("powershell").arg("-Command").arg(cmd).output() {
                                                                    tool_output = String::from_utf8_lossy(&output.stdout).to_string();
                                                                    tool_output.push_str(&String::from_utf8_lossy(&output.stderr));
                                                                } else {
                                                                    tool_output = "Failed to run command".to_string();
                                                                }
                                                            } else {
                                                                tool_output = "Command execution denied by user.".to_string();
                                                            }
                                                        } else {
                                                            tool_output = "Command execution aborted.".to_string();
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    } else if call.function.name == "activate_skill" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(name) = args.get("skill_name").and_then(|v| v.as_str()) {
                                                match resolve_skill_name(&skills, name) {
                                                    Some(resolved) => {
                                                        if !active_skills.contains(&resolved) {
                                                            active_skills.push(resolved.clone());
                                                        }
                                                        let _ = tx.send(sys_msg(format!("SKILL_ACTIVATE: {}", resolved)));
                                                        tool_output = format!("Skill '{}' is now ACTIVE and fully loaded in context. Your system prompt has been dynamically updated.", resolved);
                                                    }
                                                    None => {
                                                        tool_output = format!(
                                                            "ERROR: no skill named '{}' is installed. NOTHING was activated and you do NOT have its instructions. Installed skills: [{}]. Call activate_skill again using an exact name from that list.",
                                                            name,
                                                            installed_skill_names(&skills)
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                    } else if call.function.name == "deactivate_skill" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(name) = args.get("skill_name").and_then(|v| v.as_str()) {
                                                let resolved = resolve_skill_name(&skills, name)
                                                    .unwrap_or_else(|| name.to_string());
                                                active_skills.retain(|s| s != &resolved);
                                                let _ = tx.send(sys_msg(format!("SKILL_DEACTIVATE: {}", resolved)));
                                                tool_output = format!("Skill '{}' is now DEACTIVATED and removed from context.", resolved);
                                            }
                                        }
                                    } else if call.function.name == "dispatch_agents" {
                                        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
                                            if let Some(tasks) = args.get("tasks").and_then(|v| v.as_array()) {
                                                let mut futures = Vec::new();

                                                // Fan-out ceiling. Extra tasks are refused and reported
                                                // rather than queued, so the model can re-dispatch them
                                                // deliberately instead of the cost arriving silently.
                                                let requested = tasks.len();
                                                let accepted = requested.min(MAX_AGENTS_PER_DISPATCH);
                                                let refused_note = if requested > accepted {
                                                    format!(
                                                        "\nNOTE: {} tasks were requested but only the first {} were run \
                                                         ({} is the per-call limit). The remaining {} were NOT started — \
                                                         dispatch them in another call if they are still needed.\n\n",
                                                        requested, accepted, MAX_AGENTS_PER_DISPATCH, requested - accepted
                                                    )
                                                } else {
                                                    String::new()
                                                };
                                                let _ = tx.send(sys_msg(format!("Spawning {} background agents...", accepted)));

                                                for task in tasks.iter().take(accepted) {
                                                    if let Some(task_str) = task.as_str() {
                                                        let prompt = task_str.to_string();
                                                        let key = api_key.clone();
                                                        let skills_clone = skills.clone();
                                                        let active_skills_clone = active_skills.clone();
                                                        let shell = dispatched_agent_policy(shell_policy);
                                                        let ft = file_tracker.clone();
                                                        let child_depth = depth.saturating_add(1);

                                                        futures.push(tokio::spawn(async move {
                                                            let (dummy_tx, mut dummy_rx) = mpsc::unbounded_channel();
                                                            let (_dummy_action_tx, dummy_action_rx) = mpsc::unbounded_channel();
                                                            
                                                            let history = vec![ChatMessage {
                                                                role: "user".to_string(),
                                                                content: Some(prompt.clone()),
                                                                tool_calls: None,
                                                                tool_call_id: None,
                                                                name: None,
                                                            }];
                                                            
                                                            // auto_approve_tools = true: nothing here can
                                                            // prompt a human. That is exactly why `shell`
                                                            // above is NoShell — see dispatched_agent_policy.
                                                            let agent = tokio::spawn(async move {
                                                                fetch_llm_response(history, key, dummy_tx, skills_clone, dummy_action_rx, active_skills_clone, shell, ft, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)), child_depth).await;
                                                            });

                                                            let collect = async {
                                                                let mut result = String::new();
                                                                while let Some(msg) = dummy_rx.recv().await {
                                                                    if msg.role == "system" && msg.content == Some("DONE".to_string()) {
                                                                        break;
                                                                    }
                                                                    if msg.role == "assistant" {
                                                                        if let Some(content) = msg.content {
                                                                            result = content;
                                                                        }
                                                                    }
                                                                }
                                                                result
                                                            };

                                                            // An agent that never finishes must not hold the
                                                            // session open forever. Abort it and report what
                                                            // it produced before the cut-off.
                                                            let result = match tokio::time::timeout(AGENT_TIMEOUT, collect).await {
                                                                Ok(r) => r,
                                                                Err(_) => {
                                                                    agent.abort();
                                                                    format!(
                                                                        "[TIMED OUT after {}s — this agent was stopped and its work may be incomplete]",
                                                                        AGENT_TIMEOUT.as_secs()
                                                                    )
                                                                }
                                                            };
                                                            (prompt, result)
                                                        }));
                                                    }
                                                }
                                                
                                                let results = futures::future::join_all(futures).await;
                                                let mut combined_output = refused_note;
                                                for (i, res) in results.into_iter().enumerate() {
                                                    match res {
                                                        Ok((task, out)) => combined_output.push_str(&format!("Agent {} (Task: '{}')\nOutput:\n{}\n\n", i + 1, task, out)),
                                                        Err(e) => combined_output.push_str(&format!("Agent {} failed to spawn: {}\n\n", i + 1, e)),
                                                    }
                                                }
                                                tool_output = combined_output;
                                            }
                                        }
                                    } else {
                                        tool_output = "Unknown tool".to_string();
                                    }
                                    
                                    // Truncate huge outputs to save context window. The note says how to
                                    // get less output rather than just that there was too much, because
                                    // the alternative a model reaches for on its own — piping through
                                    // `Select-Object -First N` — hides the tail of a compiler's error
                                    // list and turns one fix-up pass into many.
                                    if tool_output.len() > TOOL_OUTPUT_LIMIT {
                                        tool_output.truncate(TOOL_OUTPUT_LIMIT);
                                        tool_output.push_str(
                                            "\n...[TRUNCATED at the output limit. Do not re-run this piped through \
                                             Select-Object/head/tail — that hides whatever came last. Instead ask for \
                                             less: read_file with start_line/end_line, search_files with an array of \
                                             patterns, or a compact tool format such as `cargo build --message-format=short`.]",
                                        );
                                    }

                                    let tool_msg = ChatMessage {
                                        role: "tool".to_string(),
                                        content: Some(tool_output),
                                        tool_calls: None,
                                        tool_call_id: Some(call.id.clone()),
                                        name: Some(call.function.name.clone()),
                                    };
                                    
                                    let _ = tx.send(tool_msg.clone());
                                    current_history.push(tool_msg);
                                }
                                // Continue the loop to send the tool results back!
                                continue;
                            }
                            // Normal response finish. DONE is sent by the drop guard.
                            return;
                        }
                    }
                    let _ = tx.send(sys_msg("Error parsing JSON response".to_string()));
                } else {
                    let status = response.status();
                    let text = response.text().await.unwrap_or_default();
                    let _ = tx.send(sys_msg(format!("API Error: {} - {}", status, text)));
                }
            }
            Err(e) => {
                let _ = tx.send(sys_msg(format!("Network Request Failed: {}", e)));
            }
        }
        
        // If we hit an error or finish without tools, break the loop.
        // DONE is sent by the drop guard.
        break;
    }
    })
}

async fn run_app<B: Backend<Error = io::Error>>(terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()> {
    let menu_titles = [" File ", " Edit ", " Providers ", " Tools ", " Search ", " Skills ", " Help "];
    
    // Channel to receive async LLM responses without blocking the UI loop
    let (tx, mut rx) = mpsc::unbounded_channel::<ChatMessage>();

    loop {
        terminal.draw(|f| {
            let size = f.area();
            
            let screen_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(0)])
                .split(size);
                
            // --- 1. Dynamic DOS-Style Menu Bar ---
            let mut x_offset = screen_chunks[0].x;
            let mut button_areas = Vec::new();
            
            for (i, title) in menu_titles.iter().enumerate() {
                let width = title.len() as u16;
                let area = Rect { x: x_offset, y: screen_chunks[0].y, width, height: 1 };
                button_areas.push(area);
                
                let is_active = app.active_menu_index == Some(i);
                let bg = if is_active { Color::Blue } else { Color::Cyan };
                let fg = if is_active { Color::White } else { Color::Black };
                
                let p = Paragraph::new(*title).style(Style::default().bg(bg).fg(fg));
                f.render_widget(p, area);
                x_offset += width;
            }
            
            let remaining_width = size.width.saturating_sub(x_offset);
            if remaining_width > 0 {
                let rest_area = Rect { x: x_offset, y: screen_chunks[0].y, width: remaining_width, height: 1 };
                f.render_widget(Block::default().style(Style::default().bg(Color::Cyan)), rest_area);

                // Shell policy indicator, right-aligned. It names the tool surface
                // ("shell: on/off") rather than implying anything about the network,
                // because the tool surface is all this setting controls.
                let label = format!(" {} ", app.shell_policy.status_label());
                let label_width = label.chars().count() as u16;
                if remaining_width > label_width {
                    let fg = match app.shell_policy {
                        ShellPolicy::Unrestricted => Color::Black,
                        ShellPolicy::NoShell => Color::Red,
                    };
                    let indicator_area = Rect {
                        x: size.width - label_width,
                        y: screen_chunks[0].y,
                        width: label_width,
                        height: 1,
                    };
                    f.render_widget(
                        Paragraph::new(label).style(
                            Style::default().bg(Color::Cyan).fg(fg).add_modifier(Modifier::BOLD),
                        ),
                        indicator_area,
                    );
                }
            }
            app.menu_button_areas = button_areas;

            // --- 2. Main Chat Area & Input Box ---
            let chat_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(3)])
                .split(screen_chunks[1]);

            let chat_inner_width = chat_chunks[0].width.saturating_sub(2);
            let mut messages: Vec<ListItem> = Vec::new();
            
            let mut search_matches = Vec::new();
            let query = app.active_search_query.clone().unwrap_or_default().to_lowercase();
            let is_searching = !query.is_empty();
            
            for m in &app.chat_history {
                let mut display_text = String::new();
                let style;
                
                if m.role == "user" {
                    style = Style::default().fg(Color::Yellow);
                    display_text = format!("User: {}", m.content.as_deref().unwrap_or(""));
                } else if m.role == "assistant" {
                    style = Style::default().fg(Color::Green);
                    if let Some(content) = &m.content {
                        display_text = format!("Agent: {}", content);
                    } else if let Some(calls) = &m.tool_calls {
                        let names: Vec<String> = calls.iter().map(|c| c.function.name.clone()).collect();
                        display_text = format!("Agent is executing tools: {}", names.join(", "));
                    }
                } else if m.role == "tool" {
                    style = Style::default().fg(Color::DarkGray);
                    display_text = format!(">> Tool Output [{}]:\n{}", m.name.as_deref().unwrap_or("unknown"), m.content.as_deref().unwrap_or(""));
                } else {
                    style = Style::default().fg(Color::DarkGray);
                    display_text = format!("System: {}", m.content.as_deref().unwrap_or(""));
                }
                
                let theme = &app.theme_set.themes["base16-ocean.dark"];
                let mut in_code_block = false;
                let mut current_language = "".to_string();
                
                // Wrap text lines
                for line in display_text.lines() {
                    let mut is_code_fence = false;
                    if line.trim().starts_with("```") {
                        in_code_block = !in_code_block;
                        is_code_fence = true;
                        if in_code_block {
                            current_language = line.trim().trim_start_matches("```").trim().to_string();
                        } else {
                            current_language = "".to_string();
                        }
                    }

                    if is_searching && line.to_lowercase().contains(&query) {
                        let wrapped = textwrap::wrap(line, chat_inner_width as usize);
                        for w in wrapped {
                            messages.push(ListItem::new(w.into_owned()).style(Style::default().bg(Color::Yellow).fg(Color::Black).add_modifier(Modifier::BOLD)));
                            search_matches.push(messages.len() - 1);
                        }
                    } else if in_code_block && !is_code_fence {
                        let syntax = app.syntax_set.find_syntax_by_token(&current_language)
                            .unwrap_or_else(|| app.syntax_set.find_syntax_plain_text());
                        
                        let mut h = HighlightLines::new(syntax, theme);
                        let ranges: Vec<(SynStyle, &str)> = h.highlight_line(line, &app.syntax_set).unwrap_or_default();
                        
                        let mut current_wrapped_line: Vec<Span> = Vec::new();
                        let mut current_len = 0;
                        let bg = Color::Rgb(30, 30, 40); 
                        
                        for (s_style, text) in ranges {
                            let fg = Color::Rgb(s_style.foreground.r, s_style.foreground.g, s_style.foreground.b);
                            let mut remaining_text = text;
                            
                            while !remaining_text.is_empty() {
                                let space_left = (chat_inner_width as usize).saturating_sub(current_len);
                                if space_left == 0 {
                                    messages.push(ListItem::new(Line::from(current_wrapped_line.clone())));
                                    current_wrapped_line.clear();
                                    current_len = 0;
                                    continue;
                                }
                                
                                let chars_count = remaining_text.chars().count();
                                if chars_count <= space_left {
                                    current_wrapped_line.push(Span::styled(remaining_text.to_string(), Style::default().fg(fg).bg(bg)));
                                    current_len += chars_count;
                                    remaining_text = "";
                                } else {
                                    let mut byte_idx = 0;
                                    for (i, (b, _)) in remaining_text.char_indices().enumerate() {
                                        if i == space_left { byte_idx = b; break; }
                                    }
                                    if byte_idx == 0 { byte_idx = remaining_text.len(); }
                                    
                                    let (chunk, rest) = remaining_text.split_at(byte_idx);
                                    current_wrapped_line.push(Span::styled(chunk.to_string(), Style::default().fg(fg).bg(bg)));
                                    
                                    messages.push(ListItem::new(Line::from(current_wrapped_line.clone())));
                                    current_wrapped_line.clear();
                                    current_len = 0;
                                    remaining_text = rest;
                                }
                            }
                        }
                        
                        if current_len > 0 {
                            if current_len < chat_inner_width as usize {
                                current_wrapped_line.push(Span::styled(" ".repeat(chat_inner_width as usize - current_len), Style::default().bg(bg)));
                            }
                            messages.push(ListItem::new(Line::from(current_wrapped_line)));
                        } else if line.is_empty() {
                            messages.push(ListItem::new(Line::from(vec![Span::styled(" ".repeat(chat_inner_width as usize), Style::default().bg(bg))])));
                        }
                    } else if is_code_fence {
                        let bg = Color::Rgb(30, 30, 40);
                        let mut fence_spans = vec![Span::styled(line.to_string(), Style::default().fg(Color::DarkGray).bg(bg))];
                        let chars = line.chars().count();
                        if chars < chat_inner_width as usize {
                            fence_spans.push(Span::styled(" ".repeat(chat_inner_width as usize - chars), Style::default().bg(bg)));
                        }
                        messages.push(ListItem::new(Line::from(fence_spans)));
                    } else {
                        let wrapped_lines = textwrap::wrap(line, chat_inner_width as usize);
                        for w_line in wrapped_lines {
                            messages.push(ListItem::new(Line::from(vec![Span::styled(w_line.into_owned(), style)])));
                        }
                    }
                }
            }
            
            app.search_match_lines = search_matches;
            
            if is_searching && !app.search_match_lines.is_empty() {
                if app.current_search_index >= app.search_match_lines.len() {
                    app.current_search_index = app.search_match_lines.len() - 1;
                }
                app.chat_scroll_state.select(Some(app.search_match_lines[app.current_search_index]));
                app.auto_scroll = false;
            } else {
                if app.auto_scroll && !messages.is_empty() {
                    app.chat_scroll_state.select(Some(messages.len() - 1));
                } else if let Some(selected) = app.chat_scroll_state.selected() {
                    if selected >= messages.len() && !messages.is_empty() {
                        app.chat_scroll_state.select(Some(messages.len() - 1));
                    }
                }
            }
            
            let chat_list = List::new(messages)
                .block(Block::default().title(" Chat Output ").borders(Borders::ALL));
            
            f.render_stateful_widget(chat_list, chat_chunks[0], &mut app.chat_scroll_state);

            let input_title = if app.is_waiting_for_llm { " Input (Thinking...) " } else { " Input " };
            
            if is_searching {
                let match_text = if app.search_match_lines.is_empty() {
                    "No matches found. [Esc] to cancel.".to_string()
                } else {
                    format!("Match {} of {} | [n] Next | [p] Prev | [Esc] Cancel", app.current_search_index + 1, app.search_match_lines.len())
                };
                let input_box = Paragraph::new(match_text)
                    .block(Block::default().title(" Search Mode ").borders(Borders::ALL).style(Style::default().fg(Color::Yellow)))
                    .style(Style::default().fg(Color::White));
                f.render_widget(input_box, chat_chunks[1]);
            } else {
                // Calculate how much horizontal space we have for text
                let inner_width = chat_chunks[1].width.saturating_sub(2); // subtract left/right borders
                let max_text_len = inner_width.saturating_sub(2) as usize; // subtract space for "> "

                // If the text is longer than the box, scroll it to the left so we always see the end
                let display_text = if app.input_buffer.chars().count() > max_text_len {
                    let skip = app.input_buffer.chars().count() - max_text_len;
                    app.input_buffer.chars().skip(skip).collect::<String>()
                } else {
                    app.input_buffer.clone()
                };

                let input_text = format!("> {}", display_text);
                let input_border_color = if app.active_menu_index.is_none() { Color::Blue } else { Color::DarkGray };
                let input_box = Paragraph::new(input_text)
                    .block(Block::default().title(input_title).borders(Borders::ALL).style(Style::default().fg(input_border_color)))
                    .style(Style::default().fg(Color::White));
                
                f.render_widget(input_box, chat_chunks[1]);
                
                if app.active_menu_index.is_none() && !app.is_waiting_for_llm {
                    // The cursor x starts at chunk.x (0), +1 for border, +2 for "> ", so +3 total offset
                    f.set_cursor_position((
                        chat_chunks[1].x + 3 + display_text.chars().count() as u16,
                        chat_chunks[1].y + 1,
                    ));
                }
            }

            // --- 3. Dropdown Popups ---
            if let Some(menu_idx) = app.active_menu_index {
                let items = match menu_idx {
                    0 => vec!["New", "Import", "Export", "Quit"],
                    1 => vec!["Undo", "Redo", "Cut", "Copy", "Paste"],
                    2 => vec!["DeepSeek", "OpenAI", "Anthropic", "Local"],
                    3 => vec![
                        "Terminal",
                        "File Explorer",
                        "Git",
                        if app.shell_policy == ShellPolicy::Unrestricted { "[*] Shell: On (unrestricted)" } else { "[ ] Shell: On (unrestricted)" },
                        if app.shell_policy == ShellPolicy::NoShell { "[*] Shell: Off (no commands)" } else { "[ ] Shell: Off (no commands)" },
                        if app.auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst) { "[*] Bypass Permissions (Autonomous)" } else { "[ ] Bypass Permissions" },
                    ],
                    4 => vec!["Find in Chat...", "Find File..."],
                    5 => vec!["View Installed Skills...", "Install from URL..."],
                    6 => vec!["About", "Documentation"],
                    _ => vec![],
                };

                let list_items: Vec<ListItem> = items.iter().map(|s| ListItem::new(*s)).collect();
                
                let button_area = app.menu_button_areas[menu_idx];
                let width = items.iter().map(|i| i.len()).max().unwrap_or(10) as u16 + 4;
                let height = items.len() as u16 + 2;
                
                let dropdown_area = Rect { x: button_area.x, y: button_area.y + 1, width, height };
                app.dropdown_area = dropdown_area;
                
                f.render_widget(Clear, dropdown_area);
                
                let list = List::new(list_items)
                    .block(Block::default().borders(Borders::ALL))
                    .style(Style::default().bg(Color::LightCyan).fg(Color::Black)) 
                    .highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
                    
                f.render_stateful_widget(list, dropdown_area, &mut app.dropdown_state);
            }

            // --- 4. Popups ---
            if let Some(popup) = &mut app.popup {
                let area = centered_rect(60, 30, size);
                f.render_widget(Clear, area);
                match popup {
                    PopupType::Message(msg) => {
                        let block = Block::default().title(" Notice ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
                        let p = Paragraph::new(msg.as_str()).block(block).alignment(ratatui::layout::Alignment::Center);
                        f.render_widget(p, area);
                    }
                    PopupType::ImportWarning { selected } => {
                        let block = Block::default().title(" Warning! ").borders(Borders::ALL).style(Style::default().bg(Color::Red).fg(Color::White));
                        let text = "\nYou have unsaved chat history!\nIf you import now, your current session will be DELETED.\n\n";
                        let opt0 = if *selected == 0 { "[ > IMPORT ONLY < ]" } else { "[ Import Only ]" };
                        let opt1 = if *selected == 1 { "[ > EXPORT & IMPORT < ]" } else { "[ Export & Import ]" };
                        let opt2 = if *selected == 2 { "[ > CANCEL < ]" } else { "[ Cancel ]" };
                        let content = format!("{}{:^20} {:^20} {:^20}", text, opt0, opt1, opt2);
                        let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
                        f.render_widget(p, area);
                    }
                    PopupType::SearchPrompt { query } => {
                        let block = Block::default().title(" Find in Chat ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
                        let content = format!("\nSearch for:\n> {}\n", query);
                        let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
                        f.render_widget(p, area);
                    }
                    PopupType::FileSelector { is_export, entries, list_state, .. } => {
                        let title = if *is_export { " Export Chat " } else { " Import Chat " };
                        let block = Block::default().title(title).borders(Borders::ALL).style(Style::default().bg(Color::Cyan).fg(Color::Black));
                        
                        let items: Vec<ListItem> = entries.iter().map(|e| {
                            let style = if e.is_special_save {
                                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD).bg(Color::Black)
                            } else if e.is_dir {
                                Style::default().fg(Color::Blue)
                            } else {
                                Style::default().fg(Color::Black)
                            };
                            ListItem::new(e.name.as_str()).style(style)
                        }).collect();
                        
                        let list = List::new(items)
                            .block(block)
                            .highlight_style(Style::default().bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD));
                            
                        f.render_stateful_widget(list, area, list_state);
                    }
                    PopupType::SkillViewer { list_state } => {
                        let block = Block::default().title(" Installed Skills ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
                        if app.skills.is_empty() {
                            let p = Paragraph::new("\n\nNo skills installed yet.\n\nPress [Esc] to return.").block(block).alignment(ratatui::layout::Alignment::Center);
                            f.render_widget(p, area);
                        } else {
                            let items: Vec<ListItem> = app.skills.iter().map(|s| {
                                ListItem::new(format!("{} - {}", s.name, s.description))
                            }).collect();
                            let list = List::new(items).block(block)
                                .highlight_style(Style::default().bg(Color::White).fg(Color::Blue).add_modifier(Modifier::BOLD));
                            f.render_stateful_widget(list, area, list_state);
                        }
                    }
                    PopupType::SkillInstallerPrompt { url } => {
                        let block = Block::default().title(" Install Skill from Raw GitHub URL ").borders(Borders::ALL).style(Style::default().bg(Color::Blue).fg(Color::White));
                        let content = format!("\nPaste Raw URL below and hit [Enter]:\n\n> {}\n\n[Esc] to Cancel", url);
                        let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center);
                        f.render_widget(p, area);
                    }
                    PopupType::CommandApproval { cmd } => {
                        let block = Block::default().title(" Tool Approval ").borders(Borders::ALL).style(Style::default().bg(Color::Red).fg(Color::White));
                        let content = format!("\nThe agent wants to run the following command:\n\n> {}\n\nAllow execution? [Y/N]", cmd);
                        let p = Paragraph::new(content).block(block).alignment(ratatui::layout::Alignment::Center).wrap(ratatui::widgets::Wrap { trim: true });
                        f.render_widget(p, area);
                    }
                }
            }
        })?;

        // --- ASYNC EVENT POLLING ---
        // We only wait 16ms (approx 60fps) for keyboard input. This allows us to check for LLM responses concurrently!
        if event::poll(std::time::Duration::from_millis(16))? {
            let event = event::read()?;
            match event {
                Event::Key(key) => {
                    if key.kind != event::KeyEventKind::Press {
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                        return Ok(());
                    }

                    if let Some(popup) = &mut app.popup {
                        match popup {
                            PopupType::SearchPrompt { query } => {
                                match key.code {
                                    KeyCode::Char(c) => query.push(c),
                                    KeyCode::Backspace => { query.pop(); }
                                    KeyCode::Enter => {
                                        if !query.is_empty() {
                                            app.active_search_query = Some(query.clone());
                                            app.current_search_index = 0;
                                        }
                                        app.popup = None;
                                    }
                                    KeyCode::Esc => app.popup = None,
                                    _ => {}
                                }
                            }
                            PopupType::Message(_) => {
                                if key.code == KeyCode::Enter || key.code == KeyCode::Esc {
                                    app.popup = None;
                                }
                            }
                            PopupType::ImportWarning { selected } => {
                                match key.code {
                                    KeyCode::Left => *selected = selected.saturating_sub(1),
                                    KeyCode::Right => *selected = (*selected + 1).min(2),
                                    KeyCode::Enter => {
                                        let sel = *selected;
                                        app.popup = None;
                                        if sel == 0 {
                                            open_file_selector(app, false);
                                        } else if sel == 1 {
                                            export_history(app, None);
                                            open_file_selector(app, false);
                                        }
                                    }
                                    KeyCode::Esc => app.popup = None,
                                    _ => {}
                                }
                            }
                            PopupType::FileSelector { is_export, current_dir, entries, list_state } => {
                                match key.code {
                                    KeyCode::Up => {
                                        let i = list_state.selected().unwrap_or(0);
                                        list_state.select(Some(i.saturating_sub(1)));
                                    }
                                    KeyCode::Down => {
                                        let i = list_state.selected().unwrap_or(0);
                                        list_state.select(Some((i + 1).min(entries.len().saturating_sub(1))));
                                    }
                                    KeyCode::Enter => {
                                        if let Some(i) = list_state.selected() {
                                            if let Some(entry) = entries.get(i).cloned() {
                                                if entry.is_dir {
                                                    let new_dir = entry.path;
                                                    *current_dir = new_dir.clone();
                                                    *entries = get_dir_entries(&new_dir, *is_export);
                                                    list_state.select(Some(0));
                                                } else {
                                                    let path_to_use = if entry.is_special_save {
                                                        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                                                        current_dir.join(format!("chat_{}.json", secs))
                                                    } else {
                                                        entry.path
                                                    };
                                                    
                                                    let is_exp = *is_export;
                                                    app.popup = None; // Close popup first
                                                    
                                                    if is_exp {
                                                        export_history(app, Some(path_to_use));
                                                    } else {
                                                        import_history(app, Some(path_to_use));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    KeyCode::Esc => app.popup = None,
                                    _ => {}
                                }
                            }
                            PopupType::SkillViewer { list_state } => {
                                match key.code {
                                    KeyCode::Up => {
                                        let i = list_state.selected().unwrap_or(0);
                                        list_state.select(Some(i.saturating_sub(1)));
                                    }
                                    KeyCode::Down => {
                                        let i = list_state.selected().unwrap_or(0);
                                        list_state.select(Some((i + 1).min(app.skills.len().saturating_sub(1))));
                                    }
                                    KeyCode::Esc | KeyCode::Enter => app.popup = None,
                                    _ => {}
                                }
                            }
                            PopupType::SkillInstallerPrompt { url } => {
                                match key.code {
                                    KeyCode::Char(c) => url.push(c),
                                    KeyCode::Backspace => { url.pop(); }
                                    KeyCode::Esc => app.popup = None,
                                    KeyCode::Enter => {
                                        if !url.is_empty() {
                                            let fetch_url = url.clone();
                                            let tx = app.skill_tx.clone();
                                            tokio::spawn(async move {
                                                if let Ok(res) = reqwest::get(&fetch_url).await {
                                                    if let Ok(text) = res.text().await {
                                                        let skill = parse_skill(&text, &std::path::PathBuf::new());
                                                        let safe_name = skill.name.replace(" ", "-").to_lowercase();
                                                        let dir = dirs::home_dir().unwrap().join(".fugue").join("skills").join(&safe_name);
                                                        let _ = std::fs::create_dir_all(&dir);
                                                        let path = dir.join("SKILL.md");
                                                        let _ = std::fs::write(&path, &text);
                                                        
                                                        let mut final_skill = skill.clone();
                                                        final_skill.dir_path = dir;
                                                        let _ = tx.send(final_skill);
                                                    }
                                                }
                                            });
                                            app.popup = Some(PopupType::Message("Downloading skill...".to_string()));
                                        } else {
                                            app.popup = None;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            PopupType::CommandApproval { cmd: _ } => {
                                match key.code {
                                    KeyCode::Char('y') | KeyCode::Char('Y') => {
                                        if let Some(tx) = &app.llm_action_tx {
                                            let _ = tx.send(true);
                                        }
                                        app.popup = None;
                                    }
                                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                                        if let Some(tx) = &app.llm_action_tx {
                                            let _ = tx.send(false);
                                        }
                                        app.popup = None;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        continue; // Skip all other key handling if popup is open
                    }

                    if app.active_search_query.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                app.active_search_query = None;
                                app.auto_scroll = true;
                            }
                            KeyCode::Char('n') => {
                                if !app.search_match_lines.is_empty() {
                                    app.current_search_index = (app.current_search_index + 1) % app.search_match_lines.len();
                                }
                            }
                            KeyCode::Char('p') => {
                                if !app.search_match_lines.is_empty() {
                                    if app.current_search_index == 0 {
                                        app.current_search_index = app.search_match_lines.len() - 1;
                                    } else {
                                        app.current_search_index -= 1;
                                    }
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }

                    if app.active_menu_index.is_some() {
                        match key.code {
                            KeyCode::Esc => app.active_menu_index = None,
                            KeyCode::Left => {
                                let idx = app.active_menu_index.unwrap();
                                app.active_menu_index = Some(if idx == 0 { menu_titles.len() - 1 } else { idx - 1 });
                                app.dropdown_state.select(Some(0));
                            }
                            KeyCode::Right => {
                                let idx = app.active_menu_index.unwrap();
                                app.active_menu_index = Some((idx + 1) % menu_titles.len());
                                app.dropdown_state.select(Some(0));
                            }
                            KeyCode::Up => {
                                let idx = app.active_menu_index.unwrap();
                                let max_items = get_menu_item_count(idx);
                                let i = app.dropdown_state.selected().unwrap_or(0);
                                app.dropdown_state.select(Some(if i == 0 { max_items - 1 } else { i - 1 }));
                            }
                            KeyCode::Down => {
                                let idx = app.active_menu_index.unwrap();
                                let max_items = get_menu_item_count(idx);
                                let i = app.dropdown_state.selected().unwrap_or(0);
                                app.dropdown_state.select(Some(if i >= max_items - 1 { 0 } else { i + 1 }));
                            }
                            KeyCode::Enter => {
                                let menu_idx = app.active_menu_index.unwrap();
                                if let Some(item_idx) = app.dropdown_state.selected() {
                                    if execute_menu_action(app, menu_idx, item_idx) {
                                        return Ok(());
                                    }
                                }
                            }
                            _ => {}
                        }
                    } else {
                        // Global keys when menu is closed (Scrolling)
                        match key.code {
                            KeyCode::PageUp => {
                                app.auto_scroll = false;
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                app.chat_scroll_state.select(Some(i.saturating_sub(10)));
                            }
                            KeyCode::PageDown => {
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                let new_i = i + 10;
                                if new_i >= app.chat_line_count.saturating_sub(1) {
                                    app.chat_scroll_state.select(Some(app.chat_line_count.saturating_sub(1)));
                                    app.auto_scroll = true;
                                } else {
                                    app.chat_scroll_state.select(Some(new_i));
                                }
                            }
                            _ => {}
                        }
                        
                        if !app.is_waiting_for_llm {
                            // Typing into the input buffer (only if not waiting for LLM)
                            match key.code {
                                KeyCode::Char(c) => app.input_buffer.push(c),
                                KeyCode::Backspace => { app.input_buffer.pop(); }
                                KeyCode::Enter => {
                                    if !app.input_buffer.is_empty() {
                                        let prompt = app.input_buffer.clone();
                                        app.chat_history.push(ChatMessage {
                                            role: "user".to_string(),
                                            content: Some(prompt.clone()),
                                            tool_calls: None,
                                            tool_call_id: None,
                                            name: None,
                                        });
                                        app.is_dirty = true;
                                        app.input_buffer.clear();
                                        app.auto_scroll = true; // Auto scroll when sending a message
                                        
                                        if let Some(key) = &app.deepseek_key {
                                            // Spawn a background task!
                                            app.is_waiting_for_llm = true;
                                            let key_clone = key.clone();
                                            let tx_clone = tx.clone();
                                            let history_clone = app.chat_history.clone();
                                            let skills_clone = app.skills.clone();
                                            let active_skills_clone = app.active_skills.clone();
                                            let shell = app.shell_policy;
                                            let ft = app.file_tracker.clone();
                                            let auto_approve = app.auto_approve_tools.clone();
                                            let (action_tx, action_rx) = mpsc::unbounded_channel::<bool>();
                                            app.llm_action_tx = Some(action_tx);
                                            let handle = tokio::spawn(async move {
                                                // depth 0: this is the session the user is talking to.
                                                fetch_llm_response(history_clone, key_clone, tx_clone, skills_clone, action_rx, active_skills_clone, shell, ft, auto_approve, 0).await;
                                            });
                                            app.llm_task_handle = Some(handle);
                                        } else {
                                            app.chat_history.push(sys_msg("Please load a provider key first (Providers -> DeepSeek)".to_string()));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        } else {
                            if key.code == KeyCode::Esc {
                                if let Some(last_time) = app.last_escape_time {
                                    if last_time.elapsed().as_millis() < 500 {
                                        if let Some(handle) = app.llm_task_handle.take() {
                                            handle.abort();
                                            app.is_waiting_for_llm = false;
                                            app.chat_history.push(sys_msg("Request aborted by user (Double Esc).".to_string()));
                                            app.is_dirty = true;
                                        }
                                        app.last_escape_time = None;
                                    } else {
                                        app.last_escape_time = Some(std::time::Instant::now());
                                    }
                                } else {
                                    app.last_escape_time = Some(std::time::Instant::now());
                                }
                            }
                        }
                    }
                }
                Event::Mouse(mouse_event) => {
                    match mouse_event.kind {
                        MouseEventKind::ScrollUp => {
                            if app.active_menu_index.is_none() {
                                app.auto_scroll = false;
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                app.chat_scroll_state.select(Some(i.saturating_sub(3)));
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            if app.active_menu_index.is_none() {
                                let i = app.chat_scroll_state.selected().unwrap_or(0);
                                let new_i = i + 3;
                                if new_i >= app.chat_line_count.saturating_sub(1) {
                                    app.chat_scroll_state.select(Some(app.chat_line_count.saturating_sub(1)));
                                    app.auto_scroll = true;
                                } else {
                                    app.chat_scroll_state.select(Some(new_i));
                                }
                            }
                        }
                        MouseEventKind::Down(event::MouseButton::Left) => {
                            let col = mouse_event.column;
                            let row = mouse_event.row;
                        
                            if row == 0 {
                                let mut clicked_menu = false;
                                for (i, area) in app.menu_button_areas.iter().enumerate() {
                                    if col >= area.x && col < area.x + area.width {
                                        if app.active_menu_index == Some(i) {
                                            app.active_menu_index = None;
                                        } else {
                                            app.active_menu_index = Some(i);
                                            app.dropdown_state.select(Some(0));
                                        }
                                        clicked_menu = true;
                                        break;
                                    }
                                }
                                if !clicked_menu { app.active_menu_index = None; }
                            } else if app.active_menu_index.is_some() {
                                let d_area = app.dropdown_area;
                                if row > d_area.y && row < d_area.y + d_area.height - 1 && col >= d_area.x && col < d_area.x + d_area.width {
                                    let clicked_index = (row - d_area.y - 1) as usize;
                                    let max_items = get_menu_item_count(app.active_menu_index.unwrap());
                                    
                                    if clicked_index < max_items {
                                        app.dropdown_state.select(Some(clicked_index));
                                        if execute_menu_action(app, app.active_menu_index.unwrap(), clicked_index) {
                                            return Ok(());
                                        }
                                    }
                                } else {
                                    app.active_menu_index = None;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        // --- CHECK FOR LLM RESPONSES ---
        while let Ok(response) = rx.try_recv() {
            if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("PERMISSION_REQUEST: ") {
                let cmd = response.content.as_ref().unwrap().trim_start_matches("PERMISSION_REQUEST: ").to_string();
                app.popup = Some(PopupType::CommandApproval { cmd });
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("SKILL_ACTIVATE: ") {
                let skill = response.content.as_ref().unwrap().trim_start_matches("SKILL_ACTIVATE: ").to_string();
                if !app.active_skills.contains(&skill) { app.active_skills.push(skill); }
            } else if response.role == "system" && response.content.as_deref().unwrap_or("").starts_with("SKILL_DEACTIVATE: ") {
                let skill = response.content.as_ref().unwrap().trim_start_matches("SKILL_DEACTIVATE: ").to_string();
                app.active_skills.retain(|s| s != &skill);
            } else if response.role == "system" && response.content == Some("DONE".to_string()) {
                app.is_waiting_for_llm = false; // Unblock the input box!
            } else {
                app.chat_history.push(response);
                app.is_dirty = true;
            }
        }
        
        while let Ok(new_skill) = app.skill_rx.try_recv() {
            app.chat_history.push(sys_msg(format!("Skill '{}' installed successfully!", new_skill.name)));
            app.skills.push(new_skill);
            app.is_dirty = true;
            
            if let Some(PopupType::Message(msg)) = &app.popup {
                if msg == "Downloading skill..." {
                    app.popup = None;
                }
            }
        }
    }
}

fn get_menu_item_count(menu_idx: usize) -> usize {
    match menu_idx {
        0 => 4, // File
        1 => 5, // Edit
        2 => 4, // Providers
        3 => 6, // Tools (3 utilities + 2 shell policy choices + 1 auto approve)
        4 => 2, // Search
        5 => 2, // Skills
        6 => 2, // Help
        _ => 0,
    }
}

fn execute_menu_action(app: &mut App, menu_idx: usize, item_idx: usize) -> bool {
    match menu_idx {
        0 => { // File
            if item_idx == 1 { // Import
                if app.is_dirty && app.chat_history.len() > 1 {
                    app.popup = Some(PopupType::ImportWarning { selected: 2 }); // Default cancel
                } else {
                    open_file_selector(app, false);
                }
            } else if item_idx == 2 { // Export
                open_file_selector(app, true);
            } else if item_idx == 3 { // Quit
                return true; 
            }
        }
        3 => { // Tools
            let chosen = match item_idx {
                3 => Some(ShellPolicy::Unrestricted),
                4 => Some(ShellPolicy::NoShell),
                _ => None,
            };
            if let Some(policy) = chosen {
                app.shell_policy = policy;
                // Say exactly what the mode does and does not do. Overstating it would
                // invite using real URLs and real secrets on a guarantee that isn't there.
                let note = match policy {
                    ShellPolicy::Unrestricted =>
                        "Shell: on. Commands run unfiltered, with the same filesystem and network access you have. \
                         Nothing inspects or restricts them, so treat every command you approve as one you are \
                         running yourself.",
                    ShellPolicy::NoShell =>
                        "Shell: off. run_command is no longer offered, so no process can be spawned at all. The agent \
                         keeps read_file, list_files, search_files, write_file, edit_file, move_path and create_directory, \
                         which are plain filesystem calls inside Fugue with no network code. This is enforcement by absence \
                         of mechanism, not a filter — but note its limits: writes still change your files (each asks for \
                         approval), and the conversation itself still travels to the model provider. It stops the agent \
                         running things; it does not make the session airtight.",
                };
                app.chat_history.push(sys_msg(note.to_string()));
                app.is_dirty = true;
            } else if item_idx == 5 {
                let current = app.auto_approve_tools.load(std::sync::atomic::Ordering::SeqCst);
                app.auto_approve_tools.store(!current, std::sync::atomic::Ordering::SeqCst);
                let state = if !current { "ON" } else { "OFF" };
                let msg = format!("Bypass Permissions mode is now {}. {}", state, if !current { "The agent will execute tools autonomously without prompting for approval." } else { "The agent will ask for approval before mutating the filesystem or running commands." });
                app.chat_history.push(sys_msg(msg));
                app.is_dirty = true;
            }
        }
        2 => { // Providers
            if item_idx == 0 { // DeepSeek
                match fetch_deepseek_key() {
                    Ok(key) => {
                        let preview = format!("{}...", &key.chars().take(4).collect::<String>());
                        app.chat_history.push(sys_msg(format!("Successfully loaded DeepSeek API Key from OS Keychain! ({})", preview)));
                        app.deepseek_key = Some(key);
                    }
                    Err(e) => {
                        app.chat_history.push(sys_msg(format!("Failed to load DeepSeek key: {}", e)));
                    }
                }
            }
        }
        4 => { // Search
            if item_idx == 0 { // Find in Chat...
                app.popup = Some(PopupType::SearchPrompt { query: String::new() });
            }
        }
        5 => { // Skills
            if item_idx == 0 { // View
                let mut ls = ListState::default();
                if !app.skills.is_empty() { ls.select(Some(0)); }
                app.popup = Some(PopupType::SkillViewer { list_state: ls });
            } else if item_idx == 1 { // Install
                app.popup = Some(PopupType::SkillInstallerPrompt { url: String::new() });
            }
        }
        _ => {}
    }
    
    app.active_menu_index = None;
    false
}

fn export_history(app: &mut App, path: Option<std::path::PathBuf>) {
    let final_path = path.unwrap_or_else(|| {
        let mut d = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
        d.push(".fugue");
        d.push("history");
        std::fs::create_dir_all(&d).ok();
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        d.join(format!("chat_{}.json", secs))
    });
    
    if let Ok(json) = serde_json::to_string_pretty(&app.chat_history) {
        if std::fs::write(&final_path, json).is_ok() {
            app.is_dirty = false;
            app.popup = Some(PopupType::Message(format!("Exported to {}!", final_path.display())));
        } else {
            app.popup = Some(PopupType::Message("Failed to write JSON file!".to_string()));
        }
    } else {
        app.popup = Some(PopupType::Message("Failed to serialize JSON!".to_string()));
    }
}

fn import_history(app: &mut App, path: Option<std::path::PathBuf>) {
    let final_path = match path {
        Some(p) => p,
        None => return,
    };
    
    if let Ok(json) = std::fs::read_to_string(&final_path) {
        if let Ok(history) = serde_json::from_str::<Vec<ChatMessage>>(&json) {
            app.chat_history = history;
            app.is_dirty = false;
            app.popup = Some(PopupType::Message(format!("Imported {}!", final_path.display())));
        } else {
            app.popup = Some(PopupType::Message("Failed to parse JSON!".to_string()));
        }
    } else {
        app.popup = Some(PopupType::Message("Failed to read file!".to_string()));
    }
}

fn open_file_selector(app: &mut App, is_export: bool) {
    let mut dir = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    dir.push(".fugue");
    dir.push("history");
    std::fs::create_dir_all(&dir).ok();
    
    let entries = get_dir_entries(&dir, is_export);
    let mut list_state = ListState::default();
    list_state.select(Some(0));
    
    app.popup = Some(PopupType::FileSelector {
        is_export,
        current_dir: dir,
        entries,
        list_state,
    });
}

fn get_dir_entries(dir: &std::path::Path, is_export: bool) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    
    if is_export {
        entries.push(FileEntry {
            name: "[ Save Here As New Timestamped File ]".to_string(),
            path: dir.to_path_buf(),
            is_dir: false,
            is_special_save: true,
        });
    }
    
    if let Some(parent) = dir.parent() {
        entries.push(FileEntry {
            name: "../".to_string(),
            path: parent.to_path_buf(),
            is_dir: true,
            is_special_save: false,
        });
    }
    
    if let Ok(read_dir) = std::fs::read_dir(dir) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in read_dir.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let is_dir = path.is_dir();
            let fe = FileEntry { 
                name: if is_dir { format!("{}/", name) } else { name }, 
                path, 
                is_dir, 
                is_special_save: false 
            };
            if is_dir { dirs.push(fe); } else { files.push(fe); }
        }
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        files.sort_by(|a, b| a.name.cmp(&b.name));
        entries.extend(dirs);
        entries.extend(files);
    }
    entries
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
