# foreman-cli

foreman-cli is a Windows terminal application for agent-assisted coding. It
combines a DeepSeek chat session with a project explorer, text editor, change
review, reusable skills, and explicit controls over file mutations and shell
access.

The project is currently an early `0.1.0` release. DeepSeek is the implemented
model provider, and command execution uses Windows PowerShell 5.1.

## What it includes

- A keyboard- and mouse-driven terminal UI built with Ratatui.
- A project-confined file explorer and multi-tab editor with undo, redo, search,
  replace, recovery snapshots, and optional `rust-analyzer` completions.
- Agent file tools with read-before-write safeguards, backups, output limits,
  and confirmation before mutations unless permission bypass is enabled.
- An optional PowerShell tool. It is unrestricted when enabled and completely
  absent from the model's tool set in No-Shell mode.
- Read-only background agents with bounded fan-out, turns, and runtime.
- Local skills plus reviewed installation from allowlisted
  `raw.githubusercontent.com` URLs.
- Chat import/export and a Git working-tree change review.

## Requirements

- Windows 10 or Windows 11.
- A current stable [Rust toolchain](https://www.rust-lang.org/tools/install)
  with Rust 2024 edition support.
- Git, including submodule support.
- A DeepSeek API key.
- Optional: `rust-analyzer` on `PATH` for language-server completions and
  diagnostics. Local word completion remains available without it.

## Clone and build

The Open XML SDK is retained as a pinned Git submodule, so clone recursively:

```powershell
git clone --recurse-submodules https://github.com/NeuralDrifter/foreman-cli.git
Set-Location foreman-cli
cargo build --release
```

The executable is written to `target\release\foreman-cli.exe`.

If the repository was cloned without submodules, initialize them with:

```powershell
git submodule update --init --recursive
```

## Configure the DeepSeek key

foreman-cli does not read a plaintext key from the repository. Store a
PowerShell credential protected for your Windows account:

```powershell
$credential = [pscredential]::new(
    "deepseek",
    (Read-Host "DeepSeek API key" -AsSecureString)
)
$credential | Export-Clixml -Path "$HOME\.deepseek_key.xml"
```

Start foreman-cli from the project you want it to open:

```powershell
Set-Location C:\path\to\your\project
C:\path\to\foreman-cli\target\release\foreman-cli.exe
```

Then choose **Providers > DeepSeek**. You can optionally seed the initial chat
with a task:

```powershell
foreman-cli.exe --task "Review this project and identify the highest-risk issue"
```

## Essential controls

| Context | Control | Action |
|---|---|---|
| Anywhere | `Ctrl+C` | Request exit |
| Agent request | Double `Esc` | Abort the active request |
| Workspace | `Ctrl+D` | Toggle the project workspace |
| Workspace | `Ctrl+Tab` | Cycle focus |
| Explorer | `Enter` | Open the selected file or directory |
| Explorer | `Backspace` | Move to the parent directory |
| Explorer | `N` / `F2` / `R` | New file / rename / refresh |
| Editor | `Ctrl+S` | Save |
| Editor | `Ctrl+Tab` / `Ctrl+Shift+Tab` | Change editor tab |
| Editor | `Ctrl+W` | Close the active tab |
| Editor | `Ctrl+F` / `Ctrl+H` | Find / replace |
| Editor | `F3` / `Shift+F3` | Next / previous match |
| Editor | `Ctrl+Space` | Request completions |
| Change review | `A` / `R` / `Enter` | Mark reviewed / revert with backup / open change |

The top menu exposes chat import/export, shell policy, permission bypass,
skills, project visibility, change review, and search actions.

## Skills

At startup, foreman-cli loads skills from:

```text
%USERPROFILE%\.foreman-cli\skills
```

A skill may be a Markdown file or a directory containing `SKILL.md`. The
repository's `skills` directory contains the skills used to develop this
project. To install them locally:

```powershell
New-Item -ItemType Directory -Force "$HOME\.foreman-cli\skills" | Out-Null
Copy-Item -Recurse -Force .\skills\* "$HOME\.foreman-cli\skills\"
```

**Skills > Install from URL** accepts only HTTPS `SKILL.md` files hosted on
`raw.githubusercontent.com`. The download is size- and time-limited, reviewed by
a tool-free safety-model request, recorded with source provenance and a SHA-256
hash, and shown for confirmation before a new skill directory is created.
Remote skills are never allowed to overwrite an installed skill.

## Security model

foreman-cli has two shell policies:

- **Shell On (unrestricted):** approved commands run in a fresh,
  non-interactive PowerShell process with the same filesystem and network
  authority as the user. Commands are not sandboxed or filtered.
- **Shell Off (No-Shell):** the process-spawning tool is removed. In-process
  file tools remain available, and mutations still require approval unless
  permission bypass is enabled.

Additional enforced boundaries include:

- Agent file paths are resolved inside the opened project and reject traversal
  or symlink escapes.
- Dispatched background agents can read and search but cannot write files,
  launch commands, or dispatch more agents.
- Model responses, command output, requests, dispatch fan-out, turns, and
  runtime are bounded.
- UI lifecycle and approval events use typed internal messages rather than
  model-generated control strings.

No-Shell is not a general sandbox: conversations and skill-review requests are
still sent to DeepSeek, and approved file writes still change the project. Do
not put secrets into prompts or approve an action you would not perform
yourself. See [SECURITY.md](SECURITY.md) for reporting guidance.

## Local data

Runtime data is stored below `%USERPROFILE%\.foreman-cli`:

| Directory | Contents |
|---|---|
| `history` | Exported chat transcripts |
| `skills` | Installed skills and remote-source provenance |
| `workspaces` | Bounded editor recovery snapshots |
| `review-backups` | Backups created before reverting tracked changes |

Chat transcripts and recovery files can contain source code or conversation
content. Handle backups of this directory accordingly.

## Development

```powershell
cargo fmt --all -- --check
cargo test
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release
```

The module boundaries and trust model are documented in
[docs/architecture.md](docs/architecture.md). Contribution expectations are in
[CONTRIBUTING.md](CONTRIBUTING.md).

## License

Released under the [MIT License](LICENSE).

Copyright (c) 2026 Michael P. Burgus - https://github.com/NeuralDrifter
