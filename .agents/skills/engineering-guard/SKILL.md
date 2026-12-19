---
name: engineering-guard
description: >-
  Runs dependency-first preflight checks, audits Rust crate boundaries
  (`trm-proto`, `trm-daemon`, `trm-ui`), 3rd-party adapter isolation, and
  modular test quality. Use when the user asks to "preflight", "check
  architecture", "audit engineering standards", or "review module structure".
  Do not use for writing tests (use testing-qa) or diff/PR logic-bug reviews
  (use code-review).
---

# Engineering Guard

Applies and enforces project engineering standards in two workflows: **Preflight** (before coding) and **Audit / Refactor** (reviewing or fixing existing modules).

## Mode 1 — Preflight (before implementing)

1. **Inspect manifests first:** read `Cargo.toml` (workspace and crate manifests) to see what crates and features are already installed.
2. **Take the Easy Path:** check if an installed crate (`gpui`, `gpui-component`, `alacritty_terminal`, `tokio`, `russh`) already solves the requirement before designing custom code.
3. **Map target crate & module:** keep `trm-proto` dependency-light, `trm-daemon` headless (Linux/WSL), and `trm-ui` focused on `GPUI` presentation—never mix daemon PTY/SQLite logic into `trm-ui` or UI state into `trm-daemon`.
4. **Check performance & transport rules:** verify local WSL connections bypass ConPTY and PTY output uses 4–8 ms batching with backpressure.
5. **Scope & simplicity check:** avoid premature abstractions or extra layers for a single use case.
6. **Confirm modular test target:** identify the exact single-module/layer test command to run after changes.

## Mode 2 — Audit & Refactor (reviewing or fixing code)

Inspect the target module or `git diff` against these five checks:

1. **Reinvented wheels:** flag custom helpers, filters, serializers, validators, or state logic that duplicate an already-installed library.
2. **Flat / overloaded modules:** flag folders mixing responsibilities or accumulating unrelated files instead of splitting by module and responsibility (`/services`, `/api`, `/tests`, etc.), as well as monolithic files (>400–500 lines) that should be split via safe refactoring.
3. **Crate boundary leakage:** flag daemon/PTY/SQLite logic imported into `trm-ui`, or `GPUI` types imported into `trm-proto`/`trm-daemon`.
4. **Unisolated 3rd-party calls:** flag external SDKs/HTTP clients called directly from routes, views, or core domain instead of a service/adapter layer.
5. **Weak or coupled tests:** flag trivial/happy-path-only tests, mocked units under test, or tests that cannot run per-module/layer independently.

### Output format (when auditing)

Return findings as `file[:line] — [category] issue → concrete fix` (or `PASS` if clean). In review-only runs, do not edit files unless asked.

## Deterministic checks

Run `cargo clippy --workspace --all-targets` and `cargo test --workspace` to enforce Rust lints and crate boundaries deterministically.
