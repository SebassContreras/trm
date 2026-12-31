//! UX-S13 E2E: Claude Code lifecycle hooks via `trm hook <event>`, token verification,
//! timeout/exit-0 resilience when the daemon is gone, and agy unaffected.

use std::{
    error::Error,
    fs,
    os::unix::fs::PermissionsExt,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags};
use tempfile::TempDir;
use trm_proto::{
    AgentKind, AgentStatus, ClientMessage, PROTOCOL_VERSION, Placement, ProjectId, ProtocolError,
    ServerMessage, SessionId, TabId, UsageWindowKind, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(20);
const DAEMON_BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

fn ctl_bin() -> PathBuf {
    Path::new(DAEMON_BIN).with_file_name("trm")
}

struct Daemon {
    child: std::process::Child,
    socket: PathBuf,
    dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(bin_dir: &Path, dir: TempDir) -> Result<Self, Box<dyn Error>> {
        let socket = dir.path().join("state/daemon.sock");
        fs::write(
            dir.path().join(".bash_profile"),
            format!("export PATH=\"{}:$PATH\"\n", bin_dir.display()),
        )?;
        let child = Command::new(DAEMON_BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null())
            .spawn()?;
        let daemon = Self { child, socket, dir };
        eventually("the daemon socket", || {
            Ok(UnixStream::connect(&daemon.socket).ok())
        })?;
        Ok(daemon)
    }

    fn restart(&mut self) -> TestResult {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.socket);
        self.child = Command::new(DAEMON_BIN)
            .args(["serve", "--socket"])
            .arg(&self.socket)
            .env("HOME", self.dir.path())
            .env("SHELL", "/bin/bash")
            .stdin(Stdio::null())
            .spawn()?;
        eventually("the restarted daemon socket", || {
            Ok(UnixStream::connect(&self.socket).ok())
        })?;
        Ok(())
    }

    /// Waits until the daemon has saved the agent session of a pane. `trm hook` and
    /// `trm statusline` wait for that 800 ms at most, which a busy machine can exceed.
    fn wait_for_saved_session(&self, pane: SessionId, agent_session: &str) -> TestResult {
        let db = Connection::open_with_flags(
            self.socket.with_file_name("workspace.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let id = i64::try_from(pane.0)?;
        eventually(&format!("{agent_session} to be saved"), || {
            let saved: Option<String> = db.query_row(
                "SELECT agent_session_id FROM panes WHERE id = ?1",
                [id],
                |row| row.get(0),
            )?;
            Ok((saved.as_deref() == Some(agent_session)).then_some(()))
        })
    }

    fn client(&self) -> Result<Client, Box<dyn Error>> {
        let stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        let mut client = Client {
            stream,
            models: Vec::new(),
        };
        match client.call(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })? {
            ServerMessage::Hello { .. } => Ok(client),
            other => Err(format!("expected Hello, got {other:?}").into()),
        }
    }
}

struct Client {
    stream: UnixStream,
    /// Models of the status lines that arrived between a request and its answer.
    models: Vec<(SessionId, Option<String>)>,
}

impl Client {
    fn call(&mut self, msg: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.stream, msg)?;
        loop {
            let Some(reply) = read_frame::<ServerMessage, _>(&mut self.stream)? else {
                return Err("daemon closed the connection".into());
            };
            match reply {
                ServerMessage::PtyOutput { .. }
                | ServerMessage::Snapshot { .. }
                | ServerMessage::AgentStatus { .. }
                | ServerMessage::SessionExited { .. } => continue,
                ServerMessage::AgentStatusLineChanged {
                    session,
                    status_line,
                } => self.models.push((session, status_line.model)),
                other => return Ok(other),
            }
        }
    }

    fn next_agent_status(&mut self, target: SessionId) -> Result<(AgentKind, AgentStatus), Box<dyn Error>> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if Instant::now() >= deadline {
                return Err("timed out waiting for AgentStatus".into());
            }
            let Some(msg) = read_frame::<ServerMessage, _>(&mut self.stream)? else {
                return Err("daemon closed the connection".into());
            };
            if let ServerMessage::AgentStatus {
                session,
                agent,
                status,
            } = msg
                && session == target
            {
                return Ok((agent, status));
            }
        }
    }

    fn create_project(&mut self, name: &str, root: &Path) -> Result<ProjectId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok(project.id),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn create_tab(&mut self, project: ProjectId, title: &str) -> Result<TabId, Box<dyn Error>> {
        match self.call(&ClientMessage::CreateTab {
            project,
            title: title.to_owned(),
        })? {
            ServerMessage::TabCreated { tab } => Ok(tab.id),
            other => Err(format!("expected TabCreated, got {other:?}").into()),
        }
    }

    fn read_screen(&mut self, session: SessionId) -> Result<Vec<String>, Box<dyn Error>> {
        match self.call(&ClientMessage::ReadScreen {
            session,
            history: 0,
        })? {
            ServerMessage::ScreenText { lines, .. } => Ok(lines),
            other => Err(format!("expected ScreenText, got {other:?}").into()),
        }
    }
}

