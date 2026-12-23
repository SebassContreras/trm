//! Slice 6 E2E: project-scoped filesystem RPC over the real socket: listing, bounded reads,
//! live change events, and strict confinement to the project root (no `..`, no absolute
//! paths, no symlink escapes). Real daemon, real files, real inotify.

use std::{
    error::Error,
    fs, io,
    os::unix::{fs::symlink, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, FsKind, MAX_FS_READ, MAX_FS_WATCHES, PROTOCOL_VERSION, ProjectId, ProtocolError,
    ServerMessage, read_frame, write_frame,
};

type TestResult = Result<(), Box<dyn Error>>;

const TIMEOUT: Duration = Duration::from_secs(30);
const BIN: &str = env!("CARGO_BIN_EXE_trm-daemon");

struct Fixture {
    child: Child,
    client: UnixStream,
    project: ProjectId,
    /// The project root.
    root: PathBuf,
    _dir: TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Best effort: the daemon is ours and its temp dir goes away next.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("proj");
        fs::create_dir_all(root.join("src/deep"))?;
        fs::write(root.join("README.md"), "# hello\nsecond line\n")?;
        fs::write(root.join("src/main.rs"), "fn main() {}\n")?;
        fs::write(root.join("blob.bin"), [0u8, 159, 146, 150])?;
        let root = root.canonicalize()?;

        let socket = dir.path().join("state/daemon.sock");
        let mut command = Command::new(BIN);
        command
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null());
        let child = command.spawn()?;
        let deadline = Instant::now() + TIMEOUT;
        let stream = loop {
            match UnixStream::connect(&socket) {
                Ok(stream) => break stream,
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        let mut fixture = Self {
            child,
            client: stream,
            project: ProjectId(0),
            root: root.clone(),
            _dir: dir,
        };
        match fixture.call(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })? {
            ServerMessage::Hello { .. } => {}
            other => return Err(format!("expected Hello, got {other:?}").into()),
        }
        match fixture.call(&ClientMessage::CreateProject {
            name: "p".to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => fixture.project = project.id,
            other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
        Ok(fixture)
    }

    fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.client, request)?;
        loop {
            match read_frame::<ServerMessage, _>(&mut self.client)? {
                None => return Err("connection closed".into()),
                // Change events can arrive between a request and its reply.
                Some(ServerMessage::FsChanged { .. }) => {}
                Some(reply) => return Ok(reply),
            }
        }
    }

    fn list(&mut self, path: &str) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::FsList {
            project: self.project,
            path: path.to_owned(),
        })
    }

    fn read(&mut self, path: &str, max_bytes: u32) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::FsRead {
            project: self.project,
            path: path.to_owned(),
            max_bytes,
        })
    }

    fn watch(&mut self, path: &str) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::FsWatch {
            project: self.project,
            path: path.to_owned(),
        })
    }

    /// The next `FsChanged` path within `wait`, if any.
    fn next_change(&mut self, wait: Duration) -> Result<Option<String>, Box<dyn Error>> {
        self.client.set_read_timeout(Some(wait))?;
        let outcome = loop {
            match read_frame::<ServerMessage, _>(&mut self.client) {
                Ok(Some(ServerMessage::FsChanged { path, .. })) => break Ok(Some(path)),
                Ok(Some(_)) => {}
                Ok(None) => break Err("connection closed".into()),
                Err(trm_proto::FrameError::Io(e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break Ok(None);
                }
                Err(e) => break Err(e.into()),
            }
        };
        self.client.set_read_timeout(None)?;
        outcome
    }
}

fn is_outside(reply: &ServerMessage) -> bool {
    matches!(
        reply,
        ServerMessage::Error(ProtocolError::PathOutsideProject { .. })
    )
}

#[test]
fn directories_are_listed_and_files_read_with_a_cap() -> TestResult {
    let mut fx = Fixture::new()?;

    let ServerMessage::FsListing {
        entries, truncated, ..
    } = fx.list("")?
    else {
        return Err("no listing".into());
    };
    let names: Vec<(&str, FsKind)> = entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
    assert_eq!(
        names,
        [
            ("src", FsKind::Dir),
            ("blob.bin", FsKind::File),
            ("README.md", FsKind::File),
        ],
        "directories first, then files by name"
    );
    assert!(!truncated);
    assert!(entries.iter().all(|e| e.modified.is_some()));

    let ServerMessage::FsListing { entries, .. } = fx.list("src")? else {
        return Err("no listing of src".into());
    };
    assert_eq!(entries.len(), 2);

    let ServerMessage::FsFile {
        text,
        size,
        truncated,
        binary,
        ..
    } = fx.read("README.md", MAX_FS_READ)?
    else {
        return Err("no file".into());
    };
    assert_eq!(text, "# hello\nsecond line\n");
    assert_eq!((size, truncated, binary), (20, false, false));

    let ServerMessage::FsFile {
        text, truncated, ..
    } = fx.read("README.md", 7)?
    else {
        return Err("no file".into());
    };
    assert_eq!((text.as_str(), truncated), ("# hello", true));

    let ServerMessage::FsFile { binary, text, .. } = fx.read("blob.bin", 100)? else {
        return Err("no file".into());
    };
    assert!(binary && text.is_empty());

    // The cap holds however much is asked for.
    fs::write(
        fx.root.join("big.txt"),
        "x".repeat(MAX_FS_READ as usize + 1000),
    )?;
    let ServerMessage::FsFile {
        text, truncated, ..
    } = fx.read("big.txt", u32::MAX)?
    else {
        return Err("no file".into());
    };
    assert_eq!((text.len(), truncated), (MAX_FS_READ as usize, true));

    assert!(matches!(
        fx.read("nope.txt", 10)?,
        ServerMessage::Error(ProtocolError::FsNotFound { .. })
    ));
    assert!(matches!(
        fx.call(&ClientMessage::FsList {
            project: ProjectId(999),
            path: String::new()
        })?,
        ServerMessage::Error(ProtocolError::UnknownProject { .. })
    ));
    Ok(())
}

