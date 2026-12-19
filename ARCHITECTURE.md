# Architecture

## Workspace Crates & Boundaries

```text
  trm-ui (Windows native GPU)          trm-daemon (Linux / WSL2 headless)
  GPUI + gpui-component                openpty + scrollback ring buffer
  + alacritty_terminal                 + SQLite (layout, cron) + FS RPC
  + transport client (local / russh)   + claude/agy adapters + socket server
               \                                  /
                \------>    trm-proto    <-------/
                      (OS-free, UI-free framed
                       binary protocol & types)
```

- **`trm-proto`:** shared binary/framed protocol types (PTY byte streams, session/project/pane RPCs, `AgentStatus` events, cron RPCs, filesystem RPCs). **Allowed dependencies:** serialization/framing crates only (`serde`, `bincode`/`postcard`/`bytes`, `thiserror`). Zero OS, PTY, SQLite, SSH, or UI dependencies.
- **`trm-daemon` (Linux/WSL2):** headless PTY manager (`openpty`), 10k-line scrollback ring buffer, 4–8 ms output batcher with bounded backpressure, local socket server, SQLite persistence (workspaces + cron scheduler in `background` and `persistent_pane` modes), `claude`/`agy` state adapters, and project-scoped filesystem RPC/watcher. **Allowed dependencies:** `trm-proto` + Linux/async/SQLite crates. Never depends on `trm-ui` or `gpui`.
- **`trm-ui` (Windows native GPU):** `GPUI` + `gpui-component` dock layout (project sidebar, tabs, split panes, command palette, Cron Manager, File Manager) wrapping `alacritty_terminal` panes; connects to local WSL `trm-daemon` (Epic 1) and remote daemons over `russh` Unix-socket forwarding (Epic 2). **Allowed dependencies:** `trm-proto` + UI/transport crates. Never depends on `trm-daemon` or Linux `openpty`.

## Invariants

- **Zero ConPTY on local WSL:** local sessions always travel directly between Windows `trm-ui` and WSL `trm-daemon` via local socket (`AF_UNIX` / `127.0.0.1`). Checked via architecture review and E2E transport tests.
- **Bounded PTY backpressure:** every PTY output stream uses bounded buffers/channels and 4–8 ms coalescing frames so noisy agent logs cannot freeze UI rendering or starve sibling panes. Checked via burst-output E2E test (Slice 2).
- **FS RPC confinement:** all filesystem RPCs canonicalize and verify target paths stay inside the registered project root. Checked via path-traversal E2E test (Slice 6).
- **Crate isolation:** `cargo check -p trm-proto` must succeed on both Linux and Windows without platform-specific features.

## Decisions

- **Decision:** Decoupled Rust client–daemon (`trm-ui` on Windows GPUI, `trm-daemon` on WSL/Linux, shared `trm-proto`).
  - **Why:** Eliminates Windows ConPTY overhead, keeps sessions alive across UI restarts, and makes multi-node SSH orchestration a transport swap (`russh`) without rewriting PTY logic.
  - **Revisit if:** `GPUI` Windows DirectX stability blocks Slice 1 rendering for >1 week.
  - **Trade-off:** Cross-OS build/test workflow (WSL + Windows); mitigated by keeping `trm-proto` platform-neutral and running daemon/protocol E2E natively in WSL.
- **Decision:** Local-first MVP (Epic 1) strictly before multi-node SSH (Epic 2).
  - **Why:** Proves PTY persistence, GPUI rendering, agent awareness, cron, and FS RPC without distributed SSH complexity.
  - **Revisit if:** Remote SSH becomes a hard blocker before local workflows stabilize.
- **Decision:** SQLite embedded inside `trm-daemon` for workspace state and cron scheduler.
  - **Why:** Zero external DB ops, ACID persistence across daemon/UI restarts, single-file local storage.
  - **Revisit if:** Multi-daemon shared state requires external sync (not needed for per-node daemons).