fn eventually<T>(
    what: &str,
    mut check: impl FnMut() -> Result<Option<T>, Box<dyn Error>>,
) -> Result<T, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}").into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn claude_hooks_drive_agent_status_and_reject_bad_tokens() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;

    // Place a copy/symlink of `trm` next to `trm-daemon`? Wait: both binaries already live in
    // target/debug/, so `trm_ctl_exe()` finds `trm` right next to `trm-daemon`.
    let fake_claude = bin_dir.join("claude");
    fs::write(
        &fake_claude,
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

settings = None
args = sys.argv[1:]
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])

def run_hook(name):
    cmd = settings["hooks"][name][0]["hooks"][0]["command"]
    subprocess.run(cmd, shell=True, input=b'{"prompt":"secret"}', check=True)

run_hook("UserPromptSubmit")
time.sleep(0.15)
run_hook("PermissionRequest")
time.sleep(0.15)
run_hook("Stop")
time.sleep(0.15)
"#,
    )?;
    let mut perms = fs::metadata(&fake_claude)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_claude, perms)?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;

    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 80,
        rows: 24,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Claude, AgentStatus::Working)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Claude, AgentStatus::WaitingApproval)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Claude, AgentStatus::Idle)
    );

    // Wrong token is refused.
    let mut attacker = daemon.client()?;
    let err = attacker.call(&ClientMessage::AgentHook {
        session: pane.id,
        token: "wrong-token".to_owned(),
        event: "Stop".to_owned(),
        permission_mode: None,
        error: None,
    })?;
    assert!(matches!(
        err,
        ServerMessage::Error(ProtocolError::InvalidCommand { .. })
    ));
    Ok(())
}

/// The footer of Claude Code 2.1.358 counts its background shells, also while it works.
#[test]
fn claude_waits_for_its_shells_after_the_stop_but_not_for_servers() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    write_executable(
        &bin_dir.join("claude"),
        r#"#!/usr/bin/env python3
import json, os, signal, socket, subprocess, sys, time

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])

def run_hook(name):
    cmd = settings["hooks"][name][0]["hooks"][0]["command"]
    subprocess.run(cmd, shell=True, input=b"{}", check=True)

def draw(footer):
    line = "\u2500" * 20
    sys.stdout.write(f"\x1b[2J\x1b[H{line}\r\n\u276f\r\n{line}\r\n  \u23f5\u23f5 auto mode on{footer}")
    sys.stdout.flush()
    time.sleep(0.4)

def shell(command):
    return subprocess.Popen(["bash", "-c", command + "; :"], start_new_session=True)

def end(process):
    os.killpg(process.pid, signal.SIGKILL)
    process.wait()

# 1. The turn ends while tests run in the background.
run_hook("UserPromptSubmit")
tests = shell("sleep 60")
draw(" \u00b7 1 shell \u00b7 esc to interrupt \u00b7 \u2193 to manage")
run_hook("Stop")
draw(" \u00b7 1 shell \u00b7 \u2193 to manage")
end(tests)

# 2. They finish and Claude goes on, now with a server.
run_hook("UserPromptSubmit")
low = int(open("/proc/sys/net/ipv4/ip_local_port_range").read().split()[0])
for port in range(low - 1, low - 200, -1):
    with socket.socket() as probe:
        try:
            probe.bind(("127.0.0.1", port))
            break
        except OSError:
            continue
server = shell(f"timeout 60 python3 -m http.server {port} --bind 127.0.0.1 >/dev/null 2>&1")
while True:
    try:
        socket.create_connection(("127.0.0.1", port), 1).close()
        break
    except OSError:
        time.sleep(0.05)
draw(" \u00b7 1 shell \u00b7 esc to interrupt \u00b7 \u2193 to manage")
run_hook("Stop")
draw(" \u00b7 1 shell \u00b7 \u2193 to manage")

# 3. Tests next to the server.
run_hook("UserPromptSubmit")
tests = shell("sleep 60")
draw(" \u00b7 2 shells \u00b7 esc to interrupt \u00b7 \u2193 to manage")
run_hook("Stop")
draw(" \u00b7 2 shells \u00b7 \u2193 to manage")
end(tests)
end(server)
"#,
    )?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // The screen may be polled before the first hook.
    let mut seen = vec![client.next_agent_status(pane.id)?.1];
    seen.retain(|status| *status != AgentStatus::Idle);
    while seen.len() < 6 {
        seen.push(client.next_agent_status(pane.id)?.1);
    }
    // Ends the shells too, which are in sessions of their own.
    client.call(&ClientMessage::KillSession { session: pane.id })?;
    assert_eq!(
        seen,
        [
            AgentStatus::Working,
            AgentStatus::WaitingShells,
            AgentStatus::Working,
            AgentStatus::Idle,
            AgentStatus::Working,
            AgentStatus::WaitingShells,
        ]
    );
    Ok(())
}

