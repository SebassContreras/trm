use std::{
    fs,
    io::{self, BufReader},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::Instant,
};

use trm_proto::{
    AgentKind, ClientMessage, CronCommand, CronMode, FrameError, MAX_CRON_RUNS, MAX_NAME_LEN,
    PROTOCOL_VERSION, PaneInfo, ProjectId, ProtocolError, ServerMessage, SessionId, TabInfo,
    read_frame, write_frame,
};

use crate::{
    agents,
    cron::{self, CronRegistry, NewJob, schedule},
    error::{ConnectionError, ServeError},
    files, git,
    paths::ensure_private_parent,
    reaper::Process,
    session::{LaunchAgentRequest, NewPane, Sessions},
    storage::Store,
    usage,
};

/// Messages queued per connection before producers (PTY pumps) must wait for the client.
const OUTBOUND_QUEUE: usize = 64;

/// Bounded queue for slow background RPCs (git subprocesses, `/proc` scan, `wslpath`) so they
/// never head-of-line block interactive `PtyInput` frames on the connection reader thread.
const SLOW_RPC_QUEUE: usize = 32;

enum SlowRpc {
    ListProcesses,
    ResolveWindowsPath {
        path: String,
    },
    GitStatus {
        project: ProjectId,
        session: Option<SessionId>,
    },
    GitDiff {
        project: ProjectId,
        session: Option<SessionId>,
        path: String,
        staged: bool,
    },
    GitFetch {
        project: ProjectId,
        session: Option<SessionId>,
    },
    ListWorktrees {
        project: ProjectId,
    },
    CreateWorktree {
        project: ProjectId,
        name: String,
    },
    ListAgentModels {
        agent: AgentKind,
    },
    ReadAgentTranscript {
        session: SessionId,
        max_items: u32,
    },
}

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

fn log_line(message: &str) {
    let ts = jiff::Timestamp::now();
    eprintln!("[{ts}] trm-daemon: {message}");
}

/// Binds the daemon socket and serves clients until the process is killed.
/// With `detach`, first leaves the caller's session so the daemon outlives it.
pub fn serve(socket: &Path, detach: bool) -> Result<(), ServeError> {
    if detach {
        rustix::process::setsid().map_err(ServeError::Detach)?;
    }
    let listener = bind(socket)?;
    let store = Store::open(&workspace_path(socket))?;
    let sessions = Sessions::new(Arc::new(store), socket.to_path_buf());
    let runs_root = socket
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("cron-runs");
    let cron = cron::start(&sessions, runs_root)?;
    log_line(&format!(
        "started pid={} protocol={} socket={}",
        std::process::id(),
        PROTOCOL_VERSION,
        socket.display()
    ));
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let sessions = Arc::clone(&sessions);
                let cron = Arc::clone(&cron);
                thread::spawn(move || {
                    if let Err(e) = handle_connection(stream, &sessions, &cron) {
                        log_line(&format!("connection ended with error: {e}"));
                    }
                });
            }
            Err(e) => log_line(&format!("accept failed: {e}")),
        }
    }
    Ok(())
}

/// The workspace database lives next to the socket, in the same private directory.
fn workspace_path(socket: &Path) -> PathBuf {
    socket.with_file_name("workspace.db")
}

fn bind(socket: &Path) -> Result<UnixListener, ServeError> {
    let io_err = |source| ServeError::Io {
        path: socket.to_path_buf(),
        source,
    };
    ensure_private_parent(socket)?;

    match UnixStream::connect(socket) {
        Ok(_) => return Err(ServeError::AlreadyRunning(socket.to_path_buf())),
        // Nobody is listening: either no socket yet or a stale file from a dead daemon.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(socket).map_err(io_err)?;
        }
        Err(e) => return Err(io_err(e)),
    }

    let listener = UnixListener::bind(socket).map_err(io_err)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).map_err(io_err)?;
    Ok(listener)
}

fn handle_connection(
    stream: UnixStream,
    sessions: &Arc<Sessions>,
    cron: &Arc<cron::CronRegistry>,
) -> Result<(), ConnectionError> {
    let connection = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    log_line(&format!("conn#{connection} opened"));
    let write_half = stream.try_clone()?;
    let (queue, outbound) = sync_channel::<ServerMessage>(OUTBOUND_QUEUE);
    let writer = thread::spawn(move || write_loop(write_half, &outbound));
    // The writer ends when nobody can send to it any more, so what may outlive the connection
    // (a command in the background) only holds this weakly.
    let queue = Arc::new(queue);

    let (slow_tx, slow_rx) = sync_channel::<SlowRpc>(SLOW_RPC_QUEUE);
    let slow_sessions = Arc::clone(sessions);
    let slow_queue = SyncSender::clone(&queue);
    let slow_worker = thread::spawn(move || slow_rpc_loop(&slow_sessions, &slow_queue, &slow_rx));

    let mut attached: Vec<SessionId> = Vec::new();
    // Dropped with the connection, which stops every watcher it started.
    let mut watches = files::Watches::default();
    let served = serve_requests(
        BufReader::new(stream),
        ConnCtx {
            sessions,
            cron,
            connection,
            queue: &queue,
            slow_tx: &slow_tx,
            attached: &mut attached,
            watches: &mut watches,
        },
    );

    // Sessions outlive their clients: just stop delivering to this connection.
    sessions.unsubscribe_agent_feed(connection);
    for &id in &attached {
        if let Ok(session) = sessions.get(id) {
            session.detach(connection);
        }
    }
    drop(slow_tx);
    // Drop the request thread's outbound sender only after the slow worker finishes so any
    // in-flight reply is still flushed when the client performed a half-close.
    let _ = slow_worker.join();
    drop(queue);
    let written = writer.join().map_err(|_| ConnectionError::WriterPanic)?;
    match served {
        Err(ConnectionError::ClientGone) => written,
        other => other.and(written),
    }
}

