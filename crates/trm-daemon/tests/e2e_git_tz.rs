//! E2E over the real socket: the git source-control view (real `git` repositories) and the
//! schedule time zone setting.

use std::{
    error::Error,
    fs,
    os::unix::{fs::symlink, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, CronMode, GitChange, GitChangeKind, PROTOCOL_VERSION, ProjectId, ProtocolError,
    ServerMessage, read_frame, write_frame,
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
        // Best effort: the daemon is ours and its temp dir goes away next.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("state/daemon.sock");
        let child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(&socket)
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + TIMEOUT;
        let client = loop {
            match UnixStream::connect(&socket) {
                Ok(stream) => break stream,
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        };
        let mut fixture = Self { child, client, dir };
        match fixture.call(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })? {
            ServerMessage::Hello { .. } => Ok(fixture),
            other => Err(format!("expected Hello, got {other:?}").into()),
        }
    }

    fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.client, request)?;
        read_frame::<ServerMessage, _>(&mut self.client)?.ok_or_else(|| "closed".into())
    }

    fn project(&mut self, name: &str) -> Result<(ProjectId, PathBuf), Box<dyn Error>> {
        let root = self.dir.path().join(name);
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        match self.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => Ok((project.id, root)),
            other => Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    fn status(&mut self, project: ProjectId) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::GitStatus { project })
    }

    fn diff(
        &mut self,
        project: ProjectId,
        path: &str,
        staged: bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::GitDiff {
            project,
            path: path.to_owned(),
            staged,
        })
    }
}

fn git(root: &Path, args: &[&str]) -> TestResult {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(root)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr)).into())
    }
}

fn find<'a>(changes: &'a [GitChange], path: &str) -> Result<&'a GitChange, Box<dyn Error>> {
    changes
        .iter()
        .find(|c| c.path == path)
        .ok_or_else(|| format!("{path} is not listed in {changes:?}").into())
}

#[test]
fn changes_are_listed_like_a_source_control_view_and_diffed() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, root) = fx.project("repo")?;
    git(&root, &["init", "-q"])?;
    fs::write(root.join(".gitignore"), "*.log\n")?;
    fs::write(root.join("a.txt"), "one\n")?;
    fs::write(root.join("b.txt"), "bee\n")?;
    git(&root, &["add", "."])?;
    git(&root, &["commit", "-q", "-m", "first"])?;

    // Clean repository: nothing to show, and the branch is known.
    let ServerMessage::GitStatus {
        branch, changes, ..
    } = fx.status(project)?
    else {
        return Err("no status".into());
    };
    assert_eq!(branch.as_deref(), Some("main"));
    assert!(changes.is_empty(), "{changes:?}");

    fs::write(root.join("a.txt"), "one\nchanged\n")?; // unstaged edit
    fs::remove_file(root.join("b.txt"))?; // unstaged delete
    fs::write(root.join("c.txt"), "added\n")?;
    git(&root, &["add", "c.txt"])?; // staged add
    fs::write(root.join("u.txt"), "hello untracked\n")?; // untracked
    fs::write(root.join("noise.log"), "ignored\n")?; // ignored: must not appear
    fs::create_dir(root.join("newdir"))?;
    fs::write(root.join("newdir/inner.txt"), "x\n")?;

    let ServerMessage::GitStatus { changes, .. } = fx.status(project)? else {
        return Err("no status".into());
    };
    let a = find(&changes, "a.txt")?;
    assert_eq!(
        (a.staged, a.unstaged),
        (None, Some(GitChangeKind::Modified))
    );
    let b = find(&changes, "b.txt")?;
    assert_eq!(b.unstaged, Some(GitChangeKind::Deleted));
    let c = find(&changes, "c.txt")?;
    assert_eq!((c.staged, c.unstaged), (Some(GitChangeKind::Added), None));
    let u = find(&changes, "u.txt")?;
    assert_eq!(u.unstaged, Some(GitChangeKind::Untracked));
    find(&changes, "newdir/inner.txt")?;
    assert!(
        changes.iter().all(|c| c.path != "noise.log"),
        "ignored files must not be listed"
    );

    let diff_of = |reply: ServerMessage| match reply {
        ServerMessage::GitDiff { text, .. } => Ok(text),
        other => Err(format!("expected a diff, got {other:?}")),
    };
    let unstaged = diff_of(fx.diff(project, "a.txt", false)?)?;
    assert!(unstaged.contains("+changed"), "{unstaged}");
    let deleted = diff_of(fx.diff(project, "b.txt", false)?)?;
    assert!(deleted.contains("-bee"), "{deleted}");
    let staged = diff_of(fx.diff(project, "c.txt", true)?)?;
    assert!(staged.contains("+added"), "{staged}");
    let untracked = diff_of(fx.diff(project, "u.txt", false)?)?;
    assert!(untracked.contains("+hello untracked"), "{untracked}");
    Ok(())
}