/// `agy` reports every background task (including dev servers) in `task_count`, and its commands
/// often `exec` directly into the server binary without keeping a `bash` wrapper alive. Servers
/// listening on a chosen TCP port must settle to `Idle` both when already bound and when they bind
/// after the turn ends.
#[test]
fn agy_waits_for_its_tasks_but_not_for_servers() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    write_executable(
        &bin_dir.join("agy"),
        r#"#!/usr/bin/env python3
import json, os, signal, socket, subprocess, sys, time

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
sl_cmd = settings["statusLine"]["command"]

def emit(payload):
    subprocess.run(sl_cmd, shell=True, input=json.dumps(payload).encode(), check=True)

def pick_port():
    low = int(open("/proc/sys/net/ipv4/ip_local_port_range").read().split()[0])
    for port in range(low - 201, low - 400, -1):
        with socket.socket() as probe:
            try:
                probe.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    raise RuntimeError("no free non-ephemeral port")

def wait_listening(port):
    while True:
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return
        except OSError:
            time.sleep(0.05)

def end(process):
    os.killpg(process.pid, signal.SIGKILL)
    process.wait()

# 1. Finite background task -> WaitingShells.
emit({"agent_state": "working"})
tests = subprocess.Popen(["sleep", "60"], start_new_session=True)
time.sleep(0.2)
emit({"agent_state": "idle", "task_count": 1})
time.sleep(0.4)
end(tests)

# 2. Direct child server (no bash wrapper) already listening -> Idle.
emit({"agent_state": "working"})
port = pick_port()
server = subprocess.Popen(
    [sys.executable, "-m", "http.server", str(port), "--bind", "127.0.0.1"],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
    start_new_session=True,
)
wait_listening(port)
emit({"agent_state": "idle", "task_count": 1})
time.sleep(0.4)

# 3. Finite task alongside the server (`task_count: 2`) -> WaitingShells.
emit({"agent_state": "working"})
tests = subprocess.Popen(["sleep", "60"], start_new_session=True)
time.sleep(0.2)
emit({"agent_state": "idle", "task_count": 2})
time.sleep(0.4)
end(tests)
end(server)

# 4. Server binds its port AFTER agy goes idle -> WaitingShells, then Idle once bound.
emit({"agent_state": "working"})
port2 = pick_port()
delayed = subprocess.Popen(
    [
        sys.executable,
        "-c",
        f"import socket, time; time.sleep(0.6); s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(('127.0.0.1', {port2})); s.listen(1); time.sleep(60)",
    ],
    start_new_session=True,
)
time.sleep(0.1)
emit({"agent_state": "idle", "task_count": 1})
wait_listening(port2)
time.sleep(0.8)
end(delayed)
"#,
    )?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["agy".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    let mut seen = vec![client.next_agent_status(pane.id)?.1];
    seen.retain(|status| *status != AgentStatus::Idle);
    while seen.len() < 9 {
        seen.push(client.next_agent_status(pane.id)?.1);
    }
    client.call(&ClientMessage::KillSession { session: pane.id })?;
    assert_eq!(
        seen,
        [
            AgentStatus::Working,
            AgentStatus::WaitingShells,
            AgentStatus::Working,
            AgentStatus::Idle,
            AgentStatus::Working,
            AgentStatus::WaitingShells,
            AgentStatus::Working,
            AgentStatus::WaitingShells,
            AgentStatus::Idle,
        ]
    );
    Ok(())
}

#[test]
fn trm_hook_exits_zero_silently_when_daemon_is_gone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let missing_sock = dir.path().join("missing.sock");
    let start = Instant::now();
    let out = Command::new(ctl_bin())
        .args(["--socket"])
        .arg(&missing_sock)
        .args(["hook", "Stop"])
        .env("TRM_PANE_ID", "1")
        .env("TRM_SESSION_TOKEN", "abc")
        .stdin(Stdio::null())
        .output()?;
    assert!(out.status.success(), "trm hook must exit 0");
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty());
    assert!(start.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[test]
fn agy_statusline_drives_agent_status_including_background_tasks_and_ask_question() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;

    let fake_agy = bin_dir.join("agy");
    fs::write(
        &fake_agy,
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

settings = None
args = sys.argv[1:]
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])

assert settings is not None, "expected --settings injected for agy"
assert settings["statusLine"].get("stack_with_default") is True
sl_cmd = settings["statusLine"]["command"]

def emit(payload):
    subprocess.run(
        sl_cmd,
        shell=True,
        input=json.dumps(payload).encode(),
        check=True,
    )

# 1. Active turn.
emit({"agent_state": "working", "model": {"display_name": "Gemini Neon (High)"}})
time.sleep(0.2)

# 2. Background command running after turn ended (`agent_state` is idle, `task_count` is 1,
#    and screen has NO spinner) -> is WaitingShells.
emit({"agent_state": "idle", "task_count": 1, "model": {"display_name": "Gemini Neon (High)"}})
time.sleep(0.5)

# 3. Tool confirmation dialog (`tool_confirmation_pending: true`) -> WaitingApproval.
emit({
    "agent_state": "tool_use",
    "tool_confirmation_pending": True,
    "model": {"display_name": "Gemini Neon (High)"},
})
time.sleep(0.2)

# 4. Approved tool running -> Working.
emit({"agent_state": "tool_use", "model": {"display_name": "Gemini Neon (High)"}})
time.sleep(0.2)

# 5. Interactive `ask_question` UI while `agent_state` stays `tool_use` -> WaitingApproval.
sys.stdout.write(
    "\nQuestion 1/1: Pick one\n> 1. Option A\n  2. Option B\n  ↑/↓ Navigate · enter Select · esc Skip\n"
)
sys.stdout.flush()
time.sleep(0.45)
# Repeated `tool_use` callback must not clobber WaitingApproval.
emit({"agent_state": "tool_use", "model": {"display_name": "Gemini Neon (High)"}})
time.sleep(0.2)

