# trm

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)
[![Guardrails](https://github.com/SebassContreras/trm/actions/workflows/guardrails.yml/badge.svg)](https://github.com/SebassContreras/trm/actions/workflows/guardrails.yml)

High-performance, agent-aware terminal and multi-node orchestrator built in Rust (`GPUI` + headless Linux/WSL2 daemon).

## Highlights

- **Zero-ConPTY architecture:** native Windows GPU client (`trm-ui`) talks to a headless Linux/WSL2 daemon (`trm-daemon`) over redirected stdio pipes — sessions survive UI restarts.
- **Agent-aware:** first-class tracking and launchers for `claude`, `agy`, and `opencode` without modifying your global agent config files.
- **Scriptable CLI (`trm`):** open panes, send input, wait for agents, read screens, manage worktrees, templates, and cron jobs from any shell.
- **Multi-node over SSH:** connect to remote Linux daemons over OpenSSH with the same UI and protocol.

> **Platform status:** `trm-daemon` and `trm` run natively on Linux/WSL2; `trm-ui` currently builds for Windows (native Linux UI is planned).

## Installation

### Prerequisites

- **WSL2** (Linux) with `systemd=true` in `/etc/wsl.conf`
- **Rust toolchain** (Edition 2024) installed on **both** WSL2 (`cargo`) and Windows (`cargo.exe`)

### Quick Install (Windows + WSL2)

Run inside your WSL2 terminal:

```bash
git clone https://github.com/SebassContreras/trm.git
cd trm
./scripts/dev-restart.sh --release
```

This installs `trm-daemon` and `trm` into your WSL2 Cargo bin directory, builds `trm-ui.exe` in release mode (`C:\cargo-target\trm\release\trm-ui.exe`), and launches the app.

To update later, run the same command: it pulls the latest changes first, and stops if you have uncommitted ones (`--no-pull` skips both).

<details>
<summary>Manual install (step by step)</summary>

```bash
# 1. Install daemon and CLI in WSL2
cargo install --locked --path crates/trm-daemon
cargo install --locked --path crates/trm-ctl

# 2. Build the Windows UI (keep its target dir on Windows, never share with WSL)
cargo.exe build --release --locked -p trm-ui --target-dir 'C:\cargo-target\trm'
```

Launch `C:\cargo-target\trm\release\trm-ui.exe`. It spawns `trm-daemon` automatically on startup.

</details>

### Remote Linux Nodes (Optional)

Build static binaries and copy both `trm-daemon` and `trm` to the same directory on the remote host:

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl -p trm-daemon -p trm-ctl
```

## Quick Start

Once `trm` is running, control panes and agents from any terminal or inside a pane:

```bash
trm ls                                              # list panes and agent status
trm open claude "Review the latest diff" --name rev # launch an agent in a new pane
trm wait rev --agent --timeout 600                  # wait until it finishes or needs input
trm read rev --scrollback 100                       # read its output
```

See the full CLI reference in [crates/trm-ctl/README.md](./crates/trm-ctl/README.md) and the system design in [ARCHITECTURE.md](./ARCHITECTURE.md).

## Contributing

Contributions are welcome through **Issues** and **Pull Requests** (direct pushes to `main` are restricted). Please read [CONTRIBUTING.md](./CONTRIBUTING.md) before opening a PR.

## License

Licensed under the [Apache License, Version 2.0](./LICENSE).

You may freely use, modify, and distribute this software for both **non-commercial and commercial** purposes, provided that you retain the copyright notice, license text, and source attribution in [NOTICE](./NOTICE).
