# GitHub Issues Continuity Workflow (`gh` CLI)

Use GitHub Issues as the persistent backlog for Epics and vertical slices so any future session can resume cleanly without committing `PLAN.md` or local spec files.

## 1. Preflight

Verify authentication and repository remote before creating issues:

```bash
gh auth status
gh repo view --json nameWithOwner,url
```

- If the repo has no GitHub remote yet, ask the user whether to create one (`gh repo create <name> --private --source=. --remote=origin`). Never fall back silently to writing `PLAN.md`.
- Check CLI version (`gh --version`): `gh >= 2.94` supports native `--parent` and `--blocked-by`.
- Avoid failing on missing labels: either omit `--label` or ensure labels exist first with `gh label create <name> --force` (only if the user wants labels).

## 2. Epic Issue Template

```markdown
## Goal
<1-2 sentences describing the user outcome.>

## Non-Goals
- <Out-of-scope item>

## Shared Contracts & Module Boundaries
- **Modules:** `<dir/module>` — responsibility
- **Data / API / UI boundaries:** <key interfaces shared across slices>
- **E2E Strategy:** <runner, command, and how Slice 1 proves the stack>

## Slice Execution Order
1. Slice 1 (Tracer Bullet): <title> — `AFK|HITL`
2. Slice 2: <title> — blocked by Slice 1 — `AFK|HITL`
```

Create the Epic and capture its number:

```bash
EPIC_URL=$(gh issue create \
  --title "Epic: <Feature or Project Name>" \
  --body-file /tmp/epic.md)
EPIC_NUM="${EPIC_URL##*/}"
```

## 3. Vertical Slice Sub-Issue Template

Every slice issue must be self-contained so a fresh session can implement it without prior chat history:

```markdown
## Outcome (Observable Behavior)
<What a user or E2E test can observe once this slice is done.>

## Module Boundary
- Primary module(s): `<path/to/module>`
- Autonomy: `AFK` (agent-ready) | `HITL` (needs human review/decision)

## Vertical Layers
- **DB / Storage:** <migration, schema, or "None — reuses existing">
- **Backend / Core:** <endpoint, handler, service, or RPC>
- **UI / Interface:** <screen, component, CLI command, or interaction>
- **E2E Verification:** <exact test file/scenario and command>

## Definition of Done
- [ ] Scoped changes implemented across listed layers only
- [ ] E2E test passes: `<exact command>`
- [ ] Lint and typecheck pass: `<exact commands>`
```

Create slices in **topological order** (dependencies first) so each `--blocked-by` references real issue numbers:

```bash
# Slice 1 (Tracer Bullet — no blockers)
S1_URL=$(gh issue create \
  --title "Slice 1 (Tracer Bullet): <capability>" \
  --body-file /tmp/slice-1.md \
  --parent "$EPIC_NUM")
S1_NUM="${S1_URL##*/}"

# Slice 2 (blocked by Slice 1)
S2_URL=$(gh issue create \
  --title "Slice 2: <capability>" \
  --body-file /tmp/slice-2.md \
  --parent "$EPIC_NUM" \
  --blocked-by "$S1_NUM")
```

Clean up any temporary `/tmp/*.md` files after creation (or pass bodies via `--body "$(cat <<'EOF' ... EOF)"` to avoid temp files altogether).

### Fallback for `gh < 2.94` (no native `--parent` / `--blocked-by`)

If `gh issue create --help` does not list `--parent` or `--blocked-by`:
1. Create the Epic and each slice with standard `gh issue create`.
2. Add `Parent: #<EPIC_NUM>` and `Blocked by: #<N>` at the top of each slice body.
3. Update the Epic body with a GitHub task list (`- [ ] #<S1_NUM> Slice 1: ...`) via `gh issue edit "$EPIC_NUM"`.

## 4. Resuming & Closing Slices in a New Session

```bash
# List open slices / epics
gh issue list --state open --limit 30

# Inspect Epic hierarchy and blockers (gh >= 2.94)
gh issue view "$EPIC_NUM" --json title,state,subIssues,blockedBy

# Read a specific slice as the execution spec
gh issue view "$SLICE_NUM"
```

When a slice's E2E test, lint, and typecheck pass:
- **PR workflow:** reference `Closes #<SLICE_NUM>` in the PR body (`gh pr create`).
- **Direct-branch workflow:** comment the verification commands/results and close:
  ```bash
  gh issue comment "$SLICE_NUM" --body "Verified: <E2E + lint/typecheck commands passed>."
  gh issue close "$SLICE_NUM"
  ```