# 6. Turn finishes -> Idle.
sys.stdout.write("\x1b[2J\x1b[H● Done.\n>\n")
sys.stdout.flush()
emit({"agent_state": "idle", "model": {"display_name": "Gemini Neon (High)"}})
time.sleep(0.3)
"#,
    )?;
    let mut perms = fs::metadata(&fake_agy)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_agy, perms)?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;

    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["agy".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // Initial startup may emit Idle before the first statusLine callback; skip leading Idle.
    let first = loop {
        let ev = client.next_agent_status(pane.id)?;
        if ev != (AgentKind::Agy, AgentStatus::Idle) {
            break ev;
        }
    };
    assert_eq!(first, (AgentKind::Agy, AgentStatus::Working));
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Agy, AgentStatus::WaitingShells)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Agy, AgentStatus::WaitingApproval)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Agy, AgentStatus::Working)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Agy, AgentStatus::WaitingApproval)
    );
    assert_eq!(
        client.next_agent_status(pane.id)?,
        (AgentKind::Agy, AgentStatus::Idle)
    );
    Ok(())
}

/// What an agent has left: `(agent, group, window, percent)`.
type Left = (AgentKind, String, UsageWindowKind, u8);

fn next_usage(client: &mut Client) -> Result<Vec<Left>, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let Some(message) = read_frame::<ServerMessage, _>(&mut client.stream)? else {
            return Err("daemon closed the connection".into());
        };
        if let ServerMessage::AgentUsage { usage } = message {
            return Ok(usage
                .into_iter()
                .flat_map(|u| u.groups.into_iter().map(move |g| (u.agent, g)))
                .flat_map(|(agent, group)| {
                    group
                        .windows
                        .into_iter()
                        .map(move |w| (agent, group.name.clone(), w.kind, w.remaining_percent))
                })
                .collect());
        }
    }
    Err("timed out waiting for AgentUsage".into())
}

#[test]
fn plan_limits_come_from_claude_usage_and_the_agy_statusline() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    let asked = dir.path().join("asked");
    write_executable(
        &bin_dir.join("claude"),
        &format!(
            r#"#!/bin/sh
echo "$*" >> '{}'
printf '%s\n' '{{"type":"result","result":"Current session: 19% used · resets Dec 24, 1:10pm (Europe/Madrid)\nCurrent week (all models): 48% used"}}'
"#,
            asked.display()
        ),
    )?;
    write_executable(
        &bin_dir.join("agy"),
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
for quota in [None, {"gemini-weekly": {"remaining_fraction": 0.337}}]:
    subprocess.run(
        settings["statusLine"]["command"],
        shell=True,
        input=json.dumps({"agent_state": "idle", "quota": quota}).encode(),
        check=True,
    )
time.sleep(30)
"#,
    )?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let claude = [
        (AgentKind::Claude, String::new(), UsageWindowKind::Session, 81),
        (AgentKind::Claude, String::new(), UsageWindowKind::Week, 52),
    ];

    // Nothing is known at first; the answer of claude follows without asking again.
    write_frame(&mut client.stream, &ClientMessage::GetAgentUsage)?;
    assert_eq!(next_usage(&mut client)?, []);
    assert_eq!(next_usage(&mut client)?, claude);

    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    write_frame(
        &mut client.stream,
        &ClientMessage::CreatePane {
            tab,
            name: None,
            cols: 100,
            rows: 30,
            placement: Placement::ColumnsEqual,
            command: Some(vec!["agy".to_owned()]),
            cwd: None,
        },
    )?;
    let mut both = claude.to_vec();
    both.push((
        AgentKind::Agy,
        "Gemini".to_owned(),
        UsageWindowKind::Week,
        34,
    ));
    assert_eq!(next_usage(&mut client)?, both);

    // Another client gets the same readings, and claude is not asked again so soon.
    let mut other = daemon.client()?;
    write_frame(&mut other.stream, &ClientMessage::GetAgentUsage)?;
    assert_eq!(next_usage(&mut other)?, both);
    assert_eq!(
        fs::read_to_string(&asked)?,
        "-p /usage --safe-mode --no-session-persistence --output-format json\n"
    );
    Ok(())
}

#[test]
fn opencode_gets_the_status_plugin_inline_and_drives_agent_status() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    let user_config = dir.path().join(".config/opencode/cli.json");
    fs::create_dir_all(user_config.parent().ok_or("no parent")?)?;
    let user_json = r#"{"plugins":["user-plugin"]}"#;
    fs::write(&user_config, user_json)?;

    let fake_opencode = bin_dir.join("opencode");
    fs::write(
        &fake_opencode,
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

assert sys.argv[1:] == ["--standalone"], sys.argv
plugins = json.loads(os.environ["OPENCODE_CLI_CONFIG_CONTENT"])["plugins"]
assert plugins[0] == "user-plugin", plugins
ours = plugins[1]
assert "opencode:" in open(os.path.join(ours["package"], "tui.ts")).read()

# The screen keeps saying "idle": the plugin must win over it.
print("ready", flush=True)
for status in ["working", "waiting_approval", "working", "idle"]:
    subprocess.run([ours["options"]["trm"], "hook", "opencode:" + status], check=True)
    time.sleep(0.6)
"#,
    )?;
    let mut perms = fs::metadata(&fake_opencode)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_opencode, perms)?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["opencode".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // The screen may report Idle before the first hook arrives.
    let mut first = client.next_agent_status(pane.id)?;
    if first == (AgentKind::Opencode, AgentStatus::Idle) {
        first = client.next_agent_status(pane.id)?;
    }
    assert_eq!(first, (AgentKind::Opencode, AgentStatus::Working));
    for expected in [
        AgentStatus::WaitingApproval,
        AgentStatus::Working,
        AgentStatus::Idle,
    ] {
        assert_eq!(
            client.next_agent_status(pane.id)?,
            (AgentKind::Opencode, expected)
        );
    }
    assert_eq!(fs::read_to_string(&user_config)?, user_json);
    Ok(())
}

