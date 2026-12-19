---
name: brainstorming
description: >-
  Refines ambiguous ideas and feature requests into a concrete, agreed design
  spec through bounded exploration, Socratic questioning, and trade-off
  analysis before any code is written. Use when asked to "brainstorm", "design
  this feature", "clarify requirements", "explore this idea", or when a task
  has multiple valid approaches, unclear scope, or needs research and
  deliberation. Do not use for well-specified bug fixes (use
  systematic-debugging), step-by-step task execution (use planning-execution),
  or visual-only UI direction (use ui-ux-craft).
---

# Brainstorming

Turns vague or open-ended requests into a crisp design decision before touching implementation files—without losing the thread during long research and deliberation.

## Automatic Checkpoints & State

Maintain a live, compact state (in a session scratchpad/artifact or a compact inline block) with three sections:

- **`CP-1`, `CP-2`, … (Checkpoints):** 1–3 bullets of locked decisions/facts at each milestone.
- **`EXPLORING`:** The single current question or branch under investigation.
- **`DEAD-END` (Discarded):** Abandoned branches + a 1-line reason why, so they are never revisited.

**Always checkpoint automatically:** Never wait for the user to ask. Create a new `CP-N` automatically whenever a milestone is reached (initial problem framed, a key constraint/decision agreed, or a research round yields a solid finding) and note it briefly inline.

## Workflow

0. **Bounded exploration (when the topic is not clear yet):**
   - **Isolate heavy research:** When subagents are available, delegate multi-file reads or broad searches to a read-only research/explorer subagent so only a short synthesis enters the main deliberation thread.
   - **Auto-brake every 3–4 turns:** If 3–4 turns pass without a new decision or `CP`, pause automatically, summarize the current branch, and ask whether to: (a) lock a `CP`, (b) discard the branch to `DEAD-END` and try another angle, or (c) roll back to a previous `CP-N`.
   - **Rollback & discard:** When rolling back to `CP-N`, move everything explored after `CP-N` into `DEAD-END` with a 1-line reason, treat `CP-N` as the sole active truth, and continue cleanly from `CP-N`. If prior noise still clouds the context, suggest compacting the conversation keeping only `CP-N` + `DEAD-END`.
1. **Inspect context silently first:** Read relevant repo manifests, `AGENTS.md` / `ARCHITECTURE.md`, and the directly affected files so you do not ask questions the codebase already answers.
2. **Ask one focused question at a time:** Ask only what blocks the design (scope boundaries, data/API shape, failure modes, UX constraints). Prefer short multiple-choice options with a recommended default. Stop asking once key ambiguities are resolved (usually 2–5 questions).
3. **Propose 2–3 approaches with trade-offs:** Compare options briefly (complexity, reuse of existing dependencies/modules, reversibility) and state your recommendation.
4. **Lock the spec before coding:** Summarize the agreed behavior, non-goals, affected modules, and verification criteria in a concise spec block. Wait for user confirmation before handing off to `planning-execution` to publish vertical slices to GitHub Issues (never write `PLAN.md` or local spec files into the repo).

## Gotchas

- Never wait for the user to ask for a checkpoint—create `CP-N` automatically at every settled decision or milestone.
- Never flood the main deliberation thread with raw multi-file research when a read-only subagent can return a compact summary.
- Never dump a 10-question form at once; ask sequentially so the user can steer early.
- Never start editing source files during brainstorming—exploration is read-only.
- Always check installed libraries and existing modules first so proposed approaches take the easiest, dependency-first path.
