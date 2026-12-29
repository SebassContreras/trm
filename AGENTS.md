<!-- agentry:contracts -->
# trm

Personal high-performance, agent-aware terminal and multi-node orchestrator built in **Rust Edition 2024** (`resolver = "3"`): Windows native GPU client (`trm-ui` on **GPUI 0.3 + `gpui-kit` 1.0**) ↔ WSL2/Linux headless daemon (`trm-daemon`) over redirected `wsl.exe -e trm-daemon connect` stdio pipes bridged to a Unix socket (zero ConPTY). See [ARCHITECTURE.md](ARCHITECTURE.md) for deep design and protocol invariants.

## Commands

- **Test (WSL/Linux crates):** `cargo test -p trm-proto -p trm-daemon -p trm-ctl`
- **E2E (daemon + protocol + CLI):** `cargo test -p trm-daemon -p trm-ctl --test '*'` (single: `cargo test -p trm-daemon --test e2e_hello`)
- **Lint (WSL/Linux crates):** `cargo clippy -p trm-proto -p trm-daemon -p trm-ctl --all-targets -- -D warnings`
- **UI Check / Test / Clippy (Windows native):**
  - `cargo.exe check -p trm-ui --target-dir 'C:\cargo-target\trm'`
  - `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`
  - `cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings`
- **Install, update or relaunch trm (daemon + CLI + UI):** `./scripts/dev-restart.sh` (`--release` for daily use, `--ui` for only the UI, `--reset-db`). It pulls first and stops if there are uncommitted changes; `--no-pull` builds the working tree as it is.
- **Binaries for a remote node:** `cargo build --release --locked --target x86_64-unknown-linux-musl -p trm-daemon -p trm-ctl` (static, so they do not depend on its glibc); copy `trm-daemon` and `trm` to the same folder there.
- **CLI reference (after changing a command):** `TRM_UPDATE_DOCS=1 cargo test -p trm-ctl --test cli_docs`; without the variable it fails if `crates/trm-ctl/README.md` or `skills/trm/SKILL.md` do not match the commands.
- **Dependency hygiene (on-demand):** `cargo machete`
- **Git hooks (once per clone):** `git config core.hooksPath .githooks`

## Workspace Map

- `crates/trm-proto/` — OS-free, UI-free `postcard` wire protocol (`u32` BE length prefix + `Hello` handshake), IDs, limits and RPC types.
- `crates/trm-daemon/` — WSL2/Linux headless daemon: `serve.rs` (socket RPC + `SlowRpc`), `connect.rs` (stdio↔Unix socket bridge), `session.rs` (`openpty`, headless `alacritty_terminal` with 10k scrollback, 4–8 ms batching), `storage.rs` (SQLite, single schema — recreated cleanly on version bump, no migrations), `agents/` (one file per agent: `claude.rs`, `agy.rs`, `opencode.rs`; shared launch, tracking and screen heuristics), `usage.rs` (plan limits of `claude`/`agy`), `cron/`, `files.rs` (project-confined FS + `notify`), `git.rs` (subprocess RPCs), `reaper.rs`, `snapshot.rs`. E2E suites in `crates/trm-daemon/tests/`.
- `crates/trm-ctl/` — CLI binary `trm`; depends **only** on `trm-proto`. `commands/` (one file per group of commands, listed in `commands/mod.rs`) builds on shared modules, so no command does these on its own: `client.rs` (`Conn::request` + `answer!`), `select.rs` (find a pane, tab, project or job), `confirm.rs` (ask before ending or deleting), `output.rs` (all stdout), `report.rs` (what agents send), `error.rs` (exit codes). `README.md` documents every command: its reference is generated, never edited by hand.
- `skills/trm/` — skill that teaches agents of any project to use the `trm` CLI; the user links it into their global skills. Update it with the CLI.
- `crates/trm-ui/` — Windows native GPUI client: `transport.rs`, `client.rs`, pure helpers (`blocks.rs`, `changes.rs`, `palette.rs`, etc.), `theme.rs` (the only file that defines app colors), `icons.rs` (embedded icons), `main.rs` (`TerminalView`, chrome/PTY canvas), and `workbench/` (`DockArea` panels, `controls.rs` shared controls, `floating_panel.rs`, `catalogue.rs`, `layout_math.rs`, `layout_persistence.rs`).

## Skills & Subagents

