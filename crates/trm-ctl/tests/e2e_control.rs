//! Slice 3b E2E: the `trm` CLI against a real daemon with real PTYs, from outside and from
//! inside a pane.

use std::{
    error::Error,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_ctl::Conn;
use trm_proto::{
    ClientMessage, Layout, ProjectId, ServerMessage, SessionId, SplitAxis, TabId, TabInfo,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const TRM: &str = env!("CARGO_BIN_EXE_trm");

/// Kills the daemon when dropped, even if setup fails halfway.
struct DaemonGuard(Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        // Best effort: the daemon is ours and its temp dir goes away next.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    _daemon: DaemonGuard,
    socket: PathBuf,
    dir: TempDir,
    /// Kept open: panes are daemon-owned, but this connection created them.
    conn: Conn,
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

/// An agent that prints its last argument, the prompt, and stays open.
fn fake_agent(dir: &Path, name: &str) -> TestResult {
    let file = dir.join(name);
    std::fs::create_dir_all(dir)?;
    std::fs::write(
        &file,
        "#!/bin/sh\nfor last; do :; done\necho \"PROMPT:$last:$PWD\"\nexec cat\n",
    )?;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        let bin_dir = Path::new(TRM).parent().ok_or("trm has no parent dir")?;
        let agents = dir.path().join("agents");
        fake_agent(&agents, "claude")?;
        let path = format!(
            "{}:{}:{}",
            agents.display(),
            bin_dir.display(),
            std::env::var("PATH")?
        );
        let mut daemon = Command::new(daemon_binary()?);
        daemon
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env("PATH", path)
            .stdin(Stdio::null());
        let daemon = DaemonGuard(daemon.spawn()?);
        let deadline = Instant::now() + TIMEOUT;
        let conn = loop {
            match Conn::open(&socket) {
                Ok(conn) => break conn,
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        Ok(Self {
            _daemon: daemon,
            socket,
            dir,
            conn,
        })
    }

    fn project(&mut self, name: &str) -> Result<(ProjectId, TabId), Box<dyn Error>> {
        let root = self.dir.path().canonicalize()?;
        let ServerMessage::ProjectCreated { project } =
            self.conn.call(&ClientMessage::CreateProject {
                name: name.to_owned(),
                root: root.to_string_lossy().into_owned(),
            })?
        else {
            return Err("no ProjectCreated".into());
        };
        let ServerMessage::TabCreated { tab } = self.conn.call(&ClientMessage::CreateTab {
            project: project.id,
            title: "main".to_owned(),
        })?
        else {
            return Err("no TabCreated".into());
        };
        Ok((project.id, tab.id))
    }

    fn pane(&mut self, tab: TabId, name: &str) -> Result<SessionId, Box<dyn Error>> {
        let ServerMessage::PaneCreated { pane, .. } =
            self.conn.call(&ClientMessage::CreatePane {
                tab,
                name: Some(name.to_owned()),
                cols: 100,
                rows: 30,
                placement: trm_proto::Placement::Beside,
                command: None,
                cwd: None,
            })?
        else {
            return Err("no PaneCreated".into());
        };
        Ok(pane.id)
    }

    fn tabs(&mut self) -> Result<Vec<TabInfo>, Box<dyn Error>> {
        match self.conn.call(&ClientMessage::ListTabs)? {
            ServerMessage::Tabs { tabs } => Ok(tabs),
            other => Err(format!("no Tabs: {other:?}").into()),
        }
    }

    /// Runs `trm` from outside any pane.
    fn trm(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        let mut command = Command::new(TRM);
        command
            .arg("--socket")
            .arg(&self.socket)
            .args(args)
            .env_remove("TRM_PANE_ID")
            .env_remove("TRM_SOCKET");
        Ok(command.output()?)
    }

    fn read(&self, pane: &str) -> Result<String, Box<dyn Error>> {
        let out = self.trm(&["read", pane, "--scrollback", "200"])?;
        Ok(String::from_utf8(out.stdout)?)
    }

    fn wait_for(&self, pane: &str, needle: &str) -> TestResult {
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

fn code(out: &Output) -> Option<i32> {
    out.status.code()
}

#[test]
fn ls_send_read_and_wait_work_from_outside() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "alpha")?;
    fx.pane(tab, "beta")?;

    let listed = fx.trm(&["ls", "--json"])?;
    let rows: serde_json::Value = serde_json::from_slice(&listed.stdout)?;
    let names: Vec<&str> = rows
        .as_array()
        .ok_or("ls --json is not an array")?
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert_eq!(rows[0]["project"], "proj");

    let sent = fx.trm(&["send", "proj/alpha", "echo sum-$((20+22))", "--enter"])?;
    assert_eq!(code(&sent), Some(0), "{sent:?}");
    fx.wait_for("alpha", "sum-42")?;
    assert!(!fx.read("beta")?.contains("sum-42"), "beta must not see it");

    // `wait --match` returns once the text is on screen, and times out with 4 otherwise.
    let matched = fx.trm(&["wait", "alpha", "--match", "sum-4\\d", "--timeout", "10"])?;
    assert_eq!(code(&matched), Some(0));
    let missed = fx.trm(&[
        "wait",
        "alpha",
        "--match",
        "never-printed",
        "--timeout",
        "1",
    ])?;
    assert_eq!(code(&missed), Some(4));

    // A quiet pane is idle.
    let idle = fx.trm(&["wait", "beta", "--idle", "300", "--timeout", "10"])?;
    assert_eq!(code(&idle), Some(0));

    // --raw sends control bytes; \x03 interrupts a running command.
    fx.trm(&["send", "beta", "sleep 300", "--enter"])?;
    fx.trm(&["send", "beta", "\\x03", "--raw"])?;
    fx.trm(&["send", "beta", "echo back-$((1+1))", "--enter"])?;
    fx.wait_for("beta", "back-2")?;

    // The shell ending is observable: start waiting first, the pane vanishes once it exits.
    let waiter = Command::new(TRM)
        .arg("--socket")
        .arg(&fx.socket)
        .args(["wait", "beta", "--exit", "--timeout", "10"])
        .spawn();
    let mut waiter = waiter?;
    thread::sleep(Duration::from_millis(500));
    fx.trm(&["send", "beta", "exit", "--enter"])?;
    assert_eq!(waiter.wait()?.code(), Some(0));
    Ok(())
}

#[test]
fn unknown_and_ambiguous_panes_have_their_own_exit_codes() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "twin")?;
    fx.pane(tab, "twin")?;
    assert_eq!(code(&fx.trm(&["read", "ghost"])?), Some(3));
    assert_eq!(code(&fx.trm(&["send", "999", "x"])?), Some(3));
    assert_eq!(code(&fx.trm(&["read", "twin"])?), Some(1));
    assert_eq!(code(&fx.trm(&["read", "@self"])?), Some(2));
    Ok(())
}

#[test]
fn a_pane_can_control_another_pane_using_only_its_environment() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    let agent = fx.pane(tab, "agent")?;
    fx.pane(tab, "target")?;

    // The agent pane learns who it is and finds the daemon through its environment.
    fx.trm(&[
        "send",
        "agent",
        "echo ENV:$TRM_PANE_NAME:$TRM_PROJECT:$TRM_PANE_ID",
        "--enter",
    ])?;
    fx.wait_for("agent", &format!("ENV:agent:proj:{}", agent.0))?;

    // From inside `agent`, a plain `trm` (no flags) lists panes and types into `target`.
    fx.trm(&["send", "agent", "trm ls | grep -c running", "--enter"])?;
    fx.wait_for("agent", "\n2\n")?;
    fx.trm(&[
        "send",
        "agent",
        "trm send target 'echo from-$TRM_PANE_NAME' --enter",
        "--enter",
    ])?;
    // `target` runs the command in its own shell, so the expansion is its own name.
    fx.wait_for("target", "from-target")?;
    // `@self` reads the pane the command runs in.
    // (The bracket keeps the typed command line from matching its own pattern.)
    fx.trm(&[
        "send",
        "agent",
        "trm read @self | grep -c 'ENV:agen[t]:proj'",
        "--enter",
    ])?;
    fx.wait_for("agent", "\n1\n")?;
    Ok(())
}

#[test]
fn an_agent_opens_another_one_in_a_column_of_its_own_tab() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    let caller = fx.pane(tab, "caller")?;

    // No flags: the tab comes from the environment of the pane the command runs in.
    fx.trm(&[
        "send",
        "caller",
        "echo opened-$(trm open claude 'review \"this\" diff' --name helper)",
        "--enter",
    ])?;
    fx.wait_for("helper", "PROMPT:review \"this\" diff:")?;

    let helper = fx.conn.resolve("helper")?.pane;
    fx.wait_for("caller", &format!("opened-{}", helper.id.0))?;
    assert_eq!(helper.tab, tab);
    let tabs = fx.tabs()?;
    assert_eq!(tabs.len(), 1);
    assert_eq!(
        tabs[0].layout,
        Layout::equal_split(&[caller, helper.id], SplitAxis::Horizontal)
    );

    // The prompt can come from stdin, as `skills/trm` tells agents to send it.
    fx.trm(&[
        "send",
        "caller",
        "printf 'first line\\nsecond' | trm open claude - --model sonnet --effort medium --name piped",
        "--enter",
    ])?;
    fx.wait_for("piped", "PROMPT:first line\nsecond:")?;
    Ok(())
}

