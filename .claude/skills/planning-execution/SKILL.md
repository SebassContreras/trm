---
name: planning-execution
description: >-
  Breaks an approved spec into thin vertical slices across the `trm` Rust
  crates (`trm-proto`, `trm-daemon`, `trm-ui`) and executes them iteratively so
  working, testable software ships from Slice 1. Use when asked to "plan and
  implement this spec", "implement in vertical slices", "break down this
  feature", or when a new feature spans multiple crates. Do not use for bug
  investigation or fixes (use systematic-debugging), or standalone test-suite
  authoring (use testing-qa).
---

# Planning & Execution (Agile Vertical Slices)

Converts an approved spec into thin, end-to-end **vertical slices**—never horizontal waterfall phases—so each completed slice delivers working, testable behavior from Slice 1.

## Phase 1: Vertical Slice Plan

0. **Spec gate:** if no agreed behavior, non-goals, and verification criteria exist yet, stop and clarify requirements directly with the user first (or check `PLAN.md`).
1. **Preflight:** inspect manifests and target modules (or delegate mapping to `explorer` in multi-module repos) to confirm installed libraries, layer boundaries, and test/E2E/lint commands.
2. **Design thin vertical slices (3–6 slices):** split by user/business capability, **not** by technical layer. Each slice cuts vertically across only the layers it needs:
   - **Slice 1 (Tracer Bullet / Walking Skeleton):** thinnest working end-to-end path (e.g., `trm-proto → trm-daemon → trm-ui → integration test`) proving real data flow across the stack.
   - **Slices 2..N (Iterative Increments):** each slice adds one concrete behavior (validation, edge case, secondary action, UI state) across its required layers and finishes with its own automated verification.
3. **Slice definition:** every slice must state `Outcome (observable behavior)`, `Layers & files touched`, and `Automated verification (E2E, integration, or behavioral test)`.
4. **Confirm before big blasts:** if the plan touches >5 files, adds a dependency, or alters public APIs/schemas, get brief user confirmation before editing.

## Phase 2: Execute & Verify (Slice by Slice)

1. **Finish one slice end-to-end before starting the next:** implement the scoped changes across the slice's required crates, run its automated verification (`cargo check --workspace && cargo test --workspace && cargo clippy --workspace`), and confirm green before moving on. Run slices serially by default; only parallelize Slices 2..N with disjoint files using isolated worktrees from the main session.
2. **Keep state visible:** track slice status (`pending`, `in_progress`, `done`) using the host's task/todo tool (or an explicit checklist in `PLAN.md`) and re-state progress after each slice.
3. **Handoff & final check:** after the final slice, run `testing-qa` and `code-review` (when requested) plus full workspace Cargo checks.

## Gotchas

- **Never plan horizontally (anti-waterfall):** do not schedule "Step 1: all DB tables, Step 2: all APIs, Step 3: all UI, Step 4: tests". Every slice must be runnable and testable on its own.
- Never mark a slice `done` until its automated verification has passed after the last edit.
- Unrelated cleanups belong in a separate slice, never mixed into feature slices.