fn write_executable(path: &Path, script: &str) -> TestResult {
    fs::write(path, script)?;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[test]
fn all_three_agents_persist_session_id_and_resume_after_daemon_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;

    write_executable(
        &bin_dir.join("claude"),
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

args = sys.argv[1:]
settings = None
resume = None
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])
    elif a == "--resume" and i + 1 < len(args):
        resume = args[i + 1]

if resume:
    print(f"CLAUDE_RESUMED={resume}", flush=True)
else:
    hook_cmd = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
    payload = {"session_id": "claude-sess-1"}
    subprocess.run(hook_cmd, shell=True, input=json.dumps(payload).encode(), check=True)
    print("CLAUDE_REPORTED", flush=True)
time.sleep(60)
"#,
    )?;

    write_executable(
        &bin_dir.join("agy"),
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

args = sys.argv[1:]
settings = None
resume = None
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])
    elif a == "--resume" and i + 1 < len(args):
        resume = args[i + 1]

if resume:
    print(f"AGY_RESUMED={resume}", flush=True)
else:
    sl_cmd = settings["statusLine"]["command"]
    payload = {"conversation_id": "agy-conv-2", "agent_state": "idle", "model": {"display_name": "Gemini Neon (High)"}}
    subprocess.run(sl_cmd, shell=True, input=json.dumps(payload).encode(), check=True)
    print("AGY_REPORTED", flush=True)
time.sleep(60)
"#,
    )?;

    write_executable(
        &bin_dir.join("opencode"),
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

args = sys.argv[1:]
assert "--standalone" in args, args
session = None
for i, a in enumerate(args):
    if a == "--session" and i + 1 < len(args):
        session = args[i + 1]

if session:
    print(f"OPENCODE_RESUMED={session}", flush=True)
else:
    plugins = json.loads(os.environ["OPENCODE_CLI_CONFIG_CONTENT"])["plugins"]
    trm = plugins[-1]["options"]["trm"]
    # Report session_id without a model field to verify it still persists cleanly.
    subprocess.run(
        [trm, "statusline", "--agent", "opencode"],
        input=json.dumps({"session_id": "oc-sess-3"}).encode(),
        check=True,
    )
    print("OPENCODE_REPORTED", flush=True)
time.sleep(60)
"#,
    )?;

    let mut daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "agents")?;

    let mut create = |cmd: &str| -> Result<SessionId, Box<dyn Error>> {
        match client.call(&ClientMessage::CreatePane {
            tab,
            name: Some(cmd.to_owned()),
            cols: 100,
            rows: 30,
            placement: Placement::ColumnsEqual,
            command: Some(vec![cmd.to_owned()]),
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    };

    let p_claude = create("claude")?;
    let p_agy = create("agy")?;
    let p_opencode = create("opencode")?;

    for (pane, marker) in [
        (p_claude, "CLAUDE_REPORTED"),
        (p_agy, "AGY_REPORTED"),
        (p_opencode, "OPENCODE_REPORTED"),
    ] {
        eventually(marker, || {
            let lines = client.read_screen(pane)?;
            Ok(lines.iter().any(|l| l.contains(marker)).then_some(()))
        })?;
    }
    for (pane, agent_session) in [
        (p_claude, "claude-sess-1"),
        (p_agy, "agy-conv-2"),
        (p_opencode, "oc-sess-3"),
    ] {
        daemon.wait_for_saved_session(pane, agent_session)?;
    }
    drop(client);
    daemon.restart()?;

    let mut client = daemon.client()?;
    for pane in [p_claude, p_agy, p_opencode] {
        match client.call(&ClientMessage::Attach { session: pane })? {
            ServerMessage::Attached { session } if session == pane => {}
            other => return Err(format!("expected Attached, got {other:?}").into()),
        }
    }

    for (pane, marker) in [
        (p_claude, "CLAUDE_RESUMED=claude-sess-1"),
        (p_agy, "AGY_RESUMED=agy-conv-2"),
        (p_opencode, "OPENCODE_RESUMED=oc-sess-3"),
    ] {
        eventually(marker, || {
            let lines = client.read_screen(pane)?;
            Ok(lines.iter().any(|l| l.contains(marker)).then_some(()))
        })?;
    }
    Ok(())
}

#[test]
fn stale_agent_resume_falls_back_to_fresh_session_without_deleting_pane() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    let log_file = dir.path().join("claude_calls.log");

    write_executable(
        &bin_dir.join("claude"),
        &format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys, time

args = sys.argv[1:]
settings = None
resume = None
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])
    elif a == "--resume" and i + 1 < len(args):
        resume = args[i + 1]

