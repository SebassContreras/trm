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
    ClientMessage, CronMode, GitChange, GitChangeKind, PROTOCOL_VERSION, PaneGitInfo, Placement,
    ProjectId, ProtocolError, ServerMessage, SessionId, read_frame, write_frame,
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
        self.call(&ClientMessage::GitStatus {
            project,
            session: None,
        })
    }

    fn diff(
        &mut self,
        project: ProjectId,
        path: &str,
        staged: bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        self.call(&ClientMessage::GitDiff {
            project,
            session: None,
            path: path.to_owned(),
            staged,
        })
    }

    /// Reads frames until `pred` matches a `PaneGitChanged` for `session`, ignoring async PTY output.
    fn wait_pane_git(
        &mut self,
        session: SessionId,
        pred: impl Fn(Option<&PaneGitInfo>) -> bool,
    ) -> Result<Option<PaneGitInfo>, Box<dyn Error>> {
        self.client.set_read_timeout(Some(Duration::from_millis(250)))?;
        let deadline = Instant::now() + Duration::from_secs(12);
        let mut last: Option<Option<PaneGitInfo>> = None;
        loop {
            match read_frame::<ServerMessage, _>(&mut self.client) {
                Ok(Some(ServerMessage::PaneGitChanged {
                    session: sid,
                    git,
                })) if sid == session => {
                    if pred(git.as_ref()) {
                        self.client.set_read_timeout(None)?;
                        return Ok(git);
                    }
                    last = Some(git);
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err("connection closed while waiting for PaneGitChanged".into()),
                Err(trm_proto::FrameError::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => return Err(e.into()),
            }
            if Instant::now() > deadline {
                self.client.set_read_timeout(None)?;
                return Err(format!("timed out waiting for PaneGitChanged; last={last:?}").into());
            }
        }
    }

    /// Calls `request` and skips asynchronous `PtyOutput` / `PaneGitChanged` frames until a matching reply arrives.
    fn call_filtered(
        &mut self,
        request: &ClientMessage,
        is_reply: impl Fn(&ServerMessage) -> bool,
    ) -> Result<ServerMessage, Box<dyn Error>> {
        write_frame(&mut self.client, request)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let msg = read_frame::<ServerMessage, _>(&mut self.client)?
                .ok_or_else(|| "closed".to_owned())?;
            if is_reply(&msg) {
                return Ok(msg);
            }
            if Instant::now() > deadline {
                return Err(format!("timed out waiting for reply to {request:?}").into());
            }
        }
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
fn a_repository_cannot_run_its_own_program_through_fsmonitor() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, root) = fx.project("hostile")?;
    git(&root, &["init", "-q"])?;
    fs::write(root.join("f.txt"), "f\n")?;
    let marker = root.with_file_name("fsmonitor-ran");
    let hook = format!("touch '{}'; false", marker.display());
    git(&root, &["config", "core.fsmonitor", &hook])?;

    assert!(matches!(fx.status(project)?, ServerMessage::GitStatus { .. }));
    fx.diff(project, "f.txt", false)?;
    assert!(!marker.exists(), "git ran the repository's fsmonitor program");
    Ok(())
}