fn slow_rpc_loop(
    sessions: &Arc<Sessions>,
    queue: &SyncSender<ServerMessage>,
    jobs: &Receiver<SlowRpc>,
) {
    for job in jobs {
        let result = match job {
            SlowRpc::ListProcesses => sessions
                .list_processes()
                .map(|processes| ServerMessage::Processes { processes }),
            SlowRpc::ResolveWindowsPath { path } => resolve_windows_path(&path)
                .map(|linux_path| ServerMessage::WindowsPathResolved { linux_path }),
            SlowRpc::GitStatus { project, session } => git_dir_for(sessions, project, session)
                .and_then(|root| git::status(&root))
                .map(|status| ServerMessage::GitStatus {
                    project,
                    session,
                    branch: status.branch,
                    summary: status.summary,
                    changes: status.changes,
                    truncated: status.truncated,
                }),
            SlowRpc::GitDiff {
                project,
                session,
                path,
                staged,
            } => git_dir_for(sessions, project, session)
                .and_then(|root| git::diff(&root, &path, staged))
                .map(|diff| ServerMessage::GitDiff {
                    project,
                    session,
                    path,
                    staged,
                    text: diff.text,
                    truncated: diff.truncated,
                }),
            SlowRpc::GitFetch { project, session } => git_dir_for(sessions, project, session)
                .and_then(|root| git::fetch(&root))
                .map(|()| {
                    sessions.nudge_git_monitor();
                    ServerMessage::GitFetched { project, session }
                }),
            SlowRpc::ListWorktrees { project } => project_root(sessions, project)
                .and_then(|root| git::list_worktrees(&root))
                .map(|worktrees| ServerMessage::Worktrees { project, worktrees }),
            SlowRpc::CreateWorktree { project, name } => project_root(sessions, project)
                .and_then(|root| git::create_worktree(&root, &name))
                .map(|worktree| {
                    sessions.nudge_git_monitor();
                    ServerMessage::WorktreeCreated { project, worktree }
                }),
            SlowRpc::ListAgentModels { agent } => Ok(ServerMessage::AgentModels {
                agent,
                models: agents::list_agent_models(agent),
            }),
            SlowRpc::ReadAgentTranscript { session, max_items } => {
                sessions.read_agent_transcript(session, max_items)
            }
        };
        if reply(queue, result).is_err() {
            return;
        }
    }
}

/// Answers with the readings there are. If it is time to ask Claude Code again, that goes on in
/// a thread of its own, so that git and the rest never wait for it, and its answer follows.
fn send_agent_usage(
    sessions: &Arc<Sessions>,
    queue: &SyncSender<ServerMessage>,
) -> Result<(), ConnectionError> {
    let latest = |sessions: &Sessions| ServerMessage::AgentUsage {
        usage: sessions.usage().latest(),
    };
    send(queue, latest(sessions))?;
    if sessions.usage().claim_claude(Instant::now()) {
        let sessions = Arc::clone(sessions);
        let queue = queue.clone();
        thread::spawn(move || match usage::ask_claude() {
            Ok(groups) => {
                let read_at = jiff::Timestamp::now().as_second();
                if sessions.usage().record(AgentKind::Claude, groups, read_at) {
                    // The client may be gone; the next one gets the reading anyway.
                    let _ = queue.send(latest(&sessions));
                }
            }
            Err(e) => log_line(&format!("cannot read the limits of claude: {e}")),
        });
    }
    Ok(())
}

fn enqueue_slow(
    slow_tx: &SyncSender<SlowRpc>,
    queue: &SyncSender<ServerMessage>,
    job: SlowRpc,
    on_full: ProtocolError,
) -> Result<(), ConnectionError> {
    match slow_tx.try_send(job) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => send(queue, ServerMessage::Error(on_full)),
        Err(TrySendError::Disconnected(_)) => Err(ConnectionError::ClientGone),
    }
}

