---
name: planning-execution
description: >-
  Breaks an approved spec into small, modular Agile vertical slices
  (DB/Core → Backend → UI → E2E testable from Slice 1), publishes them as
  GitHub Issues (Epic + linked sub-issues, never local PLAN.md files) for
  cross-session continuity, and resumes or executes slice by slice. Use when
  asked to "plan this spec", "create vertical slices", "break down this feature
  into issues", "continue the next slice", or implement a multi-layer feature.
  Do not use for clarifying ambiguous requirements (use brainstorming), bug
  investigation or fixes (use systematic-debugging), module-splitting refactors
  (use refactoring), standalone test-suite authoring (use testing-qa), or
  pre-commit/PR verification (use ship-check).
---

# Planning & Execution (Vertical Slices + GitHub Issues)

Converts an approved spec into small, modular **vertical slices** persisted in **GitHub Issues** so work survives across sessions and delivers E2E-tested software from Slice 1.

## Mode 1: Plan & Publish (to GitHub Issues)

0. **Spec gate:** if agreed behavior, non-goals, and verification criteria are missing, stop and hand off to `brainstorming` first.
1. **Delegate read-only slicing to `slice-planner`:** invoke the read-only `slice-planner` subagent with the approved spec and repo constraints (if subagents are unavailable, inspect manifests, schema/storage, backend routes, UI modules, and E2E setup directly). Enforce strict vertical slicing:
   - **Slice 1 (Tracer Bullet / Walking Skeleton):** thinnest real end-to-end path across every layer the feature needs (`DB/storage → backend/service → UI → first passing E2E test`). If no E2E runner exists yet, Slice 1 wires the minimal E2E harness and runs that first real E2E test.
   - **Slices 2..N (Modular Vertical Increments):** each slice delivers one observable user capability inside tight module boundaries, explicitly specifying `DB`, `Backend`, `UI`, `E2E Test`, `Blocked by`, and `Mode` (`AFK` autonomous vs. `HITL` needs human input/design review).
2. **Human review gate (mandatory):** present the proposed Epic and Slice DAG table to the user. Refine granularity (split/merge) and resolve open ambiguities **before** creating any GitHub issues.
3. **Publish to GitHub Issues via `gh` CLI:** follow [references/gh-issue-workflow.md](references/gh-issue-workflow.md).
   - Create one parent **Epic** issue, then create each **Slice** in topological order as a native sub-issue (`--parent <epic>` and `--blocked-by <nums>`).
   - **Never write `PLAN.md` or local spec files into the repo.** If the repo has no GitHub remote yet, ask the user before running `gh repo create` (never dump a local plan file as a silent fallback).
4. **Handoff or stop:** if running as project bootstrap or plan-only, return the created Epic/Slice issue links and stop cleanly so coding starts in a fresh session inside the target repo.

## Mode 2: Resume & Execute (Cross-Session Continuity)

1. **Load backlog state from GitHub:** follow [references/gh-issue-workflow.md](references/gh-issue-workflow.md) (`gh issue list` / `gh issue view <epic> --json subIssues,blockedBy` or `gh issue view <N>`) to select the requested or next unblocked open slice.
2. **Execute one slice end-to-end:** treat the GitHub issue body as the source of truth. Implement only that slice's scoped changes across `DB → Backend → UI` inside its module boundaries.
3. **Verify before advancing:** run the slice's E2E/behavioral test plus typecheck and lint after the final edit. Never mark a slice done until green.
4. **Sync progress back to GitHub:** track in-session status with the host's task tool, then close/link the issue upon green verification (`Closes #<N>` in the PR/commit or comment with verification output + `gh issue close <N>`).
5. **Safe parallelism:** execute slices serially by default; only parallelize unblocked Slices 2..N with disjoint modules/files using isolated worktrees (`Workspace: branch` or `isolation: worktree`).
6. **Final check:** hand off to `ship-check` (and `code-review` when requested) before merging or pushing.

## Gotchas

- **Anti-waterfall:** never schedule layer-only slices ("all DB tables", "all APIs", "all UI"). Every slice must cross the layers it needs and be verifiable end-to-end from Slice 1.
- **No local spec sprawl:** keep plans and continuity in GitHub Issues, not in committed `PLAN.md` / `specs/` files.
- **Never spam GitHub:** always get explicit user confirmation on the slice DAG before running `gh issue create`.
- **Keep in main session:** never set `context: fork` on this skill so it can dispatch `slice-planner`, confirm with the user, and run `gh`.
