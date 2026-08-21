# Boundary Refactor Plan: foreman-cli

> Historical completed planning record. See `architecture.md` for the current
> module map and enforced boundaries.

Status: complete — phase 5 verified (build + 59/59 tests green from clean, no
warnings). Followed by clean-code over the touched hotspots, per normal handoff.
| Started: 2026-08-05

Context: the monolith decomposition (see `refactor-plan.md`, marked complete) and
a clean-code pass are done. This campaign is the `refactor-legacy` pass: repair
the *boundaries* between the now-separated modules. Behavior must never change.
One boundary fix per commit, green between commits.

## Map                       (Phase 1)

Source: 10 lib files (`api, skills, policy, file_tools, tools, state, menu,
agent, ui, main`). Built from the current `use crate::` edges.

### Dependency picture (main-code edges)
```
main → ui → menu → agent → tools?? → skills → api
  │     │     └─────────→ state → policy? → file_tools
  │     └───────────────→ agent, skills, policy, api
  └─────→ (upstream) skills, policy, file_tools, api
tools → api, policy, file_tools
menu → state, agent, skills, policy, api
state → api, skills, policy, file_tools
agent → tools, skills, policy, file_tools, api
(api, policy: leaves)
```
Acyclic (verified by inspection of every `use crate::`).

### The four diseases

- MISPLACED: `read_file` is the only file tool whose implementation is NOT a
  `tool_*` function in `file_tools.rs`. Its full body (line-range slicing, the
  "counts as read only if not truncated" rule, the `note_read` call) is inlined in
  the agent loop (`agent.rs` lines 208-247). Every other file tool lives in
  `file_tools.rs`. The file-tools boundary is inconsistent and the agent owns a
  slice of the edit-safety protocol.

- MISPLACED / MONOLITHIC HOTSPOT: the tool-dispatch if/else-if chain in
  `fetch_llm_response` (agent.rs lines 204-489, ~285 lines) fuses five unrelated
  responsibilities that only share "parse args -> truncate -> wrap in ChatMessage":
  1. file tools      (read_file inline + mutating dispatch)
  2. list/search     (non-mutating file tools)
  3. command exec    (run_command + approval dance)
  4. skill lifecycle (activate/deactivate)
  5. agent dispatch  (fan-out + timeout)
  The bodies are distinct and non-uniform, so the fix is to extract the two file
  tool bodies out of the chain (so file_tools owns all of them) and to extract
  each remaining tool body into a named helper — NOT to rewrite the bodies.

- DUPLICATE: the mutating-tool set `write_file|edit_file|copy_lines|delete_lines|
  move_path|create_directory` is listed twice — once as `tool_mutates_filesystem`
  in `file_tools.rs` (the owner), and again as the match arms of
  `summarize_mutation` in `agent.rs`. Two lists of the same tool set that must stay
  in sync by hand.

- INCONSISTENT VOCABULARY / ORPHANED PROTOCOL: the agent<=>UI out-of-band signal
  protocol is hardcoded string literals duplicated across `agent.rs` (sender) and
  `ui.rs` (receiver): `"DONE"`, `"PERMISSION_REQUEST: "`, `"AUTO_APPROVED: "`,
  `"BLOCKED: "`, `"SKILL_ACTIVATE: "`, `"SKILL_DEACTIVATE: "`. If a prefix changes
  in one module the other silently stops matching. These are a shared kernel with
  no single owner.

### Hotspots
- agent.rs (514 lines, tool-dispatch chain + read_file inline) — highest churn x
  size in history; carries the worst boundary.
- file_tools.rs (1524 lines) — large but leaf-ish; owns the edit-safety protocol.

## Safety Net                (Phase 2)

- Build: `cargo build --message-format=short`   Test: `cargo test`
- Baseline measured 2026-08-05: clean build, 55/55 tests pass, 0 fail.
- Seams to backfill before cutting:
  - The agent<=>UI signal protocol has no test pinning the prefixes. Will add a
    characterization test that asserts agent-facing prefixes and the receiver's
    matching, so the extract-shared-kernel move is covered.
  - read_file: existing edit_safety_tests cover the FileTracker side; the inline
    body's line-slice/not-truncated-counts-as-read rule will be pinned by the
    extraction tests that already live in file_tools (run through the tools).
- No external wire contract changes (internal module code only).

## Target Architecture       (Phase 3)

- Shape (same as decomposition, plus explicit ownership fixes):
  - `file_tools` owns EVERY file tool, including `read_file`. The agent loop calls
    it like the others; nothing about file reading lives in agent.rs.
  - The agent loop owns orchestration only: build request -> get tool_calls ->
    route each tool to its owning module -> wrap output -> truncate -> send.
  - The mutating-tool set is declared once, in file_tools (already true); agent's
    `summarize_mutation` derives from it instead of re-listing the names.
  - The out-of-band signal protocol gets a single owner: an extracted set of
    constants (and possibly small construct/match helpers) shared by agent and ui.
