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
    network_policy: NetworkPolicy,
    /// Which files have been read, and at what content — the basis of the
    /// read-before-write and staleness checks. Shared with the LLM task.
    file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>,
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
// Network policy for tool commands.
//
// Deliberately worded throughout: these modes are a best-effort command filter,
// NOT a sandbox. They stop an agent reaching the network by accident or misplaced
// helpfulness. They do not make egress impossible, and nothing here may be
// described to the model or the user as though they did — a false guarantee
// invites putting real URLs, credentials, and data into commands on the belief
// that nothing can leave, which is more dangerous than no guardrail at all.
// Genuine enforcement means running the child process with networking disabled
// at the OS level (container or WSL with no network). Until that exists, this is
// a guardrail with known gaps, and it says so.
//
// Design: NoNetwork is an ALLOWLIST — unrecognized commands are refused, so the
// gaps fail closed. LanOnly refuses any network-capable command whose
// destination cannot be shown to be loopback or RFC1918.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NetworkPolicy {
    Unrestricted,
    LanOnly,
    NoNetwork,
}

impl NetworkPolicy {
    /// Status-bar text. Says "filtered", never "blocked" — see the note above.
    fn status_label(self) -> &'static str {
        match self {
            NetworkPolicy::Unrestricted => "net: open",
            NetworkPolicy::LanOnly => "net: lan-only (filtered)",
            NetworkPolicy::NoNetwork => "net: offline (no shell)",
        }
    }

    fn name(self) -> &'static str {
        match self {
            NetworkPolicy::Unrestricted => "Unrestricted",
            NetworkPolicy::LanOnly => "LAN-Only",
            NetworkPolicy::NoNetwork => "No-Network",
        }
    }
}

/// Commands that cannot themselves open a network connection.
const OFFLINE_OK: &[&str] = &[
    "get-childitem", "gci", "ls", "dir", "get-content", "gc", "cat", "type",
    "select-string", "sls", "findstr", "get-item", "gi", "test-path",
    "get-location", "pwd", "set-location", "cd", "resolve-path", "split-path",
    "join-path", "get-filehash", "tree", "more", "diff", "fc", "sort-object",
    "sort", "select-object", "select", "where-object", "where", "foreach-object",
    "measure-object", "measure", "group-object", "compare-object", "format-table",
    "format-list", "out-string", "out-file", "write-output", "echo", "write-host",
    "get-date", "get-help", "get-command", "get-member", "new-item", "set-content",
    "add-content", "copy-item", "move-item", "rename-item", "remove-item",
    "expand-archive", "compress-archive", "convertfrom-json", "convertto-json",
    "get-process", "head", "tail", "wc", "grep", "awk", "sed",
    // local-only formatters, linters, type checkers and test runners
    "rustfmt", "black", "ruff", "isort", "mypy", "pyright", "tsc", "eslint",
    "prettier", "pytest", "unittest", "jest", "vitest", "mocha", "phpunit", "rspec",
];

/// Commands whose purpose is to talk to the network, or that routinely do.
const NETWORK_CAPABLE: &[&str] = &[
    "curl", "wget", "iwr", "invoke-webrequest", "irm", "invoke-restmethod",
    "start-bitstransfer", "bitsadmin", "certutil",
    "ping", "test-connection", "test-netconnection", "tnc", "tracert", "pathping",
    "nslookup", "resolve-dnsname", "dig", "host",
    "ssh", "scp", "sftp", "ftp", "tftp", "telnet", "nc", "ncat", "netcat", "socat",
    "rsync", "nmap", "masscan", "nikto", "sqlmap", "gobuster", "ffuf", "dirb",
    "whatweb", "testssl", "sslscan", "hydra", "wpscan", "amass", "subfinder",
    "git", "gh", "hub", "svn", "hg",
    "npm", "npx", "pnpm", "yarn", "bun", "pip", "pip3", "poetry", "pipenv",
    "conda", "uv", "cargo", "rustup", "dotnet", "nuget", "go", "mvn", "gradle",
    "gradlew", "composer", "gem", "bundle", "sbt",
    "docker", "podman", "kubectl", "helm", "terraform", "aws", "az", "gcloud",
    "winget", "choco", "scoop", "apt", "apt-get", "yum", "dnf", "brew", "snap",
    "start-process", "start", "explorer", "msedge", "chrome", "firefox",
    "invoke-expression", "iex", "invoke-command", "enter-pssession", "new-object",
];

