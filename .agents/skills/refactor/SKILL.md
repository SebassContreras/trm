---
name: refactor
description: Restructures and modernizes working, non-visual Rust code in trm in small steps that keep behavior identical and tests green. Splits oversized crates or modules (client.rs, session.rs, serve.rs, agents.rs, storage.rs, centre.rs), extracts service/adapter layers, removes dead code and unused deps with cargo machete, modernizes to Rust Edition 2024 idioms, and optimizes measured hot paths (PTY batching, SQLite, snapshot). Use when asked to "refactor", "split this module", "extract a service layer", "modernize to Rust 2024" or "clean up unused deps". Do not use for bugs or regressions (delegate to debugger), visual UI, themes, icons, responsive layout or gpui-kit styling (use ui-ux), test suites alone (delegate to qa-engineer) or read-only review (use review).
---

# Refactor (trm / Rust Edition 2024)

Gives existing `trm` Rust code a simpler, cleaner, KISS/YAGNI shape with clear service-layer separation—without changing behavior. Behavior changes, bug fixes and features never ride along in a refactor.

## Steps

1. **Understand the target before editing.** Read the module, its callers, `pub`/`pub(crate)` exports, side effects and `Cargo.toml`. For a large module or many callers, delegate the mapping to the `explorer` subagent. State your assumptions.
2. **Show a short plan and wait for approval** when the change touches several files, public crate APIs or `trm-proto` wire types: what is wrong now, the target module/service layout, the ordered steps, what stays untouched. Read [references/modernization-guide.md](references/modernization-guide.md) when the target is not obvious.
3. **Get a green baseline.** Run the affected tests and clippy:
   - WSL/Linux (`trm-proto`, `trm-daemon`, `trm-ctl`):
     - `cargo test -p trm-proto -p trm-daemon -p trm-ctl`
     - `cargo test -p trm-daemon -p trm-ctl --test '*'` (or single test: `cargo test -p trm-daemon --test e2e_hello`)
     - `cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings`
   - Windows native (`trm-ui`, prefix stdin `</dev/null` from non-interactive WSL):
     - `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`
     - `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
   If critical behavior has no coverage, write characterization tests first (delegate to `qa-engineer`). Without a baseline, stop and say so.
4. **Move in small steps**, one cohesive change at a time, updating every caller, `mod` declaration and re-export in the same step. After each step run the affected tests and clippy; never leave a broken intermediate state. If a step breaks a test and the cause is not obvious, ask the `debugger` subagent for a diagnosis only. When the same edit repeats across many files, prove it by hand on one, then give the rest to parallel subagents or the host's dynamic workflows, split so that no two touch the same file, and read the merged diff yourself.
5. **Modernize with Rust Edition 2024 and installed crates.** Prefer `let` chains (`if let ... && ...`), native async closures (`async || {}`), precise RPIT capturing (`use<...>`), `thiserror 2`, `jiff`, `postcard`, `rustix`, `alacritty_terminal`, `rusqlite` and `std` over custom helpers. Add a dependency only with user approval.
6. **Optimize only with evidence** (PTY batching latency, `alacritty_terminal` frame budget of 8.33 ms / 120 FPS, SQLite query time, binary size). Measure before and after; if you cannot measure the gain, do not change the code for speed.
7. **Document what you touched:** concise Rustdoc (`///` / `//!`) on public structs, traits, functions and new submodules whose intent is not obvious from the name. Update `ARCHITECTURE.md` only when crate/module ownership changes.
8. **Verify parity** after the last edit: affected tests, full relevant crate suite, clippy with `-D warnings`, `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'` (if `trm-ui` was touched), and `cargo machete` (if dependencies or modules changed). Confirm `git diff` shows no unintended behavior change.

## Project boundaries & size limits

- **Crate isolation:** `trm-proto` is OS/UI-free (`postcard` wire protocol, IDs, limits; `Hello`/`Pong`/`Error` stay first in `ServerMessage`, other variants can be changed/removed when bumping `PROTOCOL_VERSION`). `trm-daemon` owns Linux PTY, `rusqlite` storage (single schema, no migrations), `files.rs` project-confined FS RPC, `git.rs`, `agents.rs`, `cron/` and `serve.rs`. `trm-ctl` depends only on `trm-proto`. `trm-ui` owns Windows GPUI views, `transport.rs`, `client.rs` and `workbench/`.
- **No backwards compatibility:** never keep legacy modes, fallback parsers, deprecated variants, or DB migrations; delete the old mode cleanly when replacing it.
- **Service layer & KISS/YAGNI:** views (`trm-ui/src/workbench/*.rs`, `main.rs`) and RPC dispatch (`trm-daemon/src/serve.rs`) call focused service modules; services call OS/adapter layers (`storage.rs`, `git.rs`, `files.rs`, `reaper.rs`, `transport.rs`). No trait or abstraction for a single implementation unless needed for testability or a real boundary.
- **Size guideline:** target cohesive modules under ~400–500 lines and functions under ~60 lines. Known monoliths to split incrementally when touched are listed in `AGENTS.md` (Engineering Criteria); check the current size with `wc -l`.
- **Error handling:** workspace denies `unwrap_used` and `expect_used`. Propagate typed `thiserror` enums; never swallow errors or suppress clippy lints.
- **Dead code & hygiene:** prove unused code via search/compiler warnings (`dead_code`) and `cargo machete` for unused dependencies; delete rather than commenting out.

## Output

Report, shaped like [evals/output.example.md](evals/output.example.md): what changed and why, files moved or renamed, verification commands with results, measurements when you optimized, docs updated, and anything left for later. If you found a bug on the way, report it for `debugger`; do not fix it here.

## Gotchas

- `trm-ui` builds natively on Windows (`cargo.exe ... --target-dir 'C:\cargo-target\trm'`); `CARGO_TARGET_DIR` is ignored across WSL unless passed via `--target-dir`.
- From non-interactive WSL shells, redirect stdin (`</dev/null`) when invoking `cargo.exe` to prevent hanging on an open pipe.
- Keep `Hello`, `Pong`, and `Error` first in `trm-proto::ServerMessage` (so mismatched binaries still decode `VersionMismatch`); other variants may be freely changed or removed when bumping `PROTOCOL_VERSION`.
- Never introduce Windows ConPTY for local WSL sessions or unbounded channels/buffers on PTY output.
- Presentation code (layout, `Theme` tokens, `IconName`, GPUI styling) goes to `ui-ux`.
- Bugs and regressions go to `debugger`.
