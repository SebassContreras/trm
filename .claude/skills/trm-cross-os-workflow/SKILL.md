---
name: trm-cross-os-workflow
description: >-
  Guides cross-OS Rust build, run, and stdio-transport integration between the
  WSL2/Linux daemon (trm-daemon + trm-proto) and the Windows native GPU client
  (trm-ui with GPUI + gpui-component + alacritty_terminal) without ConPTY. Use
  when building, running, wiring local Windows-to-WSL transport, or verifying
  cross-OS changes in trm. Do not use for PTY framing/backpressure protocol
  details (use trm-pty-proto-e2e), generic visual styling (use ui-ux-craft), or
  planning slices (use planning-execution).
---

# trm Cross-OS Build & Integration Workflow

`trm` splits compilation and runtime across two OS boundaries while sharing `trm-proto`:
- **WSL2 / Linux:** `trm-proto` and `trm-daemon` (`openpty`, headless VT, Unix socket, `connect` bridge, SQLite, `claude`/`agy` adapters).
- **Windows native (DirectX GPU):** `trm-ui` (`GPUI` + `gpui-component` + `alacritty_terminal`).

## Build & Check Rules

1. **Always verify `trm-proto` stays platform-neutral:**
   ```bash
   cargo check -p trm-proto
   ```
   Never introduce `#[cfg(unix)]`-only or Windows-only types into public `trm-proto` message schemas.
2. **Build and test Linux/WSL crates inside WSL:**
   ```bash
   cargo check -p trm-proto -p trm-daemon
   cargo test -p trm-proto -p trm-daemon
   cargo clippy -p trm-proto -p trm-daemon --all-targets -- -D warnings
   ```
3. **Build and run `trm-ui` with the Windows toolchain (never cross-compile GPUI inside WSL Linux):**
   ```bash
   cargo.exe check -p trm-ui --target-dir 'C:\cargo-target\trm'
   cargo.exe clippy -p trm-ui --all-targets --target-dir 'C:\cargo-target\trm' -- -D warnings
   cargo.exe run -p trm-ui --target-dir 'C:\cargo-target\trm'
   ```
   - Always pass `--target-dir` with a Windows-disk path: it keeps Linux and Windows artifacts apart and avoids building over the slow WSL file share.
4. **Local Windows ↔ WSL transport (Zero ConPTY):**
   - `trm-ui` spawns `wsl.exe -e trm-daemon connect` with redirected stdin/stdout/stderr and no console window; `connect` bridges to the daemon's Unix socket and starts the daemon if needed.
   - Keep `connect` stdout protocol-only. `wsl.exe` can print its own errors, so validate the `Hello` handshake before parsing frames.
   - Never spawn `wsl.exe` inside Windows ConPTY as the terminal transport.
5. **Cross-OS smoke check before marking UI/transport slices done:**
   - Install `trm-daemon` in WSL2 where `wsl.exe -e` can find it, or configure its absolute path (`-e` does not run a login shell).
   - Launch `trm-ui` on Windows with the `cargo.exe run` command above.
   - Verify live keyboard input, terminal output, resize, and detach/reattach preserve the running WSL shell.

## Gotchas

- Sharing a single `target/` directory between WSL `cargo` and Windows `cargo.exe` triggers full rebuilds and lock contention; always use `--target-dir` for Windows builds. `CARGO_TARGET_DIR=... cargo.exe` does nothing from WSL unless `WSLENV` lists the variable.
- `GPUI` requires native Windows GPU drivers (DirectX); headless WSL tests must target `trm-proto` and `trm-daemon`, never `trm-ui` window creation.
- Windows↔WSL2 `AF_UNIX` does not work (microsoft/WSL#5961); do not attempt it.
- The daemon opens no TCP port. Its Unix socket lives in a `0700` directory with `0600` permissions.
- A running daemon may not keep the WSL VM alive once every `wsl.exe` session exits; use the mechanism recorded in `ARCHITECTURE.md`.