#[test]
fn a_diff_path_is_a_literal_name_and_not_a_git_pattern() -> TestResult {
    let mut fx = Fixture::new()?;
    let (_, outer) = fx.project("outer")?;
    git(&outer, &["init", "-q"])?;
    fs::create_dir(outer.join("app"))?;
    fs::write(outer.join("app/x.txt"), "x\n")?;
    fs::write(outer.join("secret.txt"), "old\n")?;
    git(&outer, &["add", "."])?;
    git(&outer, &["commit", "-q", "-m", "first"])?;
    fs::write(outer.join("secret.txt"), "outside-the-project\n")?;
    let inner = match fx.call(&ClientMessage::CreateProject {
        name: "inner".to_owned(),
        root: outer.join("app").to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("{other:?}").into()),
    };
    for staged in [false, true] {
        let reply = fx.diff(inner, ":/", staged)?;
        assert!(
            !format!("{reply:?}").contains("secret.txt"),
            "the diff left the project: {reply:?}"
        );
    }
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
        command: trm_proto::CronCommand::shell("true"),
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
fn a_weekly_job_runs_on_its_day_and_moves_with_the_time_zone() -> TestResult {
    let mut fx = Fixture::new()?;
    let (project, _) = fx.project("p")?;
    let set_zone = |name: &str| ClientMessage::SetTimezone {
        name: name.to_owned(),
    };
    fx.call(&set_zone("UTC"))?;
    let ServerMessage::CronJobCreated { job } = fx.call(&ClientMessage::CreateCronJob {
        project: Some(project),
        name: "mondays".to_owned(),
        schedule: "weekly mon 09:00".to_owned(),
        command: trm_proto::CronCommand::shell("true"),
        mode: CronMode::Background,
    })?
    else {
        return Err("no job".into());
    };
    assert_eq!(job.schedule, "weekly mon 09:00");
    // The Unix epoch was a Thursday, so Mondays start four days into each 7-day period.
    let into_week = |job: &trm_proto::CronJobInfo| job.next_run.map(|t| t % (7 * 86_400));
    assert_eq!(into_week(&job), Some(4 * 86_400 + 9 * 3600));

    // Tokyo is UTC+9 all year, so Monday 09:00 there is Monday 00:00 UTC.
    fx.call(&set_zone("Asia/Tokyo"))?;
    let ServerMessage::CronJobs { jobs } = fx.call(&ClientMessage::ListCronJobs)? else {
        return Err("no jobs".into());
    };
    let moved = jobs.iter().find(|j| j.id == job.id).ok_or("job vanished")?;
    assert_eq!(into_week(moved), Some(4 * 86_400));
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

#[test]
fn daemon_tracks_pane_git_worktree_stash_ahead_behind_and_enforces_cwd_confinement() -> TestResult {
    let mut fx = Fixture::new()?;
    let bare = fx.dir.path().join("origin.git");
    fs::create_dir_all(&bare)?;
    git(&bare, &["init", "--bare", "-q"])?;

    let (project, root) = fx.project("repo")?;
    git(&root, &["init", "-q"])?;
    git(&root, &["remote", "add", "origin", &bare.to_string_lossy()])?;
    fs::write(root.join("readme.md"), "hello\n")?;
    git(&root, &["add", "."])?;
    git(&root, &["commit", "-q", "-m", "initial"])?;
    git(&root, &["push", "-q", "-u", "origin", "main"])?;

    let tab = match fx.call(&ClientMessage::CreateTab {
        project,
        title: "dev".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab.id,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };

    // Plain shell (zero agents): daemon must push PaneGitChanged directly from git + /proc cwd.
    let main_pane = match fx.call(&ClientMessage::CreatePane {
        tab,
        name: Some("shell".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::Beside,
        command: None,
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    let initial = fx
        .wait_pane_git(main_pane, |g| {
            g.is_some_and(|info| info.branch.as_deref() == Some("main") && info.dirty_count == 0)
        })?
        .ok_or("expected git info")?;
    assert_eq!(initial.worktree, None);
    assert!(!initial.is_non_default_branch());
    assert!(initial.has_upstream);
    assert_eq!((initial.ahead, initial.behind, initial.stash), (0, 0, 0));

    // Uncommitted change -> dirty_count = 1.
    fs::write(root.join("readme.md"), "hello\ndirty\n")?;
    let dirty = fx
        .wait_pane_git(main_pane, |g| g.is_some_and(|i| i.dirty_count == 1))?
        .ok_or("expected dirty info")?;
    assert_eq!(dirty.dirty_count, 1);

    // Stash -> dirty_count = 0, stash = 1.
    git(&root, &["stash", "push", "-q", "-m", "wip"])?;
    let stashed = fx
        .wait_pane_git(main_pane, |g| {
            g.is_some_and(|i| i.dirty_count == 0 && i.stash == 1)
        })?
        .ok_or("expected stash info")?;
    assert_eq!(stashed.stash, 1);

    // Local commit -> ahead = 1.
    fs::write(root.join("local.txt"), "ahead\n")?;
    git(&root, &["add", "local.txt"])?;
    git(&root, &["commit", "-q", "-m", "local commit"])?;
    let ahead = fx
        .wait_pane_git(main_pane, |g| g.is_some_and(|i| i.ahead == 1))?
        .ok_or("expected ahead info")?;
    assert_eq!(ahead.ahead, 1);

    // Push a commit from a second clone into origin, then call GitFetch -> behind = 1.
    let other_clone = fx.dir.path().join("other");
    git(
        fx.dir.path(),
        &["clone", "-q", &bare.to_string_lossy(), &other_clone.to_string_lossy()],
    )?;
    fs::write(other_clone.join("remote.txt"), "from remote\n")?;
    git(&other_clone, &["add", "remote.txt"])?;
    git(&other_clone, &["commit", "-q", "-m", "remote commit"])?;
    git(&other_clone, &["push", "-q", "origin", "main"])?;

    let fetched = fx.call_filtered(
        &ClientMessage::GitFetch {
            project,
            session: Some(main_pane),
        },
        |m| matches!(m, ServerMessage::GitFetched { .. } | ServerMessage::Error(_)),
    )?;
    assert!(
        matches!(fetched, ServerMessage::GitFetched { .. }),
        "expected GitFetched, got {fetched:?}"
    );
    let diverged = fx
        .wait_pane_git(main_pane, |g| {
            g.is_some_and(|i| i.ahead == 1 && i.behind == 1)
        })?
        .ok_or("expected diverged info")?;
    assert_eq!((diverged.ahead, diverged.behind), (1, 1));

    // CreateWorktree + ListWorktrees + launch pane directly inside the new worktree.
    let wt = match fx.call_filtered(
        &ClientMessage::CreateWorktree {
            project,
            name: "feat/login".to_owned(),
        },
        |m| matches!(m, ServerMessage::WorktreeCreated { .. } | ServerMessage::Error(_)),
    )? {
        ServerMessage::WorktreeCreated { worktree, .. } => worktree,
        other => return Err(format!("expected WorktreeCreated, got {other:?}").into()),
    };
    assert_eq!(wt.name, "feat-login");
    assert_eq!(wt.branch.as_deref(), Some("feat/login"));
    assert!(!wt.is_main);

    let list = match fx.call_filtered(
        &ClientMessage::ListWorktrees { project },
        |m| matches!(m, ServerMessage::Worktrees { .. } | ServerMessage::Error(_)),
    )? {
        ServerMessage::Worktrees { worktrees, .. } => worktrees,
        other => return Err(format!("expected Worktrees, got {other:?}").into()),
    };
    assert_eq!(list.len(), 2);
    assert!(list[0].is_main);
    assert_eq!(list[1].name, "feat-login");

    // Launching outside the project/worktrees must be refused.
    let escape_dir = fx.dir.path().join("outside");
    fs::create_dir_all(&escape_dir)?;
    let refused = fx.call_filtered(
        &ClientMessage::CreatePane {
            tab,
            name: Some("escape".to_owned()),
            cols: 80,
            rows: 24,
            placement: Placement::ColumnsEqual,
            command: None,
            cwd: Some(escape_dir.to_string_lossy().into_owned()),
        },
        |m| matches!(m, ServerMessage::PaneCreated { .. } | ServerMessage::Error(_)),
    )?;
    assert!(
        matches!(refused, ServerMessage::Error(ProtocolError::PathOutsideProject { .. })),
        "expected PathOutsideProject, got {refused:?}"
    );

    // Launching inside the created worktree succeeds and reports worktree + non-default branch.
    let wt_pane = match fx.call_filtered(
        &ClientMessage::CreatePane {
            tab,
            name: Some("wt-shell".to_owned()),
            cols: 80,
            rows: 24,
            placement: Placement::ColumnsEqual,
            command: None,
            cwd: Some(wt.path.clone()),
        },
        |m| matches!(m, ServerMessage::PaneCreated { .. } | ServerMessage::Error(_)),
    )? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    let wt_git = fx
        .wait_pane_git(wt_pane, |g| {
            g.is_some_and(|i| {
                i.worktree.as_deref() == Some("feat-login")
                    && i.branch.as_deref() == Some("feat/login")
            })
        })?
        .ok_or("expected worktree git info")?;
    assert!(wt_git.is_non_default_branch());
    assert!(!wt_git.has_upstream);

    // GitStatus following wt_pane sees only the linked worktree's changes.
    fs::write(Path::new(&wt.path).join("wt_only.txt"), "isolated\n")?;
    let ServerMessage::GitStatus {
        summary, changes, ..
    } = fx.call_filtered(
        &ClientMessage::GitStatus {
            project,
            session: Some(wt_pane),
        },
        |m| matches!(m, ServerMessage::GitStatus { .. } | ServerMessage::Error(_)),
    )?
    else {
        return Err("expected GitStatus for worktree pane".into());
    };
    let summary = summary.ok_or("expected summary")?;
    assert_eq!(summary.worktree.as_deref(), Some("feat-login"));
    assert_eq!(summary.branch.as_deref(), Some("feat/login"));
    assert_eq!(summary.dirty_count, 1);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "wt_only.txt");
    Ok(())
}
