# Architecture

foreman-cli is a single Windows terminal application. `main.rs` creates the
application state and terminal, while the remaining modules separate provider
transport, agent orchestration, tool enforcement, project editing, persistence,
and rendering.

## Module map

| Module | Responsibility |
|---|---|
| `main.rs` | CLI argument parsing, terminal setup, application composition, and cleanup |
| `api.rs` | DeepSeek-compatible request, response, message, and tool wire types |
| `agent.rs` | Bounded provider loop, tool routing, command execution, and background-agent coordination |
| `signals.rs` | Typed agent-to-UI messages, lifecycle events, approval requests, and skill changes |
| `policy.rs` | Shell policy and dispatch depth, fan-out, turn, and runtime limits |
| `tools.rs` | Model-visible tool schemas for the current policy and dispatch depth |
| `file_tools.rs` | Workspace confinement, file operations, edit tracking, backups, mutation summaries, and mutation dispatch |
| `skills.rs` | Skill discovery, parsing, provenance validation, activation lookup, and prompt construction |
| `skill_installer.rs` | Allowlisted remote download, deterministic checks, tool-free safety review, confirmation data, and create-new installation |
| `project.rs` | Project-confined explorer, editor buffers, tabs, undo/redo, search, and safe saves |
| `workspace_recovery.rs` | Versioned, bounded, project-relative recovery snapshots |
| `change_review.rs` | Git diff discovery, review navigation, and confirmed tracked-file reverts with backups |
| `language_service.rs` | Optional `rust-analyzer` JSON-RPC bridge, diagnostics, and completion state |
| `app_paths.rs` | Application data locations and legacy-data compatibility |
| `menu.rs` | Menu actions and chat-history import/export |
| `state.rs` | Shared application and popup state |
| `ui.rs` | Input loop, focus handling, popups, and Ratatui rendering |

## Agent and UI boundary

Provider-produced messages enter the UI only through `AgentEvent::Message`.
Permission requests, skill changes, and completion use separate enum variants,
so model text cannot impersonate application control messages.

The UI owns human approval. The agent sends a typed approval request and waits
on a separate action channel before an interactive mutation or command runs.
Permission bypass is explicit application state and is visible in the Tools
menu.

## Filesystem boundary

All model-visible file operations live in `file_tools.rs`. Every supplied path
passes through `confine_tool_args` before dispatch. Relative paths resolve
against the opened project; traversal, outside absolute paths, and existing
symlink escapes are refused. The returned normalized path is the path the tool
uses, keeping validation and execution aligned.

Mutations share one classification function and one dispatch path. The
`FileTracker` requires appropriate prior reads for destructive edits, detects
stale views, rejects likely truncation, and creates backups before replacing
existing content.

Project-editor creation and rename accept confined names and do not overwrite
existing destinations. Recovery snapshots store project-relative paths and
reject unsupported versions, excessive document counts, oversized files, and
path traversal. Change review never deletes untracked files; confirmed tracked
file reverts first copy the current bytes to
`~/.foreman-cli/review-backups`.

## Shell and delegation boundary

Shell-on mode exposes `run_command`. Commands run in a fresh, non-interactive
PowerShell process rooted at the opened project with the user's operating-system
authority. There is no command filter or sandbox. Runtime and captured output
are bounded.

No-Shell mode omits `run_command` entirely. In-process file tools remain
available to the interactive agent, and mutations retain the normal approval
gate.

Dispatched agents always receive No-Shell policy and only the read, list, and
search file tools. They cannot mutate files, run commands, or dispatch more
agents. Runtime checks backstop the reduced tool surface. Dispatch fan-out,
turns, and wall-clock duration are capped.

## Provider boundary

DeepSeek is currently the implemented provider. Both normal conversations and
remote-skill reviews use clients with connection and request timeouts, disabled
redirect following, and bounded response bodies. The application does not log
the API key; it loads a Windows-protected credential from
`%USERPROFILE%\.deepseek_key.xml`.

Conversation content, tool results, and remote skill content submitted for
review leave the local machine and are subject to the provider's handling.

## Remote skill boundary

Remote skill content remains untrusted throughout installation and later use.
The installer enforces HTTPS, an exact host allowlist, URL and content limits,
strict metadata, a confined destination slug, no overwrite, and a tool-free
safety-model response with strict structured parsing. Timeout, transport,
malformed-response, or dangerous-review outcomes fail closed.

An allowed candidate is shown to the user before installation. Installation
stores the source URL and SHA-256 hash and adds a Windows Mark of the Web when
the filesystem supports it. At load time, modified remote content is withheld
from model instructions when it no longer matches the reviewed hash.

## Persistent data

Current data lives below `~/.foreman-cli`:

- `history`: exported chat transcripts.
- `skills`: installed local and remote skills.
- `workspaces`: unsaved editor recovery snapshots.
- `backups`: backups created by agent file tools.
- `review-backups`: backups created before change-review reverts.

Compatibility reads and migrations for older application data are isolated in
`app_paths.rs`, `skills.rs`, and `workspace_recovery.rs`.

## Verification

The release gate is:

```powershell
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
git diff --check
```

Boundary changes require focused tests in the same change.