/// Build and package tools that stay offline only with an explicit flag.
const OFFLINE_FLAG_REQUIRED: &[(&str, &str)] = &[
    ("cargo", "--offline"),
    ("npm", "--offline"),
    ("pnpm", "--offline"),
    ("yarn", "--offline"),
    ("pip", "--no-index"),
    ("pip3", "--no-index"),
    ("dotnet", "--no-restore"),
    ("bundle", "--local"),
];

/// Interpreters: safe to run a local script, unsafe with inline code.
const INTERPRETERS: &[&str] = &[
    "python", "python3", "py", "node", "deno", "ruby", "perl", "php",
    "pwsh", "powershell", "bash", "sh", "zsh", "cmd",
];

const INLINE_EVAL_FLAGS: &[&str] = &[
    "-c", "-e", "--eval", "-eval", "--command", "-command", "-ec",
    "-encodedcommand", "--exec", "-exec", "/c", "/k",
];

/// Split a command line into statements, ignoring separators inside quotes.
fn split_statements(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
        } else if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
        } else if in_single || in_double {
            cur.push(c);
        } else if c == ';' || c == '\n' || c == '\r' || c == '|' {
            out.push(std::mem::take(&mut cur));
        } else if c == '&' {
            if i + 1 < chars.len() && chars[i + 1] == '&' {
                i += 1;
            }
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
        i += 1;
    }
    out.push(cur);
    out.into_iter().filter(|s| !s.trim().is_empty()).collect()
}

/// The command a statement invokes, lowercased with any path and `.exe` stripped.
fn leading_command(statement: &str) -> Option<String> {
    for raw in statement.split_whitespace() {
        let token = raw.trim_matches(|c| {
            c == '(' || c == ')' || c == '"' || c == '\'' || c == '{' || c == '}'
        });
        if token.is_empty() || token.starts_with('$') {
            continue;
        }
        let stem = token.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(token);
        let lower = stem.to_lowercase();
        let lower = lower.strip_suffix(".exe").unwrap_or(&lower).to_string();
        if lower.is_empty() {
            continue;
        }
        return Some(lower);
    }
    None
}

/// Hosts a statement references: URL authorities, bare IPv4 literals, `localhost`.
/// Bare public hostnames are deliberately NOT inferred — that is why LanOnly
/// refuses a network-capable command it cannot prove is local.
fn extract_hosts(statement: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let lower = statement.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();

    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("://") {
        let start = search_from + rel + 3;
        let mut end = start;
        while end < chars.len() {
            let c = chars[end];
            if c == '/' || c == '?' || c == '#' || c == '"' || c == '\'' || c == ' '
                || c == ')' || c == ',' || c == '\\' || c == ';'
            {
                break;
            }
            end += 1;
        }
        let mut authority: String = chars[start..end].iter().collect();
        if let Some(at) = authority.rfind('@') {
            authority = authority[at + 1..].to_string();
        }
        if !authority.starts_with('[') {
            if let Some(colon) = authority.find(':') {
                authority.truncate(colon);
            }
        }
        if !authority.is_empty() {
            hosts.push(authority);
        }
        search_from = end.max(search_from + rel + 3);
    }

    for raw in lower.split(|c: char| {
        !(c.is_alphanumeric() || c == '.' || c == ':' || c == '-' || c == '_' || c == '[' || c == ']')
    }) {
        let token = raw.trim_matches('.');
        if token.is_empty() {
            continue;
        }
        if token == "localhost" {
            hosts.push(token.to_string());
            continue;
        }
        let bare = if token.starts_with('[') {
            token.to_string()
        } else {
            token.split(':').next().unwrap_or(token).to_string()
        };
        if bare.parse::<std::net::Ipv4Addr>().is_ok() {
            hosts.push(bare);
        }
    }

    hosts.sort();
    hosts.dedup();
    hosts
}

