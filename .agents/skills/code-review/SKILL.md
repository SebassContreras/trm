---
name: code-review
description: >-
  Performs read-only code and diff reviews focused on logic bugs, edge cases,
  regressions, error handling, and readability. Use when asked to "review this
  PR", "review my diff", "check these changes for bugs", or "do a code review".
  Do not use for static architecture/crate-boundary audits (use
  engineering-guard).
---

# Code Review

Inspects a `git diff`, PR, or target files for behavioral correctness, edge cases, and maintainability without modifying code.

## Review Checklist

1. **Correctness & Edge Cases:** off-by-one errors, null/empty/zero inputs, race conditions, async error propagation, timezone/encoding assumptions, and partial failure states.
2. **Regressions & Contracts:** breaking changes to public function signatures, API payloads, DB queries/migrations, or existing callers (check call sites).
3. **Error Handling & Observability:** swallowed exceptions, silent fallbacks that hide bugs, missing timeouts/retries on I/O, or unclear error messages.
4. **Clarity & Scope:** dead code, duplicated logic, overly complex nesting that should use early returns, or unrelated changes bundled into the diff.
5. **Test Coverage of the Change:** verify new behavior and edge cases have matching tests (not just happy-path assertions).

## Output Format

Group verified findings by severity (`critical` > `major` > `minor`) using exact locations:
- `file[:line] — [severity] issue → concrete fix`
- End with exactly one `Verdict`: `APPROVE` (no blocking issues), `REQUEST_CHANGES`, or `NEEDS_TESTS`.

## Multi-angle PR reviews (optional)

For PR-sized diffs, if running in the main session, you may delegate a read-only diff review to `code-reviewer`. When already executing inside `code-reviewer` (which cannot spawn subagents), skip fan-out and run the checklist directly.

## Gotchas

- Never report speculative or stylistic nitpicks without a concrete impact; cite exact `file[:line]` evidence you actually read.
- Do not edit files during a review-only run unless the user explicitly asks to apply fixes.
- Check callers of modified functions—most regressions happen at call sites outside the diff hunk.