Both `.agents/` (Antigravity) and `.claude/` (Claude Code) hold independent copies:

| Skill | Owns |
|---|---|
| `planning` | Work before code: epics, vertical slices and backlog refinement, published as GitHub issues (sub-issues with blocked-by links) after the owner approves the plan |
| `refactor` | Non-visual Rust restructuring, splitting monoliths, extracting service/adapter layers, Rust 2024 modernization, `cargo machete` hygiene, measured optimizations |
| `review` | Read-only diff/PR/module review: correctness, security (FS confinement, injection, secrets), KISS/YAGNI, crate boundaries, `unwrap_used`/`expect_used`, service separation |
| `ui-ux` | `trm-ui` design on GPUI 0.3 + `gpui-kit` 1.0: `cx.theme()` tokens, `IconName` / `icon_named!`, responsive `DockArea` & container-width layouts, shared controls, keyboard rules, states, WCAG AA, `#[gpui_kit::test]` |

Subagents: `reviewer` (parallel read-only passes for `review`), `design-engineer` (GPUI UI/UX via `ui-ux`), `explorer` (fast read-only mapping), `debugger` (root-cause diagnosis & minimal fixes), `qa-engineer` (real E2E & `#[gpui_kit::test]` verification).

## Architecture & Performance Invariants

- **Strict crate boundaries:** `trm-proto` is OS/UI-free (`Hello`, `Pong`, `Error` stay first in `ServerMessage` so mismatched binaries still report `VersionMismatch`, while all other variants can be freely changed or removed when bumping `PROTOCOL_VERSION`); `trm-daemon` never depends on `trm-ui`/`gpui`; `trm-ctl` depends only on `trm-proto`; `trm-ui` never depends on `trm-daemon`.
- **No backwards compatibility (testing phase):** `trm` is in active pre-1.0 development. Whenever a feature, format, RPC, config, cron syntax, status shape, or SQLite schema changes, design cleanly for the new model and **delete the old mode completely**. Never add or keep legacy fallbacks, migration shims, deprecated wire variants, serde aliases for old formats, or incremental SQLite migrations (edit the single `SCHEMA` in place and bump `SCHEMA_VERSION` / `PROTOCOL_VERSION`).
- **Zero ConPTY & no TCP port:** `trm-ui` spawns `wsl.exe -e trm-daemon connect` with redirected stdio pipes (no console window); `connect` stdout is protocol-only and bridges to a Unix socket in a `0700` dir (`0600` socket). Validate the `Hello` handshake before parsing frames.
- **Daemon owns VT state & backpressure:** each pane runs a headless `alacritty_terminal` (10k scrollback) in `trm-daemon` with 4–8 ms coalescing and bounded channels. On slow clients, discard queued bytes and resync with a tagged `Snapshot`. Only the daemon VT answers terminal queries. Dropping a client must never kill the child shell; propagate `TIOCSWINSZ` + `SIGWINCH` on resize.
- **Local-first & initial agents:** local Windows↔WSL2 stability comes first; remote daemons over OpenSSH already work (`transport.rs::spawn_ssh`), so transport changes must keep both paths working; first-class agent support is **`agy`**, **`claude`** and **`opencode`**.
- **Agent-config-agnostic integration:** `trm` must never modify user-global agent configuration files (`~/.claude/`, `~/.gemini/antigravity-cli/`, `~/.gemini/config/`, `~/.codex/`, `~/.config/opencode/`). Use read-only inspection, inline per-process settings (`--settings <json>`, `OPENCODE_CLI_CONFIG_CONTENT`), and passive screen heuristics only.
- **Lean VT core + GPUI UI:** keep `alacritty_terminal` grid rendering lean (~8.33 ms / 120 FPS budget); custom UI lives in `gpui-component` panels using `cx.theme()` tokens and `IconName`.

## UI Rules (`trm-ui`)

Load the `ui-ux` skill before changing anything visible; it has the recipes and a panel template.

- **Controls:** use `workbench/controls.rs` first, then a kit component, and a bare `div()` only for layout or when neither fits (say why). Never hand-make buttons, menus, tabs or text fields.
- **Colors:** read `cx.theme()`. A color the kit has no token for is a named constant in `theme.rs`, with its pair added to the contrast test there. VT colors stay in `palette.rs`.
- **Icons:** an `IconName` outside the kit's default set compiles but draws nothing until it is listed in `ExtraIcons` (`icons.rs`).
- **Keyboard:** keys bubble from every panel to `TerminalView::on_key`, which types them into the shell. Every focusable surface needs `panel_root` or `keep_control_keys`, and a test proving that nothing leaks to the shell.
- **Destructive actions:** ask with `confirm_card` inside the panel, not with `AlertDialog` (it takes Enter as "yes" even on Cancel).

