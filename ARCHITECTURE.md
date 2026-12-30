# Architecture

## Workspace Crates & Boundaries

```text
  trm-ui (Windows native GPU)          trm-daemon (Linux / WSL2 headless)
  GPUI + gpui-component                openpty + headless VT per pane
  + alacritty_terminal                 + SQLite (layout, cron) + FS RPC
  + stdio client (wsl.exe / ssh.exe)   + claude/agy/opencode adapters + Unix socket
               \                                  /
                \------>    trm-proto    <-------/
                      (OS-free, UI-free framed
                       binary protocol & types)
```

- **`trm-proto`:** shared binary/framed protocol types (PTY byte streams, session/project/pane RPCs, `AgentStatus` events, cron RPCs, filesystem RPCs). **Allowed dependencies:** serialization/framing crates only (`serde`, `postcard`, `bytes`, `thiserror`). Zero OS, PTY, SQLite, SSH, or UI dependencies.
- **`trm-daemon` (Linux/WSL2):** headless PTY manager (`openpty`), headless `alacritty_terminal` state per pane with 10k-line scrollback, 4–8 ms output batcher with bounded backpressure, Unix socket server, `connect` stdio bridge, SQLite persistence (workspaces + cron scheduler in `background` and `persistent_pane` modes), `claude`/`agy` state adapters, and project-scoped filesystem RPC/watcher. **Allowed dependencies:** `trm-proto` + `alacritty_terminal` + Linux/async/SQLite crates. Never depends on `trm-ui` or `gpui`.
- **`trm-ctl` (Linux/WSL2, binary `trm`):** command-line control of panes (`ls`, `open`, `send`, `read`, `wait`, `close`), tabs, projects, scheduled jobs (`cron`), the global template, worktrees and plan limits (`usage`), for people, scripts and external agents, from a normal shell or from inside a pane. `open` starts an agent (with its prompt) or a shell as a column of the caller's tab or in a new tab; windows find the pane in their periodic refresh, without changing the focus. No command starts a stopped pane, because that would resume the agent in it. What ends or deletes something asks first and needs `--yes` without a terminal. Left out on purpose: what only a window has (layout, sizes, pins), what `git`, `ls` and `cat` do, and deleting the folder of a project. **Allowed dependencies:** `trm-proto` + CLI crates only. Never depends on `trm-daemon`, `trm-ui` or `gpui`.
- **`trm-ui` (Windows native GPU):** `GPUI` + `gpui-component` dock layout (project sidebar, tabs, split panes, command palette, Cron Manager, File Manager) wrapping `alacritty_terminal` panes; connects over child-process stdio to the local WSL `trm-daemon` via `wsl.exe` and to remote daemons via `ssh.exe` (or `wsl.exe -e ssh`). **Allowed dependencies:** `trm-proto` + UI/transport crates. Never depends on `trm-daemon` or Linux `openpty`.

## Transport

```text
trm-ui --stdio--> wsl.exe -e trm-daemon connect      --> Unix socket (0600) --> trm-daemon (WSL)
trm-ui --stdio--> ssh.exe <host> trm-daemon connect  --> Unix socket (0600) --> trm-daemon (remote)
```

- `trm-daemon connect` is a thin byte bridge between stdio and the daemon's Unix socket. It starts the daemon if none is running, guarded by a lock so concurrent clients never start two.
- Its stdout carries protocol frames only; logs and errors go to stderr.
- Every connection opens with a versioned `Hello` handshake, because a running daemon can outlive a `trm-ui` upgrade. A mismatch is a typed error, never a silent daemon restart that would kill sessions.

## Terminal State

- `trm-daemon` feeds PTY output to both attached clients and a headless `alacritty_terminal` per pane (10k-line scrollback).
- `Snapshot` is a self-contained VT byte stream generated from that state (scrollback, screen, cursor, modes, alternate screen). Clients feed it to a fresh parser, so `trm-proto` never exposes `alacritty_terminal` types.
- Each snapshot carries the output sequence number it includes, so live output resumes without gaps or duplicates.
- Only the daemon answers terminal queries (cursor position, device attributes). `trm-ui` discards replies from its own parser; otherwise the child process would receive them twice.

## Invariants

