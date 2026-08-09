use crate::api::*;
use crate::file_tools::TOOL_OUTPUT_LIMIT;
use crate::policy::*;

pub(crate) fn get_tools(policy: ShellPolicy, depth: u8) -> Vec<Tool> {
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
    use crate::file_tools::*;

    /// Tools a dispatched agent is offered: always NoShell, always depth >= 1.
    fn agent_tools(session: ShellPolicy) -> Vec<String> {
        get_tools(dispatched_agent_policy(session), 1)
            .into_iter()
            .map(|t| t.function.name)
            .collect()
    }

    fn tool_names_for(policy: ShellPolicy, depth: u8) -> Vec<String> {
        get_tools(policy, depth)
            .into_iter()
            .map(|t| t.function.name)
            .collect()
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
        for expected in [
            "read_file",
            "list_files",
            "search_files",
            "write_file",
            "edit_file",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "{expected} missing for agents"
            );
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
        assert!(
            desc.contains("NO shell"),
            "must state agents have no shell: {desc}"
        );
        assert!(
            desc.contains("cannot dispatch agents"),
            "must state agents cannot recurse: {desc}"
        );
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
        assert!(
            !can_dispatch(MAX_DISPATCH_DEPTH),
            "agents at the limit may not"
        );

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
        const {
            assert!(
                MAX_DISPATCH_DEPTH >= 1,
                "the session must be able to dispatch at all"
            )
        };
        const {
            assert!(
                MAX_AGENTS_PER_DISPATCH > 0,
                "fan-out must be bounded above zero"
            )
        };
        assert!(
            max_turns(0) > 0 && max_turns(1) > 0,
            "both turn limits are real"
        );
        assert!(
            max_turns(1) < max_turns(0),
            "an unattended agent gets less rope than the watched session",
        );
        assert!(
            AGENT_TIMEOUT.as_secs() > 0,
            "agents must have a wall-clock ceiling"
        );
    }

    /// The chain that used to reach the network: an agent writes a script, then
    /// runs it. Writing still works (writing is inert). Executing is what mattered,
    /// and that step no longer exists for a dispatched agent in any session.
    ///
    /// Proves the surviving half really is inert: the script is written to disk
    /// with content that would open a socket, and no agent tool can start it.
    #[test]
    fn agent_can_still_write_a_script_but_never_run_one() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "foreman_cli_agent_chain_test_{}_{}",
            std::process::id(),
            unique
        ));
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
mod tool_surface_tests {
    use super::*;
    use crate::file_tools::tool_mutates_filesystem;
    use crate::policy::ShellPolicy;

    fn tool_names(policy: ShellPolicy) -> Vec<String> {
        get_tools(policy, 0)
            .into_iter()
            .map(|t| t.function.name)
            .collect()
    }

    #[test]
    fn no_shell_mode_offers_no_shell() {
        let names = tool_names(ShellPolicy::NoShell);
        assert!(
            !names.contains(&"run_command".to_string()),
            "No-Shell must not expose a process-spawning tool"
        );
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
        assert!(
            desc.contains("not filtered"),
            "must state commands are unfiltered: {desc}"
        );
    }

    #[test]
    fn file_tools_available_in_every_mode() {
        for policy in [ShellPolicy::Unrestricted, ShellPolicy::NoShell] {
            let names = tool_names(policy);
            for expected in [
                "read_file",
                "list_files",
                "search_files",
                "write_file",
                "move_path",
                "create_directory",
            ] {
                assert!(
                    names.contains(&expected.to_string()),
                    "{expected} missing for {policy:?}"
                );
            }
        }
    }

    #[test]
    fn mutating_tools_are_gated() {
        for name in [
            "write_file",
            "edit_file",
            "copy_lines",
            "delete_lines",
            "move_path",
            "create_directory",
        ] {
            assert!(
                tool_mutates_filesystem(name),
                "{name} must require approval"
            );
        }
        for name in ["read_file", "list_files", "search_files"] {
            assert!(
                !tool_mutates_filesystem(name),
                "{name} should not need approval"
            );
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
        assert!(
            desc.contains("`&&`"),
            "must warn that && is a parse error: {desc}"
        );
        assert!(
            desc.contains("Select-Object -First"),
            "must warn against head-truncating output"
        );
        assert!(
            desc.contains("message-format=short"),
            "must offer a compact alternative"
        );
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
        assert!(
            desc.contains("BATCH YOUR EDITS"),
            "must ask for batched edits: {desc}"
        );
        assert!(
            desc.contains("all-or-nothing"),
            "must state the failure semantics"
        );
    }
}
