---
name: trm-cross-os-workflow
description: >-
  Guides cross-OS Rust build, run, and local-socket integration between the
  WSL2/Linux daemon (trm-daemon + trm-proto) and the Windows native GPU client
  (trm-ui with GPUI + gpui-component + alacritty_terminal) without ConPTY. Use
  when building, running, wiring local Windows-to-WSL transport, or verifying
  cross-OS changes in trm. Do not use for PTY framing/backpressure protocol
  details (use trm-pty-proto-e2e), generic visual styling (use ui-ux-craft), or
  planning slices (use planning-execution).
---

# trm Cross-OS Build & Integration Workflow

`trm` splits compilation and runtime across two OS boundaries while sharing `trm-proto`:
- **WSL2 / Linux:** `trm-proto` and `trm-daemon` (`openpty`, Unix socket / loopback, SQLite, `claude`/`agy` adapters).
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
   cargo.exe check -p trm-ui
   cargo.exe clippy -p trm-ui --all-targets -- -D warnings
   cargo.exe run -p trm-ui
   ```
   - Keep `trm-ui`'s Windows `target/` directory separate from WSL's `target/` (e.g. `CARGO_TARGET_DIR=target-win` when invoking `cargo.exe` from WSL) so Linux and Windows build artifacts never thrash each other.
4. **Local Windows ↔ WSL transport (Zero ConPTY):**
   - Connect Windows `trm-ui` directly to WSL `trm-daemon` via local socket (`127.0.0.1:<port>` with loopback-only bind + auth token, or Windows/WSL `AF_UNIX` bridge).
   - Never spawn `wsl.exe` inside Windows ConPTY as the terminal transport.
5. **Cross-OS smoke check before marking UI/transport slices done:**
   - Start `trm-daemon` inside WSL2 listening on the local socket.
   - Launch `trm-ui` via `cargo.exe run -p trm-ui` on Windows.
   - Verify live keyboard input, terminal output, resize, and detach/reattach preserve the running WSL shell.

## Gotchas

- Sharing a single `target/` directory between WSL `cargo` and Windows `cargo.exe` triggers full rebuilds and lock contention; always set `CARGO_TARGET_DIR=target-win` for Windows builds.
- `GPUI` requires native Windows GPU drivers (DirectX); headless WSL tests must target `trm-proto` and `trm-daemon`, never `trm-ui` window creation.
- Bind local TCP fallback strictly to `127.0.0.1` (never `0.0.0.0`) and require a per-daemon session token stored with `0600` permissions.
