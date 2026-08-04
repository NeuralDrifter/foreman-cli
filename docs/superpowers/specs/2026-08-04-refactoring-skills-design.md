# Refactoring Skills Design — `refactor-monolith` and `refactor-legacy`

**Date:** 2026-08-04
**Status:** Approved by user

## Goal

Give LLM agents the skills to take a messy codebase to a clean, well-organized, modular one. Two new standalone skills in Fugue's `skills/` directory, each teaching a disciplined, staged refactoring campaign focused on **organization, modularity, and human readability** — not function-level polish (the existing `clean-code` skill owns that and is run afterward).

## Deliverables

Two single-file skills matching the house format (frontmatter with `name` + trigger-rich `description`, ~500–650 lines, language-agnostic pseudocode, dense prescriptive prose):

1. `skills/refactor-monolith/SKILL.md`
2. `skills/refactor-legacy/SKILL.md`

## Relationship to existing skills

- **Standalone.** Each skill works in isolation; both ship alongside `clean-code`.
- **No duplication of clean-code content.** No smell catalog, no naming/function/comment rules. Each skill ends with a one-line pointer: run `clean-code` afterward for function-level polish.
- **Cross-reference each other** for the borderline case: monolith = "few huge files, everything tangled"; legacy = "many files, rotten boundaries."

## Shared design principles (appear in both skills, phrased per-context)

1. **Prime directive: behavior preservation.** Structure changes, behavior doesn't. Refactoring never mixes with behavior changes.
2. **Small verified steps.** Every move compiles and passes tests before the next. One move per commit. Green before proceeding; revert a broken move rather than stacking fixes.
3. **Never big-bang rewrite.** Rewrites discard embedded bug fixes and institutional knowledge.
4. **Safety net before surgery.** If tests don't exist, write characterization/smoke tests first to pin current behavior. One-command build + test must exist before any move.
5. **Persistent refactor plan file.** At the start of the campaign, write a plan document (target structure + ordered move checklist) to the repo. Update it as moves complete. This lets multi-session refactors survive context loss and lets any agent resume mid-campaign.
6. **Hybrid structure:** mandatory phase workflow as the spine + named move catalog referenced from the migration phase. Each move: when to use it, how to execute it, its pitfall.
7. **House-style closers:** decision table ("situation → action") and rationalizations-vs-reality table.

## Skill 1: `refactor-monolith`

**Target mess:** vibecoded/organic monoliths — a few giant files (e.g., a 3000-line `main.rs`), everything tangled, few or no tests, grown feature-by-feature without design.

**Description triggers:** split this file, break up main, modularize, this file is huge, organize this project, decompose, too big.

**Philosophy:** decomposition is *discovering* the modules already hiding inside the monolith, not inventing new architecture. A module = one responsibility + a narrow interface.

**Phase spine:**

1. **Survey** — read everything; build a responsibility map: what distinct jobs live in the file(s), what state they share, who calls whom, where the entry points are.
2. **Safety net** — baseline commit; establish one-command build + test; add characterization/smoke tests where coverage is missing.
3. **Design target structure** — module tree with a one-line responsibility per module; dependency direction rules (dependencies point from wiring → logic → data, never back); present for approval when working interactively.
4. **Extract in dependency order** — leaf utilities first → data types → pure logic → I/O wrappers → entry-point wiring last. One move per commit, green between moves, plan file updated per move.
5. **Final pass** — entry point is thin wiring only; actual structure matches the designed structure (or the plan documents why it diverged); plan file closed out; pointer to `clean-code`.

**Move catalog (~10 moves):** `extract-leaf-module`, `extract-data-types`, `extract-pure-core`, `separate-io-shell`, `parameterize-globals`, `lift-shared-state`, `group-by-feature-not-by-type`, `introduce-facade`, `thin-entry-point`, `split-config-from-logic`.

## Skill 2: `refactor-legacy`

**Target mess:** large multi-file codebases with poor boundaries — circular dependencies, misplaced logic across layers, duplicated concepts, inconsistent conventions accreted over time.

**Description triggers:** restructure, reorganize this codebase, circular dependencies, untangle, fix the architecture, clean up the structure, tech debt.

**Philosophy:** legacy code works and carries knowledge; respect it. Boundaries first. Incremental strangler-style migration over rewrite — the old paths keep working until the new structure is proven.

**Phase spine:**

1. **Map** — build the dependency picture from imports; find cycles, hotspots (churn × size), misplaced logic, duplicated concepts.
2. **Safety net** — assess test coverage; add characterization tests at the seams that will be cut; one-command verify.
3. **Target architecture** — define layers/features and dependency rules; assign every existing piece a destination; order the migration by risk and value.
4. **Incremental migration** — new structure grows alongside old; one module at a time; old paths keep working until cutover; green between steps; plan file updated per move.
5. **Consolidate** — delete old paths; enforce boundaries going forward (arch tests / lint rules / import rules); document the structure; pointer to `clean-code`.

**Move catalog (~10 moves):** `strangler-fig`, `branch-by-abstraction`, `break-cycle-by-inversion`, `extract-shared-kernel`, `introduce-seam`, `relocate-misplaced-logic`, `consolidate-duplicates`, `collapse-dead-layer`, `unify-vocabulary`, `anti-corruption-layer`.

## Out of scope

- Function-level refactoring rules (naming, function size, comments) — `clean-code` owns these.
- Behavior changes, feature work, performance optimization.
- Language-specific tooling instructions (the skills describe intent; the agent maps to the project's language/toolchain).

## Success criteria

- Each skill reads as a complete standalone campaign an agent can execute end-to-end on a real messy repo without further guidance.
- An agent given a vague request ("clean up this project") picks the correct skill from the descriptions alone.
- Format, tone, and density are indistinguishable from the existing three Fugue skills.