- **Zero ConPTY on local WSL:** local sessions always travel between Windows `trm-ui` and WSL `trm-daemon` through redirected `wsl.exe` stdio pipes, never a pseudo-console. The daemon opens no TCP port. Checked via architecture review and E2E transport tests.
- **Bounded PTY backpressure:** every PTY output stream uses bounded buffers/channels and 4–8 ms coalescing frames so noisy agent logs cannot freeze UI rendering or starve sibling panes. A client that falls behind has its queued output discarded and receives a fresh `Snapshot`; output is never dropped without that resync. Checked via burst-output E2E test (Slice 2).
- **FS RPC confinement:** all filesystem RPCs canonicalize and verify target paths stay inside the registered project root. Checked via path-traversal E2E test (Slice 6).
- **Crate isolation:** `cargo check -p trm-proto` must succeed on both Linux and Windows without platform-specific features.

## Decisions

- **Decision:** Decoupled Rust client–daemon (`trm-ui` on Windows GPUI, `trm-daemon` on WSL/Linux, shared `trm-proto`).
  - **Why:** Eliminates Windows ConPTY overhead, keeps sessions alive across UI restarts, and makes multi-node SSH orchestration a transport swap (`ssh.exe` instead of `wsl.exe`) without rewriting PTY logic.
  - **Revisit if:** `GPUI` Windows DirectX stability blocks Slice 0 or Slice 1 rendering for >1 week.
  - **Trade-off:** Cross-OS build/test workflow (WSL + Windows); mitigated by keeping `trm-proto` platform-neutral and running daemon/protocol E2E natively in WSL.
