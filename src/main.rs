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
use tokio::sync::mpsc;

mod api;
use api::*;

mod skills;
use skills::*;

mod policy;
use policy::*;

mod file_tools;
use file_tools::*;

mod tools;
// Used by the in-main test modules (tool_surface/agent_containment) via `use super::*`;
// the non-test binary only reaches get_tools through `agent`. Keep the import so
// running `cargo test` does not break the doctest-free unit tests below.
#[allow(unused_imports)]
use tools::*;

mod agent;
use agent::*;

mod state;
use state::*;

mod menu;
use menu::*;

mod ui;
use ui::*;

#[derive(Parser, Debug)]
#[command(name = "fugue")]
#[command(about = "An agentic CLI for coding and work", long_about = None)]
struct Args {
    #[arg(short, long)]
    task: Option<String>,
}


// ---------------------------------------------------------------------------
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