with open({log_path:?}, "a") as f:
    f.write(f"resume={{resume}}\n")

if resume == "deleted-sess":
    print("No conversation found with session ID: deleted-sess", file=sys.stderr, flush=True)
    sys.exit(1)

if not open({log_path:?}).read().count("resume=None") > 1:
    hook_cmd = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
    payload = {{"session_id": "deleted-sess"}}
    subprocess.run(hook_cmd, shell=True, input=json.dumps(payload).encode(), check=True)
    print("INITIAL_OK", flush=True)
else:
    print("FALLBACK_FRESH_OK", flush=True)
time.sleep(60)
"#,
            log_path = log_file.to_string_lossy()
        ),
    )?;

    let mut daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: Some("claude".to_owned()),
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    eventually("initial report", || {
        let lines = client.read_screen(pane)?;
        Ok(lines.iter().any(|l| l.contains("INITIAL_OK")).then_some(()))
    })?;
    daemon.wait_for_saved_session(pane, "deleted-sess")?;

    drop(client);
    daemon.restart()?;

    let mut client = daemon.client()?;
    match client.call(&ClientMessage::Attach { session: pane })? {
        ServerMessage::Attached { session } if session == pane => {}
        other => return Err(format!("expected Attached, got {other:?}").into()),
    }

    // The failed `--resume deleted-sess` must fall back to a fresh `claude` in the same pane.
    eventually("fallback fresh claude", || {
        let lines = client.read_screen(pane)?;
        Ok(lines
            .iter()
            .any(|l| l.contains("FALLBACK_FRESH_OK"))
            .then_some(()))
    })?;

    // Pane is still alive in the workspace.
    match client.call(&ClientMessage::ListPanes)? {
        ServerMessage::Panes { panes } => {
            assert!(
                panes.iter().any(|p| p.id == pane && p.running),
                "expected pane {pane:?} to stay running after resume fallback, got {panes:?}"
            );
        }
        other => return Err(format!("expected Panes, got {other:?}").into()),
    }

    // A second restart must NOT retry the cleared `deleted-sess` id.
    drop(client);
    daemon.restart()?;
    let mut client = daemon.client()?;
    match client.call(&ClientMessage::Attach { session: pane })? {
        ServerMessage::Attached { session } if session == pane => {}
        other => return Err(format!("expected Attached on 2nd restart, got {other:?}").into()),
    }
    eventually("second restart fresh claude", || {
        let lines = client.read_screen(pane)?;
        Ok(lines
            .iter()
            .any(|l| l.contains("FALLBACK_FRESH_OK"))
            .then_some(()))
    })?;
    let log = fs::read_to_string(&log_file)?;
    assert_eq!(
        log.matches("resume=deleted-sess").count(),
        1,
        "stale session id must be cleared after fallback; calls:\n{log}"
    );
    Ok(())
}

#[test]
fn claude_session_start_hook_beats_the_disk_and_the_statusline() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;

    write_executable(
        &bin_dir.join("claude"),
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

args = sys.argv[1:]
settings = None
resume = None
for i, a in enumerate(args):
    if a == "--settings" and i + 1 < len(args):
        settings = json.loads(args[i + 1])
    elif a == "--resume" and i + 1 < len(args):
        resume = args[i + 1]

if resume:
    print(f"CLAUDE_HOOK_RESUMED={resume}", flush=True)
else:
    home = os.environ["HOME"]
    cwd = os.getcwd()
    pid = os.getpid()
    outer_sid = "outer-wrapper-pid-sess"
    sess_dir = os.path.join(home, ".claude", "sessions")
    os.makedirs(sess_dir, exist_ok=True)
    with open(os.path.join(sess_dir, f"{pid}.json"), "w") as f:
        start = open("/proc/self/stat").read().rsplit(")", 1)[1].split()[19]
        json.dump({"pid": pid, "sessionId": outer_sid, "cwd": cwd, "procStart": start}, f)

    encoded = "".join(c if (c.is_ascii_alphanumeric() if hasattr(c, "is_ascii_alphanumeric") else (c.isalnum() and ord(c) < 128)) else "-" for c in cwd)
    proj_dir = os.path.join(home, ".claude", "projects", encoded)
    os.makedirs(proj_dir, exist_ok=True)
    with open(os.path.join(proj_dir, f"{outer_sid}.jsonl"), "w") as f:
        f.write('{"type":"assistant","message":{"model":"claude-opus-4-6"}}\n')

    hook_cmd = settings["hooks"]["SessionStart"][0]["hooks"][0]["command"]
    subprocess.run(
        hook_cmd,
        shell=True,
        input=json.dumps({"session_id": "hook-real-sess-42"}).encode(),
        check=True,
    )
    sl_cmd = settings["statusLine"]["command"]
    subprocess.run(
        sl_cmd,
        shell=True,
        input=json.dumps({"session_id": "statusline-should-not-win", "model": {"display_name": "From statusline"}}).encode(),
        check=True,
    )
    print("CLAUDE_HOOK_WRITTEN", flush=True)
time.sleep(60)
"#,
    )?;

    let mut daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "claude")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: Some("claude".to_owned()),
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // Claude runs the status line after the hook, so once it is here both have reported.
    let reported = (pane, Some("From statusline".to_owned()));
    eventually("the status line of claude", || {
        client.read_screen(pane)?;
        Ok(client.models.contains(&reported).then_some(()))
    })?;
    daemon.wait_for_saved_session(pane, "hook-real-sess-42")?;

    drop(client);
    daemon.restart()?;

    let mut client = daemon.client()?;
    match client.call(&ClientMessage::Attach { session: pane })? {
        ServerMessage::Attached { session } if session == pane => {}
        other => return Err(format!("expected Attached, got {other:?}").into()),
    }
    eventually("claude resumed from SessionStart hook id", || {
        let lines = client.read_screen(pane)?;
        Ok(lines
            .iter()
            .any(|l| l.contains("CLAUDE_HOOK_RESUMED=hook-real-sess-42"))
            .then_some(()))
    })?;
    Ok(())
}

