//! E2E over the real socket: global workbench layout persistence,
//! restart survival, clearing, and validation of oversized/malformed values.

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
    ClientMessage, MAX_WORKBENCH_LAYOUT_BYTES, PROTOCOL_VERSION, ProtocolError, ServerMessage,
    read_frame, write_frame,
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
        match read_frame::<ServerMessage, _>(&mut self.client)? {
            Some(msg) => Ok(msg),
            None => Err("unexpected EOF from daemon".into()),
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
    let mut fx = Fixture::start(dir)?;

    // Initially empty.
    let reply = fx.call(&ClientMessage::GetWorkbenchLayout)?;
    assert_eq!(reply, ServerMessage::WorkbenchLayout { json: None });

    // Save global layout.
    let global_json = r#"{"version":1,"left_open":true}"#.to_owned();
    let saved = fx.call(&ClientMessage::SetWorkbenchLayout {
        json: Some(global_json.clone()),
    })?;
    assert_eq!(
        saved,
        ServerMessage::WorkbenchLayout {
            json: Some(global_json.clone()),
        }
    );

    // Reject malformed JSON, non-object JSON, and oversized JSON.
    let malformed = fx.call(&ClientMessage::SetWorkbenchLayout {
        json: Some("{not-json".to_owned()),
    })?;
    assert!(matches!(
        malformed,
        ServerMessage::Error(ProtocolError::InvalidWorkbenchLayout { .. })
    ));

    let non_object = fx.call(&ClientMessage::SetWorkbenchLayout {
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
        json: Some(oversized_payload),
    })?;
    assert!(matches!(
        oversized,
        ServerMessage::Error(ProtocolError::InvalidWorkbenchLayout { .. })
    ));

    // Restart daemon and verify layout survives.
    fx.restart()?;
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout)?,
        ServerMessage::WorkbenchLayout {
            json: Some(global_json),
        }
    );

    // Clearing the layout persists as None.
    assert_eq!(
        fx.call(&ClientMessage::SetWorkbenchLayout { json: None })?,
        ServerMessage::WorkbenchLayout { json: None }
    );
    assert_eq!(
        fx.call(&ClientMessage::GetWorkbenchLayout)?,
        ServerMessage::WorkbenchLayout { json: None }
    );

    Ok(())
}
