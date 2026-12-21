//! E2E over the real socket: workbench layout persistence (global + per-project),
//! restart survival, clearing, and validation of unknown/oversized/malformed values.

use std::{
    error::Error,
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, MAX_WORKBENCH_LAYOUT_BYTES, PROTOCOL_VERSION, ProjectId, ProtocolError,
    ServerMessage, WorkbenchScope, read_frame, write_frame,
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
fn workbench_layout_persists_across_restart_and_validates_inputs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let proj_dir = dir.path().join("repo");
    std::fs::create_dir_all(&proj_dir)?;

    let mut fx = Fixture::start(dir)?;

    // Initially empty.
    let reply = fx.call(&ClientMessage::GetWorkbenchLayout {
        scope: WorkbenchScope::Global,
    })?;
    assert_eq!(
        reply,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Global,
            json: None,
        }
    );

    // Create a project.
    let project = match fx.call(&ClientMessage::CreateProject {
        name: "repo".to_owned(),
        root: proj_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };

    // Save global and per-project layouts.
    let global_json = r#"{"version":1,"left_open":true}"#.to_owned();
    let project_json = r#"{"version":1,"left_open":false}"#.to_owned();

    let saved_global = fx.call(&ClientMessage::SetWorkbenchLayout {
        scope: WorkbenchScope::Global,
        json: Some(global_json.clone()),
    })?;
    assert_eq!(
        saved_global,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Global,
            json: Some(global_json.clone()),
        }
    );

    let saved_proj = fx.call(&ClientMessage::SetWorkbenchLayout {
        scope: WorkbenchScope::Project(project),
        json: Some(project_json.clone()),
    })?;
    assert_eq!(
        saved_proj,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Project(project),
            json: Some(project_json.clone()),
        }
    );

    // Reject unknown project, malformed JSON, non-object JSON, and oversized JSON.
    let unknown = fx.call(&ClientMessage::GetWorkbenchLayout {
        scope: WorkbenchScope::Project(ProjectId(9999)),
    })?;
    assert_eq!(
        unknown,
        ServerMessage::Error(ProtocolError::UnknownProject {
            project: ProjectId(9999)
        })
    );

    let malformed = fx.call(&ClientMessage::SetWorkbenchLayout {
        scope: WorkbenchScope::Global,
        json: Some("{not-json".to_owned()),
    })?;
    assert!(matches!(
        malformed,
        ServerMessage::Error(ProtocolError::InvalidWorkbenchLayout { .. })
    ));

    let non_object = fx.call(&ClientMessage::SetWorkbenchLayout {
        scope: WorkbenchScope::Global,
        json: Some("[1,2,3]".to_owned()),
    })?;
    assert!(matches!(
        non_object,
        ServerMessage::Error(ProtocolError::InvalidWorkbenchLayout { .. })
    ));

    let oversized_payload = format!(
        r#"{{"pad":"{}"}}"#,
        "x".repeat(MAX_WORKBENCH_LAYOUT_BYTES + 16)
    );
    let oversized = fx.call(&ClientMessage::SetWorkbenchLayout {
        scope: WorkbenchScope::Global,
        json: Some(oversized_payload),
    })?;
    assert!(matches!(
        oversized,
        ServerMessage::Error(ProtocolError::InvalidWorkbenchLayout { .. })
    ));

    // Restart daemon and verify both layouts survive.
    fx.restart()?;
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout {
            scope: WorkbenchScope::Global,
        })?,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Global,
            json: Some(global_json.clone()),
        }
    );
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout {
            scope: WorkbenchScope::Project(project),
        })?,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Project(project),
            json: Some(project_json),
        }
    );

    // Clearing the project override leaves global intact.
    assert_eq!(
        fx.call(&ClientMessage::SetWorkbenchLayout {
            scope: WorkbenchScope::Project(project),
            json: None,
        })?,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Project(project),
            json: None,
        }
    );
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout {
            scope: WorkbenchScope::Project(project),
        })?,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Project(project),
            json: None,
        }
    );
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout {
            scope: WorkbenchScope::Global,
        })?,
        ServerMessage::WorkbenchLayout {
            scope: WorkbenchScope::Global,
            json: Some(global_json),
        }
    );

    Ok(())
}