- **Decision:** Child-process stdio transport (`wsl.exe` / `ssh.exe` + `trm-daemon connect`), no TCP and no `russh`.
  - **Why:** Windows↔WSL2 `AF_UNIX` does not work (microsoft/WSL#5961), and loopback TCP needs a port and an auth token. Measured on the dev machine (2026-12-19, 64-byte round trip): stdio p50 0.11 ms / p99 0.24 ms, TCP p50 0.12 ms / p99 0.19 ms. OpenSSH already handles keys, agent, host aliases, and host-key verification.
  - **Passwords and new hosts:** `ssh.exe` has no terminal, so it asks `trm-ui.exe` itself through `SSH_ASKPASS` (`askpass.rs`). The password is stored in the Windows Credential Manager, never in `daemons.json`, and reaches `ssh.exe` in its environment. Password connections use `-F none`, so that a jump host of `~/.ssh/config` cannot receive it. An unknown host key is refused until the user accepts that exact fingerprint in the Daemons panel; `ssh` then keeps it in `known_hosts`.
  - **Revisit if:** Slice 0 finds stdio unreliable for long-lived connections; fall back to `127.0.0.1` + token.
- **Decision:** Daemon-side headless VT instead of a raw-byte scrollback ring buffer.
  - **Why:** Replaying truncated bytes or dropping frames corrupts full-screen TUIs such as `claude`.
  - **Trade-off:** Output is parsed twice (daemon and UI) and each pane holds its grid in daemon memory.
- **Decision:** `postcard` for `trm-proto` serialization.
  - **Why:** Compact and maintained; `bincode` is unmaintained (RUSTSEC-2025-0141).
- **Decision:** Keep the WSL VM alive with `systemd=true` in `/etc/wsl.conf`; no helper process.
  - **Evidence (Slice 0, 2026-12-19):** with systemd enabled, the daemon (started by `connect`, detached with `setsid`) survived 10 minutes with `trm-ui` closed and no other WSL session open: same `boot_id` and same daemon start time at +0, +4 and +10 minutes. Not tested for longer, nor without systemd.
  - **Limits:** `wsl --shutdown`, a Windows reboot, or a WSL update still kill the daemon and its panes; running shells are lost, but the projects, tabs, pane layout and names persist in SQLite (`workspace.db` beside the socket) and each pane's shell is started again, in its project directory, when a client attaches.
  - **Revisit if:** the daemon dies while idle for longer than 10 minutes; then add a hidden `wsl.exe` holder process or a scheduled task.
- **Measured (Slice 0):** a 20+ minute `trm-ui` ↔ `wsl.exe` ↔ `connect` ↔ daemon connection (1200 pings at 1 Hz, debug build) showed RTT 0.46–0.72 ms, no gap above 4 s and no failures. A 92 s Windows suspend/resume (sleep 21:32:35, wake 21:34:07) did not break the connection: the same session kept counting pings, with no reconnect and no error; the WSL VM was paused for the same time and the daemon pid was unchanged. Longer suspends were not tested. Building `trm-ui` with `cargo.exe` from the WSL checkout works: 2 min 4 s cold, 3–7 s incremental.
- **Decision:** Local-first MVP (Epic 1) strictly before multi-node SSH (Epic 2).
  - **Why:** Proves PTY persistence, GPUI rendering, agent awareness, cron, and FS RPC without distributed SSH complexity.
  - **Revisit if:** Remote SSH becomes a hard blocker before local workflows stabilize.
- **Decision:** SQLite embedded inside `trm-daemon` for workspace state and cron scheduler.
  - **Why:** Zero external DB ops, ACID persistence across daemon/UI restarts, single-file local storage.
  - **Revisit if:** Multi-daemon shared state requires external sync (not needed for per-node daemons).

- **Decision (Slice 3b): pane control CLI.**
  - *Who may control panes:* any process of the same user that can open the `0600` socket; no per-pane token. Risk accepted for the MVP: such a process can also answer an approval prompt of `claude`/`agy` in another pane. Slice 4 tracks which panes wait for approval, so a `--no-approve` guard can be added later.
  - *Concurrent writers:* no lock. Each `PtyInput` message is written to the PTY while holding the pane's writer lock, so a message is never interleaved with another (tested with two `trm send` of 100 lines each). `trm send` splits large input into chunks of at most 64 KiB, so atomicity holds per chunk. Humans and agents may interleave between messages.
  - *Crate placement:* a separate `trm-ctl` crate that only depends on `trm-proto`, keeping CLI code out of `trm-daemon`.
  - *Pane identity:* every pane shell gets `TRM_SOCKET`, `TRM_PANE_ID`, `TRM_PANE_NAME` and `TRM_PROJECT`. `trm` finds the daemon through `TRM_SOCKET` and `@self` through `TRM_PANE_ID`.
  - *Reading:* `ReadScreen` renders the pane's headless terminal (plus optional scrollback) as plain text without attaching. `wait --match` polls it every 100 ms; `wait --idle` and `--exit` follow the live stream.
  - *Not done:* logging the origin (pid/pane) of input that did not come from the UI; creating or closing panes from the CLI.

- **Decision (Slice 4 & UX-S13): agent awareness uses structured hooks/statusline with strict screen heuristics as fallback.** When `claude`, `agy`, or `opencode` is launched via `CreatePane.command`, the unified launch adapter (`trm-daemon/src/agents/launch.rs`) injects inline `--settings` hooks/statusline or the OpenCode TUI plugin (`trm-daemon/assets/opencode/tui.ts`), verified by `TRM_SESSION_TOKEN` (`ClientMessage::AgentHook` and `ClientMessage::AgentStatusLine`). Structured telemetry takes precedence (`trm-daemon/src/agents/tracker.rs`), including structured rate-limit reports (`StopFailure` error payloads, `agy` exhausted quota/error states, and OpenCode retry/error status); strict screen heuristics (`trm-daemon/src/agents/screen.rs`, `agents/opencode.rs`) act only as fallback for manually typed agents, agents whose hooks a managed policy blocks (`allowManagedHooksOnly`), interactive prompts not signaled by hooks, and `WaitingSubagents` in `claude`, whose `Stop` hook also fires while background subagents run. `WaitingShells` is the same wait for background commands: Claude's footer counts them, and `agents/shells.rs` leaves out those that listen on a chosen TCP port, because a dev server never ends and would hide the finished turn. `trm-ui` shows the most urgent state per tab and project and raises no desktop notifications (the Windows balloon was removed on purpose: the badges are the only signal).
  - *Claude's permission mode:* its `statusLine` JSON has no mode and no hook fires on Shift+Tab, so the daemon reads the footer (`⏵⏵ auto mode on`), and takes `permission_mode` from the hook payload (`trm hook <event> --stdin`) while a prompt hides the footer.
  - *Claude's conversation to resume:* the hooks report it. If they never run (`allowManagedHooksOnly`), the daemon reads it from `~/.claude/sessions/<pid>.json`, only when its `procStart` matches the live process and its transcript exists.
- **Decision (2026-12-22): OpenCode status comes from a TUI plugin injected per process.**
  - *How:* for `opencode` launched via `CreatePane.command`, the daemon writes its plugin (`trm-daemon/assets/opencode/tui.ts`) next to the socket and loads it through `OPENCODE_CLI_CONFIG_CONTENT`. The user's `cli.json` is only read, because inline arrays replace its `plugins`. The plugin calls `trm hook opencode:<status>` and `trm statusline --agent opencode`, and its state always wins over the screen. OpenCode typed by hand in a shell falls back to the screen heuristic in `trm-daemon/src/agents/opencode.rs`.
  - *Private server:* these panes and OpenCode cron jobs run with `--standalone`. The shared background service would inherit `TRM_SESSION_TOKEN` from the pane that started it, and closing that pane would end it for every other client.
  - *Limit:* the OpenCode TUI has no model or agent flag, so cron jobs take a model or plan mode only in the background (`opencode run`).

- **Decision (2026-12-24): plan limits come only from what the official CLIs give, never from their credentials.** The status bar shows what is left of the 5-hour session of `claude` and `agy`; a card over it lists every limit, the weekly ones included. They belong to the account on the daemon host, not to a pane, so `trm-daemon/src/usage.rs` keeps one reading per agent.
  - *`agy`:* the `quota` field of the JSON it pipes to `trm statusline`. It is not polled: Google's forum answers say that programs calling `agy -p` (`/usage` included) are not supported on consumer plans. Its figures therefore age while no `agy` pane is in use.
  - *`claude`:* `claude -p "/usage" --safe-mode --no-session-persistence --output-format json`, which calls no model, at most every 5 minutes and only while a client asks (`GetAgentUsage`, sent by `trm-ui` with its 3 s sync). Its status line has limits only on some plans, and `allowManagedHooksOnly` in managed settings turns injected status lines off.
  - *Limit:* the answer of `/usage` is text and not a documented format. What cannot be read is left out, so a change shows `—` instead of a wrong figure. The same goes for a limit whose reset time has passed.

- **Decision (Slice 5): the cron scheduler lives in the daemon.** A thread ticks every second and fires enabled jobs whose `next_run` has passed. Schedules are `every <n>s|m|h`, `daily HH:MM` or `weekly <day>[,<day>…] HH:MM` (days `mon`–`sun`), parsed by `trm-proto/src/schedule.rs` for both daemon and UI; `daily` and `weekly` are wall-clock times in the daemon-wide time zone (see the time zone decision below; it started as UTC). A job is a shell command line run in the project root through the login shell, so its `PATH` matches the user's terminal:
  - `background`: no terminal; stderr is merged into stdout, the last 4 KiB of output and the exit code are stored in `cron_runs`; killed after 1 hour; at most one run of a job at a time (an overlapping tick is recorded as `skipped`).
  - `persistent_pane`: a new tab named after the job with one interactive pane, typed the command. Clients find it through `ListTabs`/`ListPanes`, which `trm-ui` polls every 3 s, so panes opened by jobs or by `trm` appear without any push channel.
  - **Commands of a client:** a command of the Commands panel runs like a `background` job, with the same limits, but only its window is told how it ended (`RunCommand`, `CommandFinished`): nothing is stored. It goes on if the window closes, and ends with its project.
  - **Command length:** set by Linux, not by `trm`. A command that travels as an argument (every agent job and every background one) may take almost 128 KiB (`MAX_ARG_STRLEN`); a shell command typed into a pane, 4095 bytes (the terminal's input buffer). The form checks it before closing, so a long prompt is not lost. Covered by `e2e_cron::commands_of_the_longest_length_run_whole_in_both_modes`.
  - **Missed-run policy: skip.** Runs that came due while the daemon was not running are *not* made up. At startup each such job gets one `skipped` entry ("missed: the daemon was not running at the scheduled time") and its next run is computed from the present. Runs still marked `running` when the daemon stopped become `failed` ("interrupted"). Covered by `e2e_cron::runs_missed_while_the_daemon_was_down_are_skipped_not_made_up`.
  - Protocol hygiene: `Hello`, `Pong`, and `Error` keep the first three positions in `ServerMessage` so a client/daemon version mismatch always decodes `VersionMismatch` (frozen by a unit test). All other variants and fields may be freely changed or deleted when bumping `PROTOCOL_VERSION` — no backwards-compatibility shims or deprecated variants are kept while `trm` is in active testing.

- **Decision (Slice 6): filesystem RPC is project-scoped, per-directory and bounded.** `FsList`, `FsRead`, `FsWatch` and `FsUnwatch` take a project id and a path relative to its root; the daemon never accepts a client-chosen absolute path.
  - **Confinement** (`trm-daemon/src/files.rs`): `..`, absolute paths and other non-normal components are refused before touching the disk; the rest is canonicalized (which resolves every symlink) and must still start with the canonical root. Listings show symlinks as links without following them, so one that points outside is harmless until someone opens it, and then it is refused with `PathOutsideProject`. `FsRead` re-checks the file it actually opened through `/proc/self/fd`, closing the swap-after-check window.
  - **Deviation from the issue:** the issue sketched a recursive `FsWatchProject`. Watching a whole project recursively would exhaust inotify watches on trees like `target/` or `.git/`, so watching is per directory: the UI watches the directories it is showing and nothing else, at most `MAX_FS_WATCHES` (64) per connection. Watchers stop when the connection drops.
  - **Backpressure:** `FsChanged` is debounced (150 ms), coalesced (one pending event per watch) and sent with `try_send`; if the connection queue is full the event is dropped, because the client converges the next time it lists. Reads are capped at `MAX_FS_READ` (256 KiB) and listings at `MAX_FS_ENTRIES` (5000, flagged `truncated`). Binary or non-UTF-8 content is reported as `binary` instead of being sent.
  - The UI keeps one `Listing` per open directory and re-lists on `FsChanged`; a previewed file is re-read when its directory changes.

- **Decision (Slice 5b): schedule time zone and source-control view.**
  - **Time zone:** the `HH:MM` of `daily` and `weekly` is read in one daemon-wide IANA zone stored in the `settings` table, defaulting to `Europe/Madrid`; `GetTimezone`/`SetTimezone` read and change it (palette: "Set schedule time zone…", or "change" in the jobs panel). Zones come from `jiff` with its bundled tz database, so the daemon does not depend on the host's `/usr/share/zoneinfo`. A clock time follows daylight saving: a time inside the spring gap runs right after it, one inside the autumn overlap runs once (the first). Changing the zone recomputes the next run of enabled `daily` and `weekly` jobs; `every` intervals keep their rhythm. Per-job zones were left out on purpose: one setting covers the use case.
  - **Source control:** `GitStatus` and `GitDiff` run the system `git` in the project root (`--no-optional-locks`, never prompting) and parse `status --porcelain=v2 -z`; only what git reports is shown (tracked changes plus untracked files, never ignored ones), grouped as staged and working-tree changes like VS Code. A project that is a subdirectory of a repository sees only its own files, with paths relative to it. Diff paths get the same confinement as the filesystem RPC (no `..`, no absolute paths, untracked files must resolve inside the root since git reads them directly). The UI polls while the panel is open (3 s) instead of watching `.git`, which also catches commits and checkouts. Output is capped (`MAX_GIT_CHANGES`, `MAX_GIT_DIFF`) and a capped git process is killed.

- **Decision (UX-S1): closing a tab or pane ends every process started from it.**
  - **Finding them** (`trm-daemon/src/reaper.rs`): each start of a pane puts a unique `TRM_SESSION_TOKEN` in its shell's environment, and the daemon searches `/proc/*/environ` for it; members of the shell's terminal session count too. Process groups miss background jobs and programs that call `setsid`, as Claude Code does for its tools. Programs left in the background on purpose (a `tmux` server) end too: that is the owner's decision.
  - **Ending them:** SIGHUP, 1.5 s of grace, then SIGKILL until a search finds none (3 s limit), through pidfds so a recycled pid is never hit. It runs in the background: `TabClosed`/`PaneClosed` answer at once, and what is still alive at the end is logged and reported with `ProcessesSurvived`.
  - **Limits:** a process that cleared its environment *and* left the session is not found; one of another user (`sudo`) is found only inside the session, and reported as a survivor. `cgroup.kill` would close both gaps but needs a systemd scope per pane; revisit if real leaks appear.
  - A daemon started from inside a pane drops the pane's variables, so closing that pane does not end it.
  - `InspectTab` and `InspectPane` say what closing would end; `trm-ui` asks for confirmation only if that is more than idle shells. Closing the last tab leaves the project selected and empty.
  - A tab ends with its last pane, however that pane ended (Ctrl+D, `exit`, `ClosePane`). No shell is restarted in its place.
  - Pane ids are never reused while the daemon runs, so late news about a closed pane cannot reach a new one.
  - **`persistent_pane` jobs** keep at most 5 tabs: the oldest finished one is closed to make room, and if all are busy the run is recorded as `skipped`. Tabs the user added panes to are not counted or closed.
- **Decision (2026-12-23): input reaches a PTY through a bounded queue and one thread per pane.** Writing to a PTY blocks while its program does not read, and a blocked writer used to freeze the connection, the pane's output and the git monitor. A full queue refuses the input with `InputBlocked`.
- **Decision (2026-12-23): a program that tracks the mouse owns the left button.** `claude` and `opencode` redraw their own text when the wheel turns, so a selection kept by `trm-ui` was lost. Press, drag and release now go to the program, like the wheel, and it copies through OSC 52, accepted only from the focused pane and never answered with the clipboard's contents. Shift+drag still selects in `trm-ui`.
- **Development daemon:** `TRM_WSL_SOCKET` makes `trm-ui` use another daemon socket (with its own workspace beside it), so protocol changes can be tried without ending the shells of the daily daemon.
