# Refactor Plan: foreman-cli

> Historical completed planning record. See `architecture.md` for the current
> module map and enforced boundaries.

Status: complete — decomposition finished (phase 5 verified), followed by a
clean-code pass over the new modules (structure-only, behavior unchanged).
| Started: 2026-08-04

## Context

`src/main.rs` is a 4,053-line monolith that is a single-binary agentic CLI/TUI
(foreman-cli). It couples five concerns in one file:

1. DeepSeek/OpenAI wire types and tool schemas
2. Skill loading and LLM system-prompt generation
3. Shell policy + runaway-cost limits
4. In-process file tools (list/search/edit-safety protocol/line-range tools)
5. The whole agent orchestration loop + the TUI event loop + menu/history.

This plan records the campaign. Behavior must never change. Moves are one per
commit, green between moves.

## Responsibility Map        (Phase 1)

Source: src/main.rs, 4,053 lines. Line refs are to the file at campaign start.

- 1-168:     Data types — Args, FileEntry, PopupType, Skill, App; DeepSeek wire
             structs (ChatRequest, ChatMessage, Tool, FunctionConfig, ToolCall,
             FunctionCall, ChatResponse, Choice)
- 170-293:   Skill loading & prompt gen — parse_skill, load_skills,
             resolve_skill_name, installed_skill_names, get_skills_system_prompt,
             sys_msg
- 295-405:   Shell policy & cost limits — ShellPolicy, status_label,
             dispatched_agent_policy, MAX_* / AGENT_TIMEOUT constants,
             can_dispatch, max_turns
- 407-1359:  In-process file tools + edit-safety protocol — tool_list_files,
             tool_search_files, FileTracker/FileReadRecord, content_hash,
             tracker_key, merge_range, missing_ranges, check_seen,
             check_range_seen, delimiter_balance, looks_truncated, backup_file,
             tool_write_file, parse_edits, retarget_line_endings,
             same_ignoring_whitespace, matches_but_for_whitespace,
             longest_found_prefix, divergence_hint, apply_replacements,
             tool_edit_file, FileLines, split/join_file_lines, has_mixed_endings,
             normalisation_note, parse_line_range, tool_copy_lines,
             tool_delete_lines, tool_move_path, tool_create_directory,
             tool_mutates_filesystem
- 1360-1635: get_tools — LLM-facing tool schema surface (builds on api types +
             policy)
- 1637-2479: Tests — tool_surface_tests, batch_edit_tests,
             multi_pattern_search_tests, agent_containment_tests,
             edit_safety_tests, line_range_tests  (55 tests, all pass)
- 2481-2553: main() — Args parse, terminal setup, App construction, run_app call,
             teardown
- 2555-2587: fetch_deepseek_key, DoneOnDrop
- 2590-3051: fetch_llm_response — the agent orchestration loop (API call + all
             tool dispatch + approval + fan-out)
- 3053-3833: run_app — TUI event loop: rendering, keyboard/mouse, LLM response
             RX, skill install RX
- 3835-4053: Menu helpers — get_menu_item_count, execute_menu_action,
             export_history, import_history, open_file_selector,
             get_dir_entries, centered_rect

Shared state: `App` (owns UI + skills + ShellPolicy + FileTracker + api key),
`FileTracker` (Arc<Mutex>) threaded through the tool implementations and the
agent loop, `ShellPolicy` threaded through tool-schema and agent dispatch.

