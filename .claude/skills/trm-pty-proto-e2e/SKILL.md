---
name: trm-pty-proto-e2e
description: >-
  Defines trm-proto binary framing, PTY 4-8 ms output batching with bounded
  backpressure, daemon-side VT snapshot invariants, and real headless openpty +
  socket E2E test patterns for trm-daemon. Use when designing or modifying
  trm-proto messages, PTY I/O loops, scrollback/reattach, or writing daemon E2E
  tests in trm. Do not use for Windows GPUI layout/builds (use
  trm-cross-os-workflow or ui-ux-craft) or generic unit test guidance (use
  testing-qa).
---

# trm Protocol, PTY Backpressure & Headless E2E

Keeps `trm-daemon` fast under heavy `claude`/`agy` output bursts and ensures every slice is verified by real end-to-end PTY + socket tests from Slice 1.

## Protocol & PTY Invariants

1. **Framed binary messages in `trm-proto`:**
   - Length-prefixed frames (`u32` big-endian payload length + versioned `postcard` enum payload) with an explicit max frame cap (e.g. 1–4 MiB) to reject malformed/oversized frames cleanly.
   - Open every connection with a versioned `Hello`; reject mismatches with a typed error.
   - Separate control RPCs (`CreateSession`, `Attach`, `Detach`, `Resize`, `AgentStatus`, `Cron*`, `Fs*`) from raw `PtyInput`/`PtyOutput` byte frames.
2. **4–8 ms output coalescing & bounded backpressure:**
   - Read PTY output in a dedicated async/OS reader task per pane and batch bytes over a 4–8 ms window (or flush immediately at a chunk cap such as 32–64 KiB).
   - Push batched frames through **bounded channels** per attached client; if a slow client lags, discard its queued output and send a fresh `Snapshot` rather than blocking the PTY reader or sibling panes. Never drop output without that resync: it corrupts VT state.
3. **Daemon-side VT state & persistence:**
   - Feed each pane's output to a headless `alacritty_terminal` inside `trm-daemon` (10,000-line scrollback). Never replay a raw-byte ring buffer: truncation can cut escape sequences and breaks TUIs.
   - `Snapshot` is a self-contained VT byte stream built from that state, tagged with the output sequence number it includes.
   - Only the daemon's VT answers terminal queries; `trm-ui` discards its own parser's replies.
   - On `Attach`/`Reattach`, send the `Snapshot` and current PTY dimensions before streaming live frames; dropping a client connection must **never** send `SIGHUP`/kill the child shell.

## Real Headless E2E Pattern (No Mock PTYs)

Every slice touching `trm-proto` or `trm-daemon` must include an integration/E2E test under `crates/trm-daemon/tests/` that exercises the real stack:
1. Spawn `trm-daemon` in-process or as a child binary bound to a `tempdir` socket path and temporary SQLite file.
2. Connect a real protocol test client over that socket, and cover the `trm-daemon connect` stdio bridge in at least one test (no mocked channels bypassing framing).
3. Drive real commands through Linux `openpty` (e.g. `echo trm-e2e-ok`, `seq 1 50000` for burst backpressure, detach + reconnect to confirm process survival and scrollback restoration).
4. Assert deterministic outcomes with explicit timeouts (no bare `sleep` races—wait on expected output markers) and clean up child processes on drop.

## Gotchas

- Never use unbounded `mpsc::unbounded_channel` for PTY output; a verbose build log will spike memory and starve other panes.
- Always propagate `TIOCSWINSZ` resize ioctl to the PTY master before/with `SIGWINCH` so `claude`/`agy` TUI layouts stay aligned.
- Guard all tests with a drop guard that kills spawned shells/daemons so failed E2E runs never leak orphan processes in WSL.
