//! Axum router, SSE streaming endpoint, and private Unix-socket listener (`0600` in `0700` dir).

use std::{
    convert::Infallible,
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
        net::UnixStream as StdUnixStream,
    },
    path::Path,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use tokio::{net::UnixListener, sync::mpsc};
use tokio_stream::wrappers::ReceiverStream;
use trm_proto::{
    ClientMessage, MAX_PTY_CHUNK, MAX_TRANSCRIPT_ITEMS, ProjectId, ProtocolError, ServerMessage,
    SessionId, TabId,
};

use crate::{
    api::{
        AckAlertRequest, AgentModelDto, ApiErrorBody, ChatEntryDto, LaunchAgentRequest,
        LaunchAgentResponse, PaneChatDto, PaneDto, RespondApprovalRequest, SendPromptRequest,
        SseEvent, StopAgentRequest, TabDto, WorkspaceSnapshot, agent_kind_str, parse_launch_agent,
        parse_permission,
    },
    assets,
    daemon::{BridgeError, DaemonHub},
    security::{SecurityConfig, auth_and_origin_guard, security_headers},
};

const SSE_CLIENT_BUFFER: usize = 64;
const SSE_KEEPALIVE: Duration = Duration::from_secs(15);
const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;

#[derive(Clone)]
struct AppState {
    hub: DaemonHub,
}

/// Owned private Unix socket listener paired with its exclusive lockfile so two `trm-web`
/// processes can never race to unlink each other's live socket.
pub struct PrivateUnixListener {
    pub listener: UnixListener,
    _lock: File,
}

/// Builds the full `axum::Router` protected by Tailscale identity, Funnel rejection, `Origin`
/// validation on mutating routes, and strict CSP/security headers on every response.
pub fn build_router(hub: DaemonHub, security: SecurityConfig) -> Router {
    let app_state = AppState { hub };
    Router::new()
        .route("/api/workspace", get(get_workspace))
        .route("/api/events", get(sse_events))
        .route("/api/alerts/ack", post(ack_alert))
        .route("/api/panes/{id}/chat", get(get_pane_chat))
        .route("/api/panes/{id}/prompt", post(send_pane_prompt))
        .route("/api/panes/{id}/approval", post(respond_pane_approval))
        .route("/api/panes/{id}/stop", post(stop_pane_agent))
        .route("/api/agents/launch", post(launch_agent))
        .route("/api/agents/{kind}/models", get(list_agent_models))
        .route("/api", axum::routing::any(api_not_found))
        .route("/api/{*rest}", axum::routing::any(api_not_found))
        .fallback(assets::serve_asset)
        .with_state(app_state)
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            security,
            auth_and_origin_guard,
        ))
        .layer(middleware::from_fn(security_headers))
}

async fn get_workspace(State(state): State<AppState>) -> Json<WorkspaceSnapshot> {
    Json(state.hub.snapshot())
}

async fn ack_alert(
    State(state): State<AppState>,
    Json(body): Json<AckAlertRequest>,
) -> StatusCode {
    state.hub.ack_alert(body.id);
    StatusCode::NO_CONTENT
}

async fn api_not_found() -> (StatusCode, Json<ApiErrorBody>) {
    (
        StatusCode::NOT_FOUND,
        Json(ApiErrorBody::simple("unknown API endpoint")),
    )
}