/// The only place that writes to the socket, so frames from different producers never
/// interleave.
fn write_loop(
    mut stream: UnixStream,
    outbound: &Receiver<ServerMessage>,
) -> Result<(), ConnectionError> {
    for message in outbound {
        match write_frame(&mut stream, &message) {
            Ok(()) => {}
            Err(FrameError::Io(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn send(queue: &SyncSender<ServerMessage>, message: ServerMessage) -> Result<(), ConnectionError> {
    queue.send(message).map_err(|_| ConnectionError::ClientGone)
}

struct ConnCtx<'a> {
    sessions: &'a Arc<Sessions>,
    cron: &'a Arc<cron::CronRegistry>,
    connection: u64,
    queue: &'a Arc<SyncSender<ServerMessage>>,
    slow_tx: &'a SyncSender<SlowRpc>,
    attached: &'a mut Vec<SessionId>,
    watches: &'a mut files::Watches,
}

fn serve_requests(
    mut reader: BufReader<UnixStream>,
    ctx: ConnCtx<'_>,
) -> Result<(), ConnectionError> {
    let ConnCtx {
        sessions,
        cron,
        connection,
        queue,
        slow_tx,
        attached,
        watches,
    } = ctx;
    match read_frame::<ClientMessage, _>(&mut reader)? {
        None => return Ok(()),
        Some(ClientMessage::Hello { version }) if version == PROTOCOL_VERSION => send(
            queue,
            ServerMessage::Hello {
                version: PROTOCOL_VERSION,
                daemon_pid: std::process::id(),
            },
        )?,
        Some(ClientMessage::Hello { version }) => {
            log_line(&format!(
                "version mismatch: client={version} server={PROTOCOL_VERSION}"
            ));
            let error = ProtocolError::VersionMismatch {
                server: PROTOCOL_VERSION,
                client: version,
            };
            return send(queue, ServerMessage::Error(error));
        }
        Some(_) => {
            return send(
                queue,
                ServerMessage::Error(ProtocolError::HandshakeRequired),
            );
        }
    }

    while let Some(message) = read_frame::<ClientMessage, _>(&mut reader)? {
        match message {
            ClientMessage::Ping { seq } => send(queue, ServerMessage::Pong { seq })?,
            ClientMessage::Hello { .. } => {
                send(
                    queue,
                    ServerMessage::Error(ProtocolError::UnexpectedMessage),
                )?;
            }
            ClientMessage::CreatePane {
                tab,
                name,
                cols,
                rows,
                placement,
                command,
                cwd,
            } => match check_name(name.as_deref()) {
                Ok(()) => {
                    let request = NewPane {
                        tab,
                        name: name.as_deref(),
                        cols,
                        rows,
                        placement,
                        command: command.as_deref(),
                        cwd: cwd.as_deref(),
                    };
                    start_pane(
                        sessions,
                        request,
                        connection,
                        queue,
                        attached,
                        |pane, tab| ServerMessage::PaneCreated { pane, tab },
                    )?;
                }
                Err(e) => send(queue, ServerMessage::Error(e))?,
            },
            ClientMessage::ClosePane { session } => {
                let closed = sessions
                    .close_pane(session, report_survivors(queue))
                    .map(|tab| ServerMessage::PaneClosed { session, tab });
                attached.retain(|&id| id != session);
                reply(queue, closed)?;
            }
            ClientMessage::InspectTab { tab } => reply(
                queue,
                sessions.tab_activity(tab).map(|(terminals, processes)| {
                    ServerMessage::TabActivity {
                        tab,
                        terminals,
                        processes,
                    }
                }),
            )?,
            ClientMessage::InspectPane { session } => reply(
                queue,
                sessions
                    .pane_activity(session)
                    .map(|processes| ServerMessage::PaneActivity { session, processes }),
            )?,
            ClientMessage::CloseTab { tab } => {
                let closed = sessions.close_tab(tab, report_survivors(queue));
                if let Ok(panes) = &closed {
                    attached.retain(|id| !panes.contains(id));
                }
                reply(queue, closed.map(|_| ServerMessage::TabClosed { tab }))?;
            }
            ClientMessage::CloseProject { project } => {
                let closed = sessions
                    .close_project(project, report_survivors(queue))
                    .and_then(|panes| {
                        attached.retain(|id| !panes.contains(id));
                        cron.kill_project_runs(project)?;
                        Ok(ServerMessage::ProjectClosed { project })
                    });
                reply(queue, closed)?;
            }
            ClientMessage::RemoveProject { project } => {
                let removed = sessions
                    .remove_project(project, report_survivors(queue))
                    .and_then(|panes| {
                        attached.retain(|id| !panes.contains(id));
                        cron.kill_project_runs(project)?;
                        Ok(ServerMessage::ProjectRemoved { project })
                    });
                reply(queue, removed)?;
            }
            ClientMessage::MoveProject { project, before } => reply(
                queue,
                sessions
                    .store()
                    .move_project(project, before)
                    .and_then(|()| sessions.store().projects())
                    .map(|projects| ServerMessage::Projects { projects })
                    .map_err(Into::into),
            )?,
            ClientMessage::DeleteProjectFolder { project } => {
                let deleted = delete_project_folder(sessions, cron, project)
                    .map(|()| ServerMessage::ProjectFolderDeleted { project });
                reply(queue, deleted)?;
            }
            ClientMessage::ListProcesses => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::ListProcesses,
                ProtocolError::ProcessLookupFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::KillSession { session } => {
                attached.retain(|&id| id != session);
                reply(
                    queue,
                    sessions
                        .kill_session(session)
                        .map(|()| ServerMessage::SessionKilled { session }),
                )?;
            }
            ClientMessage::KillCronRun { run } => reply(
                queue,
                cron.kill_run(run)
                    .map(|()| ServerMessage::CronRunKilled { run }),
            )?,
            ClientMessage::AgentHook {
                session,
                token,
                event,
                permission_mode,
                error,
            } => {
                let res = sessions.get(session).and_then(|s| {
                    s.apply_hook(&token, &event, permission_mode.as_deref(), error.as_deref())
                });
                if let Err(e) = res {
                    send(queue, ServerMessage::Error(e))?;
                }
            }
            ClientMessage::AgentStatusLine {
                session,
                token,
                agent,
                status_line,
                usage,
            } => {
                if let Err(e) =
                    sessions.apply_status_line(session, &token, agent, status_line, usage)
                {
                    send(queue, ServerMessage::Error(e))?;
                }
            }
            ClientMessage::AgentSession {
                session,
                token,
                session_id,
            } => {
                if let Err(e) = sessions.apply_agent_session(session, &token, session_id) {
                    send(queue, ServerMessage::Error(e))?;
                }
            }
            ClientMessage::GetAgentUsage => send_agent_usage(sessions, queue)?,
            ClientMessage::ResolveWindowsPath { path } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::ResolveWindowsPath { path: path.clone() },
                ProtocolError::InvalidWindowsPath {
                    path,
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::GetWorkbenchLayout => {
                reply(queue, get_workbench_layout(sessions))?;
            }
            ClientMessage::SetWorkbenchLayout { json } => {
                reply(queue, set_workbench_layout(sessions, json))?;
            }
            ClientMessage::SaveTemplate {
                scope,
                from,
                include_commands,
            } => {
                let res = save_template(sessions, scope, from, include_commands);
                reply(queue, res)?;
            }
            ClientMessage::GetTemplate { scope } => {
                let res = get_template(sessions, scope);
                reply(queue, res)?;
            }
            ClientMessage::ApplyTemplate { project, scope } => {
                let res = apply_template(sessions, project, scope, connection, queue);
                reply(queue, res)?;
            }
            ClientMessage::SetPanePinned { session, cells } => {
                let res = sessions
                    .store()
                    .set_pane_pinned(session, cells)
                    .map(|()| ServerMessage::PanePinned { session, cells });
                reply(queue, res)?;
            }
            ClientMessage::CreateProject { name, root } => {
                let created = check_name(Some(&name))
                    .and_then(|()| check_root(&root))
                    .and_then(|()| {
                        let (project, reopened) =
                            sessions.store().open_or_create_project(&name, &root)?;
                        if reopened {
                            cron::reschedule_project(sessions, project.id)?;
                        }
                        Ok(project)
                    })
                    .map(|project| ServerMessage::ProjectCreated { project });
                reply(queue, created)?;
            }
            ClientMessage::ListProjects => reply(
                queue,
                sessions
                    .store()
                    .projects()
                    .map(|projects| ServerMessage::Projects { projects })
                    .map_err(Into::into),
            )?,
            ClientMessage::CreateTab { project, title } => {
                let created = check_name(Some(&title))
                    .and_then(|()| Ok(sessions.store().create_tab(project, &title)?))
                    .map(|tab| ServerMessage::TabCreated { tab });
                reply(queue, created)?;
            }
            ClientMessage::RenameTab { tab, title } => {
                let trimmed = title.trim();
                let updated = check_name(Some(trimmed))
                    .and_then(|()| Ok(sessions.store().rename_tab(tab, trimmed)?))
                    .map(|tab| ServerMessage::TabUpdated { tab });
                reply(queue, updated)?;
            }
            ClientMessage::ListTabs => reply(
                queue,
                sessions
                    .store()
                    .tabs()
                    .map(|tabs| ServerMessage::Tabs { tabs })
                    .map_err(Into::into),
            )?,
            ClientMessage::ListPanes => reply(
                queue,
                sessions.panes().map(|panes| ServerMessage::Panes { panes }),
            )?,
            ClientMessage::SetLayout { tab, layout } => reply(
                queue,
                sessions
                    .store()
                    .set_layout(tab, layout)
                    .map(|tab| ServerMessage::TabUpdated { tab })
                    .map_err(Into::into),
            )?,
            ClientMessage::Attach { session } => match sessions.ensure_running(session) {
                Ok(found) => {
                    // `Attached` goes first; the session then queues the `Snapshot` after it.
                    send(queue, ServerMessage::Attached { session })?;
                    found.attach(connection, SyncSender::clone(queue));
                    attached.retain(|&id| id != session);
                    attached.push(session);
                    sessions.nudge_git_monitor();
                }
                Err(e) => reply_error(queue, "attach", e)?,
            },
            ClientMessage::Detach { session } => {
                if let Some(index) = attached.iter().position(|&id| id == session) {
                    attached.remove(index);
                    if let Ok(found) = sessions.get(session) {
                        found.detach(connection);
                    }
                } else {
                    reply_error(
                        queue,
                        "detach",
                        ProtocolError::UnknownSession { session },
                    )?;
                }
            }
            ClientMessage::PtyInput { session, data } => {
                if let Err(e) = sessions.get(session).and_then(|s| s.write_input(&data)) {
                    reply_error(queue, "pty_input", e)?;
                }
            }
            ClientMessage::CreateCronJob {
                project,
                name,
                schedule: text,
                command,
                mode,
            } => {
                let created = check_name(Some(&name))
                    .and_then(|()| check_command(&command, mode))
                    .and_then(|()| {
                        let next_run = cron::next_run(sessions.store(), &text, cron::unix_now())?;
                        Ok(sessions.store().create_cron_job(&NewJob {
                            project,
                            name: &name,
                            schedule: text.trim(),
                            command: &command,
                            mode,
                            next_run,
                        })?)
                    })
                    .map(|job| ServerMessage::CronJobCreated { job });
                reply(queue, created)?;
            }
            ClientMessage::UpdateCronJob {
                job,
                name,
                schedule: text,
                command,
                mode,
            } => {
                let updated = check_name(Some(&name))
                    .and_then(|()| check_command(&command, mode))
                    .and_then(|()| {
                        let next_run = cron::next_run(sessions.store(), &text, cron::unix_now())?;
                        Ok(sessions.store().update_cron_job(
                            job,
                            &name,
                            text.trim(),
                            &command,
                            mode,
                            next_run,
                        )?)
                    })
                    .map(|job| ServerMessage::CronJobUpdated { job });
                reply(queue, updated)?;
            }
            ClientMessage::GetTimezone => {
                let zone = sessions
                    .store()
                    .setting(cron::TIMEZONE_SETTING)
                    .map(|name| ServerMessage::Timezone {
                        name: name.unwrap_or_else(|| trm_proto::DEFAULT_TIMEZONE.to_owned()),
                    })
                    .map_err(Into::into);
                reply(queue, zone)?;
            }
            ClientMessage::SetTimezone { name } => {
                let name = name.trim().to_owned();
                let changed = schedule::timezone(&name)
                    .map_err(|_| ProtocolError::InvalidTimezone { name: name.clone() })
                    .and_then(|_| {
                        sessions
                            .store()
                            .set_setting(cron::TIMEZONE_SETTING, &name)?;
                        cron::reschedule_clock_times(sessions)?;
                        Ok(ServerMessage::Timezone { name })
                    });
                reply(queue, changed)?;
            }
            ClientMessage::ListCronJobs => reply(
                queue,
                sessions
                    .store()
                    .cron_jobs()
                    .map(|jobs| ServerMessage::CronJobs { jobs })
                    .map_err(Into::into),
            )?,
            ClientMessage::SetCronEnabled { job, enabled } => {
                let updated = set_cron_enabled(sessions, job, enabled)
                    .map(|job| ServerMessage::CronJobUpdated { job });
                reply(queue, updated)?;
            }
            ClientMessage::DeleteCronJob { job } => {
                let deleted = sessions.store().delete_cron_job(job);
                if deleted.is_ok() {
                    cron.remove_job_dir(job);
                }
                reply(
                    queue,
                    deleted
                        .map(|()| ServerMessage::CronJobDeleted { job })
                        .map_err(Into::into),
                )?;
            }
            ClientMessage::ListCronRuns { job, limit } => reply(
                queue,
                sessions
                    .store()
                    .cron_runs(job, limit.min(MAX_CRON_RUNS))
                    .map(|runs| ServerMessage::CronRuns { runs })
                    .map_err(Into::into),
            )?,
            ClientMessage::RunCronJob { job } => reply(
                queue,
                cron.run_now(job)
                    .map(|(run, pane)| ServerMessage::CronJobTriggered { job, run, pane }),
            )?,
            ClientMessage::RunCommand {
                run,
                project,
                cwd,
                command,
            } => {
                let (sessions, cron) = (Arc::clone(sessions), Arc::clone(cron));
                let queue = Arc::downgrade(queue);
                thread::spawn(move || {
                    // Never anywhere else, like the home directory: the command may delete files.
                    let dir = project_root(&sessions, project).and_then(|root| {
                        git::validate_pane_cwd(&root, cwd.as_deref().unwrap_or(&root))
                    });
                    let (exit_code, output) = match dir {
                        Ok(dir) => cron.run_command(connection, run, project, &dir, &command),
                        Err(e) => (None, format!("could not run: {e}")),
                    };
                    if let Some(queue) = queue.upgrade() {
                        // The client may leave right now; then nobody is waiting for this.
                        let _ = queue.send(ServerMessage::CommandFinished {
                            run,
                            exit_code,
                            output,
                        });
                    }
                });
            }
            ClientMessage::KillCommand { run } => {
                if let Err(e) = cron.kill_command(connection, run) {
                    reply_error(queue, "kill command", e)?;
                }
            }
            ClientMessage::ListCronRunArtifacts { run } => reply(
                queue,
                cron.list_run_artifacts(run)
                    .map(|artifacts| ServerMessage::CronRunArtifacts { run, artifacts }),
            )?,
            ClientMessage::ReadCronRunLog {
                run,
                offset,
                max_bytes,
            } => reply(
                queue,
                cron.read_run_log(run, offset, max_bytes)
                    .map(|(content, total_size)| ServerMessage::CronRunLog {
                        run,
                        offset,
                        content,
                        total_size,
                    }),
            )?,
            ClientMessage::ResolveCronArtifactPath { run, path } => reply(
                queue,
                cron.resolve_artifact_path(run, &path)
                    .and_then(|linux_path| resolve_linux_to_windows_path(&linux_path))
                    .map(|windows_path| ServerMessage::CronArtifactPathResolved {
                        run,
                        path,
                        windows_path,
                    }),
            )?,
            ClientMessage::SubscribeAgentFeed => {
                sessions.subscribe_agent_feed(connection, SyncSender::clone(queue));
            }
            ClientMessage::UnsubscribeAgentFeed => {
                sessions.unsubscribe_agent_feed(connection);
                send(queue, ServerMessage::AgentFeedUnsubscribed)?;
            }
            ClientMessage::SendPrompt {
                session,
                text,
                force,
            } => {
                let sent = sessions
                    .get_running_or_closed(session)
                    .and_then(|found| found.send_prompt(&text, force))
                    .map(|()| ServerMessage::PromptSent { session });
                reply(queue, sent)?;
            }
            ClientMessage::LaunchAgent {
                project,
                tab,
                name,
                agent,
                prompt,
                model,
                effort,
                permission,
                cwd,
            } => {
                let launched = check_name(name.as_deref())
                    .and_then(|()| {
                        sessions.launch_agent(LaunchAgentRequest {
                            project,
                            tab,
                            name: name.as_deref(),
                            agent,
                            prompt: prompt.as_deref(),
                            model: model.as_deref(),
                            effort: effort.as_deref(),
                            permission,
                            cwd: cwd.as_deref(),
                        })
                    })
                    .map(|(pane, tab)| ServerMessage::AgentLaunched { pane, tab });
                reply(queue, launched)?;
            }
            ClientMessage::StopAgent { session, force } => {
                let stopped = sessions.stop_agent(session, force).map(|()| {
                    if force {
                        attached.retain(|&id| id != session);
                    }
                    ServerMessage::AgentStopped {
                        session,
                        forced: force,
                    }
                });
                reply(queue, stopped)?;
            }
            ClientMessage::ReadAgentTranscript { session, max_items } => {
                enqueue_slow(
                    slow_tx,
                    queue,
                    SlowRpc::ReadAgentTranscript { session, max_items },
                    ProtocolError::ProcessLookupFailed {
                        reason: "daemon slow-RPC queue is full; retry shortly".to_owned(),
                    },
                )?;
            }
            ClientMessage::RespondApproval {
                session,
                fingerprint,
                option_index,
                text,
            } => {
                let res = sessions
                    .get_running_or_closed(session)
                    .and_then(|found| {
                        found.respond_approval(&fingerprint, option_index, text.as_deref())
                    })
                    .map(|()| ServerMessage::ApprovalResponded { session });
                reply(queue, res)?;
            }
            ClientMessage::BrowseDirs { path } => {
                let answer = files::browse_dirs(path.as_deref()).map(|(path, parent, entries)| {
                    ServerMessage::DirsListed {
                        path,
                        parent,
                        entries,
                    }
                });
                reply(queue, answer)?;
            }
            ClientMessage::FsList { project, path } => {
                let listing = project_root(sessions, project)
                    .and_then(|root| files::list(&root, &path))
                    .map(|(entries, truncated)| ServerMessage::FsListing {
                        project,
                        path,
                        entries,
                        truncated,
                    });
                reply(queue, listing)?;
            }
            ClientMessage::FsRead {
                project,
                path,
                max_bytes,
            } => {
                let file = project_root(sessions, project)
                    .and_then(|root| files::read(&root, &path, max_bytes))
                    .map(|file| ServerMessage::FsFile {
                        project,
                        path,
                        size: file.size,
                        truncated: file.truncated,
                        binary: file.binary,
                        text: file.text,
                    });
                reply(queue, file)?;
            }
            ClientMessage::GitStatus { project, session } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::GitStatus { project, session },
                ProtocolError::GitFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::GitDiff {
                project,
                session,
                path,
                staged,
            } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::GitDiff {
                    project,
                    session,
                    path,
                    staged,
                },
                ProtocolError::GitFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::GitFetch { project, session } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::GitFetch { project, session },
                ProtocolError::GitFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::ListWorktrees { project } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::ListWorktrees { project },
                ProtocolError::GitFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::CreateWorktree { project, name } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::CreateWorktree { project, name },
                ProtocolError::InvalidWorktree {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::ListAgentModels { agent } => enqueue_slow(
                slow_tx,
                queue,
                SlowRpc::ListAgentModels { agent },
                ProtocolError::ProcessLookupFailed {
                    reason: "background request queue is full".to_owned(),
                },
            )?,
            ClientMessage::FsWatch { project, path } => {
                let watching = project_root(sessions, project)
                    .and_then(|root| watches.add(project, &root, &path, queue))
                    .map(|()| ServerMessage::FsWatching { project, path });
                reply(queue, watching)?;
            }
            ClientMessage::FsUnwatch { project, path } => {
                watches.remove(project, &path);
                send(queue, ServerMessage::FsUnwatched { project, path })?;
            }
            ClientMessage::ReadScreen { session, history } => reply(
                queue,
                sessions
                    .ensure_running(session)
                    .map(|found| found.screen_text(history)),
            )?,
            ClientMessage::Resize {
                session,
                cols,
                rows,
            } => {
                // A resize can race with a pane that just exited or failed to start;
                // never raise a misleading UnknownSession banner over the real error.
                if let Err(e) = sessions.get(session).and_then(|s| s.resize(cols, rows))
                    && !matches!(e, ProtocolError::UnknownSession { .. })
                {
                    reply_error(queue, "resize", e)?;
                }
            }
        }
    }
    Ok(())
}

fn reply_error(
    queue: &SyncSender<ServerMessage>,
    context: &str,
    err: ProtocolError,
) -> Result<(), ConnectionError> {
    match &err {
        ProtocolError::NotAGitRepository { .. } => {}
        // Never write the user's half-typed draft text (which may contain secrets) to logs.
        ProtocolError::DraftDetected { session, .. } => {
            log_line(&format!("rpc error ({context}): draft detected in {session:?}"));
        }
        _ => log_line(&format!("rpc error ({context}): {err}")),
    }
    send(queue, ServerMessage::Error(err))
}

fn reply(
    queue: &SyncSender<ServerMessage>,
    result: Result<ServerMessage, ProtocolError>,
) -> Result<(), ConnectionError> {
    match result {
        Ok(msg) => send(queue, msg),
        Err(err) => reply_error(queue, "rpc", err),
    }
}

/// Tells this client which processes outlived the pane or tab it closed.
fn report_survivors(
    queue: &SyncSender<ServerMessage>,
) -> impl FnOnce(Vec<Process>) + Send + 'static {
    let queue = queue.clone();
    move |left| {
        let processes = left.into_iter().map(|p| (p.pid, p.name)).collect();
        // A client that is gone cannot be told; the daemon's log has it too.
        let _ = queue.send(ServerMessage::ProcessesSurvived { processes });
    }
}

/// Starts a pane for this connection and sends `answer(pane, tab)` before any of its output.
fn start_pane(
    sessions: &Arc<Sessions>,
    request: NewPane<'_>,
    connection: u64,
    queue: &SyncSender<ServerMessage>,
    attached: &mut Vec<SessionId>,
    answer: impl FnOnce(PaneInfo, TabInfo) -> ServerMessage,
) -> Result<(), ConnectionError> {
    match sessions.create_pane(request, Some((connection, queue.clone()))) {
        Ok((session, pump, pane, tab)) => {
            let created = send(queue, answer(pane, tab));
            // Start pumping even if the client just vanished: the session is daemon-owned
            // and stays alive for the next client to attach.
            pump.spawn();
            attached.push(session.id());
            created
        }
        Err(e) => send(queue, ServerMessage::Error(e)),
    }
}

fn check_name(name: Option<&str>) -> Result<(), ProtocolError> {
    match name {
        Some(name)
            if name.is_empty()
                || name.chars().count() > MAX_NAME_LEN
                || name.chars().any(char::is_control) =>
        {
            Err(ProtocolError::InvalidName)
        }
        _ => Ok(()),
    }
}

fn project_root(sessions: &Sessions, project: ProjectId) -> Result<String, ProtocolError> {
    sessions
        .store()
        .projects()?
        .into_iter()
        .find(|p| p.id == project)
        .map(|p| p.root)
        .ok_or(ProtocolError::UnknownProject { project })
}

/// Resolves the directory to run git RPCs in: when `session` is given and belongs to `project`,
/// uses that session's live worktree toplevel (or live CWD), falling back to `project`'s root.
fn git_dir_for(
    sessions: &Sessions,
    project: ProjectId,
    session: Option<SessionId>,
) -> Result<String, ProtocolError> {
    let root = project_root(sessions, project)?;
    let Some(sid) = session else {
        return Ok(root);
    };
    let belongs = sessions
        .store()
        .pane(sid)?
        .and_then(|pane| sessions.store().project_of_tab(pane.tab).ok().flatten())
        .is_some_and(|p| p.id == project);
    if !belongs {
        return Ok(root);
    }
    let Ok(live) = sessions.get(sid) else {
        return Ok(root);
    };
    let cwd = live.live_cwd();
    if let Some(meta) = git::discover_repo(&cwd) {
        return Ok(meta.toplevel.to_string_lossy().into_owned());
    }
    if cwd.is_dir() {
        return Ok(cwd.to_string_lossy().into_owned());
    }
    Ok(root)
}

fn check_command(command: &CronCommand, mode: CronMode) -> Result<(), ProtocolError> {
    command
        .validate(mode)
        .map_err(|reason| ProtocolError::InvalidCommand { reason })
}

/// Enabling schedules the next run from now; disabling clears it.
fn set_cron_enabled(
    sessions: &Sessions,
    job: trm_proto::CronJobId,
    enabled: bool,
) -> Result<trm_proto::CronJobInfo, ProtocolError> {
    let next_run = if enabled {
        let info = sessions
            .store()
            .cron_job(job)?
            .ok_or(ProtocolError::UnknownCronJob { job })?;
        Some(cron::next_run(
            sessions.store(),
            &info.schedule,
            cron::unix_now(),
        )?)
    } else {
        None
    };
    Ok(sessions.store().set_cron_enabled(job, next_run)?)
}

fn check_root(root: &str) -> Result<(), ProtocolError> {
    let path = Path::new(root);
    if path.is_absolute() && path.is_dir() {
        Ok(())
    } else {
        Err(ProtocolError::InvalidRoot {
            root: root.to_owned(),
        })
    }
}

fn resolve_windows_path(win_path: &str) -> Result<String, ProtocolError> {
    let output = std::process::Command::new("wslpath")
        .args(["-u", win_path])
        .output()
        .map_err(|e| ProtocolError::InvalidWindowsPath {
            path: win_path.to_owned(),
            reason: e.to_string(),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ProtocolError::InvalidWindowsPath {
            path: win_path.to_owned(),
            reason: if stderr.is_empty() {
                "wslpath failed".to_owned()
            } else {
                stderr
            },
        });
    }
    let translated = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if translated.is_empty() {
        return Err(ProtocolError::InvalidWindowsPath {
            path: win_path.to_owned(),
            reason: "empty translation".to_owned(),
        });
    }
    let canonical = fs::canonicalize(&translated)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(translated);
    Ok(canonical)
}

fn resolve_linux_to_windows_path(linux_path: &Path) -> Result<String, ProtocolError> {
    let raw = linux_path.to_string_lossy().into_owned();
    let output = std::process::Command::new("wslpath")
        .args(["-w", &raw])
        .output()
        .map_err(|e| ProtocolError::InvalidWindowsPath {
            path: raw.clone(),
            reason: e.to_string(),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ProtocolError::InvalidWindowsPath {
            path: raw,
            reason: if stderr.is_empty() {
                "wslpath failed".to_owned()
            } else {
                stderr
            },
        });
    }
    let translated = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if translated.is_empty() {
        return Err(ProtocolError::InvalidWindowsPath {
            path: raw,
            reason: "empty translation".to_owned(),
        });
    }
    Ok(translated)
}

const WORKBENCH_LAYOUT_KEY: &str = "workbench.global";

fn get_workbench_layout(sessions: &Sessions) -> Result<ServerMessage, ProtocolError> {
    let json = sessions.store().setting(WORKBENCH_LAYOUT_KEY)?;
    Ok(ServerMessage::WorkbenchLayout { json })
}

fn set_workbench_layout(
    sessions: &Sessions,
    json: Option<String>,
) -> Result<ServerMessage, ProtocolError> {
    match &json {
        Some(raw) => {
            if raw.len() > trm_proto::MAX_WORKBENCH_LAYOUT_BYTES {
                return Err(ProtocolError::InvalidWorkbenchLayout {
                    reason: format!(
                        "layout exceeds {} byte limit",
                        trm_proto::MAX_WORKBENCH_LAYOUT_BYTES
                    ),
                });
            }
            let parsed: serde_json::Value =
                serde_json::from_str(raw).map_err(|e| ProtocolError::InvalidWorkbenchLayout {
                    reason: format!("invalid JSON: {e}"),
                })?;
            if !parsed.is_object() {
                return Err(ProtocolError::InvalidWorkbenchLayout {
                    reason: "layout must be a JSON object".to_owned(),
                });
            }
            sessions.store().set_setting(WORKBENCH_LAYOUT_KEY, raw)?;
        }
        None => {
            sessions.store().delete_setting(WORKBENCH_LAYOUT_KEY)?;
        }
    }
    Ok(ServerMessage::WorkbenchLayout { json })
}

fn delete_project_folder(
    sessions: &Sessions,
    cron: &CronRegistry,
    project: ProjectId,
) -> Result<(), ProtocolError> {
    let root = match sessions.store().project_record(project)? {
        Some((_info, false)) => {
            return Err(ProtocolError::UnsafeFolderDelete {
                reason: "close or remove the project before deleting its folder".to_owned(),
            });
        }
        Some((info, true)) => {
            if sessions.has_live_sessions_for(project)? || cron.has_running_for(project) {
                return Err(ProtocolError::ProjectHasRunningProcesses { project });
            }
            info.root
        }
        None => match sessions.removed_project_root(project) {
            Some(root) => {
                if cron.has_running_for(project) {
                    return Err(ProtocolError::ProjectHasRunningProcesses { project });
                }
                root
            }
            None => return Err(ProtocolError::UnknownProject { project }),
        },
    };

    let all_projects = sessions.store().all_projects()?;
    let home = std::env::var_os("HOME");
    let canonical = validate_folder_delete_target(&root, project, &all_projects, home.as_deref())?;
    trash::delete(&canonical).map_err(|e| ProtocolError::TrashFailed {
        reason: e.to_string(),
    })?;
    sessions.forget_removed_project_root(project);
    Ok(())
}

fn template_setting_key(
    sessions: &Sessions,
    scope: trm_proto::WorkbenchScope,
) -> Result<String, ProtocolError> {
    match scope {
        trm_proto::WorkbenchScope::Global => Ok("template.global".to_owned()),
        trm_proto::WorkbenchScope::Project(project) => {
            if !sessions.store().project_exists(project)? {
                return Err(ProtocolError::UnknownProject { project });
            }
            Ok(format!("template.project.{}", project.0))
        }
    }
}

fn save_template(
    sessions: &Sessions,
    scope: trm_proto::WorkbenchScope,
    from: ProjectId,
    include_commands: bool,
) -> Result<ServerMessage, ProtocolError> {
    let key = template_setting_key(sessions, scope)?;
    let template = sessions
        .store()
        .capture_project_template(from, include_commands)?;
    template
        .validate()
        .map_err(|reason| ProtocolError::InvalidTemplate { reason })?;
    let json = serde_json::to_string(&template).map_err(|e| ProtocolError::InvalidTemplate {
        reason: e.to_string(),
    })?;
    if json.len() > trm_proto::MAX_TEMPLATE_BYTES {
        return Err(ProtocolError::InvalidTemplate {
            reason: format!(
                "template exceeds {} byte limit",
                trm_proto::MAX_TEMPLATE_BYTES
            ),
        });
    }
    sessions.store().set_setting(&key, &json)?;
    Ok(ServerMessage::TemplateSaved { scope, template })
}

fn get_template(
    sessions: &Sessions,
    scope: trm_proto::WorkbenchScope,
) -> Result<ServerMessage, ProtocolError> {
    let key = template_setting_key(sessions, scope)?;
    let raw = sessions.store().setting(&key)?;
    let template = match raw {
        Some(json) => {
            let parsed: trm_proto::WorkspaceTemplate =
                serde_json::from_str(&json).map_err(|e| ProtocolError::InvalidTemplate {
                    reason: format!("corrupt template: {e}"),
                })?;
            parsed
                .validate()
                .map_err(|reason| ProtocolError::InvalidTemplate { reason })?;
            Some(parsed)
        }
        None => None,
    };
    Ok(ServerMessage::Template { scope, template })
}

fn apply_template(
    sessions: &Arc<Sessions>,
    project: ProjectId,
    scope: trm_proto::WorkbenchScope,
    connection: u64,
    queue: &SyncSender<ServerMessage>,
) -> Result<ServerMessage, ProtocolError> {
    let key = template_setting_key(sessions, scope)?;
    let Some(raw) = sessions.store().setting(&key)? else {
        return Err(ProtocolError::TemplateNotFound);
    };
    let template: trm_proto::WorkspaceTemplate =
        serde_json::from_str(&raw).map_err(|e| ProtocolError::InvalidTemplate {
            reason: format!("corrupt template: {e}"),
        })?;
    template
        .validate()
        .map_err(|reason| ProtocolError::InvalidTemplate { reason })?;

    let (tabs, records) = sessions.store().apply_template(project, &template)?;
    let mut panes = Vec::with_capacity(records.len());
    for record in &records {
        match sessions.start_template_pane(record, 80, 24, Some((connection, queue.clone()))) {
            Ok(info) => panes.push(info),
            Err(e) => {
                let _ = queue.try_send(ServerMessage::LaunchFailed {
                    session: record.id,
                    exit_code: None,
                    tail: e.to_string(),
                });
                panes.push(PaneInfo {
                    id: record.id,
                    tab: record.tab,
                    name: record.name.clone(),
                    running: false,
                    pinned_cells: record.pinned_cells,
                });
            }
        }
    }
    Ok(ServerMessage::TemplateApplied {
        project,
        tabs,
        panes,
    })
}

/// Validates that `root` is safe to move to the trash:
/// - non-empty, absolute, no `..` components, not a symlink
/// - canonical path matches `root` (no symlink escape)
/// - not `/`, not `$HOME`, not an ancestor of `$HOME`
/// - does not contain any other registered project's root
pub(crate) fn validate_folder_delete_target(
    root: &str,
    project: ProjectId,
    all_projects: &[(trm_proto::ProjectInfo, bool)],
    home: Option<&std::ffi::OsStr>,
) -> Result<std::path::PathBuf, ProtocolError> {
    use std::path::Component;

    let path = Path::new(root);
    if root.is_empty()
        || !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ProtocolError::UnsafeFolderDelete {
            reason: format!("invalid project path {root:?}"),
        });
    }

    let meta = fs::symlink_metadata(path).map_err(|e| ProtocolError::UnsafeFolderDelete {
        reason: format!("cannot inspect {root:?}: {e}"),
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(ProtocolError::UnsafeFolderDelete {
            reason: format!("{root:?} must be a real directory, not a symlink"),
        });
    }

    let canonical = fs::canonicalize(path).map_err(|e| ProtocolError::UnsafeFolderDelete {
        reason: format!("cannot canonicalize {root:?}: {e}"),
    })?;
    if canonical != path {
        return Err(ProtocolError::UnsafeFolderDelete {
            reason: format!("{root:?} resolves to {canonical:?}; symlinked ancestors are refused"),
        });
    }
    if canonical == Path::new("/") {
        return Err(ProtocolError::UnsafeFolderDelete {
            reason: "refusing to delete the filesystem root /".to_owned(),
        });
    }
    if let Some(home_raw) = home
        && let Ok(home_canon) = fs::canonicalize(Path::new(home_raw))
        && (canonical == home_canon || home_canon.starts_with(&canonical))
    {
        return Err(ProtocolError::UnsafeFolderDelete {
            reason: "refusing to delete $HOME or an ancestor of $HOME".to_owned(),
        });
    }

    for (other, _) in all_projects {
        if other.id == project {
            continue;
        }
        let other_canon = fs::canonicalize(&other.root).unwrap_or_else(|_| Path::new(&other.root).to_path_buf());
        if other_canon.starts_with(&canonical) {
            return Err(ProtocolError::UnsafeFolderDelete {
                reason: format!(
                    "directory contains another registered project ({:?} at {:?})",
                    other.name, other.root
                ),
            });
        }
    }

    Ok(canonical)
}