#[test]
fn open_can_use_a_new_tab_and_leaves_none_behind_when_it_fails() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, tab) = fx.project("proj")?;
    fx.pane(tab, "caller")?;

    let opened = fx.trm(&["open", "claude", "hello", "--new-tab", "--at", "caller"])?;
    assert_eq!(code(&opened), Some(0), "{opened:?}");
    let id = String::from_utf8(opened.stdout)?;
    fx.wait_for(id.trim(), "PROMPT:hello:")?;
    let pane = fx.conn.resolve(id.trim())?.pane;
    let tabs = fx.tabs()?;
    let new = tabs.iter().find(|t| t.id == pane.tab).ok_or("no new tab")?;
    assert_ne!(new.id, tab);
    assert_eq!((new.project, new.title.as_str()), (project, "claude"));

    // A shell is typed its command.
    let shell = fx.trm(&["open", "shell", "echo sum-$((20+22))", "--at", "caller"])?;
    let id = String::from_utf8(shell.stdout)?;
    fx.wait_for(id.trim(), "sum-42")?;

    // Outside the project: refused, without an empty tab left over.
    let refused = fx.trm(&[
        "open",
        "claude",
        "--new-tab",
        "--at",
        "caller",
        "--cwd",
        "/",
    ])?;
    assert_eq!(code(&refused), Some(1), "{refused:?}");
    assert_eq!(fx.tabs()?.len(), 2);

    // Outside a pane there is no tab to default to.
    assert_eq!(code(&fx.trm(&["open", "shell"])?), Some(2));
    Ok(())
}

