<!-- agentry:contracts -->
# trm

Personal high-performance, agent-aware terminal and multi-node orchestrator built in **Rust** (Windows native GPU client `trm-ui` ↔ WSL2/Linux headless daemon `trm-daemon` over plain stdio pipes, zero ConPTY).

## Commands

> Workspace (`Cargo.toml`) is initialized in **Slice 0**. Once initialized:

- Check / test (WSL/Linux crates): `cargo test -p trm-proto -p trm-daemon`
- Lint (WSL/Linux crates): `cargo clippy -p trm-proto -p trm-daemon --all-targets -- -D warnings`
- Check / test / clippy / build / run UI (Windows native):
  - `cargo.exe check -p trm-ui --target-dir 'C:\cargo-target\trm'`
  - `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`
  - `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
  - `cargo.exe build -p trm-ui --target-dir 'C:\cargo-target\trm'` (use `--release` for daily use)
  - `cargo.exe run -p trm-ui --target-dir 'C:\cargo-target\trm'`
- Clean rebuild & relaunch (kills previous `trm-ui.exe` + `trm-daemon`, rebuilds both, launches UI): `./scripts/dev-restart.sh` (or `--release`)
- E2E (daemon + protocol): `cargo test -p trm-daemon --test '*'`
- Hygiene (on-demand): `cargo machete`

## Scope & Performance Rules

- **Local-first delivery:** build and verify local Windows `trm-ui` ↔ WSL `trm-daemon` (Epic 1) reliably before starting multi-node SSH (system OpenSSH, Epic 2).
- **Initial agent support:** first-class integration only for **`agy`** (Antigravity CLI) and **`claude`** (Claude Code).
- **Zero ConPTY:** never route local WSL sessions through Windows ConPTY; `trm-ui` spawns `wsl.exe -e trm-daemon connect` with redirected stdio pipes, bridged to the daemon's Unix socket.
- **PTY batching & backpressure:** coalesce PTY output in `trm-daemon` (4–8 ms windows) with bounded backpressure so high-throughput agent logs never stall UI frames or other panes.
- **Daemon owns terminal state:** each pane has a headless `alacritty_terminal` in `trm-daemon`; reattach and slow-client recovery send a snapshot of that state, never a replay of truncated raw bytes.
- **Fast standard VT core:** keep `alacritty_terminal` grid rendering lean; custom UI/UX lives around the terminal in `gpui-component` panels.

## Engineering Criteria

- **Language:** code, comments, docs, and commits in English; talk to the user in Spanish.
- **Dependency-first:** inspect `Cargo.toml` and crate docs (`gpui`, `gpui-component`, `alacritty_terminal`, `postcard`, `rusqlite`/`sqlx`) before reinventing protocol, terminal, or UI primitives.
- **Strict crate boundaries:** see `ARCHITECTURE.md` (`trm-proto` stays OS/UI-free; `trm-daemon` owns Linux PTY/SQLite/RPC; `trm-ui` owns Windows GPUI/transport client).
- **Strict error handling:** no silent error swallowing, `.unwrap()` in production daemon/UI paths, or masking fallbacks; propagate typed errors cleanly across module boundaries.
- **Testing:** write real behavioral and E2E tests per slice (real `openpty` + Unix socket + `trm-daemon connect` bridge, never mocking the unit under test).
- **Planning & continuity:** track Epics and vertical slices in **GitHub Issues** via `planning-execution` (`gh issue list` / `gh issue view`); never commit `PLAN.md` or local spec files.
- **Event-driven hygiene:** run `cargo machete` only after dependency changes, deleted crates/modules, or pivots.

## Stop Conditions (No Workarounds)

Stop and report before writing code if fulfilling a task would require:
1. Routing local WSL terminals through Windows ConPTY.
2. Duplicating protocol types outside `trm-proto` or coupling `trm-daemon` to UI crates.
3. Unbounded channels/buffers on PTY output streams.
4. Suppressed clippy lints, skipped tests, or empty error handlers.

## Hard Rules

1. No AI attribution trailers (`Co-Authored-By`, etc.) in commits or PRs; use Conventional Commits.
2. Never bypass git hooks (`--no-verify`), force-push `main`, or stage `.env`, keys, or `.db`/`.sock` artifacts.
3. Validate filesystem RPC paths strictly against the project root (block `../` traversal and symlink escapes).

## Gotchas

- `trm-ui` targets Windows native GPU (`GPUI` + DirectX); run `trm-daemon`/`trm-proto` cargo commands in WSL Linux and `trm-ui` cargo builds from Windows (`cargo.exe` or Windows shell).
- From a non-interactive or sandboxed WSL shell, invoke `/mnt/c/Users/scontreras/.cargo/bin/cargo.exe ... </dev/null` (redirecting stdin from `/dev/null` prevents Windows `.exe` binaries from hanging on an open pipe).
- WSL does not pass env vars to Windows processes unless listed in `WSLENV`, so `CARGO_TARGET_DIR=... cargo.exe` is silently ignored; use `--target-dir` with a Windows-disk path.
- Pin exact `gpui` / `gpui-component` versions and upgrade them together; `gpui` is pre-1.0 and ships breaking changes.