#[test]
fn a_project_inside_a_repository_sees_paths_relative_to_itself() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_outer, outer_root) = fx.project("mono")?;
    git(&outer_root, &["init", "-q"])?;
    fs::create_dir(outer_root.join("app"))?;
    fs::write(outer_root.join("app/x.txt"), "x\n")?;
    fs::write(outer_root.join("top.txt"), "top\n")?;
    git(&outer_root, &["add", "."])?;
    git(&outer_root, &["commit", "-q", "-m", "first"])?;
    fs::write(outer_root.join("app/x.txt"), "x\ny\n")?;
    fs::write(outer_root.join("top.txt"), "top\nchanged\n")?;

    let (inner, _) = {
        let root = outer_root.join("app");
        match fx.call(&ClientMessage::CreateProject {
            name: "app".to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => (project.id, root),
            other => return Err(format!("{other:?}").into()),
        }
    };
    let ServerMessage::GitStatus { changes, .. } = fx.status(inner)? else {
        return Err("no status".into());
    };
    let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        ["x.txt"],
        "only this project's files, relative to it"
    );
    assert!(matches!(
        fx.diff(inner, "x.txt", false)?,
        ServerMessage::GitDiff { .. }
    ));
    Ok(())
}

#[test]
fn non_repositories_and_escaping_paths_are_typed_errors() -> TestResult {
    let mut fx = Fixture::new()?;
    let (plain, _) = fx.project("plain")?;
    assert!(matches!(
        fx.status(plain)?,
        ServerMessage::Error(ProtocolError::NotAGitRepository { .. })
    ));

    let (project, root) = fx.project("repo2")?;
    git(&root, &["init", "-q"])?;
    fs::write(root.join("f.txt"), "f\n")?;
    git(&root, &["add", "."])?;
    git(&root, &["commit", "-q", "-m", "first"])?;
    symlink("/etc", root.join("escape"))?;

    for path in [
        "../x",
        "..",
        "/etc/passwd",
        "a/../../x",
        "",
        "escape/hostname",
    ] {
        assert!(
            matches!(
                fx.diff(project, path, false)?,
                ServerMessage::Error(ProtocolError::PathOutsideProject { .. })
            ),
            "{path:?} must be refused"
        );
    }
    assert!(matches!(
        fx.status(ProjectId(999))?,
        ServerMessage::Error(ProtocolError::UnknownProject { .. })
    ));
    Ok(())
}

#[test]
fn the_time_zone_defaults_to_madrid_is_validated_and_moves_daily_jobs() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, _) = fx.project("p")?;
    assert_eq!(
        fx.call(&ClientMessage::GetTimezone)?,
        ServerMessage::Timezone {
            name: "Europe/Madrid".to_owned()
        }
    );
    assert!(matches!(
        fx.call(&ClientMessage::SetTimezone {
            name: "Mars/Olympus".to_owned()
        })?,
        ServerMessage::Error(ProtocolError::InvalidTimezone { .. })
    ));

    let ServerMessage::CronJobCreated { job } = fx.call(&ClientMessage::CreateCronJob {
        project: Some(project),
        name: "morning".to_owned(),
        schedule: "daily 09:00".to_owned(),
        command: "true".to_owned(),
        mode: CronMode::Background,
    })?
    else {
        return Err("no job".into());
    };
    let seconds_into_day = |job: &trm_proto::CronJobInfo| job.next_run.map(|t| t % 86_400);
    // Madrid is UTC+1 or UTC+2, so 09:00 there is 08:00 or 07:00 UTC.
    assert!(
        matches!(seconds_into_day(&job), Some(25_200 | 28_800)),
        "{:?}",
        job.next_run
    );

    assert_eq!(
        fx.call(&ClientMessage::SetTimezone {
            name: "UTC".to_owned()
        })?,
        ServerMessage::Timezone {
            name: "UTC".to_owned()
        }
    );
    let ServerMessage::CronJobs { jobs } = fx.call(&ClientMessage::ListCronJobs)? else {
        return Err("no jobs".into());
    };
    let moved = jobs.iter().find(|j| j.id == job.id).ok_or("job vanished")?;
    assert_eq!(seconds_into_day(moved), Some(9 * 3600), "now 09:00 UTC");
    assert_eq!(
        fx.call(&ClientMessage::GetTimezone)?,
        ServerMessage::Timezone {
            name: "UTC".to_owned()
        }
    );
    Ok(())
}

#[test]
fn the_time_zone_survives_a_daemon_restart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("state/daemon.sock");
    let start = |socket: &Path| -> Result<(Child, UnixStream), Box<dyn Error>> {
        let child = Command::new(BIN)
            .args(["serve", "--socket"])
            .arg(socket)
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match UnixStream::connect(socket) {
                Ok(mut stream) => {
                    write_frame(
                        &mut stream,
                        &ClientMessage::Hello {
                            version: PROTOCOL_VERSION,
                        },
                    )?;
                    read_frame::<ServerMessage, _>(&mut stream)?;
                    return Ok((child, stream));
                }
                Err(e) if Instant::now() > deadline => return Err(e.into()),
                Err(_) => thread::sleep(Duration::from_millis(50)),
            }
        }
    };

    let (mut first, mut stream) = start(&socket)?;
    write_frame(
        &mut stream,
        &ClientMessage::SetTimezone {
            name: "Asia/Tokyo".to_owned(),
        },
    )?;
    read_frame::<ServerMessage, _>(&mut stream)?;
    first.kill()?;
    first.wait()?;
    // The stale socket file of the killed daemon is replaced by the next one.
    let (mut second, mut stream) = start(&socket)?;
    write_frame(&mut stream, &ClientMessage::GetTimezone)?;
    let reply = read_frame::<ServerMessage, _>(&mut stream)?;
    second.kill()?;
    second.wait()?;
    assert_eq!(
        reply,
        Some(ServerMessage::Timezone {
            name: "Asia/Tokyo".to_owned()
        })
    );
    Ok(())
}
