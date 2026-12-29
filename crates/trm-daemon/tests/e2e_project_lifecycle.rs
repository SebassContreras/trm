//! E2E over the real socket: project lifecycle (close, reopen, remove, delete folder).

use std::{
    error::Error,
    fs,
    os::unix::{fs::symlink, net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;
use trm_proto::{
    ClientMessage, CronCommand, CronMode, PROTOCOL_VERSION, Placement, ProtocolError,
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
        let client = connect_when_ready(&socket)?;
        let mut fx = Self { child, client, dir };
        fx.handshake()?;
        Ok(fx)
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
                    | ServerMessage::SessionExited { .. }
                    | ServerMessage::ProcessesSurvived { .. },
                ) => {
                    continue;
                }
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

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[test]
fn close_reopen_remove_and_last_tab_close_lifecycle() -> TestResult {
    let mut fx = Fixture::new()?;
    let proj_dir = fx.dir.path().join("alpha");
    fs::create_dir_all(&proj_dir)?;
    let link_dir = fx.dir.path().join("alpha-link");
    symlink(&proj_dir, &link_dir)?;

    let project = match fx.call(&ClientMessage::CreateProject {
        name: "alpha".to_owned(),
        root: proj_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };

    let tab = match fx.call(&ClientMessage::CreateTab {
        project: project.id,
        title: "work".to_owned(),
    })? {
        ServerMessage::TabCreated { tab } => tab,
        other => return Err(format!("expected TabCreated, got {other:?}").into()),
    };

    let pane = match fx.call(&ClientMessage::CreatePane {
        tab: tab.id,
        name: Some("agent".to_owned()),
        cols: 80,
        rows: 24,
        placement: Placement::ColumnsEqual,
        command: Some(vec!["sleep".to_owned(), "60".to_owned()]),
        cwd: None,
    })? {
        ServerMessage::PaneCreated { pane, .. } => pane,
        other => return Err(format!("expected PaneCreated, got {other:?}").into()),
    };

    // Confirm a process is running in the pane.
    let pid = match fx.call(&ClientMessage::ListProcesses)? {
        ServerMessage::Processes { processes } => processes
            .into_iter()
            .find(|p| p.session == pane.id)
            .map(|p| p.pid)
            .ok_or("pane process not listed")?,
        other => return Err(format!("expected Processes, got {other:?}").into()),
    };
    assert!(pid_alive(pid));

    // Create two cron jobs: one enabled, one disabled; save a project layout.
    let job_enabled = match fx.call(&ClientMessage::CreateCronJob {
        project: Some(project.id),
        name: "tick".to_owned(),
        schedule: "every 5s".to_owned(),
        command: CronCommand::shell("true"),
        mode: CronMode::Background,
    })? {
        ServerMessage::CronJobCreated { job } => job,
        other => return Err(format!("expected CronJobCreated, got {other:?}").into()),
    };
    let job_disabled = match fx.call(&ClientMessage::CreateCronJob {
        project: Some(project.id),
        name: "off".to_owned(),
        schedule: "every 5s".to_owned(),
        command: CronCommand::shell("true"),
        mode: CronMode::Background,
    })? {
        ServerMessage::CronJobCreated { job } => job,
        other => return Err(format!("expected CronJobCreated, got {other:?}").into()),
    };
    fx.call(&ClientMessage::SetCronEnabled {
        job: job_disabled.id,
        enabled: false,
    })?;

    // Close project: kills processes, hides project, keeps folder & rows.
    assert_eq!(
        fx.call(&ClientMessage::CloseProject {
            project: project.id
        })?,
        ServerMessage::ProjectClosed {
            project: project.id
        }
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!pid_alive(pid), "pane process must be killed on CloseProject");
    assert!(proj_dir.exists(), "CloseProject must keep folder");

    let listed = match fx.call(&ClientMessage::ListProjects)? {
        ServerMessage::Projects { projects } => projects,
        other => return Err(format!("expected Projects, got {other:?}").into()),
    };
    assert!(!listed.iter().any(|p| p.id == project.id));

    // Reopen through symlinked path: restores same project, tab, pane, disabled cron stays disabled.
    let reopened = match fx.call(&ClientMessage::CreateProject {
        name: "alpha".to_owned(),
        root: link_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };
    assert_eq!(reopened.id, project.id);

    let tabs = match fx.call(&ClientMessage::ListTabs)? {
        ServerMessage::Tabs { tabs } => tabs,
        other => return Err(format!("expected Tabs, got {other:?}").into()),
    };
    assert!(tabs.iter().any(|t| t.id == tab.id));

    let panes = match fx.call(&ClientMessage::ListPanes)? {
        ServerMessage::Panes { panes } => panes,
        other => return Err(format!("expected Panes, got {other:?}").into()),
    };
    assert!(panes.iter().any(|p| p.id == pane.id));

    let jobs = match fx.call(&ClientMessage::ListCronJobs)? {
        ServerMessage::CronJobs { jobs } => jobs,
        other => return Err(format!("expected CronJobs, got {other:?}").into()),
    };
    assert!(jobs.iter().any(|j| j.id == job_enabled.id && j.enabled));
    assert!(jobs.iter().any(|j| j.id == job_disabled.id && !j.enabled));

    // Closing the last tab keeps the project open with no tabs.
    assert_eq!(
        fx.call(&ClientMessage::CloseTab { tab: tab.id })?,
        ServerMessage::TabClosed { tab: tab.id }
    );
    let listed = match fx.call(&ClientMessage::ListProjects)? {
        ServerMessage::Projects { projects } => projects,
        other => return Err(format!("expected Projects, got {other:?}").into()),
    };
    assert!(listed.iter().any(|p| p.id == project.id));

    // RemoveProject deletes all rows and settings.
    assert_eq!(
        fx.call(&ClientMessage::RemoveProject {
            project: project.id
        })?,
        ServerMessage::ProjectRemoved {
            project: project.id
        }
    );
    let jobs = match fx.call(&ClientMessage::ListCronJobs)? {
        ServerMessage::CronJobs { jobs } => jobs,
        other => return Err(format!("expected CronJobs, got {other:?}").into()),
    };
    assert!(jobs.is_empty());

    // DeleteProjectFolder on a removed project moves its temp folder to trash.
    assert_eq!(
        fx.call(&ClientMessage::DeleteProjectFolder {
            project: project.id
        })?,
        ServerMessage::ProjectFolderDeleted {
            project: project.id
        }
    );
    assert!(!proj_dir.exists(), "folder must be moved to trash");
    Ok(())
}

#[test]
fn a_moved_project_keeps_its_place_in_the_list() -> TestResult {
    let mut fx = Fixture::new()?;
    let mut ids = Vec::new();
    for name in ["one", "two", "three"] {
        let root = fx.dir.path().join(name);
        fs::create_dir_all(&root)?;
        match fx.call(&ClientMessage::CreateProject {
            name: name.to_owned(),
            root: root.to_string_lossy().into_owned(),
        })? {
            ServerMessage::ProjectCreated { project } => ids.push(project.id),
            other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
        }
    }

    let move_first_to_the_end = ClientMessage::MoveProject {
        project: ids[0],
        before: None,
    };
    for request in [move_first_to_the_end, ClientMessage::ListProjects] {
        match fx.call(&request)? {
            ServerMessage::Projects { projects } => assert_eq!(
                projects.iter().map(|p| p.id).collect::<Vec<_>>(),
                [ids[1], ids[2], ids[0]]
            ),
            other => return Err(format!("expected Projects, got {other:?}").into()),
        }
    }
    Ok(())
}

#[test]
fn delete_folder_rejects_unsafe_paths_and_parent_of_other_project() -> TestResult {
    let mut fx = Fixture::new()?;
    let parent_dir = fx.dir.path().join("parent");
    let child_dir = parent_dir.join("child");
    fs::create_dir_all(&child_dir)?;

    let parent_proj = match fx.call(&ClientMessage::CreateProject {
        name: "parent".to_owned(),
        root: parent_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };
    let _child_proj = match fx.call(&ClientMessage::CreateProject {
        name: "child".to_owned(),
        root: child_dir.to_string_lossy().into_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };

    // Refuses while open.
    let open_err = fx.call(&ClientMessage::DeleteProjectFolder {
        project: parent_proj.id,
    })?;
    assert!(matches!(
        open_err,
        ServerMessage::Error(ProtocolError::UnsafeFolderDelete { .. })
    ));

    // Close parent, then try to delete: must refuse because it contains child project.
    fx.call(&ClientMessage::CloseProject {
        project: parent_proj.id,
    })?;
    let contains_err = fx.call(&ClientMessage::DeleteProjectFolder {
        project: parent_proj.id,
    })?;
    assert!(matches!(
        contains_err,
        ServerMessage::Error(ProtocolError::UnsafeFolderDelete { .. })
    ));
    assert!(parent_dir.exists());

    // Also refuse root `/`.
    let root_proj = match fx.call(&ClientMessage::CreateProject {
        name: "root".to_owned(),
        root: "/".to_owned(),
    })? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
    };
    fx.call(&ClientMessage::CloseProject {
        project: root_proj.id,
    })?;
    let root_err = fx.call(&ClientMessage::DeleteProjectFolder {
        project: root_proj.id,
    })?;
    assert!(matches!(
        root_err,
        ServerMessage::Error(ProtocolError::UnsafeFolderDelete { .. })
    ));

    // Also refuse `$HOME`.
    if let Some(home) = std::env::var_os("HOME") {
        let home_str = home.to_string_lossy().into_owned();
        if Path::new(&home_str).is_dir() {
            let home_proj = match fx.call(&ClientMessage::CreateProject {
                name: "home".to_owned(),
                root: home_str,
            })? {
                ServerMessage::ProjectCreated { project } => project,
                other => return Err(format!("expected ProjectCreated, got {other:?}").into()),
            };
            fx.call(&ClientMessage::CloseProject {
                project: home_proj.id,
            })?;
            let home_err = fx.call(&ClientMessage::DeleteProjectFolder {
                project: home_proj.id,
            })?;
            assert!(matches!(
                home_err,
                ServerMessage::Error(ProtocolError::UnsafeFolderDelete { .. })
            ));
        }
    }

    Ok(())
}