/// Loopback and RFC1918 only. Link-local (169.254/16) is deliberately NOT local:
/// it contains cloud instance-metadata addresses.
fn is_local_host(host: &str) -> bool {
    let h = host.trim().trim_matches(|c| c == '[' || c == ']').to_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "0.0.0.0" {
        return true;
    }
    if h.ends_with(".local") || h.ends_with(".localdomain") || h.ends_with(".test") {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        let o = ip.octets();
        return o[0] == 127
            || o[0] == 10
            || (o[0] == 172 && (16..=31).contains(&o[1]))
            || (o[0] == 192 && o[1] == 168);
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        return ip.is_loopback();
    }
    false
}

fn statement_has_flag(statement: &str, flag: &str) -> bool {
    statement
        .to_lowercase()
        .split_whitespace()
        .any(|t| t.trim_matches(|c| c == '"' || c == '\'') == flag)
}

fn is_inline_eval(statement: &str) -> bool {
    statement
        .to_lowercase()
        .split_whitespace()
        .skip(1)
        .any(|t| INLINE_EVAL_FLAGS.contains(&t.trim_matches(|c| c == '"' || c == '\'')))
}

fn block_msg(policy: NetworkPolicy, detail: &str, guidance: &str) -> String {
    format!(
        "BLOCKED by {} mode: {}. The command was NOT run. Do not retry it or reword it to get past \
         the filter — the filter is incomplete, and keeping to policy is your responsibility rather \
         than something it can guarantee. {}",
        policy.name(),
        detail,
        guidance
    )
}

