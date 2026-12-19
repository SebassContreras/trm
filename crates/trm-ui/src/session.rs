//! Slice 0 probe: keeps one daemon connection open, pings it every second and records
//! the numbers needed to judge stdio-transport health (latency, uptime, stalls).

use std::{
    fs::OpenOptions,
    io::{BufReader, Write},
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, ProtocolError, ServerMessage, read_frame,
    write_frame,
};

use crate::transport::{StdioTransport, TransportError};

const PING_INTERVAL: Duration = Duration::from_secs(1);
/// A gap between two pings longer than this is logged (sleep/resume, stalled pipe).
const STALL_THRESHOLD: Duration = Duration::from_secs(3);
const SUMMARY_EVERY: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Connecting,
    Connected,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct SessionStatus {
    pub phase: Phase,
    pub daemon_pid: Option<u32>,
    pub connected_at: Option<Instant>,
    pub handshake: Option<Duration>,
    pub pings: u64,
    pub last_rtt: Option<Duration>,
    pub max_rtt: Duration,
    pub last_reply_at: Option<Instant>,
    pub failure: Option<String>,
}

pub type SharedStatus = Arc<Mutex<SessionStatus>>;

#[derive(Debug, thiserror::Error)]
enum SessionError {
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("the daemon rejected the connection: {0}")]
    Rejected(#[from] ProtocolError),
    #[error("the connection closed before the daemon replied")]
    Closed,
    #[error("unexpected reply from the daemon: {0:?}")]
    Unexpected(ServerMessage),
}

/// Appends one line to `%TEMP%/trm-probe.log` so long runs can be judged without watching.
fn log_event(message: &str) {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = std::env::temp_dir().join("trm-probe.log");
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut file| writeln!(file, "unix={unix} {message}"));
    if let Err(e) = written {
        eprintln!("trm-ui: cannot write {}: {e}", path.display());
    }
}

pub fn snapshot(status: &SharedStatus) -> SessionStatus {
    status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn update(status: &SharedStatus, change: impl FnOnce(&mut SessionStatus)) {
    change(&mut status.lock().unwrap_or_else(PoisonError::into_inner));
}

/// Starts the probe on its own thread; progress is published through `status`.
pub fn spawn(daemon_path: String, status: SharedStatus) {
    thread::spawn(move || {
        if let Err(message) = run(&daemon_path, &status) {
            log_event(&format!("FAILED {message}"));
            update(&status, |s| {
                s.phase = Phase::Failed;
                s.failure = Some(message);
            });
        }
    });
}

fn run(daemon_path: &str, status: &SharedStatus) -> Result<(), String> {
    let mut transport = StdioTransport::spawn_wsl(daemon_path).map_err(|e| e.to_string())?;
    match drive(&mut transport, status) {
        Ok(()) => Ok(()),
        Err(error) => {
            let stderr = transport.stop_and_collect_stderr();
            Err(if stderr.is_empty() {
                error.to_string()
            } else {
                format!("{error} (wsl: {stderr})")
            })
        }
    }
}

fn drive(transport: &mut StdioTransport, status: &SharedStatus) -> Result<(), SessionError> {
    let mut reader = BufReader::new(&mut transport.stdout);
    let writer = &mut transport.stdin;

    let started = Instant::now();
    write_frame(
        writer,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
    )?;
    let daemon_pid = match read_reply(&mut reader)? {
        ServerMessage::Hello { daemon_pid, .. } => daemon_pid,
        ServerMessage::Error(e) => return Err(e.into()),
        other => return Err(SessionError::Unexpected(other)),
    };
    let now = Instant::now();
    log_event(&format!(
        "connected daemon_pid={daemon_pid} handshake_ms={:.2}",
        (now - started).as_secs_f64() * 1000.0
    ));
    update(status, |s| {
        s.phase = Phase::Connected;
        s.daemon_pid = Some(daemon_pid);
        s.connected_at = Some(now);
        s.last_reply_at = Some(now);
        s.handshake = Some(now - started);
    });

    let mut last_ok = now;
    for seq in 1_u64.. {
        thread::sleep(PING_INTERVAL);
        let sent = Instant::now();
        write_frame(writer, &ClientMessage::Ping { seq })?;
        match read_reply(&mut reader)? {
            ServerMessage::Pong { seq: echoed } if echoed == seq => {}
            ServerMessage::Error(e) => return Err(e.into()),
            other => return Err(SessionError::Unexpected(other)),
        }
        let rtt = sent.elapsed();
        let since_previous = sent.duration_since(last_ok);
        if since_previous > PING_INTERVAL + STALL_THRESHOLD {
            log_event(&format!(
                "gap seq={seq} since_previous_ping_s={:.1} rtt_ms={:.2}",
                since_previous.as_secs_f64(),
                rtt.as_secs_f64() * 1000.0
            ));
        }
        last_ok = Instant::now();
        if seq % SUMMARY_EVERY == 0 {
            log_event(&format!(
                "alive pings={seq} last_rtt_ms={:.2}",
                rtt.as_secs_f64() * 1000.0
            ));
        }
        update(status, |s| {
            s.pings = seq;
            s.last_rtt = Some(rtt);
            s.max_rtt = s.max_rtt.max(rtt);
            s.last_reply_at = Some(Instant::now());
        });
    }
    Ok(())
}

fn read_reply(reader: &mut impl std::io::Read) -> Result<ServerMessage, SessionError> {
    read_frame::<ServerMessage, _>(reader)?.ok_or(SessionError::Closed)
}
