**Goal:** find text in a pane's scrollback and jump to it, from the UI and from the `trm` CLI.

**Current state**
- `crates/trm-daemon/src/session.rs:231` renders screen and scrollback as text (`screen_text`); `crates/trm-daemon/src/serve.rs:840` serves it as `ReadScreen`.
- `crates/trm-ctl/src/main.rs:285` already polls that text for `wait --match`. No search exists in the UI.

**Approach:** search in the daemon, which owns the full 10k-line state, and return bounded matches. Searching in the UI loses: `trm` could not reuse it.

**Epic: Search in Pane Scrollback** (tag `FIND`)
1. FIND-S1 (Tracer Bullet): `trm find` prints the matches of a pane — `AFK`, no blockers. Layers: `SearchPane` in `trm-proto`, `session.rs`, `serve.rs`, `trm-ctl`. Accept: matches carry line and column, capped with a truncated flag. Verify: `cargo test -p trm-ctl --test e2e_control`.
2. FIND-S2: search bar in the focused pane, with next and previous — `HITL`, blocked by FIND-S1. Layers: `client.rs`, `main.rs`, `keymap.rs`. Accept: Enter jumps to the next match and no key reaches the shell. Verify: `cargo.exe test -p trm-ui --target-dir 'C:\cargo-target\trm'`.
3. FIND-S3 (optional): regular expressions — `AFK`, blocked by FIND-S1. Layers: `session.rs`, `trm-ctl`. Accept: an invalid pattern is a typed error. Verify: `cargo test -p trm-ctl --test e2e_control`.

**Risks:** FIND-S1 bumps the protocol, so installing it restarts the daemon and ends running shells. A search over 10k lines must not delay PTY output: measure it in FIND-S1.

**Out of scope:** search across panes or projects.

**Open questions:** none. Assumed: case-insensitive by default.

**Publish?** 1 epic and 3 sub-issues in GitHub, with these titles and links.