#[test]
fn concurrent_senders_never_interleave_inside_a_line() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, tab) = fx.project("proj")?;
    fx.pane(tab, "sink")?;
    let out = fx.dir.path().join("sink.txt");
    fx.trm(&[
        "send",
        "sink",
        &format!("cat > {}", out.display()),
        "--enter",
    ])?;
    thread::sleep(Duration::from_millis(500));

    let senders: Vec<_> = ["A", "B"]
        .into_iter()
        .map(|tag| {
            let socket = fx.socket.clone();
            thread::spawn(move || -> Result<(), String> {
                let text: String = (0..100)
                    .map(|n| format!("{tag}-{n:03}-{}\n", "x".repeat(40)))
                    .collect();
                let mut child = Command::new(TRM)
                    .arg("--socket")
                    .arg(socket)
                    .args(["send", "sink", "-"])
                    .stdin(Stdio::piped())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let mut stdin = child.stdin.take().ok_or("no stdin")?;
                std::io::Write::write_all(&mut stdin, text.as_bytes())
                    .map_err(|e| e.to_string())?;
                drop(stdin);
                let status = child.wait().map_err(|e| e.to_string())?;
                if status.success() {
                    Ok(())
                } else {
                    Err("trm send failed".to_owned())
                }
            })
        })
        .collect();
    for sender in senders {
        sender.join().map_err(|_| "sender panicked")??;
    }
    fx.trm(&["send", "sink", "\\x04", "--raw"])?;

    let deadline = Instant::now() + TIMEOUT;
    let lines = loop {
        let text = std::fs::read_to_string(&out).unwrap_or_default();
        if text.lines().count() >= 200 || Instant::now() > deadline {
            break text;
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(lines.lines().count(), 200, "{lines}");
    let bar = "x".repeat(40);
    for line in lines.lines() {
        let ok = ["A", "B"].iter().any(|tag| {
            line.strip_prefix(&format!("{tag}-"))
                .and_then(|rest| rest.split_once('-'))
                .is_some_and(|(n, tail)| n.len() == 3 && tail == bar)
        });
        assert!(ok, "corrupted line: {line:?}");
    }
    Ok(())
}
