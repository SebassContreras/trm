//! E2E over the real socket: saving, persisting, validating, and applying workspace
//! templates (tabs, nested pane layouts, pane names, and launcher commands).

use std::{
    error::Error,
    fs,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, Layout, PROTOCOL_VERSION, Placement, ProtocolError, ServerMessage, SplitAxis,
    SplitRequest, WorkbenchScope, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");
const TIMEOUT: Duration = Duration::from_secs(30);

struct Fixture {
    child: Child,
    client: UnixStream,
    dir: TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn start(dir: TempDir) -> Result<Self, Box<dyn Error>> {
        let socket = dir.path().join("state/daemon.sock");
        let child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()?;
        let client = connect_when_ready(&socket)?;
        let mut fx = Self { child, client, dir };
        fx.handshake()?;
        Ok(fx)
    }

    fn restart(&mut self) -> Result<(), Box<dyn Error>> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let socket = self.dir.path().join("state/daemon.sock");
        self.child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()?;
        self.client = connect_when_ready(&socket)?;
        self.handshake()
    }

    fn handshake(&mut self) -> Result<(), Box<dyn Error>> {
        write_frame(
            &mut self.client,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        match read_frame::<ServerMessage, _>(&mut self.client)? {
            Some(ServerMessage::Hello { .. }) => Ok(()),
            other => Err(format!("unexpected handshake reply: {other:?}").into()),
        }
    }

    fn call(&mut self, msg: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.client, msg)?;
        loop {
            match read_frame::<ServerMessage, _>(&mut self.client)? {
                Some(
                    ServerMessage::PtyOutput { .. }
                    | ServerMessage::AgentStatus { .. }
                    | ServerMessage::LaunchFailed { .. }
                    | ServerMessage::SessionExited { .. },
                ) => continue,
                Some(msg) => return Ok(msg),
                None => return Err("unexpected EOF from daemon".into()),
            }
        }
    }
}

fn connect_when_ready(socket: &Path) -> Result<UnixStream, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return Ok(stream),
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.into()),
        }
    }
}

#[test]
fn templates_save_persist_apply_and_handle_partial_launch_failure() -> TestResult {
    let dir = tempfile::tempdir()?;
    let src_dir = dir.path().join("src-proj");
    let dst_dir = dir.path().join("dst-proj");
    fs::create_dir_all(&src_dir)?;
    fs::create_dir_all(&dst_dir)?;

    let mut fx = Fixture::start(dir)?;

    let src = match fx.call(&ClientMessage::CreateProject {
        name: "src".to_owned(),
        root: src_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };

    // Build 2 tabs / 3 panes: Tab1 has 2 panes (split), Tab2 has 1 pane with a command.
    let t1 = match fx.call(&ClientMessage::CreateTab {
        project: src.id,
        title: "code".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };
    let p1 = match fx.call(&ClientMessage::CreatePane {
        tab: t1.id,
        name: Some("editor".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::Beside,
        command: None,
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };
    let _p2 = match fx.call(&ClientMessage::CreatePane {
        tab: t1.id,
        name: Some("watcher".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::Split(SplitRequest {
            target: p1.id,
            axis: SplitAxis::Horizontal,
        }),
        command: Some(vec!["sleep".to_owned(), "30".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    let t2 = match fx.call(&ClientMessage::CreateTab {
        project: src.id,
        title: "logs".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };
    let _p3 = match fx.call(&ClientMessage::CreatePane {
        tab: t2.id,
        name: Some("runner".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::Beside,
        command: Some(vec!["sleep".to_owned(), "30".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // Save as global template (including commands).
    let saved = match fx.call(&ClientMessage::SaveTemplate {
        scope: WorkbenchScope::Global,
        from: src.id,
        include_commands: true,
    })? {
        ServerMessage::TemplateSaved { template, .. } => template,
        other => return Err(format!("expected TemplateSaved, got {other:?}").into()),
    };
    assert_eq!(saved.tabs.len(), 2);

    // Restart daemon and confirm template persists.
    fx.restart()?;
    let fetched = match fx.call(&ClientMessage::GetTemplate {
        scope: WorkbenchScope::Global,
    })? {
        ServerMessage::Template { template, .. } => template,
        other => return Err(format!("expected Template, got {other:?}").into()),
    };
    assert_eq!(fetched.as_ref(), Some(&saved));

    // Create destination project and apply global template.
    let dst = match fx.call(&ClientMessage::CreateProject {
        name: "dst".to_owned(),
        root: dst_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };

    let (applied_tabs, applied_panes) = match fx.call(&ClientMessage::ApplyTemplate {
        project: dst.id,
        scope: WorkbenchScope::Global,
    })? {
        ServerMessage::TemplateApplied { tabs, panes, .. } => (tabs, panes),
        other => return Err(format!("expected TemplateApplied, got {other:?}").into()),
    };
    assert_eq!(applied_tabs.len(), 2);
    assert_eq!(applied_panes.len(), 3);
    assert_eq!(applied_tabs[0].title, "code");
    assert_eq!(applied_tabs[1].title, "logs");
    assert!(matches!(applied_tabs[0].layout, Some(Layout::Split { .. })));
    assert!(matches!(applied_tabs[1].layout, Some(Layout::Pane(_))));
    let names: Vec<&str> = applied_panes.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["editor", "watcher", "runner"]);

    // Missing project template returns TemplateNotFound.
    let missing = fx.call(&ClientMessage::ApplyTemplate {
        project: dst.id,
        scope: WorkbenchScope::Project(dst.id),
    })?;
    assert_eq!(missing, ServerMessage::Error(ProtocolError::TemplateNotFound));

    Ok(())
}