async fn get_pane_chat(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
) -> Response {
    match state
        .hub
        .rpc(&ClientMessage::ReadAgentTranscript {
            session: SessionId(id),
            max_items: 200.min(MAX_TRANSCRIPT_ITEMS),
        })
        .await
    {
        Ok(ServerMessage::AgentTranscript {
            session,
            agent,
            entries,
            truncated,
            fallback_screen,
        }) => Json(PaneChatDto {
            session: session.0,
            agent: agent.map(|k| agent_kind_str(k).to_owned()),
            entries: entries.iter().map(ChatEntryDto::from).collect(),
            truncated,
            fallback_screen,
        })
        .into_response(),
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

async fn send_pane_prompt(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    Json(body): Json<SendPromptRequest>,
) -> Response {
    if body.text.len() > MAX_PTY_CHUNK {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("prompt exceeds maximum allowed size")),
        )
            .into_response();
    }
    match state
        .hub
        .rpc(&ClientMessage::SendPrompt {
            session: SessionId(id),
            text: body.text,
            force: body.force,
        })
        .await
    {
        Ok(ServerMessage::PromptSent { .. }) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

async fn respond_pane_approval(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    Json(body): Json<RespondApprovalRequest>,
) -> Response {
    if body.fingerprint.trim().is_empty() || body.fingerprint.len() > 64 {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("invalid approval fingerprint")),
        )
            .into_response();
    }
    if body.text.as_deref().is_some_and(|t| t.len() > 4096) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("answer text exceeds maximum allowed size")),
        )
            .into_response();
    }
    match state
        .hub
        .rpc(&ClientMessage::RespondApproval {
            session: SessionId(id),
            fingerprint: body.fingerprint,
            option_index: body.option_index,
            text: body.text,
        })
        .await
    {
        Ok(ServerMessage::ApprovalResponded { .. }) => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

async fn stop_pane_agent(
    State(state): State<AppState>,
    RoutePath(id): RoutePath<u64>,
    Json(body): Json<StopAgentRequest>,
) -> Response {
    match state
        .hub
        .rpc(&ClientMessage::StopAgent {
            session: SessionId(id),
            force: body.force,
        })
        .await
    {
        Ok(ServerMessage::AgentStopped { .. }) => {
            state.hub.nudge_refresh();
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

async fn launch_agent(
    State(state): State<AppState>,
    Json(body): Json<LaunchAgentRequest>,
) -> Response {
    let Some(agent) = parse_launch_agent(&body.agent) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple(
                "only claude and agy can be launched from mobile",
            )),
        )
            .into_response();
    };
    let permission = match parse_permission(body.permission.as_deref()) {
        Ok(p) => p,
        Err(reason) => {
            return (StatusCode::BAD_REQUEST, Json(ApiErrorBody::simple(reason))).into_response();
        }
    };
    match state
        .hub
        .rpc(&ClientMessage::LaunchAgent {
            project: ProjectId(body.project),
            tab: body.tab.map(TabId),
            name: body.name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            agent,
            prompt: body.prompt.filter(|s| !s.trim().is_empty()),
            model: body.model.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            effort: body.effort.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            permission,
            cwd: None,
        })
        .await
    {
        Ok(ServerMessage::AgentLaunched { pane, tab }) => {
            state.hub.nudge_refresh();
            (
                StatusCode::CREATED,
                Json(LaunchAgentResponse {
                    pane: PaneDto::from_info(&pane, None, None, None, None),
                    tab: TabDto::from(&tab),
                }),
            )
                .into_response()
        }
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

async fn list_agent_models(
    State(state): State<AppState>,
    RoutePath(kind): RoutePath<String>,
) -> Response {
    let Some(agent) = parse_launch_agent(&kind) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("unsupported agent kind")),
        )
            .into_response();
    };
    match state
        .hub
        .rpc(&ClientMessage::ListAgentModels { agent })
        .await
    {
        Ok(ServerMessage::AgentModels { models, .. }) => Json(
            models
                .iter()
                .map(AgentModelDto::from)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Ok(_) => (
            StatusCode::BAD_GATEWAY,
            Json(ApiErrorBody::simple("unexpected reply from daemon")),
        )
            .into_response(),
        Err(err) => map_bridge_error(err),
    }
}

fn map_bridge_error(err: BridgeError) -> Response {
    match err {
        BridgeError::Protocol(ProtocolError::DraftDetected { preview, .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "an unsent draft is currently in the agent input box".to_owned(),
                code: Some("draft_detected".to_owned()),
                preview: Some(preview),
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::PromptDialogOpen { .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "an interactive permission or question dialog is open; resolve it first"
                    .to_owned(),
                code: Some("prompt_dialog_open".to_owned()),
                preview: None,
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::SessionClosed { .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "pane is not running".to_owned(),
                code: Some("session_closed".to_owned()),
                preview: None,
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::InputBlocked { .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "the pane is currently not reading input; retry shortly".to_owned(),
                code: Some("input_blocked".to_owned()),
                preview: None,
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::ApprovalStale { .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "this request was already answered or changed on the terminal".to_owned(),
                code: Some("approval_stale".to_owned()),
                preview: None,
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::ApprovalUnsupported { .. }) => (
            StatusCode::CONFLICT,
            Json(ApiErrorBody {
                error: "remote approvals are only supported for Claude dialogs".to_owned(),
                code: Some("approval_unsupported".to_owned()),
                preview: None,
            }),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::UnknownSession { .. }) => (
            StatusCode::NOT_FOUND,
            Json(ApiErrorBody::simple("pane not found")),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::UnknownProject { .. }) => (
            StatusCode::NOT_FOUND,
            Json(ApiErrorBody::simple("project not found")),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::UnknownTab { .. }) => (
            StatusCode::NOT_FOUND,
            Json(ApiErrorBody::simple("tab not found")),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::InvalidCommand { reason }) => (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple(reason)),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::InvalidName) => (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("invalid name")),
        )
            .into_response(),
        BridgeError::Protocol(ProtocolError::PayloadTooLarge { .. }) => (
            StatusCode::BAD_REQUEST,
            Json(ApiErrorBody::simple("request payload is too large")),
        )
            .into_response(),
        BridgeError::Protocol(other) => {
            eprintln!("trm-web: daemon returned protocol error: {other}");
            (
                StatusCode::BAD_GATEWAY,
                Json(ApiErrorBody::simple("daemon rejected request")),
            )
                .into_response()
        }
        BridgeError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(ApiErrorBody::simple("trm-daemon did not respond in time")),
        )
            .into_response(),
        other => {
            eprintln!("trm-web: daemon bridge error: {other}");
            (
                StatusCode::BAD_GATEWAY,
                Json(ApiErrorBody::simple("could not reach trm-daemon")),
            )
                .into_response()
        }
    }
}

async fn sse_events(State(state): State<AppState>) -> Response {
    let mut rx = state.hub.subscribe();
    let mut shutdown = state.hub.subscribe_shutdown();
    let initial = state.hub.snapshot();
    let hub = state.hub.clone();

    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(SSE_CLIENT_BUFFER);
    tokio::spawn(async move {
        if *shutdown.borrow() || send_sse(&tx, &SseEvent::Snapshot(initial)).await.is_err() {
            return;
        }
        loop {
            tokio::select! {
                _ = shutdown.changed() => return,
                recv = rx.recv() => match recv {
                    Ok(event) => {
                        if send_sse(&tx, &event).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let fresh = hub.snapshot();
                        if send_sse(&tx, &SseEvent::Snapshot(fresh)).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        }
    });

    let sse = Sse::new(ReceiverStream::new(stream_rx)).keep_alive(
        KeepAlive::new()
            .interval(SSE_KEEPALIVE)
            .text("keepalive"),
    );

    let mut response = sse.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

async fn send_sse(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    payload: &SseEvent,
) -> Result<(), ()> {
    let json = match serde_json::to_string(payload) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("trm-web: failed to serialize SSE event: {e}");
            return Ok(());
        }
    };
    tx.send(Ok(Event::default().data(json)))
        .await
        .map_err(|_| ())
}

/// Binds a private Unix socket (`0600`) inside a verified `0700` non-symlink parent directory
/// owned by the current user, guarded by an exclusive sibling lockfile so concurrent startups
/// cannot unlink a live socket.
pub fn bind_private_unix_socket(socket: &Path) -> io::Result<PrivateUnixListener> {
    let parent = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "socket path has no parent"))?;

    DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    let meta = fs::symlink_metadata(parent)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("socket directory {} must be a real directory", parent.display()),
        ));
    }
    let my_uid = fs::metadata("/proc/self")?.uid();
    if meta.uid() != my_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("socket directory {} is not owned by the current user", parent.display()),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "socket directory {} is accessible to other users (mode {:o}); expected 0700",
                parent.display(),
                meta.mode() & 0o777
            ),
        ));
    }

    let lock_path = socket.with_extension("lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)?;
    lock_file.try_lock().map_err(|_| {
        io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another trm-web instance holds {}", lock_path.display()),
        )
    })?;

    match fs::symlink_metadata(socket) {
        Ok(existing) => {
            if !existing.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to remove non-socket path {}", socket.display()),
                ));
            }
            match StdUnixStream::connect(socket) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("trm-web is already listening on {}", socket.display()),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(socket)?;
                }
                Err(e) => return Err(e),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    Ok(PrivateUnixListener {
        listener,
        _lock: lock_file,
    })
}