#[test]
fn traversal_and_symlink_escapes_are_refused_with_typed_errors() -> TestResult {
    let mut fx = Fixture::new()?;
    symlink("/etc", fx.root.join("escape"))?;
    symlink("/etc/passwd", fx.root.join("passwd_link"))?;
    symlink("src", fx.root.join("alias"))?;

    for path in [
        "..",
        "../x",
        "src/../..",
        "src/deep/../../../etc",
        "../../etc/passwd",
        "/etc",
        "/etc/passwd",
    ] {
        assert!(is_outside(&fx.list(path)?), "list {path:?} must be refused");
        assert!(
            is_outside(&fx.read(path, 100)?),
            "read {path:?} must be refused"
        );
    }

    // Symlinks leaving the project are refused as soon as they are followed...
    assert!(is_outside(&fx.list("escape")?));
    assert!(is_outside(&fx.read("escape/hostname", 100)?));
    assert!(is_outside(&fx.read("passwd_link", 100)?));
    assert!(is_outside(&fx.call(&ClientMessage::FsWatch {
        project: fx.project,
        path: "escape".to_owned(),
    })?));

    // ...but listing the project still shows them, as links, and links inside work.
    let ServerMessage::FsListing { entries, .. } = fx.list("")? else {
        return Err("no listing".into());
    };
    for name in ["escape", "passwd_link", "alias"] {
        let kind = entries.iter().find(|e| e.name == name).map(|e| e.kind);
        assert_eq!(kind, Some(FsKind::Symlink), "{name}");
    }
    assert!(matches!(fx.list("alias")?, ServerMessage::FsListing { .. }));
    assert!(matches!(
        fx.read("alias/main.rs", 100)?,
        ServerMessage::FsFile { .. }
    ));
    Ok(())
}

#[test]
fn watched_directories_report_changes_until_unwatched() -> TestResult {
    let mut fx = Fixture::new()?;
    assert!(matches!(fx.watch("src")?, ServerMessage::FsWatching { .. }));

    fs::write(fx.root.join("src/new.rs"), "// new")?;
    assert_eq!(fx.next_change(TIMEOUT)?.as_deref(), Some("src"));

    // A burst is one event, and a change elsewhere is not reported.
    for n in 0..20 {
        fs::write(fx.root.join(format!("src/burst{n}.txt")), "x")?;
    }
    fs::write(fx.root.join("elsewhere.txt"), "x")?;
    assert_eq!(fx.next_change(TIMEOUT)?.as_deref(), Some("src"));
    assert_eq!(fx.next_change(Duration::from_millis(800))?, None);

    // Removals count as changes too.
    fs::remove_file(fx.root.join("src/new.rs"))?;
    assert_eq!(fx.next_change(TIMEOUT)?.as_deref(), Some("src"));

    assert!(matches!(
        fx.call(&ClientMessage::FsUnwatch {
            project: fx.project,
            path: "src".to_owned()
        })?,
        ServerMessage::FsUnwatched { .. }
    ));
    thread::sleep(Duration::from_millis(300));
    fs::write(fx.root.join("src/after.rs"), "// after")?;
    assert_eq!(fx.next_change(Duration::from_millis(800))?, None);
    Ok(())
}

#[test]
fn a_connection_cannot_watch_more_than_the_limit() -> TestResult {
    let mut fx = Fixture::new()?;
    for n in 0..=MAX_FS_WATCHES {
        fs::create_dir(fx.root.join(format!("d{n}")))?;
    }
    for n in 0..MAX_FS_WATCHES {
        assert!(matches!(
            fx.watch(&format!("d{n}"))?,
            ServerMessage::FsWatching { .. }
        ));
    }
    assert!(matches!(
        fx.watch(&format!("d{MAX_FS_WATCHES}"))?,
        ServerMessage::Error(ProtocolError::TooManyWatches)
    ));
    // Watching the same directory again is not a new watch.
    assert!(matches!(fx.watch("d0")?, ServerMessage::FsWatching { .. }));
    Ok(())
}

#[test]
fn a_named_pipe_is_refused_instead_of_blocking_the_connection() -> TestResult {
    let mut fx = Fixture::new()?;
    fx.client.set_read_timeout(Some(Duration::from_secs(5)))?;
    let pipe = fx.root.join("pipe");
    if !Command::new("mkfifo").arg(&pipe).status()?.success() {
        return Err("mkfifo failed".into());
    }
    let reply = fx.read("pipe", 1024)?;
    assert!(
        matches!(reply, ServerMessage::Error(ProtocolError::FsFailed { .. })),
        "{reply:?}"
    );
    Ok(())
}
