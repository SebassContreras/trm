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

### Remote `trm-ui` over Tailscale SSH (Optional)

Connect a second computer running `trm-ui` to your main WSL2 or Linux `trm-daemon` without opening any public TCP ports:

1. **Install Tailscale `>= 1.104.4`** on both machines (includes the fixes for TS-2026-005, TS-2026-009, and TS-2026-014..017).
2. On the host running `trm-daemon` (WSL2 or Linux), enable Tailscale SSH with an `accept` rule in your tailnet ACLs:
   ```bash
   sudo tailscale up --ssh
   ```
   > **Note:** Tailscale SSH `action: "check"` (interactive browser re-authentication) is not supported because `trm-ui` disables keyboard-interactive SSH prompts; use `action: "accept"`.
3. On the second computer, open the **Daemons** panel in `trm-ui`, add a daemon, and fill in:
   - **Where does trm-daemon run?** `Another computer`
   - **Address:** `<host>.<tailnet>.ts.net` (MagicDNS name or Tailscale IP)
   - **How do you sign in there?** `SSH key` (OpenSSH tries `none` auth first, which Tailscale SSH accepts automatically without requiring an SSH key or password)
   - **User (optional):** `<linux-user>`
   - **Use the keys and `~/.ssh/config` of WSL…:** leave unchecked to use Windows `ssh.exe` (prompts to trust the host key on first connect). Check it only if Tailscale runs exclusively inside WSL on the second computer, and run `ssh <linux-user>@<host>.<tailnet>.ts.net` once in WSL first to record the host key.
   - **Advanced → WSL distro there:** leave empty when Tailscale SSH runs directly inside WSL2/Linux; set it only when connecting to Windows OpenSSH Server on the remote PC.
   - **Advanced → Daemon binary:** leave as `trm-daemon` (searched in `~/.cargo/bin` and `~/.local/bin`) or set an explicit path.

> **Multi-window resize note:** `trm-daemon` shares one PTY size (`TIOCSWINSZ`) among attached `trm-ui` clients, so two `trm-ui` windows attached to the same pane will resize each other. The mobile PWA (`trm-web`) never attaches to a PTY and never resizes panes.

### Mobile PWA over Tailscale Serve (Optional)

Monitor panes, chat with agents, approve prompts, run commands, and receive lock-screen Web Push alerts from your phone over your private tailnet (zero TCP ports exposed):

```bash
# 1. Build the mobile frontend (embedded into trm-web) and install trm-web
npm --prefix web ci
npm --prefix web run build
cargo install --locked --path crates/trm-web

# 2. Start trm-web on its private Unix socket (~/.local/state/trm/web.sock)
trm-web --owner <your-tailscale-login>

# 3. Expose the Unix socket privately over HTTPS via Tailscale Serve (Tailscale >= 1.104.4)
sudo tailscale serve --bg unix:/home/<linux-user>/.local/state/trm/web.sock
```

Open `https://<host>.<tailnet>.ts.net` on your phone. On iOS/iPadOS, add the site to your Home Screen first so lock-screen Web Push can be enabled in **Settings**.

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