## Engineering Criteria

- **Language:** code, comments, docs and commits in English; reply to the user in Spanish.
- **KISS, YAGNI & service layer:** keep views (`workbench/*.rs`, `main.rs`) and RPC dispatch (`serve.rs`) thin, delegating to focused services/adapters. Target cohesive modules under ~400–500 lines, not counting the tests in the same file (known monoliths to split incrementally via `refactor`: `client.rs`, `trm-proto/src/lib.rs`, `main.rs`, `session.rs`, `serve.rs`, `storage.rs`, `centre.rs`, `cron/mod.rs`, `git.rs`, `cron_panel.rs`, `daemons.rs`, `cron_form.rs`, `projects_panel.rs`, `daemon_form.rs`).
- **Dependency-first:** reuse `std` and installed crates (`serde`, `postcard`, `thiserror`, `jiff`, `clap`, `rustix`, `rusqlite`, `alacritty_terminal`, `gpui-kit`) before writing custom helpers.
- **Strict error handling:** workspace lints deny `unwrap_used` and `expect_used`. Propagate typed `thiserror` errors; no silent swallowing or suppressed clippy lints.
- **Testing:** real behavioral/E2E tests (`openpty`, Unix socket, `trm-daemon connect`, drop guards, no bare `sleep` races); use `#[gpui_kit::test]` inside `src/` for `trm-ui` logic/interactions (it is a binary crate, so `crates/trm-ui/tests/` cannot reach its code).
- **Optional Rust architecture tools:** `cargo-bylaw` (boundary rules), `cargo-modules` (visibility leaks), `cargo-deny` (advisories/licenses/duplicates).

## Hard Rules & Stop Conditions

1. No AI attribution trailers (`Co-Authored-By`, etc.); use Conventional Commits.
2. Never bypass git hooks (`--no-verify`), force-push `main`, or stage `.env`, keys, or `.db`/`.sock` artifacts.
3. Validate filesystem RPC paths strictly against the project root (block `../` traversal and symlink escapes).
4. Never modify user-global agent config files (`~/.claude/`, `~/.gemini/antigravity-cli/`, `~/.gemini/config/`, `~/.codex/`, `~/.config/opencode/`) from `trm` code or tools; keep `trm` agent-config-agnostic (read-only + inline `--settings` / screen heuristics only). In Claude Code, `.claude/settings.json` denies its edit tools on those paths; in `~/.claude/` it lists only the configuration, so that Claude can save its memory in `~/.claude/projects/`. Nothing else enforces it.
5. Never add backwards-compatibility layers, legacy fallback parsers, migration banners, deprecated wire variants, or incremental SQLite migrations for old formats/configs/crons/statuses; break cleanly and remove the old mode.
6. Stop and report before writing code if a task requires: Windows ConPTY for local WSL, duplicating protocol types outside `trm-proto`, coupling `trm-daemon` to UI crates, unbounded PTY buffers, or suppressed clippy lints / skipped tests.

## Gotchas

- Never share `target/` between WSL `cargo` and Windows `cargo.exe`; always pass `--target-dir 'C:\cargo-target\trm'` (`CARGO_TARGET_DIR` is ignored without `WSLENV`).
- If `cargo.exe` is not on the WSL `PATH`, call it as `/mnt/c/Users/*/.cargo/bin/cargo.exe`.
- From non-interactive WSL shells, invoke Windows `.exe` binaries with `</dev/null` so they do not hang on stdin.
- While `trm-ui.exe` is open, `cargo.exe build` compiles but fails to replace it (`Acceso denegado`). Never kill the user's app: report it. `dev-restart.sh` closes that window and, without `--ui`, also ends every open shell, so ask before running it.
- `rustfmt` exists only on the Windows side (`rustfmt.exe`) and parts of the crate are not formatted with it: format the lines you change, not whole files.
- Windows↔WSL2 `AF_UNIX` does not work (microsoft/WSL#5961); never attempt it.
- Pin `gpui-kit = "=1.0.0"` and upgrade it as one unit (`gpui` is pre-1.0).