External deps per region: file tools = std::fs only (+serde_json);
get_tools = serde_json + api types + policy; skills = dirs + std::fs;
agent = reqwest + tokio + syntect(no, that's ui) ... agent uses reqwest+tokio;
tui = ratatui + crossterm + syntect + textwrap.

## Safety Net                (Phase 2)

- Build: `cargo build`          Test: `cargo test`
- Baseline: 55 tests pass, 0 fail (measured 2026-08-04 before any move).
- Existing tests already pin: tool surface by policy/depth, edit-safety
  protocol (FileTracker, looks_truncated, apply_replacements), line-range
  tools, agent shell containment, dispatch depth limits.
- Coverage gaps to backfill during extraction where a move disturbs them:
  the agent orchestration loop and the TUI have no unit coverage; they will be
  preserved by small verbatim moves and the compiler, not characterization.

## Target Structure          (Phase 3)

    src/
      main.rs         — thin entry: parse args, set up terminal, construct App,
                        call run_app, tear down; nothing else
      api.rs          — DeepSeek/OpenAI wire types (depends on nothing but serde)
      skills.rs       — Skill struct, parse/load/resolve/install, system-prompt gen,
                        sys_msg (depends on api)
      policy.rs       — ShellPolicy, cost-limit constants, dispatched_agent_policy,
                        can_dispatch, max_turns (depends on nothing)
      file_tools.rs   — FileTracker + edit-safety protocol + all file tools
                        (depends on nothing but std/serde_json)
      tools.rs        — get_tools schema surface (depends on api, policy, file_tools)
      agent.rs        — fetch_llm_response + DoneOnDrop + fetch_deepseek_key
                        (depends on api, skills, policy, file_tools, tools)
      state.rs        — App, PopupType, FileEntry (depends on api, skills, policy,
                        file_tools)
      menu.rs         — menu item counts, execute_menu_action, export/import,
                        file selector (depends on state, agent, skills, policy, api)
      ui.rs           — run_app event loop + rendering + centered_rect
                        (depends on state, menu, agent, skills, policy, api)
    Dependency rule (as built): main → ui → {menu, agent, state} → {tools, skills,
    policy, api, file_tools} → nothing. Acyclic; verified by inspection.

## Move Checklist           (Phase 4, dependency order; leaf-first)

- [x] extract-leaf-module: api wire types (lines 110-168 + supporting) -> src/api.rs
- [x] extract-leaf-module: skills + prompt gen (lines 170-293 + Skill type) -> src/skills.rs
- [x] extract-leaf-module: policy + cost limits (lines 295-405) -> src/policy.rs
- [x] extract-leaf-module: file tools + edit-safety protocol (lines 407-1359) -> src/file_tools.rs
- [x] extract-pure-module: get_tools schema surface (lines 1360-1635) -> src/tools.rs
- [x] extract-agent-loop: fetch_llm_response + DoneOnDrop + fetch_deepseek_key -> src/agent.rs
- [x] extract-data-types: App/PopupType/FileEntry (lines ~31-120) -> src/state.rs
- [x] extract-menu: menu actions + history io (lines 3835-4033) -> src/menu.rs
- [x] thin-entry-point: main.rs holds only imports, Args, main; run_app/ui in src/ui.rs
- [x] relocate-tests-into-modules: six #[cfg(test)] modules moved out of main.rs into
      their owning files (tool_surface+agent_containment -> tools.rs; batch_edit,
      multi_pattern_search, edit_safety, line_range -> file_tools.rs). Removed the
      #[allow(unused_imports)] workaround from main.rs.
- [x] final: verify dependency rule, thin main, no utils/, full build+test.

## Final Pass Summary       (Phase 5)

- Behavior preserved: every move was verbatim relocation + required visibility/import
  wiring. No feature taken away or added. 55/55 tests green before and after.
- main.rs: 4,053 -> 133 lines (thin entry-point).
- No junk-drawer module; every module named for what it does.
- Dependency rule verified acyclic by inspecting each module's `use crate::` edges.
- Build and test are one command each and both green from a clean state.

## Decisions & Discoveries

- 2026-08-04: kept the whole edit-safety protocol (FileTracker, looks_truncated,
  apply_replacements, line-ending helpers) with the file tools in one module:
  they share the `tool_*` signatures and the Arc<Mutex<FileTracker>> parameter.
  Splitting them would thread the tracker through two modules for no gain.
- 2026-08-04: `read_file` implementation is INLINE in fetch_llm_response (the
  agent loop), not a `tool_read_file` function like the others. It stays in
  agent.rs with the rest of the dispatch. Noted, not refactored during the move
  (behavior preservation).
- 2026-08-04: The `App` struct owns `FileTracker`, `ShellPolicy`, `skills`, and
  the api key; `fetch_llm_response` takes these as parameters. Extraction of the
  agent loop and the TUI must keep handing them in, not hoist them up.
- 2026-08-04: main.rs keeps `use tools::*` behind #[allow(unused_imports)]: the
  non-test binary only reaches get_tools through agent.rs, but the in-main test
  modules (tool_surface_tests, agent_containment_tests) call it via `use super::*`.
  A plain `pub use` caused a 'no item is public enough' lint; the allow + comment
  is the honest stopgap until those test modules move into their own files.
- 2026-08-04: file_tools.rs exposes `tracker_key` as pub(crate) because the
  in-main.rs tests (self_copy alias spelling) reach it directly; otherwise it
  would be private.
- 2026-08-04: the six #[cfg(test)] modules were relocated into their owning
  modules so each module owns its tests and main.rs no longer forwards them via
  `use super::*`. This removed the temp #[allow(unused_imports)] on `use tools::*`.
  No test logic changed; only the imports each module sees were set explicitly.
- 2026-08-04: unrelated unstaged deletion of docs/superpowers/specs/...-design.md
  predated the campaign; committed it standalone so moves land on a clean tree.

## Clean-Code Pass        (post-Phase-5 handoff, structure-only)

Per the refactor skill's Phase 5 handoff, ran clean-code (refactor mode) over the
new modules. Same discipline: one concern per commit, build + 55/55 tests green
after each, no behavior change.

What moved where (each in its own commit):

- main.rs: dropped stray blank-line block and a leftover separator comment.
- ui.rs: decomposed the run_app draw closure from ~200 inline lines of mixed
  abstraction into a thin layout coordinator delegating to focused helpers:
  build_chat_messages, message_display, push_highlighted_code_line,
  push_code_fence_line, render_menu_bar, render_input_box, render_dropdown,
  render_popup, tool_menu_items. Then extracted the popup keyboard handling out
  of the Event::Key arm into handle_popup_key(app, &key) -> bool, flattening the
  three-level key->popup->keycode nesting to a guarded call.
- agent.rs: extracted dispatch_mutating_tool and summarize_mutation (the
  fs-mutating branch duplicated the name->function dispatch twice and inlined the
  approval summary), and execute_command (the run_command branch duplicated the
  powershell invocation across the auto-approve and approval paths).
- menu.rs: extracted history_dir(), deduplicating the application history path
  building that appeared in export_history and open_file_selector.
- file_tools.rs: extracted backup_and_note(), removing the identical
  backup-succeeded/backup-failed note pattern repeated across write/edit/copy/delete.

Deliberately NOT touched (would risk an untested runtime for little clarity):

- The Event::Key/Event::Mouse input-loop control flow is heavily intertwined with
  `continue`/`return`; it now reads cleanly and the risky extraction would add
  indirection for no measurable gain.
- The tool_dispatch if/else-if chain in fetch_llm_response stays a chain; it is
  the read_file-run_command-activate_skill-dispatch agent branch with distinct,
  non-uniform bodies, and is not a clean table/closure candidate.
- read_file remains inline in the agent loop (noted in the decomposition too).

Result: `cargo build` clean from scratch (no warnings), `cargo test` 55/55 green.
