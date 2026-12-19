---
name: engineering-guard
description: >-
  Runs dependency-first preflight checks, audits module structure, frontend
  ui/shared boundaries, 3rd-party adapter isolation, and modular test quality,
  and scaffolds deterministic boundary linters. Use when the user asks to
  "preflight", "check architecture", "audit engineering standards", "enforce ui
  boundaries", or "review module structure". Do not use for auditing
  skills/agents/hooks (use auditor), setting up AGENTS.md (use contracts),
  writing tests (use testing-qa), diff/PR logic-bug reviews (use code-review),
  or visual UI/UX design (use ui-ux-craft).
---

# Engineering Guard

Applies and enforces project engineering standards in two workflows: **Preflight** (before coding) and **Audit / Refactor** (reviewing or fixing existing modules).

## Mode 1 — Preflight (before implementing)

1. **Inspect manifests first:** read the repo's dependency files (`package.json`, `pyproject.toml`, `requirements*.txt`, `Cargo.toml`, `go.mod`, etc.) to see what framework and libraries are already installed.
2. **Take the Easy Path:** check if an installed library already solves the requirement. Read its official docs (or installed package source/types) before designing custom code.
3. **Map target module & layer:** identify the idiomatic module and responsibility folder (`/services`, `/api`, `/tests`, etc.) per the framework's standard—never dump new files into an overloaded flat folder.
4. **Check frontend boundaries (if UI):** verify whether an existing `shared/` component (or variant of one) already fits; only create/compose inside `shared/` and keep raw primitives strictly inside `ui/`.
5. **Scope & simplicity check:** avoid premature abstractions or extra layers for a single use case.
6. **Confirm modular test target:** identify the exact single-module/layer test command to run after changes.

## Mode 2 — Audit & Refactor (reviewing or fixing code)

Inspect the target module or `git diff` against these five checks:

1. **Reinvented wheels:** flag custom helpers, filters, serializers, validators, or state logic that duplicate an already-installed library.
2. **Flat / overloaded modules:** flag folders mixing responsibilities or accumulating unrelated files instead of splitting by module and responsibility (`/services`, `/api`, `/tests`, etc.), as well as monolithic files (>400–500 lines) that should be split via safe refactoring.
3. **Frontend leakage:** flag any raw primitive imported outside `ui/`, or duplicated UI components living outside `shared/`.
4. **Unisolated 3rd-party calls:** flag external SDKs/HTTP clients called directly from routes, views, or core domain instead of a service/adapter layer.
5. **Weak or coupled tests:** flag trivial/happy-path-only tests, mocked units under test, or tests that cannot run per-module/layer independently.

### Output format (when auditing)

Return findings as `file[:line] — [category] issue → concrete fix` (or `PASS` if clean). In review-only runs, do not edit files unless asked.

## Deterministic boundary linters (0-token enforcement)

When a project lacks automated boundary enforcement, offer to install the matching sensor instead of relying on prose rules:
- **JS/TS Frontend (`ui/` vs `shared/`):** adapt [assets/eslint-ui-boundaries.mjs](assets/eslint-ui-boundaries.mjs) into `eslint.config.*`.
- **Python / Django layers:** adapt [assets/import-linter.ini](assets/import-linter.ini) into `.importlinter` or `pyproject.toml` and run `lint-imports`.
