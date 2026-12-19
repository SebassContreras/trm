# trm

Personal high-performance, agent-aware terminal and multi-node orchestrator built in **Rust**.

## Architecture

Decoupled client–daemon architecture designed for zero-ConPTY overhead on local WSL and multi-computer orchestration over SSH:

- **`trm-proto`** *(planned crate)*: Shared binary/framed protocol definitions for PTY byte streams, agent state events (`agy`, `claude`), file operations, and cron/task RPCs.
- **`trm-daemon`** *(planned crate, Linux/WSL)*: Headless background daemon managing persistent PTYs (`openpty`), project/workspace grouping, `agy`/`claude` lifecycle tracking, SQLite-backed cron scheduler (background fire-and-forget vs persistent pane), and filesystem RPC.
- **`trm-ui`** *(planned crate, Windows native GPU)*: Desktop client built with **`GPUI` + `gpui-component` + `alacritty_terminal`** (DirectX GPU rendering). Standard fast VT terminal panes surrounded by customizable panels (tabs, project/node switcher, cron scheduler, file manager).

## Scope & Priorities

- **Local-first delivery:** Build and verify everything locally (Windows `trm-ui` <-> WSL `trm-daemon` over local socket) before enabling remote multi-node SSH (`russh`).
- **Initial agent support:** First-class integration only for **`agy`** (Antigravity CLI) and **`claude`** (Claude Code).
- **Performance rules:**
  - Never route local WSL sessions through Windows ConPTY.
  - Batch/coalesce PTY output in the daemon (e.g., 4–8 ms windows) with backpressure so high-throughput agent logs never block UI frames or other panes.
  - Keep terminal VT rendering standard and fast; custom UI/UX lives around the terminal grid.

## Code & Git Rules

- Write all code, comments, and identifiers in English.
- Never add `Co-Authored-By` lines to git commits.
- Keep functions small, single-purpose, and avoid duplicating logic across crates.
- Once Cargo workspace is initialized, verify changes with `cargo check --workspace`, `cargo test --workspace`, and `cargo clippy --workspace`.