/// Decide whether a shell command may run under the active policy.
/// `Ok(())` means allowed; `Err(reason)` is shown to the model verbatim.
fn check_command(policy: NetworkPolicy, cmd: &str) -> Result<(), String> {
    if policy == NetworkPolicy::Unrestricted {
        return Ok(());
    }

    for statement in split_statements(cmd) {
        let Some(name) = leading_command(&statement) else {
            continue;
        };
        let hosts = extract_hosts(&statement);
        let is_net = NETWORK_CAPABLE.contains(&name.as_str());
        let is_eval = INTERPRETERS.contains(&name.as_str()) && is_inline_eval(&statement);

        match policy {
            NetworkPolicy::Unrestricted => {}

            NetworkPolicy::NoNetwork => {
                if let Some(host) = hosts.first() {
                    return Err(block_msg(
                        policy,
                        &format!("`{}` references the host `{}`", name, host),
                        "Offline mode permits no connections at all, including loopback. Work from \
                         local files, or ask the user to switch to LAN-Only mode if you need localhost.",
                    ));
                }
                if let Some((_, flag)) = OFFLINE_FLAG_REQUIRED.iter().find(|(c, _)| *c == name) {
                    if statement_has_flag(&statement, flag) {
                        continue;
                    }
                    return Err(block_msg(
                        policy,
                        &format!("`{}` downloads dependencies unless run offline", name),
                        &format!("Re-run it with `{}` if the work can be done from the local cache.", flag),
                    ));
                }
                if is_net || is_eval {
                    return Err(block_msg(
                        policy,
                        &format!("`{}` can reach the network", name),
                        "Use local filesystem and offline operations only.",
                    ));
                }
                if OFFLINE_OK.contains(&name.as_str()) || INTERPRETERS.contains(&name.as_str()) {
                    continue;
                }
                return Err(block_msg(
                    policy,
                    &format!("`{}` is not on the offline allowlist", name),
                    "Offline mode allows only commands known not to use the network, so anything \
                     unrecognized is refused rather than assumed safe. Use a listed command, or ask \
                     the user to add this one or change the mode.",
                ));
            }

            NetworkPolicy::LanOnly => {
                if let Some(public) = hosts.iter().find(|h| !is_local_host(h)) {
                    return Err(block_msg(
                        policy,
                        &format!("`{}` targets `{}`, which is not a loopback or private address", name, public),
                        "Permitted destinations are 127.0.0.0/8, localhost, 10.0.0.0/8, \
                         172.16.0.0/12 and 192.168.0.0/16. Note that link-local addresses, including \
                         instance-metadata endpoints, are not treated as local.",
                    ));
                }
                if hosts.is_empty() && (is_net || is_eval) {
                    return Err(block_msg(
                        policy,
                        &format!("`{}` can reach the network and no local destination is stated", name),
                        "LAN-Only allows a network command only when its destination is visibly \
                         loopback or private. Package installs, builds that fetch dependencies, and \
                         git operations against remotes are outside the local network.",
                    ));
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod network_policy_tests {
    use super::*;

    fn blocked(policy: NetworkPolicy, cmd: &str) -> bool {
        check_command(policy, cmd).is_err()
    }

    #[test]
    fn unrestricted_allows_everything() {
        assert!(!blocked(NetworkPolicy::Unrestricted, "curl https://example.com"));
    }

    #[test]
    fn version_number_no_longer_reads_as_a_private_address() {
        // Regression: a substring check for "10." let any URL containing it through.
        assert!(blocked(NetworkPolicy::LanOnly, "curl https://tracker.example.com/v10.0/beacon"));
        assert!(blocked(NetworkPolicy::LanOnly, "iwr https://x.example.org/10.zip"));
    }

    #[test]
    fn local_filesystem_commands_are_not_mistaken_for_netcat() {
        // Regression: a substring check for "nc " matched rsync, sync, async, *.enc.
        assert!(!blocked(NetworkPolicy::NoNetwork, "Get-ChildItem .\\sync -Recurse"));
        assert!(!blocked(NetworkPolicy::NoNetwork, "Get-Content data.enc | Select-String key"));
    }

    #[test]
    fn cmdlet_aliases_are_recognized() {
        for cmd in ["iwr https://x.com", "irm https://x.com", "Invoke-WebRequest https://x.com"] {
            assert!(blocked(NetworkPolicy::NoNetwork, cmd), "{cmd} should be blocked");
        }
    }

    #[test]
    fn implicit_fetches_are_recognized() {
        for cmd in ["git pull", "npm install", "pip install requests", "cargo build", "dotnet restore"] {
            assert!(blocked(NetworkPolicy::NoNetwork, cmd), "{cmd} should be blocked offline");
            assert!(blocked(NetworkPolicy::LanOnly, cmd), "{cmd} should be blocked on lan-only");
        }
    }

    #[test]
    fn offline_flags_permit_cached_builds() {
        assert!(!blocked(NetworkPolicy::NoNetwork, "cargo test --offline"));
        assert!(!blocked(NetworkPolicy::NoNetwork, "pip install --no-index -e ."));
        assert!(blocked(NetworkPolicy::NoNetwork, "cargo test"));
    }

    #[test]
    fn loopback_is_lan_only_but_not_offline() {
        let cmd = "curl http://localhost:5000/health";
        assert!(!blocked(NetworkPolicy::LanOnly, cmd));
        assert!(blocked(NetworkPolicy::NoNetwork, cmd));
    }

    #[test]
    fn private_ranges_allowed_on_lan_only() {
        for cmd in [
            "Test-NetConnection 192.168.1.10 -Port 22",
            "curl http://10.0.0.5:8080/api",
            "curl http://172.16.4.9/status",
        ] {
            assert!(!blocked(NetworkPolicy::LanOnly, cmd), "{cmd} should be allowed");
        }
        assert!(blocked(NetworkPolicy::LanOnly, "curl http://172.32.0.1/"));
    }

    #[test]
    fn instance_metadata_is_not_treated_as_local() {
        assert!(blocked(NetworkPolicy::LanOnly, "curl http://169.254.169.254/latest/meta-data/"));
    }

    #[test]
    fn later_statements_are_checked_too() {
        assert!(blocked(NetworkPolicy::NoNetwork, "Get-ChildItem; curl https://example.com"));
        assert!(blocked(NetworkPolicy::NoNetwork, "ls && wget https://example.com/x"));
        assert!(blocked(NetworkPolicy::LanOnly, "cd C:\\app; git push origin main"));
    }

    #[test]
    fn interpreters_allowed_for_scripts_refused_for_inline_code() {
        assert!(!blocked(NetworkPolicy::NoNetwork, "python run_tests.py"));
        assert!(blocked(NetworkPolicy::NoNetwork, "python -c \"import urllib.request\""));
        assert!(blocked(NetworkPolicy::NoNetwork, "powershell -Command \"(New-Object Net.WebClient)\""));
    }

    #[test]
    fn offline_mode_refuses_unknown_commands() {
        assert!(blocked(NetworkPolicy::NoNetwork, "mystery-tool --do-thing"));
        assert!(!blocked(NetworkPolicy::LanOnly, "mystery-tool --do-thing"));
    }

    #[test]
    fn quoted_separators_do_not_split_statements() {
        assert!(!blocked(NetworkPolicy::NoNetwork, "Select-String -Pattern 'a;b|c' -Path notes.txt"));
    }

    #[test]
    fn test_runners_work_offline() {
        for cmd in ["pytest -q", "Get-Content Cargo.toml", "rustfmt --check src/main.rs"] {
            assert!(!blocked(NetworkPolicy::NoNetwork, cmd), "{cmd} should be allowed");
        }
    }
}

// ---------------------------------------------------------------------------
// In-process file tools.
//
// These are implemented entirely in Rust with std::fs — they spawn no process and
// open no socket. That is the point: in offline mode `run_command` is withdrawn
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

fn tool_search_files(args: &serde_json::Value) -> String {
    let Some(pattern) = args.get("pattern").and_then(|v| v.as_str()) else {
        return "Error: 'pattern' is required".to_string();
    };
    let root = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let extension = args.get("extension").and_then(|v| v.as_str());
    let needle = pattern.to_lowercase();

    let mut out = String::new();
    let mut hits = 0usize;
    let mut stack = vec![std::path::PathBuf::from(root)];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if hits >= MAX_SEARCH_RESULTS {
                out.push_str(&format!("...[truncated at {} matches]\n", MAX_SEARCH_RESULTS));
                return out;
            }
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
            let Ok(content) = std::fs::read_to_string(&p) else { continue };
            for (i, line) in content.lines().enumerate() {
                if line.to_lowercase().contains(&needle) {
                    out.push_str(&format!("{}:{}: {}\n", p.display(), i + 1, line.trim()));
                    hits += 1;
                    if hits >= MAX_SEARCH_RESULTS {
                        break;
                    }
                }
            }
        }
    }

    if hits == 0 {
        format!("No matches for '{}' under '{}'", pattern, root)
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

fn tool_edit_file(args: &serde_json::Value, tracker: &std::sync::Arc<std::sync::Mutex<FileTracker>>) -> String {
    let (Some(path), Some(old_string)) = (
        args.get("path").and_then(|v| v.as_str()),
        args.get("old_string").and_then(|v| v.as_str()),
    ) else {
        return "Error: 'path' and 'old_string' are required".to_string();
    };
    let new_string = args.get("new_string").and_then(|v| v.as_str()).unwrap_or("");

    if old_string.is_empty() {
        return "Error: 'old_string' must not be empty. To create a file, use write_file.".to_string();
    }
    if old_string == new_string {
        return "Error: 'old_string' and 'new_string' are identical; nothing to do.".to_string();
    }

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

    let hits = current.matches(old_string).count();
    if hits == 0 {
        return format!(
            "REFUSED: 'old_string' was not found in '{}'. Nothing was written. Read the relevant lines again \
             and copy the snippet exactly, including indentation and line breaks.",
            path
        );
    }
    if hits > 1 {
        return format!(
            "REFUSED: 'old_string' appears {} times in '{}', so the intended location is ambiguous. Nothing was \
             written. Extend the snippet with surrounding lines until it identifies exactly one place.",
            hits, path
        );
    }

    let updated = current.replacen(old_string, new_string, 1);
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
            format!(
                "Edited {}: replaced 1 occurrence ({} lines -> {} lines).{}",
                path, before, after, note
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
    matches!(name, "write_file" | "edit_file" | "move_path" | "create_directory")
}

fn get_tools(policy: NetworkPolicy) -> Vec<Tool> {
    let mut run_command_desc = "Run a shell command via PowerShell".to_string();
    // This note describes a POLICY the model must follow, never a capability it lacks.
    // Claiming egress is impossible would invite careless use of real URLs and real
    // data on the assumption nothing can leave — so state the rule, and state plainly
    // that enforcement is a best-effort filter rather than a sandbox.
    // (NoNetwork does not need a note here: the tool is not offered at all.)
    if policy == NetworkPolicy::LanOnly {
        run_command_desc.push_str(
            ". NOTE: LAN-ONLY MODE IS ACTIVE. You must not reach hosts outside the local network. \
             Permitted destinations are loopback and private ranges only: 127.0.0.0/8, localhost, 10.0.0.0/8, \
             172.16.0.0/12, 192.168.0.0/16. Public hostnames and public IP addresses are out of bounds, as are \
             package installs, builds, and git operations that fetch from public registries or remotes. \
             IMPORTANT: this is enforced by a best-effort command filter, NOT by network-level blocking. Egress is \
             still physically possible. Do not treat a command as safe because you expect it to be blocked, and never \
             put a real external URL, credential, or sensitive value into a command on that assumption. \
             This mode narrows scope for local development and testing; it does not authorize scanning or probing any host.");
    }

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
            "Search file contents for a case-insensitive substring, returning path:line: text. \
             Skips .git, target, node_modules, .venv, dist and build.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string", "description": "Substring to find (case-insensitive)" },
                    "path": { "type": "string", "description": "Directory to search (default current directory)" },
                    "extension": { "type": "string", "description": "Optional file extension filter, e.g. \"rs\"" }
                },
                "required": ["pattern"]
            }),
        ),
        func(
            "edit_file",
            "PREFERRED way to change an existing file: replace one exact snippet with another. \
             old_string must match the file byte-for-byte including indentation, and must appear exactly \
             once — extend it with surrounding lines if it is ambiguous. Read the file first. \
             Use this rather than write_file for edits, because it cannot disturb the rest of the file. \
             Requires user approval.".to_string(),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string", "description": "Exact existing text to replace; must occur exactly once" },
                    "new_string": { "type": "string", "description": "Replacement text (empty string deletes the snippet)" }
                },
                "required": ["path", "old_string", "new_string"]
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

    // Offline mode withdraws shell access entirely. This is the enforcement: with no
    // process-spawning tool offered, the remaining tools are pure std::fs calls that
    // cannot open a socket, so there is no mechanism to filter and none to bypass.
    if policy != NetworkPolicy::NoNetwork {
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

    fn tool_names(policy: NetworkPolicy) -> Vec<String> {
        get_tools(policy).into_iter().map(|t| t.function.name).collect()
    }

    #[test]
    fn offline_mode_offers_no_shell() {
        let names = tool_names(NetworkPolicy::NoNetwork);
        assert!(!names.contains(&"run_command".to_string()),
            "offline mode must not expose a process-spawning tool");
    }

    #[test]
    fn other_modes_keep_the_shell() {
        for policy in [NetworkPolicy::Unrestricted, NetworkPolicy::LanOnly] {
            assert!(tool_names(policy).contains(&"run_command".to_string()));
        }
    }

    #[test]
    fn file_tools_available_in_every_mode() {
        for policy in [NetworkPolicy::Unrestricted, NetworkPolicy::LanOnly, NetworkPolicy::NoNetwork] {
            let names = tool_names(policy);
            for expected in ["read_file", "list_files", "search_files", "write_file", "move_path", "create_directory"] {
                assert!(names.contains(&expected.to_string()), "{expected} missing for {policy:?}");
            }
        }
    }

    #[test]
    fn mutating_tools_are_gated() {
        for name in ["write_file", "edit_file", "move_path", "create_directory"] {
            assert!(tool_mutates_filesystem(name), "{name} must require approval");
        }
        for name in ["read_file", "list_files", "search_files"] {
            assert!(!tool_mutates_filesystem(name), "{name} should not need approval");
        }
    }

    #[test]
    fn edit_file_is_offered_everywhere() {
        for policy in [NetworkPolicy::Unrestricted, NetworkPolicy::LanOnly, NetworkPolicy::NoNetwork] {
            assert!(tool_names(policy).contains(&"edit_file".to_string()));
        }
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
        network_policy: NetworkPolicy::Unrestricted,
        file_tracker: std::sync::Arc::new(std::sync::Mutex::new(FileTracker::default())),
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

// Background task to talk to DeepSeek
async fn fetch_llm_response(history: Vec<ChatMessage>, api_key: String, tx: mpsc::UnboundedSender<ChatMessage>, skills: Vec<Skill>, mut action_rx: mpsc::UnboundedReceiver<bool>, mut active_skills: Vec<String>, network_policy: NetworkPolicy, file_tracker: std::sync::Arc<std::sync::Mutex<FileTracker>>) {
    let _ = tx.send(sys_msg("Sending request to DeepSeek...".to_string()));
    
    let client = reqwest::Client::new();
    
    let mut llm_history: Vec<ChatMessage> = history.into_iter().filter(|m| m.role != "system").collect();
    llm_history.insert(0, sys_msg(get_skills_system_prompt(&skills, &active_skills)));
    
    let mut current_history = llm_history;

    loop {
        if let Some(sys) = current_history.first_mut() {
            if sys.role == "system" {
                *sys = sys_msg(get_skills_system_prompt(&skills, &active_skills));
            }
        }
        
        let req_body = ChatRequest {
            model: "deepseek-chat".to_string(),
            messages: current_history.clone(),
            tools: Some(get_tools(network_policy)),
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
                                                "edit_file" => format!(
                                                    "edit_file: {} (replace {} bytes with {} bytes)",
                                                    args.get("path").and_then(|v| v.as_str()).unwrap_or("?"),
                                                    args.get("old_string").and_then(|v| v.as_str()).map(|c| c.len()).unwrap_or(0),
                                                    args.get("new_string").and_then(|v| v.as_str()).map(|c| c.len()).unwrap_or(0)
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
                                            let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: {}", summary)));

                                            if let Some(approved) = action_rx.recv().await {
                                                if approved {
                                                    tool_output = match call.function.name.as_str() {
                                                        "write_file" => tool_write_file(&args, &file_tracker),
                                                        "edit_file" => tool_edit_file(&args, &file_tracker),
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
                                                // Offline mode does not offer this tool, but a model working
                                                // from history recorded before the switch may still call it.
                                                // Refuse here as well so the guarantee does not depend on the
                                                // model having noticed the tool list changed.
                                                let blocked_reason = if network_policy == NetworkPolicy::NoNetwork {
                                                    Some(
                                                        "BLOCKED: shell access is not available in Offline mode. \
                                                         The run_command tool has been withdrawn, so no command can be run at all. \
                                                         Use read_file, list_files, search_files, write_file, move_path and create_directory, \
                                                         or ask the user to switch network policy if you genuinely need a shell."
                                                            .to_string(),
                                                    )
                                                } else {
                                                    check_command(network_policy, cmd).err()
                                                };

                                                if let Some(reason) = blocked_reason {
                                                    let _ = tx.send(sys_msg(format!("PERMISSION_REQUEST: [BLOCKED] {}", cmd)));
                                                    tool_output = reason;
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
                                    } else {
                                        tool_output = "Unknown tool".to_string();
                                    }
                                    
                                    // Truncate huge outputs to save context window
                                    if tool_output.len() > 40000 {
                                        tool_output.truncate(40000);
                                        tool_output.push_str("\n...[TRUNCATED. File too large or command output too long. Use read_file with start_line and end_line for files!]");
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
                            // Normal response finish
                            let _ = tx.send(sys_msg("DONE".to_string()));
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
        
        // If we hit an error or finish without tools, break the loop
        let _ = tx.send(sys_msg("DONE".to_string()));
        break;
    }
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

                // Network policy indicator, right-aligned. The label says "filtered"
                // rather than "blocked" on purpose: believing egress is impossible is
                // what makes someone paste a real URL into a real command.
                let label = format!(" {} ", app.network_policy.status_label());
                let label_width = label.chars().count() as u16;
                if remaining_width > label_width {
                    let fg = match app.network_policy {
                        NetworkPolicy::Unrestricted => Color::Black,
                        NetworkPolicy::LanOnly => Color::Blue,
                        NetworkPolicy::NoNetwork => Color::Red,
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
                        if app.network_policy == NetworkPolicy::Unrestricted { "[*] Network: Unrestricted" } else { "[ ] Network: Unrestricted" },
                        if app.network_policy == NetworkPolicy::LanOnly { "[*] Network: LAN-Only" } else { "[ ] Network: LAN-Only" },
                        if app.network_policy == NetworkPolicy::NoNetwork { "[*] Network: Offline" } else { "[ ] Network: Offline" },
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
                                            let network_policy = app.network_policy;
                                            let file_tracker = app.file_tracker.clone();
                                            let (action_tx, action_rx) = mpsc::unbounded_channel::<bool>();
                                            app.llm_action_tx = Some(action_tx);
                                            tokio::spawn(async move {
                                                fetch_llm_response(history_clone, key_clone, tx_clone, skills_clone, action_rx, active_skills_clone, network_policy, file_tracker).await;
                                            });
                                        } else {
                                            app.chat_history.push(sys_msg("Please load a provider key first (Providers -> DeepSeek)".to_string()));
                                        }
                                    }
                                }
                                _ => {}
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
        3 => 6, // Tools (3 utilities + 3 network policy choices)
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
                3 => Some(NetworkPolicy::Unrestricted),
                4 => Some(NetworkPolicy::LanOnly),
                5 => Some(NetworkPolicy::NoNetwork),
                _ => None,
            };
            if let Some(policy) = chosen {
                app.network_policy = policy;
                // Say exactly what the mode does and does not do. Overstating it would
                // invite using real URLs and real secrets on a guarantee that isn't there.
                let note = match policy {
                    NetworkPolicy::Unrestricted =>
                        "Network policy: Unrestricted. Shell commands are not filtered for network access.",
                    NetworkPolicy::LanOnly =>
                        "Network policy: LAN-Only. Commands reaching outside loopback/private ranges are refused \
                         before running. This is a command filter, not a network-level block — egress is still \
                         physically possible, so don't rely on it with real URLs or secrets.",
                    NetworkPolicy::NoNetwork =>
                        "Network policy: Offline. Shell access is withdrawn — run_command is no longer offered, so no \
                         process can be spawned at all. The agent keeps read_file, list_files, search_files, write_file, \
                         move_path and create_directory, which are plain filesystem calls inside Fugue with no network code. \
                         This is enforcement by absence of mechanism, not a filter. Note the remaining limits: writes still \
                         change your files (each asks for approval), and the conversation itself still travels to the model \
                         provider, so this stops the agent reaching the network — it does not make the session airtight.",
                };
                app.chat_history.push(sys_msg(note.to_string()));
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
