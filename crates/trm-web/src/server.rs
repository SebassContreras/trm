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
    extract::State,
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

use crate::{
    api::{AckAlertRequest, ApiErrorBody, SseEvent, WorkspaceSnapshot},
    assets,
    daemon::DaemonHub,
    security::{SecurityConfig, auth_and_origin_guard, security_headers},
};

const SSE_CLIENT_BUFFER: usize = 64;
const SSE_KEEPALIVE: Duration = Duration::from_secs(15);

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
        .route("/api", axum::routing::any(api_not_found))
        .route("/api/{*rest}", axum::routing::any(api_not_found))
        .fallback(assets::serve_asset)
        .with_state(app_state)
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
        Json(ApiErrorBody {
            error: "unknown API endpoint".to_owned(),
        }),
    )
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