- Dependency rule: unchanged and still acyclic. `agent` may import from
  `file_tools` and own a tiny `protocol`/`signals` module that both agent and ui
  import; nothing new depends on agent.
- Disposition table:
  | Current                      | Destination |
  |------------------------------|-------------|
  | agent.rs inline read_file    | `file_tools::tool_read_file` |
  | tool-dispatch chain bodies   | named helpers in agent.rs (orchestration stays) |
  | summarize_mutation match arms | derive from file_tools mutating-set |
  | "DONE"/"PERMISSION_REQUEST"..." | shared signal constants, one module |
- Move checklist (risk order):
  1. [x] intro-protocol-seam: add a behavior-pinning test for the signal protocol.
  2. [x] extract-read-file-tool: inline read_file -> file_tools::tool_read_file,
     agent calls it. + characterization test pinning the slice/read-tracking rule.
  3. [x] extract-shared-kernel: the signal-prefix constants into one module.
  4. [x] dedup-mutating-set: summarize_mutation derives from the file_tools list.
  5. [x] tidy-dispatch-chain: extract remaining per-tool bodies to named helpers.
  6. consolidate: verify dependency rule, run build+test from clean, close plan.

## Decisions & Discoveries
- 2026-08-05: This is a boundary campaign (refactor-legacy), not another clean-code
  pass. The clean-code pass already flattened the visual noise; here we fix *where
  logic lives* and *who may depend on what*.
- 2026-08-05: move 2 — after extracting `tool_read_file`, the file-tools boundary
  is consistent again: every file tool (list/search/read/write/edit/copy/delete/
  move/create) is a `tool_*` in file_tools.rs and the agent loop only dispatches.
  `agent.rs` no longer holds any part of the edit-safety/read-tracking protocol.
- 2026-08-05: move 3 — new `src/signals.rs` owns the agent<->UI signal tokens + a
  `done_chat_message()`/`is_done` helper. Both agent.rs (sender) and ui.rs (receiver)
  import it; the duplicated string literals are gone. `signals` depends only on
  api+skills, so it sits under both agent and ui — no cycle, rule preserved.
- 2026-08-05: move 4 — `dispatch_mutating_tool` and `summarize_mutation` moved
  into file_tools.rs as `tool_dispatch_mutating`/`tool_summarize_mutation`. The
  mutating-tool set (write/edit/copy/delete/move/create) is now enumerated in
  exactly one module with the `tool_*` handlers it names. agent.rs keeps only the
  approval orchestration around the dispatch call.
- 2026-08-05: move 5 — the tool-dispatch chain in fetch_llm_response now reads as
  a thin router: each branch is a 1-3 line call to a named helper. Extracted
  `run_command_tool` (approval gate + NoShell backstop), `activate_skill_tool`,
  `deactivate_skill_tool`. The `dispatch_agents` branch stays inline: it is the
  self-recursive fan-out core that captures nearly every loop local (api_key,
  skills, active_skills, shell_policy, file_tracker, depth, tx, action_rx);
  hoisting it would mean a large-and-growing parameter bundle, i.e. replacing one
  smell with another. Noted, deliberately not changed this pass.

## Consolidate                (Phase 5)

- Old paths removed: the inline `read_file` tool body, the duplicated agent<->UI
  signal literals, and the duplicated mutating-tool dispatch+summary are all gone.
  Grep confirms the only remaining occurrences of the protocol tokens are in
  `signals.rs` (owner) and the characterization tests that pin them.
- Dependency rule verified acyclic from the current `use crate::` edges, including
  the new `signals` module (signals -> api, skills; nothing imports signals'
  dependents from below it). A cycle would not compile.
- Boundaries enforced: Rust module privacy + explicit `use crate::` edges are the
  mechanism — a module's dependencies are named, so a cycle or a leaf importing a
  dependent fails the build. `signals` constants are `pub(crate)`; file_tools' tool
  helpers are the single home.
- Documented final structure in `docs/architecture.md` (module map, dependency rule,
  the three boundaries that must stay).
- Full clean build + `cargo test` from `cargo clean`: 59 tests pass, 0 fail, 0
  warnings.
- Files: added `src/signals.rs`; touched `file_tools.rs`, `agent.rs`, `ui.rs`,
  `main.rs`, `docs/architecture.md`, this plan.

Noted-but-deferred (candidate bugs / future work, NOT changed here):
- `fetch_llm_response`'s `dispatch_agents` body remains inline (parameter-bundle
  problem; see move 5). If the loop ever gains a context struct, that branch is the
  candidate to route through it.
- The shell-policy explanation prose is repeated (as *text*) in tools.rs
  (run_command description), menu.rs (mode switch notes), and policy.rs comments —
  a documentation-only duplication, not code; reconciled only if it drifts badly.
