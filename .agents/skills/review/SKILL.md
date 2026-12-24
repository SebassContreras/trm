---
name: review
description: Reviews trm Rust diffs, PRs, crates or modules read-only for correctness bugs, security flaws (FS path traversal, symlink escapes, command injection, unsafe code), leaked secrets, and breaks of KISS, YAGNI, service-layer separation, crate boundaries, and strict error handling (no unwrap/expect). Use when asked to "review this PR", "review my diff", "audit Rust architecture", "check KISS and YAGNI", "check for leaked secrets" or "does this PR do what the issue asks". Do not use for running tests (delegate to qa-engineer), finding root causes (delegate to debugger), restructuring code (use refactor) or GPUI visual/responsive design (use ui-ux).
---

# Review (trm / Rust Edition 2024)

Reads a change in `trm` and returns verified findings and one verdict. Never edits files.

## Steps

1. **Fix the target.** Local changes (`git diff HEAD` plus the untracked files in `git status --short`), a branch (`git diff <base>...HEAD`), PR number, crate or module path. For a PR run `gh pr view <n> --json title,body,closingIssuesReferences,files` and `gh pr diff <n>`; read each linked issue with `gh issue view`.
2. **Contrast with the task.** List acceptance criteria from the issue or PR body. Mark each `met`, `unmet` or `not evidenced`, with `file:line` proof. Flag changes outside scope. If there is no task text, say so and skip.
3. **Read beyond the hunks.** Open the callers of every changed `pub`/`pub(crate)` signature, `trm-proto` wire message, SQLite schema, or RPC payload; most regressions sit outside the diff.
4. **Run the passes** over the change:
   - **Correctness:** edge cases (empty, zero, UTF-8 boundaries, EOF, off-by-one), PTY race conditions and backpressure, `Snapshot` resync on slow clients, partial failure, swallowed errors, missing timeouts on I/O/subprocesses, tests that only cover the happy path.
   - **Security:** read [references/security-checklist.md](references/security-checklist.md) when the change touches FS RPC (`files.rs`), `git.rs` subprocesses, hooks/commands, SQLite queries, IPC sockets, `unsafe` code, or `Cargo.toml`/`Cargo.lock`. Specifically check project-root FS confinement (`../` traversal, symlink escapes) and subprocess argument injection.
   - **Sensitive leaks:** pipe the diff of step 1 into `bash "<this skill folder>/scripts/secret-scan.sh"` (scans added lines and masks values). An untracked or whole file goes in as `git diff --no-index /dev/null <file>`. Then read by eye: tokens, keys, `.env`, `.db`/`.sock` artifacts, or raw PII/payloads in logs and error messages. Never print a secret value: cite `file:line` and kind only.
   - **Engineering rules (`trm` `AGENTS.md` + `ARCHITECTURE.md`):**
     - **KISS & YAGNI:** flag layers, generic traits, options, or abstractions introduced for a single use with no test-double or boundary need.
     - **Dependency-first:** flag custom helpers that `std` or installed crates (`serde`, `postcard`, `thiserror`, `jiff`, `clap`, `rustix`, `rusqlite`, `alacritty_terminal`, `gpui-kit`) already provide.
     - **Crate boundaries:** `trm-proto` stays OS/UI-free (`Hello`, `Pong`, `Error` stay first in `ServerMessage` so `VersionMismatch` decodes cleanly, and breaking wire changes bump `PROTOCOL_VERSION`); `trm-daemon` never depends on `trm-ui`/`gpui`; `trm-ctl` depends only on `trm-proto`; `trm-ui` never depends on `trm-daemon`; zero ConPTY for local WSL sessions.
     - **No backwards compatibility:** flag any legacy fallback parsers, migration shims, deprecated RPC variants, serde aliases for old persisted formats, or incremental SQLite migrations; changes must replace and delete the old mode cleanly.
     - **Service layer & separation of concerns:** views (`trm-ui/src/workbench/*.rs`, `main.rs`) and RPC dispatch (`trm-daemon/src/serve.rs`) delegate to focused services/adapters instead of mixing rendering, state choreography, SQLite, git, or FS logic in one monolith.
     - **Types & errors:** workspace denies `unwrap_used` and `expect_used`. Flag `.unwrap()`, `.expect()`, `panic!`, `let _ =` dropping errors, empty error handlers, suppressed clippy lints (`#[allow(...)]`), and primitive obsession where a domain newtype belongs.
     - **Module hygiene & size:** flag modules growing past ~400–500 lines mixing responsibilities, unnecessary `pub` visibility (prefer `pub(crate)`), wildcard imports (`use foo::*`), or unused dependencies (`cargo machete`).
     - **Tests:** real behavioral and E2E tests (`openpty`, Unix socket, `trm-daemon connect`), real edge cases, no mocking of the unit under test.
     - **GPUI boundary (when `trm-ui` changes):** flag new hardcoded `u32` hex colors bypassing theme tokens, duplicated UI widgets, or string-based icon placeholders when `gpui_kit::assets::IconName` fits.
     - **No workarounds:** shims, duplicated logic, or special-case `if`s added to avoid touching the right module.
5. **Large changes (over ~400 changed lines or 15 files):** when the `reviewer` subagent exists, run the secret scan and `gh` commands yourself first (it has no shell), then launch one `reviewer` per pass in parallel. Give each the diff, task criteria, scan output, callers of changed code and pass name. Merge and deduplicate. If you already are `reviewer`, run your assigned pass only.
6. **Verify each finding** against the code you read before reporting it. Drop anything speculative or purely stylistic.

## Output

Shape it like [evals/output.example.md](evals/output.example.md).

- Task contrast (PR only): one line per criterion.
- Findings by severity (`critical`, `major`, `minor`): `` `file:line` — [pass] issue → concrete fix ``.
- One verdict: `APPROVE`, `REQUEST_CHANGES` or `NEEDS_TESTS` (only missing tests or a `not evidenced` criterion block it). Any `critical` or `major`, an `unmet` criterion, a hard-rule break (ConPTY, FS escape, `Hello`/`Pong`/`Error` wire break without `VersionMismatch` preservation, legacy backwards-compat shims, `.unwrap()` in prod) or a leaked secret blocks approval.
- Hand-offs, as a recommendation only: bugs to `debugger`, structure/splits to `refactor`, GPUI design/tokens/icons/responsive layout to `ui-ux`, missing tests to `qa-engineer`.

## Gotchas

- Report only what you read in the code; cite exact `file:line`.
- Do not run tests or builds here (`qa-engineer`). Note when a result you would need is missing (especially `cargo.exe` UI checks on Windows).
- For deterministic Rust boundary enforcement beyond prose, suggest `cargo-bylaw` (ArchUnit-style workspace/module rules), `cargo-modules` (visibility leaks), `cargo-deny` (advisories/licenses/duplicate versions), and `cargo machete` (unused deps). Install only if the user agrees.
