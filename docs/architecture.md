# foreman-cli — module map

Single-binary agentic CLI/TUI. One module per concern, dependency rule drawn
below. `api`, `policy`, `skills`, `file_tools` are leaves; everything else sits
above them and may import them but not the reverse.

## Dependency rule

```
ui ──► menu ──► state ──► tools ──► api    (leaves)
 │       │        │          │
 │       │        └──► file_tools ──► policy
 │       └──► agent ──► skills ──► api
 │              │   └──► signals ──► skills
 │              │   └──► tools, policy, file_tools, api
 └──► signals
```

Acyclic: every `use crate::` edge points at a module that never points back.
A module's dependencies are explicit `use crate::` lines; the Rust module system
is the enforcement — a cycle won't compile. Keep it that way: when you need
something from below, import it; never make a leaf import one of its dependents.

## Module responsibilities

| Module        | Owns |
|---------------|------|
| `api.rs`      | DeepSeek/OpenAI wire types (ChatRequest/Message/Tool/...) |
| `policy.rs`   | ShellPolicy, runaway-cost limits, dispatched-agent policy |
| `skills.rs`   | Skill struct, parse/load/resolve, system-prompt gen, sys_msg |
| `skill_installer.rs` | Confined remote download, isolated LLM safety review, pending-install validation, create-new persistence |
| `project.rs` | Project-root-confined explorer, editor buffers, tabs, undo/redo, search, and safe file operations |
| `workspace_recovery.rs` | Versioned, bounded, project-relative recovery snapshots for unsaved editor sessions |
| `change_review.rs` | Read-only Git diff discovery plus explicit, backed-up tracked-file reverts |
| `language_service.rs` | Rust-analyzer JSON-RPC bridge, diagnostics, and reusable completion state |
| `app_paths.rs` | Current `~/.foreman-cli` paths and explicit compatibility with legacy `.fugue` data |
| `file_tools.rs`| EVERY file tool (`tool_*`), FileTracker edit-safety protocol, the mutating-tool set, tool dispatch + approval summaries |
| `tools.rs`    | `get_tools` — the LLM-facing tool schema surface |
| `signals.rs`  | The agent<->UI out-of-band signal protocol (DONE, PERMISSION_REQUEST, ...) |
| `state.rs`    | App, PopupType, FileEntry |
| `agent.rs`    | `fetch_llm_response` orchestration loop, command execution, skill activation, agent dispatch |
| `menu.rs`     | Menu actions, history import/export, file selector |
| `ui.rs`       | TUI event loop, rendering, popups |
| `main.rs`     | Thin entry point only |

## Boundaries that must stay

- **All file tools live in `file_tools.rs`** as `tool_*`. The agent loop routes to
  them; it does not reimplement file reading, editing, or the read/tracker protocol.
- **The mutating-tool set is declared once** (`file_tools::tool_mutates_filesystem`);
  dispatch and the approval summary derive from it there.
- **The signal protocol lives only in `signals.rs`.** Both agent (sender) and
  ui (receiver) import the constants; never re-type a literal in either module —
  a drift in one silently breaks the other, and the characterization test in
  agent.rs pins the wire format.

## Remote skill boundary

Remote skill content remains untrusted until installation completes.
`skill_installer.rs` owns URL allowlisting, download limits, metadata checks,
the tool-free guardrail call, destination confinement, and create-new writes.
The UI may approve a reviewed pending value, but must never download or write
remote skill content directly. URL installs retain a bounded provenance sidecar
and, on Windows filesystems that support it, a `Zone.Identifier` Mark of the
Web. Model prompts continue to label the body as untrusted external content and
refuse to load it if its SHA-256 no longer matches the reviewed download.

## Editor trust boundaries

Editor recovery stores only project-relative paths and rejects absolute paths,
parent traversal, oversized snapshots, unsupported versions, and missing files.
Project creation and rename accept one path component and never overwrite an
existing destination. Change review does not delete untracked files; reverting
a tracked file requires confirmation and first copies the current bytes to
`~/.foreman-cli/review-backups`.

The product rename keeps legacy `.fugue` skill provenance and workspace
recovery readable. History is moved to `.foreman-cli/history` on first use when
the filesystem permits it, with a safe legacy-directory fallback if migration
cannot be completed.

## Verification

- Build: `cargo build`   Test: `cargo test`.
