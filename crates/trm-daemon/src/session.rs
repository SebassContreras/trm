//! One shell session: a PTY, its child process, and a headless terminal emulator that is fed
//! every output byte so the daemon always knows the real screen state.
//!
//! Output flows `PTY master -> pump thread -> (emulator, subscribers)`. The pump coalesces
//! output into 4-8 ms batches. Each subscriber has a bounded queue and the pump never waits on
//! it: a client whose queue is full is marked lagging, gets no further output, and is sent a
//! fresh `Snapshot` as soon as its queue has room. Daemon memory therefore stays bounded and a
//! stalled client cannot slow the shell, the emulator or any other client.
//!
//! Input flows `(clients, emulator replies) -> bounded queue -> input thread -> PTY master`.
//! Writing to a PTY blocks while its program is not reading, so only that thread ever does it.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::Dimensions,
    index::{Column, Line},
    term::{Config, Term, TermMode},
    vte::ansi::Processor,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    process::{Signal, kill_process_group},
    termios::{Winsize, tcgetpgrp, tcsetwinsize},
};
use trm_proto::{
    AgentCronCommand, AgentFeedItem, AgentKind, AgentStatus, CronCommand, CronMode,
    CronPermission, MAX_CRON_COMMAND_LEN, MAX_PTY_CHUNK, MAX_SCREEN_HISTORY, MAX_SNAPSHOT_LEN,
    MAX_TERMINAL_DIMENSION, PaneGitInfo, PaneInfo, PendingApproval, Placement, ProcessInfo,
    ProcessState, ProjectId, ProtocolError, ServerMessage, SessionId, TabId, TabInfo, UsageGroup,
    agent::normalize_effort,
};

use crate::{
    agents::{
        self, Tracker,
        launch::{self, restart_command},
        opencode,
    },
    cron::unix_now,
    git,
    reaper::{self, Marker},
    snapshot,
    storage::{PaneRecord, Store},
    usage::UsageBook,
};

/// Interval between daemon-wide deduplicated git status checks for subscribed panes.
const GIT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Output arriving within this window during a sustained burst is sent as one batch.
const BATCH_WINDOW: Duration = Duration::from_millis(6);

/// Quiet gap after which the next output is treated as an interactive response (keystroke
/// echo or TUI cursor update) and flushed immediately instead of waiting for `BATCH_WINDOW`.
const INTERACTIVE_IDLE: Duration = Duration::from_millis(12);

/// Number of consecutive small batches flushed immediately before switching to `BATCH_WINDOW`
/// coalescing. Allowing two lets TUIs that wrap updates in synchronized-output markers flush
/// both writes without waiting while sustained streams coalesce promptly.
const INTERACTIVE_BURST_BATCHES: u32 = 2;

/// A single read at or above this size immediately enters burst coalescing on the next read.
const BURST_BYTES_THRESHOLD: usize = 4 * 1024;

/// How long the pump sleeps when the shell is silent before it retries lagging clients.
const IDLE_TICK: Duration = Duration::from_millis(100);

/// How often a busy pane is checked for agent state changes; a quiet one is checked on every
/// idle tick.
const AGENT_POLL: Duration = Duration::from_millis(250);

/// Messages (of at most `MAX_PTY_CHUNK` bytes) that may wait for a program that is not reading
/// its input. Further ones are refused with `InputBlocked`.
const INPUT_QUEUE: usize = 256;

/// Scrollback kept by the daemon's emulator, and therefore restored on reattach.
const SCROLLBACK_LINES: usize = 10_000;

/// Size of a shell restarted for a pane before any client has told its real size.
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking pump or handler must not make the whole daemon unusable.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the newest screen lines whose total UTF-8 byte length fits within `max_bytes`.
fn cap_screen_tail_bytes(lines: Vec<String>, max_bytes: usize) -> Vec<String> {
    let mut kept_bytes = 0usize;
    let mut keep_from = lines.len();
    for (idx, line) in lines.iter().enumerate().rev() {
        let cost = line.len().saturating_add(8);
        if kept_bytes.saturating_add(cost) > max_bytes && keep_from < lines.len() {
            break;
        }
        kept_bytes = kept_bytes.saturating_add(cost);
        keep_from = idx;
    }
    if keep_from == 0 {
        lines
    } else {
        lines.into_iter().skip(keep_from).collect()
    }
}

struct Subscriber {
    connection: u64,
    queue: SyncSender<ServerMessage>,
    /// Output was dropped for this client; it only receives a `Snapshot` until it catches up.
    lagging: bool,
}

/// The emulator, the batch counter and the parser state, always changed together.
struct Emulator {
    term: Term<PtyReplies>,
    processor: Processor,
    /// Number of the last output batch applied to `term`.
    seq: u64,
}

struct TermSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// The way into a pane's PTY. Sending never blocks, and messages are never interleaved.
#[derive(Clone)]
struct PtyInput {
    queue: SyncSender<Vec<u8>>,
}

impl PtyInput {
    /// Starts the thread that writes to `master`. It ends with the shell or with the last
    /// `PtyInput`.
    fn start(master: File) -> io::Result<Self> {
        // The kernel does not wake a write blocked on a PTY whose program ends, but it does
        // wake `poll`.
        let flags = fcntl_getfl(&master)?;
        fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
        let (queue, pending) = sync_channel::<Vec<u8>>(INPUT_QUEUE);
        thread::spawn(move || {
            for data in pending {
                // It only fails once the shell is gone, which closes the queue.
                if write_when_ready(&master, &data).is_err() {
                    return;
                }
            }
        });
        Ok(Self { queue })
    }

    fn send(&self, data: &[u8]) -> Result<(), TrySendError<()>> {
        self.queue.try_send(data.to_vec()).map_err(|e| match e {
            TrySendError::Full(_) => TrySendError::Full(()),
            TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
        })
    }
}

