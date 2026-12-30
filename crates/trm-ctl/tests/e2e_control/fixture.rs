//! A daemon with real PTYs, and `trm` to control it.

use std::{
    error::Error,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_ctl::{Conn, answer};
use trm_proto::{ClientMessage, ProjectId, ServerMessage, SessionId, TabId, TabInfo};

pub type TestResult = Result<(), Box<dyn Error>>;

pub const TIMEOUT: Duration = Duration::from_secs(30);
pub const TRM: &str = env!("CARGO_BIN_EXE_trm");

/// Kills the daemon when dropped, even if setup fails halfway.
struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        // Best effort: the daemon is ours and its temp dir goes away next.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub struct Fixture {
    daemon: DaemonGuard,
    pub socket: PathBuf,
    pub dir: TempDir,
    /// `PATH` of the daemon, with the fake agents.
    path: String,
    /// Kept open: panes are daemon-owned, but this connection created them.
    pub conn: Conn,
}

/// `trm-daemon` is a different package, so cargo does not hand its path to this test. It is
/// built here, next to `trm`.
fn daemon_binary() -> Result<PathBuf, Box<dyn Error>> {
    let status = Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "trm-daemon"])
        .status()?;
    if !status.success() {
        return Err("cannot build trm-daemon".into());
    }
    let dir = Path::new(TRM).parent().ok_or("trm has no parent dir")?;
    Ok(dir.join("trm-daemon"))
}

fn fake_agent(dir: &Path, name: &str, script: &str) -> TestResult {
    let file = dir.join(name);
    std::fs::create_dir_all(dir)?;
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n"))?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn start_daemon(
    socket: &Path,
    home: &Path,
    path: &str,
) -> Result<(DaemonGuard, Conn), Box<dyn Error>> {
    let mut daemon = Command::new(daemon_binary()?);
    daemon
        .args(["serve", "--socket"])
        .arg(socket)
        .env("HOME", home)
        .env("SHELL", "/bin/sh")
        .env("PATH", path)
        .stdin(Stdio::null());
    let daemon = DaemonGuard(daemon.spawn()?);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match Conn::open(socket) {
            Ok(conn) => return Ok((daemon, conn)),
            Err(e) if Instant::now() > deadline => return Err(e.into()),
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

impl Fixture {
    pub fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        // In a new home Ubuntu shows its message of the day, whose programs make the shell look busy.
        std::fs::write(dir.path().join(".hushlogin"), "")?;
        let socket = dir.path().join("state/daemon.sock");
        let bin_dir = Path::new(TRM).parent().ok_or("trm has no parent dir")?;
        let agents = dir.path().join("agents");
        // Prints its last argument, the prompt, and stays open.
        fake_agent(
            &agents,
            "claude",
            "for last; do :; done\necho \"PROMPT:$last:$PWD\"\nexec cat",
        )?;
        // Reports every line typed into it as its state.
        fake_agent(
            &agents,
            "agy",
            "while read -r state; do trm hook \"$state\"; done",
        )?;
        let path = format!(
            "{}:{}:{}",
            agents.display(),
            bin_dir.display(),
            std::env::var("PATH")?
        );
        let (daemon, conn) = start_daemon(&socket, dir.path(), &path)?;
        Ok(Self {
            daemon,
            socket,
            dir,
            path,
            conn,
        })
    }

    /// Ends the daemon and starts another one on the same workspace: its panes are stopped.
    pub fn restart_daemon(&mut self) -> TestResult {
        self.daemon.0.kill()?;
        self.daemon.0.wait()?;
        (self.daemon, self.conn) = start_daemon(&self.socket, self.dir.path(), &self.path)?;
        Ok(())
    }

    pub fn project(&mut self, name: &str) -> Result<(ProjectId, TabId), Box<dyn Error>> {
        let root = self.dir.path().canonicalize()?;
        let project = self.conn.request(
            &ClientMessage::CreateProject {
                name: name.to_owned(),
                root: root.to_string_lossy().into_owned(),
            },
            answer!(ServerMessage::ProjectCreated { project } => project.id),
        )?;
        let tab = self.conn.request(
            &ClientMessage::CreateTab {
                project,
                title: "main".to_owned(),
            },
            answer!(ServerMessage::TabCreated { tab } => tab.id),
        )?;
        Ok((project, tab))
    }

    pub fn pane(&mut self, tab: TabId, name: &str) -> Result<SessionId, Box<dyn Error>> {
        Ok(self.conn.request(
            &ClientMessage::CreatePane {
                tab,
                name: Some(name.to_owned()),
                cols: 100,
                rows: 30,
                placement: trm_proto::Placement::Beside,
                command: None,
                cwd: None,
            },
            answer!(ServerMessage::PaneCreated { pane, .. } => pane.id),
        )?)
    }

    pub fn tabs(&mut self) -> Result<Vec<TabInfo>, Box<dyn Error>> {
        Ok(self.conn.request(
            &ClientMessage::ListTabs,
            answer!(ServerMessage::Tabs { tabs } => tabs),
        )?)
    }

    /// Runs `trm` from outside any pane.
    pub fn trm(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut command = Command::new(TRM);
        command
            .arg("--socket")
            .arg(&self.socket)
            .args(args)
            .env_remove("TRM_PANE_ID")
            .env_remove("TRM_SOCKET");
        Ok(command.output()?)
    }

    /// Runs `trm`, which must succeed, and returns what it prints.
    pub fn ok(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = self.trm(args)?;
        if !out.status.success() {
            return Err(format!("trm {args:?}: {out:?}").into());
        }
        Ok(String::from_utf8(out.stdout)?.trim_end().to_owned())
    }

    pub fn json(&self, args: &[&str]) -> Result<serde_json::Value, Box<dyn Error>> {
        Ok(serde_json::from_str(&self.ok(args)?)?)
    }

    pub fn read(&self, pane: &str) -> Result<String, Box<dyn Error>> {
        let out = self.trm(&["read", pane, "--scrollback", "200"])?;
        Ok(String::from_utf8(out.stdout)?)
    }

    pub fn wait_for(&self, pane: &str, needle: &str) -> TestResult {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let screen = self.read(pane)?;
            if screen.contains(needle) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("{needle:?} never appeared in {pane}:\n{screen}").into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn code(out: &Output) -> Option<i32> {
    out.status.code()
}