/// `allowManagedHooksOnly` in Claude's managed settings turns off the hooks and the status line
/// that trm injects, so the conversation comes from Claude's own files, also after a `/clear`.
#[test]
fn claude_resumes_after_a_restart_when_a_policy_blocks_its_hooks() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    write_executable(
        &bin_dir.join("claude"),
        r#"#!/usr/bin/env python3
import json, os, re, sys

args = sys.argv[1:]
if "--resume" in args:
    print("RESUMED=" + args[args.index("--resume") + 1], flush=True)
else:
    print("FRESH", flush=True)

claude = os.path.join(os.environ["HOME"], ".claude")
project = os.path.join(claude, "projects", re.sub("[^A-Za-z0-9-]", "-", os.getcwd()))
os.makedirs(os.path.join(claude, "sessions"), exist_ok=True)
os.makedirs(project, exist_ok=True)
start = open("/proc/self/stat").read().rsplit(")", 1)[1].split()[19]
for session in sys.stdin:
    session = session.strip()
    open(os.path.join(project, session + ".jsonl"), "w").close()
    with open(os.path.join(claude, "sessions", f"{os.getpid()}.json"), "w") as f:
        json.dump({"sessionId": session, "cwd": os.getcwd(), "procStart": start}, f)
"#,
    )?;

    let mut daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let project = client.create_project("proj", &root)?;
    let tab = client.create_tab(project, "claude")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: Some("claude".to_owned()),
        cols: 100,
        rows: 30,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    for session in ["disk-sess-1", "disk-sess-2"] {
        write_frame(
            &mut client.stream,
            &ClientMessage::PtyInput {
                session: pane,
                data: format!("{session}\n").into_bytes(),
            },
        )?;
        daemon.wait_for_saved_session(pane, session)?;
    }

    drop(client);
    daemon.restart()?;

    let mut client = daemon.client()?;
    match client.call(&ClientMessage::Attach { session: pane })? {
        ServerMessage::Attached { session } if session == pane => {}
        other => return Err(format!("expected Attached, got {other:?}").into()),
    }
    eventually("claude resumed the conversation found on disk", || {
        let lines = client.read_screen(pane)?;
        Ok(lines
            .iter()
            .any(|l| l.contains("RESUMED=disk-sess-2"))
            .then_some(()))
    })
}

/// Claude's `statusLine` JSON has no permission mode, so the pane follows the footer, and the
/// hooks while the footer is hidden.
#[test]
fn claude_mode_follows_footer_and_hooks_despite_status_line_reports() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;
    let fake_claude = bin_dir.join("claude");
    fs::write(
        &fake_claude,
        r#"#!/usr/bin/env python3
import json, subprocess, sys

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])

def run(command, payload):
    subprocess.run(command, shell=True, input=json.dumps(payload).encode(), check=True)

def status_line():
    run(settings["statusLine"]["command"],
        {"model": {"display_name": "Opus 5.6"}, "effort": {"level": "high"}})

def hook(name, **payload):
    run(settings["hooks"][name][0]["hooks"][0]["command"], payload)

def show(line):
    print("\033[2J\033[H" + line, flush=True)

for step in sys.stdin:
    step = step.strip()
    if step == "auto":
        show("  ⏵⏵ auto mode on (shift+tab to cycle)")
    elif step == "plan":
        show("  ⏸ plan mode on (shift+tab to cycle)")
    elif step == "manual":
        show("  ⏸ manual mode on")
    elif step == "hidden":
        show("Do you want to proceed?")
        hook("PostToolUse", permission_mode="plan", agent_id="sub-1")
        hook("PostToolUse", permission_mode="acceptEdits")
    status_line()
