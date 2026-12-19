---
name: systematic-debugging
description: >-
  Investigates bugs, failing tests, and runtime errors through structured
  root-cause isolation before any code is changed. Use when asked to "debug
  this error", "find the root cause", "investigate a failing test", or
  "diagnose a regression". Do not use for writing new test suites (use
  testing-qa), general code/diff reviews (use code-review), or architecture
  audits (use engineering-guard).
---

# Systematic Debugging

Isolates the exact root cause of a failure with reproducible evidence before applying a minimal fix. Never guess or apply speculative patches.

## Workflow

1. **Reproduce Directly**
   - Run the exact failing command, test, or request and capture the actual error output/exit code.
   - If intermittent, identify the conditions (concurrency, ordering, env vars, seed/data) needed to trigger it reliably.
2. **Trace & Narrow**
   - Read the exact file and line referenced in the stack trace or error log.
   - For regressions, inspect recent changes (`git log -n 10 --oneline`, `git diff`) on the affected paths; use `git bisect` when the breaking commit is unclear.
   - Isolate the smallest input or unit that still fails (commenting out or testing components in isolation without leaving temporary edits behind).
3. **Confirm Root Cause**
   - Form a single falsifiable hypothesis explaining *why* the observed behavior happens.
   - Verify it against actual code and runtime state (logs, assertions, return values). If disproved, form a new hypothesis instead of stacking workarounds.
   - **3-Strike Stop Rule:** If 3 consecutive hypotheses or fixes fail, stop patching symptoms—re-evaluate the design/architecture or escalate to the user with the gathered evidence.
4. **Minimal Fix & Verification** *(skip if asked for diagnosis only)*
   - Apply the smallest change that addresses the root cause (not just the symptom).
   - Add or run a regression test covering the failure case, verify `git diff` is free of temporary debug logs or leftover edits, then run the relevant test suite and report exact results.

## Output Format

- **Diagnosis-only:** `Root cause` (with `file[:line]` evidence), `Reproduction command/steps`, and `Recommended fix`.
- **Fix applied:** `Root cause`, `Files changed`, `Regression test`, and `Verification command + result`.
