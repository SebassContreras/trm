# trm — Implementation Plan (Local-First)

> Living roadmap for `trm`. Every phase is a verifiable vertical slice. **Do not start Phase 5 (multi-node SSH) until Phases 0–4 work reliably in local Windows <-> WSL.**

---

## Locked Technical Decisions

- **Language:** Rust (both daemon and UI).
- **UI Stack (Windows):** `GPUI` + `gpui-component` + `alacritty_terminal`.
- **Local Transport (Windows <-> WSL):** Direct local socket (`AF_UNIX` / `127.0.0.1`), bypassing Windows ConPTY.
- **Remote Transport (Phase 5):** SSH tunnel (`russh`) forwarding the remote daemon Unix socket.
- **Supported Agents (initial):** `agy` (Antigravity CLI) and `claude` (Claude Code).
- **Persistence & Scheduler:** SQLite inside `trm-daemon`.

---

## Phase 0 — Workspace & Toolchain Smoke Check

- [ ] Initialize Cargo workspace (`trm-proto`, `trm-daemon`, `trm-ui`).
- [ ] Verify `trm-daemon` compiles and runs natively inside WSL2.
- [ ] Verify `trm-ui` (`GPUI` + `gpui-component` + `alacritty_terminal`) compiles and opens a blank GPU window on Windows.
- **Done when:** Both binaries build cleanly (`cargo check --workspace`) and `trm-ui` renders a 60+ fps window on Windows.

## Phase 1 — Persistent Local WSL Daemon (Headless PTY Core)

- [ ] Implement `trm-daemon` session manager: projects/workspaces -> tabs/panes backed by Linux `openpty`.
- [ ] Implement scrollback ring buffer per pane (e.g., last 10,000 lines) so reconnecting restores terminal state.
- [ ] Implement local socket server + `trm-proto` framing (create/list/attach/detach/resize/input/output with 4–8 ms output batching).
- [ ] Add a minimal CLI test client (or `trm-daemon ctl`) to verify detaching/reattaching keeps `bash`/`claude`/`agy` alive.
- **Done when:** Killing the client does not kill running processes in WSL, and reattaching restores output and resize works cleanly.

## Phase 2 — `GPUI` Terminal Window + Project/Tab Layout

- [ ] Connect `trm-ui` on Windows to local `trm-daemon` in WSL.
- [ ] Render live `alacritty_terminal` grid inside `GPUI` with keyboard input, copy/paste, and synchronized resize.
- [ ] Build `gpui-component` dock layout around the terminal: project sidebar, tabs, split panes, and command palette.
- **Done when:** You can open 3+ parallel `agy`/`claude` panes across projects, close `trm-ui`, reopen it, and resume seamlessly with zero ConPTY lag.

## Phase 3 — `agy` & `claude` Agent Awareness

- [ ] Add dedicated adapters/hooks in `trm-daemon` for `claude` (native hooks/session state) and `agy` (CLI/session state) + PTY idle heuristics.
- [ ] Stream structured agent status events (`working`, `waiting_approval`, `idle`, `done`) over `trm-proto`.
- [ ] Display live status badges and desktop notifications in `trm-ui` sidebar/tabs.
- **Done when:** A blocked agent awaiting approval in any project/pane is immediately visible in the `trm-ui` sidebar.

## Phase 4 — Cron Scheduler (2 Modes) & File Manager

- [ ] Add SQLite-backed cron scheduler inside `trm-daemon` with two execution modes:
  - **Background (fire-and-forget):** Runs `agy`/`claude` non-interactively, stores exit status and summary/log in SQLite, notifies `trm-ui`.
  - **Persistent pane:** Spawns a real interactive pane inside the target project so the user can inspect and continue the session later.
- [ ] Add filesystem RPC endpoints in `trm-daemon` (list/read/watch project tree).
- [ ] Build the `trm-ui` Cron Manager panel (create/toggle/inspect runs) and File Manager panel around the terminal.
- **Done when:** Scheduled tasks can be created from `trm-ui`, run even when `trm-ui` is closed, and show up either as a completed log or a live pane.

## Phase 5 — Multi-Daemon Orchestration over SSH

- [ ] Add node registry in `trm-ui` (local WSL + remote SSH hosts via `~/.ssh/config`).
- [ ] Implement `russh` tunnel in `trm-ui` forwarding the remote `trm-daemon` Unix socket (auto-starting remote daemon if needed).
- [ ] Add node switcher in `trm-ui` to inspect/control projects, panes, files, and crons across multiple machines from one window.
- **Done when:** One `trm-ui` window manages local WSL and at least one remote Linux/WSL machine simultaneously.
