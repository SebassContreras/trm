//! Connection-scoped runner for saved shell commands executed via `trm-daemon`'s `RunCommand`.
//!
//! Because `RunCommand` / `KillCommand` / `CommandFinished` are scoped to the originating daemon
//! connection in `trm-proto`, each launched command owns a lightweight background task with its
//! own Unix socket connection until `CommandFinished` arrives or the server shuts down.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use jiff::Timestamp;
use tokio::{
    net::unix::{OwnedReadHalf, OwnedWriteHalf},
    sync::{mpsc, watch},
    time::Instant,
};
use trm_proto::{ClientMessage, CommandRunId, ProjectId, ServerMessage};

use crate::{
    api::{CommandRunDto, CommandRunStatusDto},
    daemon::{BridgeError, DaemonHub, connect_and_hello, read_frame_async, send_cancellable},
};

const MAX_RETAINED_RUNS: usize = 50;
const MAX_ACTIVE_RUNS: usize = 8;
const MAX_RUN_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_KILL_RETRIES: u8 = 25;
/// Slightly above `trm-daemon`'s 60-minute `RUN_TIMEOUT` so hung daemon sockets always terminate.
const MAX_RUN_DURATION: Duration = Duration::from_secs(65 * 60);

/// Parameters for launching a saved command via [`CommandRunManager::start`].
pub struct StartCommandRun {
    pub daemon_id: String,
    pub socket: PathBuf,
    pub command_id: u64,
    pub title: String,
    pub command: String,
    pub project: ProjectId,
    pub project_name: String,
    pub cwd: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum StartRunError {
    #[error("too many commands are already running (limit {MAX_ACTIVE_RUNS})")]
    TooManyActive,
    #[error(transparent)]
    Bridge(#[from] BridgeError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillOutcome {
    Signaled,
    AlreadyFinished,
    NotFound,
}

/// Manages active and recent `RunCommand` executions for `trm-web`.
#[derive(Clone)]
pub struct CommandRunManager {
    next_id: Arc<AtomicU64>,
    runs: Arc<RwLock<Vec<CommandRunDto>>>,
    kills: Arc<RwLock<HashMap<u64, mpsc::Sender<()>>>>,
}

impl Default for CommandRunManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandRunManager {
    pub fn new() -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            runs: Arc::new(RwLock::new(Vec::new())),
            kills: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Returns recent command runs for `daemon_id`, newest first.
    pub fn list(&self, daemon_id: &str) -> Vec<CommandRunDto> {
        let guard = self
            .runs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .rev()
            .filter(|dto| dto.daemon_id == daemon_id)
            .cloned()
            .collect()
    }

    /// Launches `spec.command` in `spec.project` via the pinned `spec.socket` and tracks it until
    /// completion.
    pub async fn start(
        &self,
        hub: &DaemonHub,
        spec: StartCommandRun,
    ) -> Result<CommandRunDto, StartRunError> {
        let active_count = self
            .kills
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if active_count >= MAX_ACTIVE_RUNS {
            return Err(StartRunError::TooManyActive);
        }

        let mut shutdown = hub.subscribe_shutdown();
        let (mut reader, mut writer) = connect_and_hello(&spec.socket, &mut shutdown).await?;

        let run_num = self.next_id.fetch_add(1, Ordering::Relaxed);
        let run_id = CommandRunId(run_num);
        send_cancellable(
            &mut writer,
            &ClientMessage::RunCommand {
                run: run_id,
                project: spec.project,
                cwd: spec.cwd,
                command: spec.command.clone(),
            },
            &mut shutdown,
        )
        .await?;

        let started_at = Timestamp::now().as_second();
        let dto = CommandRunDto {
            id: run_num,
            daemon_id: spec.daemon_id,
            command_id: spec.command_id,
            title: spec.title,
            command: spec.command,
            project: spec.project.0,
            project_name: spec.project_name,
            status: CommandRunStatusDto::Running,
            exit_code: None,
            output: String::new(),
            started_at,
            finished_at: None,
        };

        let (kill_tx, mut kill_rx) = mpsc::channel::<()>(1);
        {
            let mut kills = self
                .kills
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if kills.len() >= MAX_ACTIVE_RUNS {
                return Err(StartRunError::TooManyActive);
            }
            kills.insert(run_num, kill_tx);
        }
        {
            let mut runs = self
                .runs
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            runs.push(dto.clone());
            trim_runs(&mut runs);
        }

        let manager = self.clone();
        tokio::spawn(async move {
            let outcome =
                supervise_run(run_id, &mut reader, &mut writer, &mut kill_rx, &mut shutdown).await;
            manager.finish(run_num, outcome);
        });

        Ok(dto)
    }

    /// Requests termination of a running command belonging to `daemon_id`.
    pub fn kill(&self, daemon_id: &str, run_num: u64) -> KillOutcome {
        let belongs = self
            .runs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|e| e.id == run_num && e.daemon_id == daemon_id)
            .map(|e| e.status);
        let Some(status) = belongs else {
            return KillOutcome::NotFound;
        };
        if status != CommandRunStatusDto::Running {
            return KillOutcome::AlreadyFinished;
        }
        let tx = {
            let kills = self
                .kills
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kills.get(&run_num).cloned()
        };
        let Some(tx) = tx else {
            return KillOutcome::AlreadyFinished;
        };
        match tx.try_send(()) {
            Ok(()) | Err(mpsc::error::TrySendError::Full(())) => KillOutcome::Signaled,
            Err(mpsc::error::TrySendError::Closed(())) => KillOutcome::AlreadyFinished,
        }
    }

    fn finish(&self, run_num: u64, outcome: Result<(Option<i32>, String), BridgeError>) {
        {
            let mut kills = self
                .kills
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            kills.remove(&run_num);
        }
        let finished_at = Timestamp::now().as_second();
        let mut runs = self
            .runs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = runs.iter_mut().find(|e| e.id == run_num) else {
            return;
        };
        entry.finished_at = Some(finished_at);
        match outcome {
            Ok((exit_code, output)) => {
                entry.exit_code = exit_code;
                entry.output = truncate_tail_utf8(&output, MAX_RUN_OUTPUT_BYTES);
                entry.status = if exit_code == Some(0) {
                    CommandRunStatusDto::Succeeded
                } else {
                    CommandRunStatusDto::Failed
                };
            }
            Err(err) => {
                eprintln!("trm-web: command run {run_num} ended with bridge error: {err}");
                entry.status = CommandRunStatusDto::Failed;
                entry.output = public_bridge_error(&err).to_owned();
            }
        }
    }
}

async fn supervise_run(
    run_id: CommandRunId,
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    kill_rx: &mut mpsc::Receiver<()>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<(Option<i32>, String), BridgeError> {
    let deadline = Instant::now() + MAX_RUN_DURATION;
    let mut kill_requested = false;
    let mut kill_retries: u8 = 0;
    let mut retry_kill = tokio::time::interval(Duration::from_millis(200));
    retry_kill.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if *shutdown.borrow() {
            return Err(BridgeError::Eof);
        }
        tokio::select! {
            _ = shutdown.changed() => {
                return Err(BridgeError::Eof);
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Err(BridgeError::Timeout);
            }
            recv = kill_rx.recv(), if !kill_requested => {
                if recv.is_some() {
                    kill_requested = true;
                    send_cancellable(
                        writer,
                        &ClientMessage::KillCommand { run: run_id },
                        shutdown,
                    ).await?;
                    retry_kill.reset();
                }
            }
            _ = retry_kill.tick(), if kill_requested && kill_retries < MAX_KILL_RETRIES => {
                // `KillCommand` is a no-op if `trm-daemon` has not registered the child yet.
                kill_retries = kill_retries.saturating_add(1);
                send_cancellable(
                    writer,
                    &ClientMessage::KillCommand { run: run_id },
                    shutdown,
                ).await?;
            }
            msg = read_frame_async::<ServerMessage, _>(reader) => {
                match msg? {
                    ServerMessage::CommandFinished { run, exit_code, output } if run == run_id => {
                        return Ok((exit_code, output));
                    }
                    ServerMessage::Error(e) => {
                        return Err(BridgeError::Protocol(e));
                    }
                    _ => {}
                }
            }
        }
    }
}

fn trim_runs(runs: &mut Vec<CommandRunDto>) {
    while runs.len() > MAX_RETAINED_RUNS {
        let Some(pos) = runs
            .iter()
            .position(|e| e.status != CommandRunStatusDto::Running)
        else {
            break;
        };
        runs.remove(pos);
    }
}

fn truncate_tail_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…\n{}", &s[start..])
}

fn public_bridge_error(err: &BridgeError) -> &'static str {
    match err {
        BridgeError::Timeout => "command timed out waiting for daemon",
        BridgeError::Eof => "daemon connection closed before command finished",
        BridgeError::Protocol(_) => "daemon rejected command",
        BridgeError::BadHandshake | BridgeError::Codec(_) | BridgeError::FrameTooLarge { .. } => {
            "daemon protocol error"
        }
        BridgeError::Io(_) => "could not reach trm-daemon",
    }
}