/// Writes all of `data`, waiting while the program does not read. Fails if it is gone.
fn write_when_ready(mut master: &File, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match master.write(data) {
            Ok(written) => data = &data[written..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::new(&master, PollFlags::OUT)];
                match poll(&mut fds, None) {
                    Ok(_) if fds[0].revents().contains(PollFlags::HUP) => {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                    Ok(_) | Err(rustix::io::Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Answers the terminal queries the emulator receives (cursor position, device attributes, ...)
/// by writing the reply to the PTY. The daemon is the only place that answers them; clients
/// must discard the replies of their own parsers or the shell would see every reply twice.
///
/// Titles, bells, clipboard and color-change events are presentation concerns and are ignored
/// here. OSC color queries and pixel-size queries are not answered yet.
#[derive(Clone)]
struct PtyReplies {
    input: PtyInput,
}

impl EventListener for PtyReplies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(reply) = event
            && let Err(e) = self.input.send(reply.as_bytes())
        {
            eprintln!("trm-daemon: cannot send a terminal reply to the PTY: {e}");
        }
    }
}

/// Maximum grace period to suppress an identical fingerprint while Claude redraws after remote
/// approval, so an identical re-prompt shortly afterward is never permanently hidden.
const APPROVAL_REDRAW_GRACE: Duration = Duration::from_secs(3);

/// Tracked live approval dialog state for one running session.
#[derive(Default)]
struct ApprovalState {
    active: Option<PendingApproval>,
    /// Fingerprint + timestamp already answered remotely while the TUI redraws to clear the dialog.
    answered: Option<(String, Instant)>,
}

pub struct Session {
    id: SessionId,
    /// Initial working directory used when this pane's shell was spawned.
    root: String,
    /// Recognizes the processes started from this pane.
    marker: Marker,
    token: String,
    started: u64,
    /// Set when the pane was launched with an explicit command (`CreatePane.command`).
    launched_at: Option<Instant>,
    /// Set when the user explicitly closed or killed the session.
    terminated_by_user: AtomicBool,
    /// For the size and the foreground process group only; input goes through `input`.
    master: File,
    input: PtyInput,
    emulator: Mutex<Emulator>,
    subscribers: Mutex<Vec<Subscriber>>,
    /// Daemon-wide agent feed hub (shared with [`Sessions`]) that delivers agent state
    /// transitions without attaching to or resizing panes.
    agent_feed: Arc<AgentFeedHub>,
    /// The agent (`claude`, `agy`, `opencode`) running in the foreground of this pane, if any.
    agent: Mutex<Tracker>,
    /// Structured pending Claude permission/question dialog parsed from the live VT screen.
    pending_approval: Mutex<ApprovalState>,
    /// Serializes approval state transitions with their `ApprovalChanged` broadcasts so an older
    /// clear event can never overtake a newer pending dialog broadcast.
    approval_tx_lock: Mutex<()>,
    /// Latest status-line telemetry reported by `trm statusline` or parsed passively from screen.
    status_line: Mutex<Option<trm_proto::AgentStatusLine>>,
    /// True once `trm statusline` has pushed structured JSON for this session.
    status_line_from_hook: Mutex<bool>,
    /// Throttled cache for read-only daemon-native agent metadata (e.g. Claude session JSONL).
    status_line_cache: Mutex<agents::NativeMetaCache>,
    /// Latest daemon-computed git/worktree summary for this pane's live CWD.
    pane_git: Mutex<Option<PaneGitInfo>>,
    /// Last validated agent conversation/session ID persisted to SQLite for this pane.
    agent_session_id: Mutex<Option<String>>,
    /// True once the agent itself has reported its conversation ID, which then beats the disk.
    agent_session_reported: AtomicBool,
    /// True when this process was launched by `ensure_running` with a persisted resume flag,
    /// so a fast non-zero exit falls back to a fresh conversation instead of deleting the pane.
    resumed_agent: bool,
}

impl Session {
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Resolves the live working directory of this pane via `/proc/<pid>/cwd` (preferring the
    /// PTY foreground process group leader, falling back to the shell leader, then initial root).
    pub fn live_cwd(&self) -> PathBuf {
        if let Ok(group) = tcgetpgrp(&self.master) {
            let fg_pid = group.as_raw_nonzero();
            if let Ok(path) = std::fs::read_link(format!("/proc/{fg_pid}/cwd"))
                && path.is_dir()
            {
                return path;
            }
        }
        let leader = self.marker.leader();
        if let Ok(path) = std::fs::read_link(format!("/proc/{leader}/cwd"))
            && path.is_dir()
        {
            return path;
        }
        PathBuf::from(&self.root)
    }

    pub fn has_subscribers(&self) -> bool {
        !lock(&self.subscribers).is_empty()
    }

    pub fn pane_git(&self) -> Option<PaneGitInfo> {
        lock(&self.pane_git).clone()
    }

    /// Updates cached git state and broadcasts `PaneGitChanged` only when it actually changed.
    pub fn set_pane_git(&self, next: Option<PaneGitInfo>) {
        let mut slot = lock(&self.pane_git);
        if *slot == next {
            return;
        }
        *slot = next.clone();
        drop(slot);
        let message = ServerMessage::PaneGitChanged {
            session: self.id,
            git: next,
        };
        Self::broadcast(&mut lock(&self.subscribers), &message);
    }

    /// Safely submits a prompt to a running pane: refuses open approval/choice dialogs (even with
    /// `force`), refuses half-typed input-box drafts unless `force` is true, wraps multi-line
    /// text with bracketed paste when the pane enabled it, and writes body + Enter atomically.
    pub fn send_prompt(&self, text: &str, force: bool) -> Result<(), ProtocolError> {
        let tracked = lock(&self.agent).current();
        if tracked.is_some_and(|(_, status)| status == AgentStatus::WaitingApproval) {
            return Err(ProtocolError::PromptDialogOpen { session: self.id });
        }
        let kind = tracked
            .map(|(k, _)| k)
            .or_else(|| self.foreground_agent().map(|(k, _, _)| k));

        let (bracketed_paste, dialog_open, draft) = {
            let emulator = lock(&self.emulator);
            let term = &emulator.term;
            let lines = Self::screen_lines_from_term(term);
            let observed = match kind {
                Some(k) => agents::screen_status(k, &lines),
                None => agents::classify(&lines),
            };
            let dialog_open = observed == AgentStatus::WaitingApproval;
            let draft = if !force && !dialog_open {
                agents::prompt::detect_draft(term)
            } else {
                None
            };
            (
                term.mode().contains(TermMode::BRACKETED_PASTE),
                dialog_open,
                draft,
            )
        };

        if dialog_open {
            return Err(ProtocolError::PromptDialogOpen { session: self.id });
        }
        if let Some(preview) = draft {
            return Err(ProtocolError::DraftDetected {
                session: self.id,
                preview,
            });
        }

        let payload = agents::prompt::format_prompt(text, bracketed_paste)?;
        self.write_input(&payload)
    }

    /// Answers an active Claude permission or `AskUserQuestion` dialog after atomically verifying
    /// that Claude is still the live foreground process and the VT screen still matches
    /// `fingerprint` (first-responder-wins).
    pub fn respond_approval(
        &self,
        fingerprint: &str,
        option_index: u8,
        text: Option<&str>,
    ) -> Result<(), ProtocolError> {
        match self.foreground_agent().map(|(k, _, _)| k) {
            Some(AgentKind::Claude) => {}
            Some(_) => return Err(ProtocolError::ApprovalUnsupported { session: self.id }),
            None => {
                // If Claude just exited or yielded the foreground pgrp before the next poll,
                // never inject keystrokes into a shell or child process.
                let was_claude = lock(&self.agent)
                    .current()
                    .is_some_and(|(k, _)| k == AgentKind::Claude);
                return Err(if was_claude {
                    ProtocolError::ApprovalStale { session: self.id }
                } else {
                    ProtocolError::ApprovalUnsupported { session: self.id }
                });
            }
        }

        // Lock order: `approval_tx_lock` -> `pending_approval` -> `emulator` (briefly) / broadcast.
        let _tx_guard = lock(&self.approval_tx_lock);
        let mut state = lock(&self.pending_approval);
        let (lines, bracketed_paste) = {
            let emulator = lock(&self.emulator);
            (
                Self::screen_lines_from_term(&emulator.term),
                emulator.term.mode().contains(TermMode::BRACKETED_PASTE),
            )
        };
        let Some(live) = agents::approval::parse_claude_approval(self.id, &lines) else {
            state.answered = None;
            let cleared = state.active.take().is_some();
            drop(state);
            if cleared {
                self.broadcast_agent_event(&ServerMessage::ApprovalChanged {
                    session: self.id,
                    approval: None,
                });
            }
            return Err(ProtocolError::ApprovalStale { session: self.id });
        };
        let already_answered = state
            .answered
            .as_ref()
            .is_some_and(|(fp, at)| fp == fingerprint && at.elapsed() < APPROVAL_REDRAW_GRACE);
        if live.approval.fingerprint != fingerprint || already_answered {
            return Err(ProtocolError::ApprovalStale { session: self.id });
        }

        let payload =
            agents::approval::build_response_bytes(&live, option_index, text, bracketed_paste)?;
        let prev_active = state.active.take();
        let prev_answered = state.answered.replace((fingerprint.to_owned(), Instant::now()));
        drop(state);

        if let Err(err) = self.write_input(&payload) {
            let mut rollback = lock(&self.pending_approval);
            rollback.answered = prev_answered;
            rollback.active = prev_active;
            return Err(err);
        }

        if prev_active.is_some() {
            self.broadcast_agent_event(&ServerMessage::ApprovalChanged {
                session: self.id,
                approval: None,
            });
        }
        Ok(())
    }

    /// Updates cached pending approval state from the live screen (Claude only) and broadcasts
    /// `ApprovalChanged` whenever it appears, changes, or clears.
    fn sync_pending_approval(&self, kind: Option<AgentKind>, screen: &[String]) {
        let parsed = match kind {
            Some(AgentKind::Claude) => {
                agents::approval::parse_claude_approval(self.id, screen).map(|p| p.approval)
            }
            _ => None,
        };
        let _tx_guard = lock(&self.approval_tx_lock);
        let update = {
            let mut state = lock(&self.pending_approval);
            let still_suppressed = state.answered.as_ref().is_some_and(|(fp, at)| {
                parsed.as_ref().map(|a| a.fingerprint.as_str()) == Some(fp.as_str())
                    && at.elapsed() < APPROVAL_REDRAW_GRACE
            });
            if !still_suppressed {
                state.answered = None;
            }
            let visible = if still_suppressed { None } else { parsed };
            if state.active != visible {
                state.active = visible.clone();
                Some(visible)
            } else {
                None
            }
        };
        if let Some(approval) = update {
            self.broadcast_agent_event(&ServerMessage::ApprovalChanged {
                session: self.id,
                approval,
            });
        }
    }

    /// Sends `SIGINT` to the pane's foreground process group (falling back to Ctrl+C on the PTY).
    pub fn interrupt_foreground(&self) -> Result<(), ProtocolError> {
        if let Ok(pgrp) = tcgetpgrp(&self.master)
            && kill_process_group(pgrp, Signal::INT).is_ok()
        {
            return Ok(());
        }
        self.write_input(b"\x03")
    }

    fn screen_lines_from_term(term: &Term<PtyReplies>) -> Vec<String> {
        let grid = term.grid();
        let last = i32::try_from(term.screen_lines()).unwrap_or(i32::MAX);
        (0..last)
            .map(|line| agents::prompt::grid_row_text(grid, line, term.columns()))
            .collect()
    }

    pub fn write_input(&self, data: &[u8]) -> Result<(), ProtocolError> {
        if data.len() > MAX_PTY_CHUNK {
            return Err(ProtocolError::PayloadTooLarge {
                len: data.len() as u64,
            });
        }
        self.input.send(data).map_err(|e| match e {
            TrySendError::Full(()) => ProtocolError::InputBlocked { session: self.id },
            TrySendError::Disconnected(()) => ProtocolError::SessionClosed { session: self.id },
        })
    }

    /// The pane's screen as text, with up to `history` lines of scrollback before it.
    pub fn screen_text(&self, history: u32) -> ServerMessage {
        let emulator = lock(&self.emulator);
        let term = &emulator.term;
        let grid = term.grid();
        let available = u32::try_from(grid.history_size()).unwrap_or(u32::MAX);
        let history = history.min(MAX_SCREEN_HISTORY).min(available);
        let first = -i32::try_from(history).unwrap_or(0);
        let last = i32::try_from(term.screen_lines()).unwrap_or(i32::MAX);
        let lines = (first..last)
            .map(|line| {
                let row = &grid[Line(line)];
                let text: String = (0..term.columns()).map(|col| row[Column(col)].c).collect();
                text.trim_end().to_owned()
            })
            .collect();
        let cursor = grid.cursor.point;
        ServerMessage::ScreenText {
            session: self.id,
            history,
            lines,
            cursor_col: u16::try_from(cursor.column.0).unwrap_or(u16::MAX),
            cursor_row: u16::try_from(cursor.line.0).unwrap_or(0),
            alt_screen: term.mode().contains(TermMode::ALT_SCREEN),
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), ProtocolError> {
        let winsize = winsize(cols, rows)?;
        tcsetwinsize(&self.master, winsize)
            .map_err(|_| ProtocolError::SessionClosed { session: self.id })?;
        lock(&self.emulator).term.resize(TermSize {
            cols: usize::from(cols),
            rows: usize::from(rows),
        });
        Ok(())
    }

    /// Subscribes `queue` to this session. The caller has already queued `Attached`. The
    /// subscriber starts lagging, so its first message is a `Snapshot` of the current state,
    /// sent now if the queue has room and by the pump otherwise.
    pub fn attach(&self, connection: u64, queue: SyncSender<ServerMessage>) {
        let mut emulator = lock(&self.emulator);
        let mut subscribers = lock(&self.subscribers);
        subscribers.retain(|s| s.connection != connection);
        subscribers.push(Subscriber {
            connection,
            queue,
            lagging: true,
        });
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    pub fn detach(&self, connection: u64) {
        lock(&self.subscribers).retain(|s| s.connection != connection);
    }

    /// Sends a `Snapshot` to every lagging subscriber whose queue has room. Called with the
    /// emulator locked, so the snapshot and the output that follows it never overlap or leave
    /// a gap.
    fn resync_lagging(&self, emulator: &mut Emulator, subscribers: &mut Vec<Subscriber>) {
        if !subscribers.iter().any(|s| s.lagging) {
            return;
        }
        let (cols, rows) = {
            let term = &emulator.term;
            (term.columns(), term.screen_lines())
        };
        let message = ServerMessage::Snapshot {
            session: self.id,
            seq: emulator.seq,
            cols: u16::try_from(cols).unwrap_or(u16::MAX),
            rows: u16::try_from(rows).unwrap_or(u16::MAX),
            data: snapshot::capture(&mut emulator.term, MAX_SNAPSHOT_LEN),
        };
        let current_agent = lock(&self.agent).current();
        let current_status_line = lock(&self.status_line).clone();
        let current_git = lock(&self.pane_git).clone();
        subscribers.retain_mut(|subscriber| {
            if !subscriber.lagging {
                return true;
            }
            match subscriber.queue.try_send(message.clone()) {
                Ok(()) => {
                    subscriber.lagging = false;
                    if let Some((agent, status)) = current_agent {
                        // The queue just had room; if it filled up since, the next state
                        // change is announced to this client anyway.
                        let _ = subscriber.queue.try_send(ServerMessage::AgentStatus {
                            session: self.id,
                            agent,
                            status,
                        });
                    }
                    if let Some(status_line) = current_status_line.clone() {
                        let _ = subscriber
                            .queue
                            .try_send(ServerMessage::AgentStatusLineChanged {
                                session: self.id,
                                status_line,
                            });
                    }
                    if let Some(git) = current_git.clone() {
                        let _ = subscriber.queue.try_send(ServerMessage::PaneGitChanged {
                            session: self.id,
                            git: Some(git),
                        });
                    }
                    true
                }
                Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// Never blocks: a subscriber with a full queue starts lagging instead.
    fn broadcast(subscribers: &mut Vec<Subscriber>, message: &ServerMessage) {
        subscribers.retain_mut(|subscriber| {
            if subscriber.lagging {
                return true;
            }
            match subscriber.queue.try_send(message.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    subscriber.lagging = true;
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// Sends an agent lifecycle or status-line event to attached subscribers AND to daemon-wide
    /// agent feed subscribers (deduplicated by connection ID), never blocking the PTY pump.
    fn broadcast_agent_event(&self, message: &ServerMessage) {
        let attached: HashSet<u64> = {
            let mut subscribers = lock(&self.subscribers);
            Self::broadcast(&mut subscribers, message);
            subscribers.iter().map(|s| s.connection).collect()
        };
        self.agent_feed.fan_out(message, &attached);
    }

    /// Applies one batch to the emulator and fans it out, atomically with respect to `attach`.
    fn apply_output(&self, data: &[u8]) {
        let mut emulator = lock(&self.emulator);
        let Emulator {
            term,
            processor,
            seq,
        } = &mut *emulator;
        processor.advance(term, data);
        *seq += 1;
        let message = ServerMessage::PtyOutput {
            session: self.id,
            seq: *seq,
            data: data.to_vec(),
        };
        let mut subscribers = lock(&self.subscribers);
        Self::broadcast(&mut subscribers, &message);
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    /// Looks at the pane's foreground process and screen, and announces a change of agent state
    /// or native telemetry to the attached clients.
    fn refresh_agent(&self) {
        let screen = self.screen_lines();
        let fg = self.foreground_agent();
        let seen = fg
            .as_ref()
            .map(|(kind, pid, _)| (*kind, agents::observed_status(*kind, *pid, &screen)));
        let event = {
            let mut tracker = lock(&self.agent);
            if let Some((AgentKind::Agy, pid, _)) = fg.as_ref()
                && tracker
                    .agy_waiting_shells()
                    .is_some_and(|running| !agents::has_finite_shells(*pid, running))
            {
                tracker.clear_agy_waiting_shells();
            }
            tracker.observe(seen)
        };
        if let Some((agent, status)) = event {
            let message = ServerMessage::AgentStatus {
                session: self.id,
                agent,
                status,
            };
            self.broadcast_agent_event(&message);
        }
        let Some((kind, pid, cmdline)) = fg else {
            self.sync_pending_approval(None, &screen);
            *lock(&self.status_line) = None;
            *lock(&self.status_line_from_hook) = false;
            lock(&self.status_line_cache).reset();
            return;
        };
        self.sync_pending_approval(Some(kind), &screen);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if *lock(&self.status_line_from_hook) {
            // Claude's status line has no mode; its footer shows each change at once.
            if kind == AgentKind::Claude
                && let Some(mode) = agents::claude_footer_mode(&screen)
            {
                self.set_cycle_mode(mode);
            }
        } else {
            let screen_meta = agents::parse_native_screen(kind, &screen);
            let disk_meta = {
                let mut cache = lock(&self.status_line_cache);
                agents::read_native_meta(kind, pid, &cmdline, home.as_deref(), &mut cache)
            };
            let mut slot = lock(&self.status_line);
            if let Some(merged) =
                agents::merge_native_status_line(slot.as_ref(), screen_meta, disk_meta)
                && slot.as_ref() != Some(&merged)
            {
                *slot = Some(merged.clone());
                drop(slot);
                let message = ServerMessage::AgentStatusLineChanged {
                    session: self.id,
                    status_line: merged,
                };
                self.broadcast_agent_event(&message);
            }
        }
    }

    /// The conversation Claude has open according to its own files, for when its hooks never run
    /// because a managed policy blocks them (`allowManagedHooksOnly`).
    fn unreported_claude_session(&self) -> Option<String> {
        if self.launched_at.is_none() || self.agent_session_reported.load(Ordering::Relaxed) {
            return None;
        }
        let (AgentKind::Claude, pid, _) = self.foreground_agent()? else {
            return None;
        };
        let home = PathBuf::from(std::env::var_os("HOME")?);
        agents::read_claude_live_session_id(&home, pid)
    }

    /// The agent owning the PTY's foreground process group, along with its PID and raw cmdline.
    fn foreground_agent(&self) -> Option<(AgentKind, i32, Vec<u8>)> {
        let group = tcgetpgrp(&self.master).ok()?;
        let pid = group.as_raw_nonzero().get();
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let kind = agents::detect(&cmdline)?;
        Some((kind, pid, cmdline))
    }

    /// Short description of the foreground process group for the process panel.
    fn foreground_cmd(&self) -> Option<String> {
        let group = tcgetpgrp(&self.master).ok()?;
        let pid = group.as_raw_nonzero();
        let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let parts: Vec<String> = cmdline
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .take(3)
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        if let Some((first, rest)) = parts.split_first() {
            let base = first.rsplit('/').next().unwrap_or(first);
            if rest.is_empty() {
                return Some(base.to_owned());
            }
            return Some(format!("{base} {}", rest.join(" ")));
        }
        std::fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn screen_lines(&self) -> Vec<String> {
        match self.screen_text(0) {
            ServerMessage::ScreenText { lines, .. } => lines,
            _ => Vec::new(),
        }
    }

    /// Gives lagging clients their `Snapshot` while the shell is silent.
    fn retry_lagging(&self) {
        let mut emulator = lock(&self.emulator);
        let mut subscribers = lock(&self.subscribers);
        self.resync_lagging(&mut emulator, &mut subscribers);
    }

    /// Applies a lifecycle hook event from an agent running in this session.
    pub fn apply_hook(
        &self,
        token: &str,
        event: &str,
        permission_mode: Option<&str>,
        error: Option<&str>,
    ) -> Result<(), ProtocolError> {
        if token != self.token {
            return Err(ProtocolError::InvalidCommand {
                reason: "invalid session token".to_owned(),
            });
        }
        let fg_pid = self.foreground_agent().map(|(_, pid, _)| pid);
        let waits_for_shells = event == "Stop"
            && fg_pid.is_some_and(|pid| {
                agents::waits_for_shells(AgentKind::Claude, pid, &self.screen_lines())
            });
        let agy_servers_only = agents::agy_waiting_shells_count(event)
            .is_some_and(|running| fg_pid.is_some_and(|pid| !agents::has_finite_shells(pid, running)));
        let changed = {
            let mut tracker = lock(&self.agent);
            if waits_for_shells {
                tracker.apply_stop_with_shells()
            } else if agy_servers_only {
                tracker.apply_hook("agy:idle", error)
            } else {
                tracker.apply_hook(event, error)
            }
        };
        if let Some((agent, status)) = changed {
            let message = ServerMessage::AgentStatus {
                session: self.id,
                agent,
                status,
            };
            self.broadcast_agent_event(&message);
        }
        // The footer is newer than any hook, so the hook only counts while it is hidden.
        if let Some(mode) = permission_mode.and_then(agents::claude_hook_mode)
            && agents::claude_footer_mode(&self.screen_lines()).is_none()
        {
            self.set_cycle_mode(mode);
        }
        Ok(())
    }

    /// Changes only the mode of the status line, and announces it if it is new.
    fn set_cycle_mode(&self, mode: &str) {
        let mut slot = lock(&self.status_line);
        let status_line = slot.get_or_insert_default();
        if status_line.cycle_mode.as_deref() == Some(mode) {
            return;
        }
        status_line.cycle_mode = Some(mode.to_owned());
        let message = ServerMessage::AgentStatusLineChanged {
            session: self.id,
            status_line: status_line.clone(),
        };
        drop(slot);
        self.broadcast_agent_event(&message);
    }

    fn check_token(&self, token: &str) -> Result<(), ProtocolError> {
        if token != self.token {
            return Err(ProtocolError::InvalidCommand {
                reason: "invalid session token".to_owned(),
            });
        }
        Ok(())
    }

    /// Broadcasts updated status-line telemetry from an agent running in this session.
    /// Claude does not send its mode here, so the known one stays, and its default `effortLevel`
    /// from `~/.claude/settings.json` fills in when the statusline payload omits effort.
    fn set_hook_status_line(
        &self,
        agent: Option<AgentKind>,
        mut status_line: trm_proto::AgentStatusLine,
    ) {
        let resolved_agent = agent.or_else(|| lock(&self.agent).current().map(|(k, _)| k));
        let is_claude = resolved_agent == Some(AgentKind::Claude);
        if is_claude
            && status_line.effort.is_none()
            && let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        {
            status_line.effort = agents::read_claude_settings_effort(&home);
        }
        *lock(&self.status_line_from_hook) = true;
        {
            let mut slot = lock(&self.status_line);
            if is_claude && status_line.cycle_mode.is_none() {
                status_line.cycle_mode = slot.take().and_then(|known| known.cycle_mode);
            }
            *slot = Some(status_line.clone());
        }
        let message = ServerMessage::AgentStatusLineChanged {
            session: self.id,
            status_line,
        };
        self.broadcast_agent_event(&message);
    }

    fn current_size(&self) -> (u16, u16) {
        let emulator = lock(&self.emulator);
        let cols = u16::try_from(emulator.term.columns())
            .unwrap_or(DEFAULT_COLS)
            .clamp(1, MAX_TERMINAL_DIMENSION);
        let rows = u16::try_from(emulator.term.screen_lines())
            .unwrap_or(DEFAULT_ROWS)
            .clamp(1, MAX_TERMINAL_DIMENSION);
        (cols, rows)
    }

    fn take_subscribers(&self) -> Vec<Subscriber> {
        std::mem::take(&mut *lock(&self.subscribers))
    }

    fn announce_launch_failed(&self, exit_code: Option<i32>) {
        let lines = self.screen_lines();
        let non_empty: Vec<&str> = lines
            .iter()
            .map(|l| l.trim_end())
            .filter(|l| !l.is_empty())
            .collect();
        let tail_start = non_empty.len().saturating_sub(6);
        let tail = non_empty[tail_start..].join("\n");
        let message = ServerMessage::LaunchFailed {
            session: self.id,
            exit_code,
            tail,
        };
        Self::broadcast(&mut lock(&self.subscribers), &message);
    }

    /// Final message to every client, delivered even if it has to wait for queue room.
    fn announce_exit(&self, exit_code: Option<i32>) {
        if let Some((agent, status)) = lock(&self.agent).observe(None) {
            self.broadcast_agent_event(&ServerMessage::AgentStatus {
                session: self.id,
                agent,
                status,
            });
        }
        let message = ServerMessage::SessionExited {
            session: self.id,
            exit_code,
        };
        let (targets, attached): (Vec<SyncSender<ServerMessage>>, HashSet<u64>) = {
            let subs = lock(&self.subscribers);
            (
                subs.iter().map(|s| s.queue.clone()).collect(),
                subs.iter().map(|s| s.connection).collect(),
            )
        };
        for queue in targets {
            // A client that is gone just means nobody is left to tell.
            let _ = queue.send(message.clone());
        }
        self.agent_feed.fan_out(&message, &attached);
    }
}

struct FeedSubscriber {
    connection: u64,
    queue: SyncSender<ServerMessage>,
    lagging: bool,
}

/// Bounded fan-out hub for daemon-wide agent feed subscribers with lagging resync.
#[derive(Default)]
struct AgentFeedHub {
    subscribers: Mutex<Vec<FeedSubscriber>>,
}

impl AgentFeedHub {
    fn fan_out(&self, message: &ServerMessage, skip_attached: &HashSet<u64>) {
        let mut subs = lock(&self.subscribers);
        subs.retain_mut(|sub| {
            if skip_attached.contains(&sub.connection) || sub.lagging {
                return true;
            }
            match sub.queue.try_send(message.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    sub.lagging = true;
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    fn has_lagging(&self) -> bool {
        lock(&self.subscribers).iter().any(|s| s.lagging)
    }

    fn unsubscribe(&self, connection: u64) {
        lock(&self.subscribers).retain(|s| s.connection != connection);
    }
}

type SessionNames = (String, String, String);
type RemovedSession = (Arc<Session>, SessionNames);

#[derive(Clone)]
struct ClosingSession {
    marker: Marker,
    project: String,
    tab: String,
    pane_name: String,
    started: u64,
}

pub struct Sessions {
    store: Arc<Store>,
    /// Exported to every shell as `TRM_SOCKET`, so tools inside a pane find the daemon.
    socket: PathBuf,
    map: Mutex<HashMap<SessionId, Arc<Session>>>,
    /// Sessions already removed from `map` whose processes are still ending (or stuck).
    closing: Arc<Mutex<HashMap<SessionId, ClosingSession>>>,
    /// Sessions ended by `CloseProject` whose SQLite pane rows must be kept for reopen.
    preserve_rows: Mutex<HashSet<SessionId>>,
    /// Canonical roots of projects removed via `RemoveProject`, so `DeleteProjectFolder`
    /// can still locate and validate the directory afterwards.
    removed_roots: Mutex<HashMap<ProjectId, String>>,
    /// Signals the background git monitor to scan immediately (or stop on drop).
    git_signal: Arc<(Mutex<GitSignal>, Condvar)>,
    /// Connections subscribed to daemon-wide agent state transitions (without `Attach`).
    agent_feed: Arc<AgentFeedHub>,
    usage: UsageBook,
}

#[derive(Default)]
struct GitSignal {
    nudge: bool,
    stop: bool,
}

impl Drop for Sessions {
    fn drop(&mut self) {
        let (lock, cv) = &*self.git_signal;
        if let Ok(mut guard) = lock.lock() {
            guard.stop = true;
            cv.notify_all();
        }
    }
}

impl Sessions {
    pub fn new(store: Arc<Store>, socket: PathBuf) -> Arc<Self> {
        let git_signal = Arc::new((Mutex::new(GitSignal::default()), Condvar::new()));
        let sessions = Arc::new(Self {
            store,
            socket,
            map: Mutex::new(HashMap::new()),
            closing: Arc::new(Mutex::new(HashMap::new())),
            preserve_rows: Mutex::new(HashSet::new()),
            removed_roots: Mutex::new(HashMap::new()),
            git_signal: Arc::clone(&git_signal),
            agent_feed: Arc::new(AgentFeedHub::default()),
            usage: UsageBook::default(),
        });
        spawn_git_monitor(Arc::downgrade(&sessions), git_signal);
        sessions
    }

    /// Wakes the background git monitor immediately so newly attached/created panes or fetched
    /// repos report updated git/worktree info without waiting for the next periodic tick.
    pub fn nudge_git_monitor(&self) {
        let (lock, cv) = &*self.git_signal;
        if let Ok(mut guard) = lock.lock() {
            guard.nudge = true;
            cv.notify_one();
        }
    }

    pub fn usage(&self) -> &UsageBook {
        &self.usage
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn get(&self, id: SessionId) -> Result<Arc<Session>, ProtocolError> {
        lock(&self.map)
            .get(&id)
            .cloned()
            .ok_or(ProtocolError::UnknownSession { session: id })
    }

    /// Returns a currently running session without ever starting a stopped pane.
    /// Stopped workspace panes return [`ProtocolError::SessionClosed`].
    pub fn get_running_or_closed(&self, id: SessionId) -> Result<Arc<Session>, ProtocolError> {
        if let Some(session) = lock(&self.map).get(&id).cloned() {
            return Ok(session);
        }
        if self.store.pane(id)?.is_some() {
            Err(ProtocolError::SessionClosed { session: id })
        } else {
            Err(ProtocolError::UnknownSession { session: id })
        }
    }

    /// Snapshots every currently running agent without attaching or starting stopped panes.
    fn collect_feed_snapshot(&self) -> Vec<AgentFeedItem> {
        let running: Vec<Arc<Session>> = lock(&self.map).values().cloned().collect();
        let mut items: Vec<AgentFeedItem> = running
            .into_iter()
            .filter_map(|session| {
                let (agent, status) = lock(&session.agent).current()?;
                let status_line = lock(&session.status_line).clone();
                let pending_approval = lock(&session.pending_approval).active.clone();
                Some(AgentFeedItem {
                    session: session.id(),
                    agent,
                    status,
                    status_line,
                    pending_approval,
                })
            })
            .collect();
        items.sort_by_key(|item| item.session.0);
        items
    }

    /// Atomically snapshots all currently running agents, queues `AgentFeedSubscribed`, and
    /// registers `connection` for subsequent live updates (lock order: `agent_feed -> map`).
    pub fn subscribe_agent_feed(&self, connection: u64, queue: SyncSender<ServerMessage>) {
        let mut subs = lock(&self.agent_feed.subscribers);
        subs.retain(|s| s.connection != connection);
        let states = self.collect_feed_snapshot();
        match queue.try_send(ServerMessage::AgentFeedSubscribed { states }) {
            Ok(()) => subs.push(FeedSubscriber {
                connection,
                queue,
                lagging: false,
            }),
            Err(TrySendError::Full(_)) => subs.push(FeedSubscriber {
                connection,
                queue,
                lagging: true,
            }),
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Resyncs any feed subscriber whose queue filled up by delivering a fresh state snapshot.
    pub fn resync_lagging_feed(&self) {
        if !self.agent_feed.has_lagging() {
            return;
        }
        let mut subs = lock(&self.agent_feed.subscribers);
        if !subs.iter().any(|s| s.lagging) {
            return;
        }
        let states = self.collect_feed_snapshot();
        let resync = ServerMessage::AgentFeedSubscribed { states };
        subs.retain_mut(|sub| {
            if !sub.lagging {
                return true;
            }
            match sub.queue.try_send(resync.clone()) {
                Ok(()) => {
                    sub.lagging = false;
                    true
                }
                Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    pub fn unsubscribe_agent_feed(&self, connection: u64) {
        self.agent_feed.unsubscribe(connection);
    }

    /// Launches a coding agent in an existing open project, detached from the caller.
    pub fn launch_agent(
        self: &Arc<Self>,
        req: LaunchAgentRequest<'_>,
    ) -> Result<(PaneInfo, TabInfo), ProtocolError> {
        let (project_info, _) = self
            .store
            .project_record(req.project)?
            .filter(|(_, closed)| !closed)
            .ok_or(ProtocolError::UnknownProject {
                project: req.project,
            })?;

        let prompt_str = req.prompt.unwrap_or_default();
        if prompt_str.contains('\0') {
            return Err(ProtocolError::InvalidCommand {
                reason: "agent prompt cannot contain NUL bytes".to_owned(),
            });
        }
        let model = match req.model.map(str::trim).filter(|s| !s.is_empty()) {
            Some(m) => {
                if m.starts_with('-') || m.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(ProtocolError::InvalidCommand {
                        reason: format!("invalid model identifier {m:?}"),
                    });
                }
                Some(m.to_owned())
            }
            None => None,
        };
        let effort = match req.effort.map(str::trim).filter(|s| !s.is_empty()) {
            Some(e) => {
                let normalized =
                    normalize_effort(e).ok_or_else(|| ProtocolError::InvalidCommand {
                        reason: format!("invalid reasoning effort {e:?}"),
                    })?;
                Some(normalized.to_owned())
            }
            None => None,
        };

        let mut spec = AgentCronCommand::new(req.agent, prompt_str);
        spec.model = model;
        spec.effort = effort;
        spec.permission = req.permission;

        let mode = CronMode::PersistentPane;
        if (spec.model.is_some() && !spec.agent.supports_model(mode))
            || (spec.effort.is_some() && !spec.agent.supports_effort(mode))
            || !spec.agent.supported_permissions(mode).contains(&spec.permission)
        {
            return Err(ProtocolError::InvalidCommand {
                reason: format!(
                    "{} does not support the requested model, effort or permission mode in a pane",
                    spec.agent.name()
                ),
            });
        }
        let command = CronCommand::Agent(Box::new(spec));
        if !prompt_str.trim().is_empty() {
            command
                .validate(mode)
                .map_err(|reason| ProtocolError::InvalidCommand { reason })?;
        } else {
            let len = command.to_shell_line(mode).len();
            if len > MAX_CRON_COMMAND_LEN {
                return Err(ProtocolError::InvalidCommand {
                    reason: format!(
                        "the command line takes {len} bytes and the limit is {MAX_CRON_COMMAND_LEN}"
                    ),
                });
            }
        }
        let argv = command.agent_argv(mode);

        // Validate `cwd` before creating any tab so invalid folders never leave transient tabs.
        let validated_cwd = match req.cwd {
            Some(dir) => Some(git::validate_pane_cwd(&project_info.root, dir)?),
            None => None,
        };

        let pane_name = req.name.unwrap_or_else(|| req.agent.name());
        let (tab_id, created_tab) = match req.tab {
            Some(tab_id) => {
                let owner = self.store.project_of_tab(tab_id)?;
                if owner.as_ref().map(|p| p.id) != Some(req.project) {
                    return Err(ProtocolError::UnknownTab { tab: tab_id });
                }
                (tab_id, false)
            }
            None => {
                let tab = self.store.create_tab(req.project, pane_name)?;
                (tab.id, true)
            }
        };

        let created = self.create_pane(
            NewPane {
                tab: tab_id,
                name: Some(pane_name),
                cols: DEFAULT_COLS,
                rows: DEFAULT_ROWS,
                placement: Placement::ColumnsEqual,
                command: argv.as_deref(),
                cwd: validated_cwd.as_deref(),
            },
            None,
        );
        match created {
            Ok((_session, pump, pane, tab)) => {
                pump.spawn();
                Ok((pane, tab))
            }
            Err(e) => {
                if created_tab
                    && let Err(rollback) = self.store.delete_tab(tab_id)
                {
                    eprintln!(
                        "trm-daemon: cannot roll back tab {:?} after failed agent launch: {rollback}",
                        tab_id
                    );
                }
                Err(e)
            }
        }
    }

    /// Gracefully interrupts (`force: false`) or forcefully terminates (`force: true`) a running
    /// agent session without attaching or starting stopped panes.
    pub fn stop_agent(&self, id: SessionId, force: bool) -> Result<(), ProtocolError> {
        let session = self.get_running_or_closed(id)?;
        if force {
            self.kill_session(id)
        } else {
            session.interrupt_foreground()
        }
    }

    /// Reads the structured conversation transcript of a Claude/`agy` pane (or read-only screen
    /// lines for a running plain shell) without ever attaching, resizing, or starting a stopped pane.
    pub fn read_agent_transcript(
        &self,
        id: SessionId,
        max_items: u32,
    ) -> Result<ServerMessage, ProtocolError> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let state_dir = self.socket.parent();
        if let Some(session) = lock(&self.map).get(&id).cloned() {
            let fg = session.foreground_agent();
            let tracked = lock(&session.agent).current().map(|(k, _)| k);
            let agent = fg.as_ref().map(|(k, _, _)| *k).or(tracked);
            let pid = fg.as_ref().map(|(_, pid, _)| *pid);
            let session_id = lock(&session.agent_session_id).clone();
            let cwd = session.live_cwd();

            if let Some(kind @ (AgentKind::Claude | AgentKind::Agy | AgentKind::Opencode)) = agent
                && let Some(parsed) = agents::transcript::read_agent_transcript(
                    home.as_deref(),
                    state_dir,
                    kind,
                    session_id.as_deref(),
                    pid,
                    &cwd,
                    max_items,
                )
            {
                return Ok(ServerMessage::AgentTranscript {
                    session: id,
                    agent: Some(kind),
                    entries: parsed.entries,
                    truncated: parsed.truncated,
                    fallback_screen: None,
                });
            }

            let lines = match session.screen_text(200) {
                ServerMessage::ScreenText { mut lines, .. } => {
                    while lines.last().is_some_and(String::is_empty) {
                        lines.pop();
                    }
                    cap_screen_tail_bytes(lines, 512 * 1024)
                }
                _ => Vec::new(),
            };
            return Ok(ServerMessage::AgentTranscript {
                session: id,
                agent,
                entries: Vec::new(),
                truncated: false,
                fallback_screen: Some(lines),
            });
        }

        // Stopped pane: NEVER start it; read persisted transcript from disk if available.
        let record = self
            .store
            .pane(id)?
            .ok_or(ProtocolError::UnknownSession { session: id })?;
        let agent = record
            .command
            .as_deref()
            .and_then(agents::detect_argv);
        let cwd = PathBuf::from(&record.root);
        if let Some(kind @ (AgentKind::Claude | AgentKind::Agy | AgentKind::Opencode)) = agent
            && let Some(parsed) = agents::transcript::read_agent_transcript(
                home.as_deref(),
                state_dir,
                kind,
                record.agent_session_id.as_deref(),
                None,
                &cwd,
                max_items,
            )
        {
            return Ok(ServerMessage::AgentTranscript {
                session: id,
                agent: Some(kind),
                entries: parsed.entries,
                truncated: parsed.truncated,
                fallback_screen: None,
            });
        }

        Ok(ServerMessage::AgentTranscript {
            session: id,
            agent,
            entries: Vec::new(),
            truncated: false,
            fallback_screen: None,
        })
    }

    /// Persists a validated agent conversation ID to SQLite before updating the in-memory
    /// cache, so transient DB errors retry on the next report or poll. Once the agent has
    /// `reported` one itself, an ID read from disk no longer replaces it.
    fn persist_agent_session_id(
        &self,
        id: SessionId,
        session: &Session,
        new_id: String,
        reported: bool,
    ) {
        if !trm_proto::is_valid_agent_session_id(&new_id) {
            return;
        }
        // Held to the end, so that a report cannot land between the check and the write.
        let mut saved = lock(&session.agent_session_id);
        if reported {
            session
                .agent_session_reported
                .store(true, Ordering::Relaxed);
        } else if session.agent_session_reported.load(Ordering::Relaxed) {
            return;
        }
        if saved.as_deref() != Some(new_id.as_str()) {
            match self.store.set_pane_agent_session_id(id, Some(&new_id)) {
                Ok(()) => *saved = Some(new_id),
                Err(e) => eprintln!(
                    "trm-daemon: failed to persist agent session id for pane {}: {e}",
                    id.0
                ),
            }
        }
    }

    /// Validates the session token and persists the active agent conversation ID to SQLite.
    pub fn apply_agent_session(
        &self,
        id: SessionId,
        token: &str,
        session_id: String,
    ) -> Result<(), ProtocolError> {
        let session = self.get(id)?;
        session.check_token(token)?;
        self.persist_agent_session_id(id, &session, session_id, true);
        Ok(())
    }

    /// Validates the session token and broadcasts structured status-line telemetry and plan
    /// limits for the UI cards when present.
    pub fn apply_status_line(
        &self,
        id: SessionId,
        token: &str,
        agent: Option<AgentKind>,
        status_line: Option<trm_proto::AgentStatusLine>,
        usage: Vec<UsageGroup>,
    ) -> Result<(), ProtocolError> {
        let session = self.get(id)?;
        session.check_token(token)?;
        if let Some(status_line) = status_line {
            session.set_hook_status_line(agent, status_line);
        }
        let usage_agent = agent
            .or_else(|| lock(&session.agent).current().map(|(k, _)| k))
            .unwrap_or(AgentKind::Agy);
        if !usage.is_empty()
            && self
                .usage
                .record(usage_agent, usage, jiff::Timestamp::now().as_second())
        {
            let message = ServerMessage::AgentUsage {
                usage: self.usage.latest(),
            };
            self.broadcast_all(&message);
        }
        Ok(())
    }

    /// Sends an account-wide message (such as [`ServerMessage::AgentUsage`]) once to every
    /// client subscribed to any running session.
    fn broadcast_all(&self, message: &ServerMessage) {
        let sessions: Vec<Arc<Session>> = lock(&self.map).values().cloned().collect();
        let mut seen = HashSet::new();
        for session in sessions {
            let mut subscribers = lock(&session.subscribers);
            subscribers.retain(|sub| {
                if !seen.insert(sub.connection) {
                    return true;
                }
                match sub.queue.try_send(message.clone()) {
                    Ok(()) | Err(TrySendError::Full(_)) => true,
                    Err(TrySendError::Disconnected(_)) => false,
                }
            });
        }
    }

    /// Like [`Self::get`], but a pane that exists in the workspace without a running shell
    /// (the daemon restarted since) gets its shell started now, at the default size.
    pub fn ensure_running(self: &Arc<Self>, id: SessionId) -> Result<Arc<Session>, ProtocolError> {
        let mut map = lock(&self.map);
        if let Some(session) = map.get(&id) {
            return Ok(Arc::clone(session));
        }
        let mut record = self
            .store
            .pane(id)?
            .ok_or(ProtocolError::UnknownSession { session: id })?;
        let (command, resumed_agent) =
            restart_command(record.command, record.agent_session_id.as_deref());
        if resumed_agent {
            eprintln!(
                "trm-daemon: pane {} ({}) restarting with resume session_id={}",
                id.0,
                record.name,
                record.agent_session_id.as_deref().unwrap_or_default()
            );
        } else if command.is_some() {
            eprintln!(
                "trm-daemon: pane {} ({}) restarting without resume (saved session_id={})",
                id.0,
                record.name,
                record.agent_session_id.as_deref().unwrap_or("none")
            );
        }
        record.command = command;
        let (session, pump) =
            self.start(&record, DEFAULT_COLS, DEFAULT_ROWS, None, resumed_agent)?;
        map.insert(id, Arc::clone(&session));
        pump.spawn();
        Ok(session)
    }

    /// Every pane of the workspace, running or not.
    pub fn panes(&self) -> Result<Vec<PaneInfo>, ProtocolError> {
        let running = lock(&self.map);
        Ok(self
            .store
            .panes()?
            .into_iter()
            .map(|pane| PaneInfo {
                running: running.contains_key(&pane.id),
                id: pane.id,
                tab: pane.tab,
                name: pane.name,
                pinned_cells: pane.pinned_cells,
            })
            .collect())
    }

    /// Records a new pane in `tab`, starts its shell and subscribes the creating connection.
    /// The caller must queue the reply and then call [`Pump::spawn`], so the client sees
    /// that reply before any output and misses none of it.
    pub fn create_pane(
        self: &Arc<Self>,
        request: NewPane<'_>,
        subscriber: Option<(u64, SyncSender<ServerMessage>)>,
    ) -> Result<(Arc<Session>, Pump, PaneInfo, TabInfo), ProtocolError> {
        // Checked first so an invalid size or command leaves nothing behind in the workspace.
        winsize(request.cols, request.rows)?;
        if let Some(argv) = request.command
            && (argv.is_empty() || argv.iter().any(|arg| arg.is_empty() || arg.contains('\0')))
        {
            return Err(ProtocolError::InvalidCommand {
                reason: "command argv must be non-empty and contain no NUL bytes".to_owned(),
            });
        }
        let validated_cwd = match request.cwd {
            Some(dir) => {
                let project = self
                    .store
                    .project_of_tab(request.tab)?
                    .ok_or(ProtocolError::UnknownTab { tab: request.tab })?;
                Some(git::validate_pane_cwd(&project.root, dir)?)
            }
            None => None,
        };
        // Held until the session is registered: a tab closed meanwhile would leave it behind.
        let mut map = lock(&self.map);
        let (record, tab) = self.store.create_pane(
            request.tab,
            request.name,
            request.placement,
            request.command,
            validated_cwd.as_deref(),
        )?;
        let started = self.start(&record, request.cols, request.rows, subscriber, false);
        let (session, pump) = match started {
            Ok(started) => started,
            Err(e) => {
                if let Err(rollback) = self.store.delete_pane(record.id) {
                    eprintln!(
                        "trm-daemon: cannot roll back pane {:?} after a failed start: {rollback}",
                        record.id
                    );
                }
                return Err(e);
            }
        };
        map.insert(record.id, Arc::clone(&session));
        drop(map);
        self.nudge_git_monitor();
        let pane = PaneInfo {
            id: record.id,
            tab: record.tab,
            name: record.name,
            running: true,
            pinned_cells: record.pinned_cells,
        };
        Ok((session, pump, pane, tab))
    }

    /// Starts a pane that no client is attached to yet (for scheduled jobs). Clients find it
    /// through `ListPanes` and attach like to any other.
    pub fn spawn_detached_pane(
        self: &Arc<Self>,
        request: NewPane<'_>,
    ) -> Result<(Arc<Session>, PaneInfo), ProtocolError> {
        let (session, pump, pane, _tab) = self.create_pane(request, None)?;
        pump.spawn();
        Ok((session, pane))
    }

    /// Removes the pane from its tab and ends its processes in the background. Those that
    /// could not be ended are passed to `survived`.
    pub fn close_pane(
        &self,
        id: SessionId,
        survived: impl FnOnce(Vec<reaper::Process>) + Send + 'static,
    ) -> Result<TabInfo, ProtocolError> {
        let mut map = lock(&self.map);
        let meta = self.session_names(id);
        let tab = self
            .store
            .delete_pane(id)?
            .ok_or(ProtocolError::UnknownSession { session: id })?;
        let removed: Vec<(Arc<Session>, (String, String, String))> = map
            .remove(&id)
            .into_iter()
            .map(|s| (s, meta.clone()))
            .collect();
        self.begin_closing(&removed);
        end_processes(
            removed.into_iter().map(|(s, _)| s).collect(),
            Arc::clone(&self.closing),
            survived,
        );
        Ok(tab)
    }

    /// Like [`Self::close_pane`], for a tab with all its panes. Returns the ids of the panes.
    /// Closes `project`: marks it closed in SQLite first, preserves its pane rows,
    /// and kills every live session belonging to it.
    pub fn close_project(
        &self,
        project: ProjectId,
        survived: impl FnOnce(Vec<reaper::Process>) + Send + 'static,
    ) -> Result<Vec<SessionId>, ProtocolError> {
        // Persist closed=1 before killing so a crash mid-close never leaves half a project.
        self.store.close_project(project)?;
        let pane_ids = self.store.project_pane_ids(project)?;
        let mut map = lock(&self.map);
        let metas: HashMap<SessionId, (String, String, String)> = pane_ids
            .iter()
            .map(|id| (*id, self.session_names(*id)))
            .collect();
        let removed: Vec<(Arc<Session>, (String, String, String))> = {
            let mut preserve = lock(&self.preserve_rows);
            pane_ids
                .iter()
                .filter_map(|id| {
                    let s = map.remove(id)?;
                    preserve.insert(*id);
                    let meta = metas.get(id).cloned().unwrap_or_default();
                    Some((s, meta))
                })
                .collect()
        };
        drop(map);
        self.begin_closing(&removed);
        end_processes(
            removed.into_iter().map(|(s, _)| s).collect(),
            Arc::clone(&self.closing),
            survived,
        );
        Ok(pane_ids)
    }

    /// Permanently removes `project` from SQLite after killing its live sessions.
    pub fn remove_project(
        &self,
        project: ProjectId,
        survived: impl FnOnce(Vec<reaper::Process>) + Send + 'static,
    ) -> Result<Vec<SessionId>, ProtocolError> {
        let Some((info, _closed)) = self.store.project_record(project)? else {
            return Err(ProtocolError::UnknownProject { project });
        };
        let pane_ids = self.store.project_pane_ids(project)?;
        let mut map = lock(&self.map);
        let metas: HashMap<SessionId, (String, String, String)> = pane_ids
            .iter()
            .map(|id| (*id, self.session_names(*id)))
            .collect();
        let removed: Vec<(Arc<Session>, (String, String, String))> = pane_ids
            .iter()
            .filter_map(|id| {
                let s = map.remove(id)?;
                let meta = metas.get(id).cloned().unwrap_or_default();
                Some((s, meta))
            })
            .collect();
        drop(map);
        self.begin_closing(&removed);
        self.store.remove_project(project)?;
        lock(&self.removed_roots).insert(project, info.root);
        end_processes(
            removed.into_iter().map(|(s, _)| s).collect(),
            Arc::clone(&self.closing),
            survived,
        );
        Ok(pane_ids)
    }

    pub fn removed_project_root(&self, project: ProjectId) -> Option<String> {
        lock(&self.removed_roots).get(&project).cloned()
    }

    pub fn forget_removed_project_root(&self, project: ProjectId) {
        lock(&self.removed_roots).remove(&project);
    }

    pub fn has_live_sessions_for(&self, project: ProjectId) -> Result<bool, ProtocolError> {
        let pane_ids = self.store.project_pane_ids(project)?;
        let map = lock(&self.map);
        if pane_ids.iter().any(|id| map.contains_key(id)) {
            return Ok(true);
        }
        let closing = lock(&self.closing);
        Ok(pane_ids.iter().any(|id| closing.contains_key(id)))
    }

    pub fn close_tab(
        &self,
        tab: TabId,
        survived: impl FnOnce(Vec<reaper::Process>) + Send + 'static,
    ) -> Result<Vec<SessionId>, ProtocolError> {
        let mut map = lock(&self.map);
        let pane_ids = self.store.panes_of_tab(tab)?;
        let metas: HashMap<SessionId, (String, String, String)> = pane_ids
            .iter()
            .map(|id| (*id, self.session_names(*id)))
            .collect();
        let panes = self.store.delete_tab(tab)?;
        let removed: Vec<(Arc<Session>, (String, String, String))> = panes
            .iter()
            .filter_map(|id| {
                let s = map.remove(id)?;
                let meta = metas.get(id).cloned().unwrap_or_default();
                Some((s, meta))
            })
            .collect();
        self.begin_closing(&removed);
        end_processes(
            removed.into_iter().map(|(s, _)| s).collect(),
            Arc::clone(&self.closing),
            survived,
        );
        Ok(panes)
    }

    fn session_names(&self, id: SessionId) -> (String, String, String) {
        let Ok(panes) = self.store.panes() else {
            return Default::default();
        };
        let Some(pane) = panes.into_iter().find(|p| p.id == id) else {
            return Default::default();
        };
        let tab_title = self
            .store
            .tabs()
            .ok()
            .and_then(|tabs| tabs.into_iter().find(|t| t.id == pane.tab))
            .map(|t| t.title)
            .unwrap_or_default();
        let project_name = self
            .store
            .project_of_tab(pane.tab)
            .ok()
            .flatten()
            .map(|p| p.name)
            .unwrap_or_default();
        (project_name, tab_title, pane.name)
    }

    fn begin_closing(&self, removed: &[RemovedSession]) {
        if removed.is_empty() {
            return;
        }
        let mut closing = lock(&self.closing);
        for (session, (project, tab, pane_name)) in removed {
            session.terminated_by_user.store(true, Ordering::Relaxed);
            closing.insert(
                session.id(),
                ClosingSession {
                    marker: session.marker.clone(),
                    project: project.clone(),
                    tab: tab.clone(),
                    pane_name: pane_name.clone(),
                    started: session.started,
                },
            );
        }
    }

    /// Lists every running session and any closed session whose processes are still alive.
    pub fn list_processes(&self) -> Result<Vec<ProcessInfo>, ProtocolError> {
        let projects: HashMap<_, _> = self
            .store
            .projects()?
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect();
        let tabs: HashMap<_, _> = self
            .store
            .tabs()?
            .into_iter()
            .map(|t| {
                let project = projects.get(&t.project).cloned().unwrap_or_default();
                (t.id, (t.title, project))
            })
            .collect();
        let panes: HashMap<_, _> = self
            .store
            .panes()?
            .into_iter()
            .map(|p| (p.id, (p.tab, p.name)))
            .collect();

        let running: Vec<Arc<Session>> = lock(&self.map).values().cloned().collect();
        let mut out = Vec::with_capacity(running.len());
        for session in running {
            let (project, tab, pane_name) = panes
                .get(&session.id())
                .map(|(tab_id, pane_name)| {
                    let (tab_title, project) =
                        tabs.get(tab_id).cloned().unwrap_or_default();
                    (project, tab_title, pane_name.clone())
                })
                .unwrap_or_default();
            out.push(ProcessInfo {
                session: session.id(),
                pid: session.marker.leader(),
                project,
                tab,
                pane_name,
                started: session.started,
                agent: lock(&session.agent).current(),
                foreground_cmd: session.foreground_cmd(),
                subscribers: u32::try_from(lock(&session.subscribers).len()).unwrap_or(u32::MAX),
                state: ProcessState::Running,
            });
        }

        let closing_entries: Vec<(SessionId, ClosingSession)> = lock(&self.closing)
            .iter()
            .map(|(id, entry)| (*id, entry.clone()))
            .collect();
        let mut finished_closing = Vec::new();
        for (id, entry) in closing_entries {
            let alive = reaper::find(std::slice::from_ref(&entry.marker)).map_err(|e| {
                ProtocolError::ProcessLookupFailed {
                    reason: e.to_string(),
                }
            })?;
            if alive.is_empty() {
                finished_closing.push(id);
            } else {
                out.push(ProcessInfo {
                    session: id,
                    pid: alive[0].pid,
                    project: entry.project,
                    tab: entry.tab,
                    pane_name: entry.pane_name,
                    started: entry.started,
                    agent: None,
                    foreground_cmd: Some(alive[0].name.clone()),
                    subscribers: 0,
                    state: ProcessState::Closing,
                });
            }
        }
        if !finished_closing.is_empty() {
            let mut closing = lock(&self.closing);
            for id in finished_closing {
                closing.remove(&id);
            }
        }

        out.sort_by_key(|p| p.session.0);
        Ok(out)
    }

    /// Force-kills a session (running or stuck closing) and every process under it.
    /// Succeeds if the session is already gone.
    pub fn kill_session(&self, id: SessionId) -> Result<(), ProtocolError> {
        let running = {
            let mut map = lock(&self.map);
            let meta = self.session_names(id);
            let removed = map.remove(&id);
            if removed.is_some() {
                let _ = self.store.delete_pane(id);
            }
            removed.map(|s| (s, meta))
        };

        let marker = if let Some((session, (project, tab, pane_name))) = running {
            session.terminated_by_user.store(true, Ordering::Relaxed);
            let marker = session.marker.clone();
            lock(&self.closing).insert(
                id,
                ClosingSession {
                    marker: marker.clone(),
                    project,
                    tab,
                    pane_name,
                    started: session.started,
                },
            );
            marker
        } else if let Some(entry) = lock(&self.closing).get(&id).cloned() {
            entry.marker
        } else {
            return Ok(());
        };

        let left = reaper::terminate_now(&[marker]).map_err(|e| {
            ProtocolError::ProcessLookupFailed {
                reason: e.to_string(),
            }
        })?;
        if left.is_empty() {
            lock(&self.closing).remove(&id);
        }
        Ok(())
    }

    /// How many terminals run in `tab`, and the names of the programs in them other than the
    /// shells the user types into.
    pub fn tab_activity(&self, tab: TabId) -> Result<(u32, Vec<String>), ProtocolError> {
        let panes = self.store.panes_of_tab(tab)?;
        let sessions: Vec<Arc<Session>> = {
            let map = lock(&self.map);
            panes.iter().filter_map(|id| map.get(id).cloned()).collect()
        };
        Ok((
            u32::try_from(sessions.len()).unwrap_or(u32::MAX),
            besides_shells(&sessions)?
                .into_iter()
                .map(|process| process.name)
                .collect(),
        ))
    }

    /// The names of the programs in a pane other than the shell the user types into.
    pub fn pane_activity(&self, id: SessionId) -> Result<Vec<String>, ProtocolError> {
        let session = lock(&self.map)
            .get(&id)
            .cloned()
            .ok_or(ProtocolError::UnknownSession { session: id })?;
        Ok(besides_shells(&[session])?
            .into_iter()
            .map(|process| process.name)
            .collect())
    }

    /// Whether nothing but the shell itself runs in the pane. A launched agent is idle while
    /// it waits at its prompt, whatever helpers it keeps running (MCP servers, for instance).
    pub fn is_idle(&self, id: SessionId) -> Result<bool, ProtocolError> {
        let Some(session) = lock(&self.map).get(&id).cloned() else {
            return Ok(true);
        };
        let agent = lock(&session.agent).current();
        match agent {
            Some((_, status)) if session.launched_at.is_some() => {
                Ok(matches!(status, AgentStatus::Idle | AgentStatus::Done))
            }
            _ => Ok(besides_shells(&[session])?.is_empty()),
        }
    }

    fn start(
        self: &Arc<Self>,
        record: &PaneRecord,
        cols: u16,
        rows: u16,
        subscriber: Option<(u64, SyncSender<ServerMessage>)>,
        resumed_agent: bool,
    ) -> Result<(Arc<Session>, Pump), ProtocolError> {
        let start_failed = |e: io::Error| ProtocolError::SessionStartFailed {
            reason: e.to_string(),
        };
        let winsize = winsize(cols, rows)?;
        let project = self
            .store
            .project_of_tab(record.tab)?
            .map(|project| project.name)
            .unwrap_or_default();
        let token = reaper::new_token().map_err(start_failed)?;
        let pane_env = PaneEnv {
            socket: &self.socket,
            id: record.id,
            name: &record.name,
            project: &project,
            token: &token,
        };
        let (child, master) = spawn_shell(winsize, record, &pane_env).map_err(start_failed)?;
        let reader = master.try_clone().map_err(start_failed)?;

        let input = master
            .try_clone()
            .and_then(PtyInput::start)
            .map_err(start_failed)?;
        let term = Term::new(
            Config {
                scrolling_history: SCROLLBACK_LINES,
                kitty_keyboard: true,
                ..Config::default()
            },
            &TermSize {
                cols: usize::from(cols),
                rows: usize::from(rows),
            },
            PtyReplies {
                input: input.clone(),
            },
        );
        let session = Arc::new(Session {
            id: record.id,
            root: record.root.clone(),
            master,
            input,
            marker: Marker::new(&token, child.id()),
            token,
            started: unix_now(),
            launched_at: record.command.as_ref().map(|_| Instant::now()),
            terminated_by_user: AtomicBool::new(false),
            emulator: Mutex::new(Emulator {
                term,
                processor: Processor::default(),
                seq: 0,
            }),
            agent: Mutex::new(Tracker::default()),
            pending_approval: Mutex::new(ApprovalState::default()),
            approval_tx_lock: Mutex::new(()),
            status_line: Mutex::new(None),
            status_line_from_hook: Mutex::new(false),
            status_line_cache: Mutex::new(agents::NativeMetaCache::default()),
            pane_git: Mutex::new(None),
            agent_session_id: Mutex::new(record.agent_session_id.clone()),
            agent_session_reported: AtomicBool::new(false),
            resumed_agent,
            subscribers: Mutex::new(
                subscriber
                    .map(|(connection, queue)| Subscriber {
                        connection,
                        queue,
                        lagging: false,
                    })
                    .into_iter()
                    .collect(),
            ),
            agent_feed: Arc::clone(&self.agent_feed),
        });
        let pump = Pump {
            session: Arc::clone(&session),
            sessions: Arc::clone(self),
            reader,
            child,
            last_output: None,
            consecutive_batches: 0,
        };
        Ok((session, pump))
    }

    /// Starts a newly inserted `PaneRecord` (used by `ApplyTemplate`).
    pub fn start_template_pane(
        self: &Arc<Self>,
        record: &PaneRecord,
        cols: u16,
        rows: u16,
        subscriber: Option<(u64, SyncSender<ServerMessage>)>,
    ) -> Result<PaneInfo, ProtocolError> {
        let mut map = lock(&self.map);
        let (session, pump) = self.start(record, cols, rows, subscriber, false)?;
        map.insert(record.id, Arc::clone(&session));
        pump.spawn();
        Ok(PaneInfo {
            id: record.id,
            tab: record.tab,
            name: record.name.clone(),
            running: true,
            pinned_cells: record.pinned_cells,
        })
    }

    /// Replaces a resumed agent that exited immediately with a fresh conversation, clearing
    /// the stale `agent_session_id` in SQLite and transferring attached subscribers to the
    /// replacement session so the pane survives.
    fn retry_without_resume(
        self: &Arc<Self>,
        id: SessionId,
        failed: &Arc<Session>,
        exit_code: Option<i32>,
    ) -> Option<Pump> {
        let (cols, rows) = failed.current_size();
        let (new_session, pump) = {
            let mut map = lock(&self.map);
            if !map.get(&id).is_some_and(|cur| Arc::ptr_eq(cur, failed)) {
                return None;
            }
            let mut record = self.store.pane(id).ok()??;
            let stale_id = record.agent_session_id.take();
            if let Err(e) = self.store.set_pane_agent_session_id(id, None) {
                eprintln!(
                    "trm-daemon: failed to clear stale agent session id for pane {}: {e}",
                    id.0
                );
            }
            let elapsed_ms = failed
                .launched_at
                .map(|t| t.elapsed().as_millis())
                .unwrap_or(0);
            eprintln!(
                "trm-daemon: pane {} ({}) resume exited fast (code={exit_code:?}, elapsed_ms={elapsed_ms}, session_id={}); retrying without resume",
                id.0,
                record.name,
                stale_id.as_deref().unwrap_or("none")
            );
            let (command, _) = restart_command(record.command, None);
            record.command = command;
            let (new_session, pump) = self.start(&record, cols, rows, None, false).ok()?;
            map.insert(id, Arc::clone(&new_session));
            (new_session, pump)
        };
        for subscriber in failed.take_subscribers() {
            new_session.attach(subscriber.connection, subscriber.queue);
        }
        Some(pump)
    }

    /// The shell ended by itself or was closed: the pane is gone unless `CloseProject`
    /// asked to preserve its row for reopen.
    fn finished(&self, id: SessionId) {
        // Held while the row goes too, or an `Attach` in between would start a new shell for a
        // pane that is about to disappear.
        let mut map = lock(&self.map);
        map.remove(&id);
        if lock(&self.preserve_rows).remove(&id) {
            return;
        }
        if let Err(e) = self.store.delete_pane(id) {
            eprintln!("trm-daemon: cannot remove the ended pane {id:?} from the workspace: {e}");
        }
    }
}

/// Ends the processes of closed sessions without making the caller wait. Their pumps see the
/// PTYs end and finish on their own.
fn end_processes(
    sessions: Vec<Arc<Session>>,
    closing: Arc<Mutex<HashMap<SessionId, ClosingSession>>>,
    survived: impl FnOnce(Vec<reaper::Process>) + Send + 'static,
) {
    if sessions.is_empty() {
        return;
    }
    thread::spawn(move || {
        let ids: Vec<SessionId> = sessions.iter().map(|s| s.id()).collect();
        let markers: Vec<Marker> = sessions.iter().map(|s| s.marker.clone()).collect();
        match reaper::terminate(&markers) {
            Ok(left) if left.is_empty() => {
                let mut map = lock(&closing);
                for id in ids {
                    map.remove(&id);
                }
            }
            Ok(left) => {
                let mut map = lock(&closing);
                for id in ids {
                    let still_alive = map
                        .get(&id)
                        .and_then(|entry| reaper::find(std::slice::from_ref(&entry.marker)).ok())
                        .is_some_and(|found| !found.is_empty());
                    if !still_alive {
                        map.remove(&id);
                    }
                }
                eprintln!("trm-daemon: processes of a closed pane are still alive: {left:?}");
                survived(left);
            }
            Err(e) => eprintln!("trm-daemon: cannot end the processes of a closed pane: {e}"),
        }
    });
}

/// The processes of `sessions` other than the shells that lead them. The leader of a pane
/// launched with a command is that program, not a shell, so it counts.
fn besides_shells(sessions: &[Arc<Session>]) -> Result<Vec<reaper::Process>, ProtocolError> {
    let markers: Vec<Marker> = sessions.iter().map(|s| s.marker.clone()).collect();
    let mut processes = reaper::find(&markers).map_err(|e| ProtocolError::ProcessLookupFailed {
        reason: e.to_string(),
    })?;
    processes.retain(|process| {
        sessions
            .iter()
            .all(|s| s.launched_at.is_some() || s.marker.leader() != process.pid)
    });
    Ok(processes)
}

/// The parameters of [`Sessions::create_pane`].
pub struct NewPane<'a> {
    pub tab: TabId,
    pub name: Option<&'a str>,
    pub cols: u16,
    pub rows: u16,
    pub placement: Placement,
    pub command: Option<&'a [String]>,
    pub cwd: Option<&'a str>,
}

/// Structured parameters for launching a coding agent in an existing project.
pub struct LaunchAgentRequest<'a> {
    pub project: ProjectId,
    pub tab: Option<TabId>,
    pub name: Option<&'a str>,
    pub agent: AgentKind,
    pub prompt: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub permission: CronPermission,
    pub cwd: Option<&'a str>,
}

/// Runs a single background thread per daemon that inspects `/proc/<pid>/cwd` for subscribed
/// panes, deduplicates directories, runs `git` once per unique repo/worktree directory, and
/// broadcasts `PaneGitChanged` only when a pane's git state changes.
fn spawn_git_monitor(weak: Weak<Sessions>, signal: Arc<(Mutex<GitSignal>, Condvar)>) {
    thread::spawn(move || {
        loop {
            let Some(sessions) = weak.upgrade() else {
                return;
            };
            refresh_subscribed_panes_git(&sessions);
            drop(sessions);

            let (lock, cv) = &*signal;
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            if guard.stop {
                return;
            }
            if guard.nudge {
                guard.nudge = false;
                continue;
            }
            let Ok((mut guard, _)) = cv.wait_timeout(guard, GIT_POLL_INTERVAL) else {
                return;
            };
            if guard.stop {
                return;
            }
            guard.nudge = false;
        }
    });
}

fn refresh_subscribed_panes_git(sessions: &Sessions) {
    let active: Vec<Arc<Session>> = lock(&sessions.map)
        .values()
        .filter(|s| s.has_subscribers())
        .cloned()
        .collect();
    if active.is_empty() {
        return;
    }

    let mut by_cwd: HashMap<PathBuf, Vec<Arc<Session>>> = HashMap::new();
    for session in active {
        let cwd = session.live_cwd();
        by_cwd.entry(cwd).or_default().push(session);
    }

    for (cwd, group) in by_cwd {
        let info = git::pane_summary(&cwd);
        for session in group {
            session.set_pane_git(info.clone());
        }
    }
}

/// Reads the PTY until the shell is gone, mirroring every byte into the emulator and the
/// subscribers.
pub struct Pump {
    session: Arc<Session>,
    sessions: Arc<Sessions>,
    reader: File,
    child: Child,
    last_output: Option<Instant>,
    consecutive_batches: u32,
}

impl Pump {
    pub fn spawn(self) {
        thread::spawn(move || self.run());
    }

    fn refresh_agent(&self) {
        self.session.refresh_agent();
        if let Some(session_id) = self.session.unreported_claude_session() {
            self.sessions.persist_agent_session_id(
                self.session.id,
                &self.session,
                session_id,
                false,
            );
        }
    }

    fn run(mut self) {
        let id = self.session.id;
        let mut buf = vec![0u8; MAX_PTY_CHUNK];
        let mut last_agent_check = Instant::now();
        loop {
            match self.next_batch(&mut buf) {
                Ok(Batch::Data(len)) => {
                    self.session.apply_output(&buf[..len]);
                    if last_agent_check.elapsed() >= AGENT_POLL {
                        self.refresh_agent();
                        last_agent_check = Instant::now();
                    }
                }
                Ok(Batch::Idle) => {
                    self.session.retry_lagging();
                    self.sessions.resync_lagging_feed();
                    self.refresh_agent();
                    last_agent_check = Instant::now();
                }
                Ok(Batch::Closed(len)) => {
                    if len > 0 {
                        self.session.apply_output(&buf[..len]);
                    }
                    break;
                }
                Err(e) => {
                    eprintln!("trm-daemon: reading the PTY of session {id:?} failed: {e}");
                    break;
                }
            }
        }

        let exit_code = match self.child.wait() {
            Ok(status) => status.code(),
            Err(e) => {
                eprintln!("trm-daemon: waiting for the shell of session {id:?} failed: {e}");
                None
            }
        };
        let failed_fast = !self.session.terminated_by_user.load(Ordering::Relaxed)
            && self
                .session
                .launched_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
            && exit_code != Some(0);
        if failed_fast
            && self.session.resumed_agent
            && let Some(pump) = self
                .sessions
                .retry_without_resume(id, &self.session, exit_code)
        {
            pump.spawn();
            return;
        }
        if failed_fast {
            self.session.announce_launch_failed(exit_code);
        }
        self.sessions.finished(id);
        self.session.announce_exit(exit_code);
    }

    /// Waits for output, using adaptive batching:
    /// - After an idle gap (>= [`INTERACTIVE_IDLE`]), flushes the first interactive writes
    ///   immediately after draining any already-buffered bytes (`wait_readable(ZERO)`).
    /// - During sustained output bursts, coalesces bytes over [`BATCH_WINDOW`] or until `buf`
    ///   is full.
    fn next_batch(&mut self, buf: &mut [u8]) -> io::Result<Batch> {
        if !self.wait_readable(IDLE_TICK)? {
            return Ok(Batch::Idle);
        }
        let now = Instant::now();
        if self
            .last_output
            .is_none_or(|last| now.saturating_duration_since(last) >= INTERACTIVE_IDLE)
        {
            self.consecutive_batches = 0;
        }
        let coalesce = self.consecutive_batches >= INTERACTIVE_BURST_BATCHES;
        let deadline = coalesce.then(|| now + BATCH_WINDOW);
        let mut filled = 0;
        loop {
            match self.reader.read(&mut buf[filled..]) {
                Ok(0) => return Ok(Batch::Closed(filled)),
                Ok(n) => filled += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) => {}
                // Linux reports "all slave ends closed" (the shell exited) as EIO.
                Err(e) if e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => {
                    return Ok(Batch::Closed(filled));
                }
                Err(e) => return Err(e),
            }
            if filled == buf.len() {
                self.record_flush(filled);
                return Ok(Batch::Data(filled));
            }
            let wait = match deadline {
                Some(end) => end.saturating_duration_since(Instant::now()),
                None => Duration::ZERO,
            };
            if (deadline.is_some() && wait.is_zero()) || !self.wait_readable(wait)? {
                self.record_flush(filled);
                return Ok(Batch::Data(filled));
            }
        }
    }

    fn record_flush(&mut self, bytes: usize) {
        self.last_output = Some(Instant::now());
        if bytes >= BURST_BYTES_THRESHOLD {
            self.consecutive_batches = INTERACTIVE_BURST_BATCHES;
        } else {
            self.consecutive_batches = self.consecutive_batches.saturating_add(1);
        }
    }

    /// `true` if the PTY has data (or hung up) within `timeout`.
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        let timeout = Timespec {
            tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(timeout.subsec_nanos()),
        };
        loop {
            let fd = self.reader.as_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN)];
            match poll(&mut fds, Some(&timeout)) {
                Ok(ready) => return Ok(ready > 0),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

enum Batch {
    /// Output of this many bytes is ready to apply.
    Data(usize),
    /// Nothing arrived within the idle tick.
    Idle,
    /// The shell is gone; the last `len` bytes were read before it hung up.
    Closed(usize),
}

fn winsize(cols: u16, rows: u16) -> Result<Winsize, ProtocolError> {
    let valid = 1..=MAX_TERMINAL_DIMENSION;
    if !valid.contains(&cols) || !valid.contains(&rows) {
        return Err(ProtocolError::InvalidSize { cols, rows });
    }
    Ok(Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    })
}

/// What a pane's shell learns about itself, so tools running in it (like `trm`) can find the
/// daemon and know which pane they are in.
struct PaneEnv<'a> {
    socket: &'a Path,
    id: SessionId,
    name: &'a str,
    project: &'a str,
    token: &'a str,
}

/// Every variable that ties a process to a pane.
const PANE_VARS: [&str; 6] = [
    "TRM_SOCKET",
    "TRM_PANE_ID",
    "TRM_PANE_NAME",
    "TRM_PROJECT",
    reaper::TOKEN_VAR,
    opencode::CLI_CONFIG_VAR,
];

/// Makes `command` independent of the pane this process may have been started from, so that
/// closing that pane does not end it.
pub(crate) fn leave_pane(command: &mut Command) {
    for name in PANE_VARS {
        command.env_remove(name);
    }
}

fn trm_ctl_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("trm");
    candidate.is_file().then_some(candidate)
}

/// Starts `$SHELL -l` (or `$SHELL -lc 'exec "$@"' trm <argv...>`) as the leader of a new
/// session whose controlling terminal is a fresh PTY. Returns the child and the PTY master.
fn spawn_shell(
    winsize: Winsize,
    pane: &PaneRecord,
    pane_env: &PaneEnv<'_>,
) -> io::Result<(Child, File)> {
    let pty = rustix_openpty::openpty(None, Some(&winsize))?;
    let mut command = Command::new(login_shell());
    if let Some(argv) = &pane.command {
        let mut args = argv.clone();
        launch::prepare_pane_launch(
            &mut args,
            &mut command,
            trm_ctl_exe().as_deref(),
            pane_env.socket.parent(),
        );
        command.args(["-lc", "exec \"$@\"", "trm"]).args(&args);
    } else {
        command.arg("-l");
    }
    command
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .env("TRM_SOCKET", pane_env.socket)
        .env("TRM_PANE_ID", pane_env.id.0.to_string())
        .env("TRM_PANE_NAME", pane_env.name)
        .env("TRM_PROJECT", pane_env.project)
        .env(reaper::TOKEN_VAR, pane_env.token)
        .stdin(Stdio::from(pty.user.try_clone()?))
        .stdout(Stdio::from(pty.user.try_clone()?))
        .stderr(Stdio::from(pty.user));
    // `wsl.exe -e` does not export a locale; without one, UTF-8 output is garbled.
    if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
        command.env("LANG", "C.UTF-8");
    }
    // The project's root, or the home directory if it no longer exists.
    if Path::new(&pane.root).is_dir() {
        command.current_dir(&pane.root);
    } else if let Some(home) = std::env::var_os("HOME") {
        command.current_dir(home);
    }
    // SAFETY: the closure only makes the async-signal-safe `setsid` and `ioctl` syscalls
    // between fork and exec, and allocates nothing.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
    let child = command.spawn()?;
    // `command` owns the parent's copies of the slave side. They must be closed now, or the
    // master would never report that the shell exited.
    drop(command);
    Ok((child, File::from(pty.controller)))
}

/// `$SHELL`, else the shell recorded for the current user in `/etc/passwd`, else `/bin/sh`.
/// `wsl.exe -e` does not set `SHELL`, so the passwd entry is the normal source here.
pub(crate) fn login_shell() -> OsString {
    if let Some(shell) = std::env::var_os("SHELL").filter(|shell| !shell.is_empty()) {
        return shell;
    }
    match std::fs::read_to_string("/etc/passwd") {
        Ok(passwd) => {
            let uid = rustix::process::getuid().as_raw().to_string();
            passwd_shell(&passwd, &uid).map_or_else(|| "/bin/sh".into(), OsString::from)
        }
        Err(e) => {
            eprintln!("trm-daemon: cannot read /etc/passwd ({e}); using /bin/sh");
            "/bin/sh".into()
        }
    }
}

fn passwd_shell<'a>(passwd: &'a str, uid: &str) -> Option<&'a str> {
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        match (fields.get(2), fields.get(6)) {
            (Some(found), Some(shell)) if *found == uid && !shell.is_empty() => Some(*shell),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::passwd_shell;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
        sebac:x:1000:1000:S,,,:/home/sebac:/usr/bin/zsh\n\
        broken:x:2000\n\
        noshell:x:3000:3000::/home/noshell:\n";

    #[test]
    fn finds_the_shell_of_a_uid() {
        assert_eq!(passwd_shell(PASSWD, "0"), Some("/bin/bash"));
        assert_eq!(passwd_shell(PASSWD, "1000"), Some("/usr/bin/zsh"));
    }

    #[test]
    fn ignores_missing_malformed_and_empty_entries() {
        assert_eq!(passwd_shell(PASSWD, "4242"), None);
        assert_eq!(passwd_shell(PASSWD, "2000"), None);
        assert_eq!(passwd_shell(PASSWD, "3000"), None);
    }

    #[test]
    fn restart_command_resumes_all_three_agents_and_validates_id() {
        use super::restart_command;

        assert_eq!(
            restart_command(Some(vec!["claude".to_owned()]), Some("sess-1")),
            (
                Some(vec![
                    "claude".to_owned(),
                    "--resume".to_owned(),
                    "sess-1".to_owned(),
                ]),
                true,
            )
        );
        assert_eq!(
            restart_command(
                Some(vec![
                    "/usr/bin/agy".to_owned(),
                    "--mode".to_owned(),
                    "auto".to_owned(),
                    "-i".to_owned(),
                    "do not repeat".to_owned(),
                ]),
                Some("conv-2"),
            ),
            (
                Some(vec![
                    "/usr/bin/agy".to_owned(),
                    "--mode".to_owned(),
                    "auto".to_owned(),
                    "--resume".to_owned(),
                    "conv-2".to_owned(),
                ]),
                true,
            )
        );
        assert_eq!(
            restart_command(
                Some(vec!["opencode".to_owned(), "--auto".to_owned()]),
                Some("oc-3"),
            ),
            (
                Some(vec![
                    "opencode".to_owned(),
                    "--auto".to_owned(),
                    "--session".to_owned(),
                    "oc-3".to_owned(),
                ]),
                true,
            )
        );
        // Invalid IDs fall back to starting fresh.
        assert_eq!(
            restart_command(Some(vec!["claude".to_owned()]), Some("--flag")),
            (Some(vec!["claude".to_owned()]), false)
        );
        assert_eq!(
            restart_command(Some(vec!["claude".to_owned()]), Some("../escape")),
            (Some(vec!["claude".to_owned()]), false)
        );
        assert_eq!(
            restart_command(Some(vec!["agy".to_owned()]), None),
            (Some(vec!["agy".to_owned()]), false)
        );
        // Non-agent commands still open a plain shell.
        assert_eq!(
            restart_command(Some(vec!["rm".to_owned(), "-rf".to_owned()]), Some("x")),
            (None, false)
        );
    }
}
