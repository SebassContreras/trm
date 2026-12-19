---
name: ship-check
description: >-
  Runs a final pre-commit or pre-PR verification checklist covering tests,
  linters, typechecks, diff hygiene, and secrets/temp-file checks before
  shipping code. Use when asked to "verify before commit", "check if ready to
  push/PR", "run pre-ship checks", or "prepare for PR". Do not use for writing
  new test suites (use testing-qa), deep code reviews (use code-review), or
  security audits (use security-review).
---

# Ship Check

Performs a fast, deterministic readiness check before committing or opening a pull request.

## Checklist

1. **Diff & Workspace Hygiene:**
   - Run `git status` and `git diff --stat` to verify only intended files are modified/untracked.
   - Check `git diff` for leftover debug logs (`console.log`, `print`, `pdb`), commented-out code, `TODO` hacks, or unintended config/lockfile edits.
2. **Secrets & Sensitive Data:**
   - Scan staged/modified files for accidentally added `.env` files, API keys, tokens, or local credentials.
3. **Automated Quality Gates:**
   - Run the project's relevant test suite, linter, and typechecker (as defined in `package.json`, `pyproject.toml`, `Makefile`, etc.).
   - Confirm every check ran *after* the final edit and passed without skipped/relaxed assertions.
4. **Scope & Commit Readiness:**
   - Summarize what changed, exact commands executed with pass/fail results, and any remaining manual steps (e.g., migrations, env vars).

## Output Format

Report a concise readiness table (`Gate | Command | Result`) followed by `READY TO SHIP` or `BLOCKED` with exact blockers.

## Gotchas

- Never claim a check passed from an earlier run if files were edited afterward—re-run after the last edit.
- Never stage or commit `.env`, build artifacts, or scratch files; flag them in the report instead.
- If a project has no automated linter or test script, state that explicitly rather than marking it green.