"#,
    )?;
    fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755))?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "main")?;
    let pane = match client.call(&ClientMessage::CreatePane {
        tab,
        name: None,
        cols: 80,
        rows: 24,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["claude".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    for (step, expected) in [
        ("auto", "auto"),
        ("plan", "plan"),
        ("manual", "manual"),
        ("hidden", "accept-edits"),
        ("auto", "auto"),
    ] {
        write_frame(
            &mut client.stream,
            &ClientMessage::PtyInput {
                session: pane.id,
                data: format!("{step}\n").into_bytes(),
            },
        )?;
        let deadline = Instant::now() + TIMEOUT;
        let mut seen = Vec::new();
        // The model comes only from the status line, so both sources must be in one report.
        loop {
            if Instant::now() >= deadline {
                return Err(format!("no `{expected}` with a model after `{step}`: {seen:?}").into());
            }
            let Some(message) = read_frame::<ServerMessage, _>(&mut client.stream)? else {
                return Err("daemon closed the connection".into());
            };
            if let ServerMessage::AgentStatusLineChanged { session, status_line } = message
                && session == pane.id
            {
                let done = status_line.cycle_mode.as_deref() == Some(expected)
                    && status_line.model.as_deref() == Some("Opus 5.6");
                seen.push(status_line.cycle_mode);
                if done {
                    break;
                }
            }
        }
        // A subagent's own mode never shows on the pane.
        assert!(
            step != "hidden" || !seen.contains(&Some("plan".to_owned())),
            "subagent mode leaked: {seen:?}"
        );
    }
    Ok(())
}

#[test]
fn structured_rate_limit_reports_from_claude_and_agy_avoid_chat_false_positives() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bin_dir = dir.path().join("bin");
    fs::create_dir_all(&bin_dir)?;

    write_executable(
        &bin_dir.join("claude"),
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
def run_hook(name, payload):
    cmd = settings["hooks"][name][0]["hooks"][0]["command"]
    subprocess.run(cmd, shell=True, input=json.dumps(payload).encode(), check=True)

# Normal turn ending in Stop whose reply quotes a rate-limit string: must stay Idle.
run_hook("UserPromptSubmit", {"permission_mode": "default"})
print("  You've hit your limit · resets 5pm", flush=True)
time.sleep(0.2)
run_hook("Stop", {"permission_mode": "default"})
time.sleep(0.6)

# Structured StopFailure with rate_limit_error must immediately emit RateLimited.
run_hook("StopFailure", {"error": "rate_limit_error", "permission_mode": "default"})
time.sleep(60)
"#,
    )?;

    write_executable(
        &bin_dir.join("agy"),
        r#"#!/usr/bin/env python3
import json, subprocess, sys, time

settings = json.loads(sys.argv[sys.argv.index("--settings") + 1])
sl_cmd = settings["statusLine"]["command"]
def send(payload):
    subprocess.run(sl_cmd, shell=True, input=json.dumps(payload).encode(), check=True)

# Idle with healthy Gemini quota while chat quotes a limit string: must stay Idle.
print("  You've hit your limit · resets 5pm", flush=True)
send({
    "agent_state": "idle",
    "model": {"display_name": "Gemini Neon (High)"},
    "quota": {"gemini-5h": {"remaining_fraction": 0.9}, "3p-5h": {"remaining_fraction": 0.0}},
})
time.sleep(0.6)

# Active model's quota hits 0: must immediately emit RateLimited.
send({
    "agent_state": "idle",
    "model": {"display_name": "Gemini Neon (High)"},
    "quota": {"gemini-5h": {"remaining_fraction": 0.0}, "3p-5h": {"remaining_fraction": 0.5}},
})
time.sleep(60)
"#,
    )?;

    let daemon = Daemon::start(&bin_dir, dir)?;
    let mut client = daemon.client()?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let proj = client.create_project("proj", &root)?;
    let tab = client.create_tab(proj, "limits")?;

    let open = |client: &mut Client, bin: &str| -> Result<SessionId, Box<dyn Error>> {
        match client.call(&ClientMessage::CreatePane {
            tab,
            name: Some(bin.to_owned()),
            cols: 100,
            rows: 24,
            placement: Placement::ColumnsEqual,
            command: Some(vec![bin.to_owned()]),
            cwd: None,
        })? {
            ServerMessage::PaneCreated { pane, .. } => Ok(pane.id),
            other => Err(format!("expected PaneCreated, got {other:?}").into()),
        }
    };

    let p_claude = open(&mut client, "claude")?;
    let mut claude_events = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let status = client.next_agent_status(p_claude)?;
        claude_events.push(status);
        if status == (AgentKind::Claude, AgentStatus::RateLimited) {
            break;
        }
    }
    assert!(
        claude_events.contains(&(AgentKind::Claude, AgentStatus::Idle)),
        "expected Idle after normal Stop: {claude_events:?}"
    );
    assert_eq!(
        claude_events.last(),
        Some(&(AgentKind::Claude, AgentStatus::RateLimited)),
        "expected structured RateLimited after StopFailure: {claude_events:?}"
    );

    let p_agy = open(&mut client, "agy")?;
    let mut agy_events = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let status = client.next_agent_status(p_agy)?;
        agy_events.push(status);
        if status == (AgentKind::Agy, AgentStatus::RateLimited) {
            break;
        }
    }
    assert!(
        agy_events.contains(&(AgentKind::Agy, AgentStatus::Idle)),
        "expected Idle while Gemini quota remained: {agy_events:?}"
    );
    assert_eq!(
        agy_events.last(),
        Some(&(AgentKind::Agy, AgentStatus::RateLimited)),
        "expected structured RateLimited when Gemini quota hit 0: {agy_events:?}"
    );
    Ok(())
}
