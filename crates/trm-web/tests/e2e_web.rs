//! MOB-S2 E2E tests: Tailscale identity, Funnel rejection, Origin validation, strict CSP,
//! embedded PWA assets, private Unix socket permissions, and live SSE streaming + done alerts +
//! daemon disconnect handling against a real `trm-daemon`.

use std::{
    error::Error,
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt as _;
use tempfile::TempDir;
use tower::ServiceExt as _;
use trm_proto::{
    AgentKind, ClientMessage, CronPermission, PROTOCOL_VERSION, ServerMessage, read_frame,
    write_frame,
};
use trm_web::{
    api::{SseEvent, WorkspaceSnapshot},
    daemon::DaemonHub,
    security::{STRICT_CSP, SecurityConfig, TAILSCALE_FUNNEL_REQUEST, TAILSCALE_USER_LOGIN},
    server::{bind_private_unix_socket, build_router},
};

type TestResult = Result<(), Box<dyn Error>>;

const OWNER: &str = "owner@example.com";
const TIMEOUT: Duration = Duration::from_secs(20);

const FEED_AGENT_SCRIPT: &str = r#"#!/bin/sh
stty -echo
draw() {
  printf '\033[2J\033[H%b────────\n❯\n────────\n  ⏵⏵ auto mode on%s\n' "$1" "$2"
}
draw '✻ Hyperspacing… (0s · thinking)\n' ' · esc to interrupt'
read step
sleep 30 &
bg=$!
draw '● Running tests in background.\n\n' ' · 1 shell · ↓ to manage'
read step
kill "$bg" 2>/dev/null
wait "$bg" 2>/dev/null
draw '● All done.\n\n' ''
read step
"#;

struct DaemonGuard {
    child: Child,
    socket: PathBuf,
    dir: TempDir,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn daemon_binary() -> Result<PathBuf, Box<dyn Error>> {
    let status = Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "trm-daemon"])
        .status()?;
    if !status.success() {
        return Err("cannot build trm-daemon".into());
    }
    let dir = Path::new(env!("CARGO_BIN_EXE_trm-web"))
        .parent()
        .ok_or("trm-web binary has no parent dir")?;
    Ok(dir.join("trm-daemon"))
}

impl DaemonGuard {
    fn start() -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir)?;
        for name in ["claude", "agy"] {
            let p = bin_dir.join(name);
            fs::write(&p, FEED_AGENT_SCRIPT)?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
        }
        let socket = dir.path().join("state/daemon.sock");
        let child = Command::new(daemon_binary()?)
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("HOME", dir.path())
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                format!("{}:{}", bin_dir.display(), std::env::var("PATH")?),
            )
            .stdin(Stdio::null())
            .spawn()?;

        let deadline = Instant::now() + TIMEOUT;
        while !socket.exists() {
            if Instant::now() >= deadline {
                return Err("timed out waiting for trm-daemon socket".into());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(Self { child, socket, dir })
    }

    fn kill_now(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn restart(&mut self) -> Result<(), Box<dyn Error>> {
        self.kill_now();
        let _ = fs::remove_file(&self.socket);
        let bin_dir = self.dir.path().join("bin");
        self.child = Command::new(daemon_binary()?)
            .args(["serve", "--socket"])
            .arg(&self.socket)
            .env("HOME", self.dir.path())
            .env("SHELL", "/bin/sh")
            .env(
                "PATH",
                format!("{}:{}", bin_dir.display(), std::env::var("PATH")?),
            )
            .stdin(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + TIMEOUT;
        while !self.socket.exists() {
            if Instant::now() >= deadline {
                return Err("timed out waiting for restarted trm-daemon socket".into());
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(())
    }
}

fn daemon_rpc(socket: &Path, msg: &ClientMessage) -> Result<ServerMessage, Box<dyn Error>> {
    let mut stream = UnixStream::connect(socket)?;
    write_frame(
        &mut stream,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
    )?;
    let _ = read_frame::<ServerMessage, _>(&mut stream)?;
    write_frame(&mut stream, msg)?;
    read_frame::<ServerMessage, _>(&mut stream)?
        .ok_or_else(|| "daemon closed connection".into())
}

fn daemon_send_and_sync(socket: &Path, msg: &ClientMessage) -> Result<(), Box<dyn Error>> {
    let mut stream = UnixStream::connect(socket)?;
    write_frame(
        &mut stream,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
    )?;
    let _ = read_frame::<ServerMessage, _>(&mut stream)?;
    write_frame(&mut stream, msg)?;
    write_frame(&mut stream, &ClientMessage::Ping { seq: 1 })?;
    let _ = read_frame::<ServerMessage, _>(&mut stream)?;
    Ok(())
}

fn security() -> Result<SecurityConfig, Box<dyn Error>> {
    SecurityConfig::new(OWNER).map_err(Into::into)
}

#[tokio::test]
async fn tailscale_identity_funnel_csp_and_embedded_pwa_assets_are_enforced() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let hub = DaemonHub::start(tmp.path().join("missing-daemon.sock"));
    let app = build_router(hub.clone(), security()?);

    // 1. Missing Tailscale identity -> 401 + CSP header.
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/api/workspace").body(Body::empty())?)
        .await?;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );

    // 2. Wrong Tailscale user -> 403 + CSP header.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/workspace")
                .header(TAILSCALE_USER_LOGIN, "stranger@example.com")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );

    // 3. Tailscale Funnel request -> 403 even with owner login header or empty/non-UTF-8 value.
    for val in [
        axum::http::HeaderValue::from_static("?1"),
        axum::http::HeaderValue::from_static(""),
        axum::http::HeaderValue::from_bytes(&[0xff])?,
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/workspace")
                    .header(TAILSCALE_USER_LOGIN, OWNER)
                    .header(TAILSCALE_FUNNEL_REQUEST, val)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    // 3b. Duplicate Tailscale-User-Login headers -> 403.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/workspace")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .header(TAILSCALE_USER_LOGIN, "stranger@example.com")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // 4. Valid owner (case-insensitive) gets embedded PWA HTML + hardening headers.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header(TAILSCALE_USER_LOGIN, "OWNER@EXAMPLE.COM")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );
    assert_eq!(
        res.headers().get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        res.headers().get(header::X_FRAME_OPTIONS).and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let html = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(html.contains("manifest.webmanifest"), "{html}");

    // 5. Embedded manifest is served as manifest+json.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/manifest.webmanifest")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let manifest = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(manifest.contains("\"display\": \"standalone\""), "{manifest}");

    // 6. Unknown /api and /api/* routes return JSON 404 (never SPA HTML).
    for uri in ["/api", "/api/does-not-exist"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(TAILSCALE_USER_LOGIN, OWNER)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{uri}");
    }

    hub.shutdown();
    Ok(())
}

#[tokio::test]
async fn mutating_endpoints_enforce_origin_validation() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let hub = DaemonHub::start(tmp.path().join("missing-daemon.sock"));
    let app = build_router(hub.clone(), security()?);

    let post_ack = |origin: Option<&str>, sec_fetch: Option<&str>| {
        let mut b = Request::builder()
            .method(Method::POST)
            .uri("/api/alerts/ack")
            .header(header::HOST, "trm.tailnet.ts.net")
            .header(header::CONTENT_TYPE, "application/json")
            .header(TAILSCALE_USER_LOGIN, OWNER);
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(s) = sec_fetch {
            b = b.header("sec-fetch-site", s);
        }
        b.body(Body::from(r#"{"id":null}"#))
    };

    // Missing Origin -> 403.
    let res = app.clone().oneshot(post_ack(None, None)?).await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Cross-origin -> 403.
    let res = app
        .clone()
        .oneshot(post_ack(Some("https://evil.example"), None)?)
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Spoofed X-Forwarded-Host matching Origin while Host differs -> 403.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/alerts/ack")
                .header(header::HOST, "trm.tailnet.ts.net")
                .header("x-forwarded-host", "evil.example")
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::from(r#"{"id":null}"#))?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Sec-Fetch-Site: cross-site or same-site -> 403 even with matching Origin.
    for site in ["cross-site", "same-site"] {
        let res = app
            .clone()
            .oneshot(post_ack(Some("https://trm.tailnet.ts.net"), Some(site))?)
            .await?;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{site}");
    }

    // Matching Origin -> 204 No Content.
    let res = app
        .oneshot(post_ack(Some("https://trm.tailnet.ts.net"), Some("same-origin"))?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    hub.shutdown();
    Ok(())
}

#[tokio::test]
async fn private_unix_socket_enforces_0700_dir_0600_socket_and_cleans_stale_file() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let sock_dir = tmp.path().join("private");
    let sock_path = sock_dir.join("web.sock");

    let listener = bind_private_unix_socket(&sock_path)?;
    let dir_mode = fs::metadata(&sock_dir)?.permissions().mode() & 0o777;
    let sock_mode = fs::metadata(&sock_path)?.permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    // Second bind while active is refused.
    assert!(bind_private_unix_socket(&sock_path).is_err());

    // Dropping the listener leaves a stale socket file; re-binding removes it cleanly.
    drop(listener);
    let rebound = bind_private_unix_socket(&sock_path)?;
    drop(rebound);

    // Refuses to unlink a regular file sitting at the socket path.
    let regular = sock_dir.join("not-a-socket.sock");
    fs::write(&regular, b"keep me")?;
    assert!(bind_private_unix_socket(&regular).is_err());
    assert_eq!(fs::read(&regular)?, b"keep me");
    Ok(())
}

struct SseReader {
    body: Body,
    buf: String,
}

impl SseReader {
    fn new(body: Body) -> Self {
        Self {
            body,
            buf: String::new(),
        }
    }

    async fn next_event(&mut self) -> Result<SseEvent, Box<dyn Error>> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            if let Some(pos) = self.buf.find("\n\n") {
                let block = self.buf[..pos].to_owned();
                self.buf.drain(..pos + 2);
                for line in block.lines() {
                    if let Some(json) = line.strip_prefix("data:") {
                        let parsed: SseEvent = serde_json::from_str(json.trim())?;
                        return Ok(parsed);
                    }
                }
                continue;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = tokio::time::timeout(left, self.body.frame()).await?;
            match frame {
                Some(Ok(f)) => {
                    if let Some(data) = f.data_ref() {
                        self.buf.push_str(&String::from_utf8_lossy(data));
                    }
                }
                Some(Err(e)) => return Err(format!("SSE body error: {e}").into()),
                None => return Err("SSE stream ended unexpectedly".into()),
            }
        }
    }

    async fn wait_for(
        &mut self,
        mut pred: impl FnMut(&SseEvent) -> bool,
    ) -> Result<SseEvent, Box<dyn Error>> {
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let ev = tokio::time::timeout(left, self.next_event()).await??;
            if pred(&ev) {
                return Ok(ev);
            }
        }
    }
}

#[tokio::test]
async fn sse_streams_live_agent_states_done_alerts_and_daemon_disconnect() -> TestResult {
    let mut daemon = DaemonGuard::start()?;

    // Create an existing project in the real daemon.
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "demo".to_owned(),
            root: daemon.dir.path().to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), security()?);

    // Open live SSE stream.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/events")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers().get(header::CONTENT_SECURITY_POLICY).and_then(|v| v.to_str().ok()),
        Some(STRICT_CSP)
    );
    assert_eq!(
        res.headers().get("x-accel-buffering").and_then(|v| v.to_str().ok()),
        Some("no")
    );

    let mut sse = SseReader::new(res.into_body());

    // Wait for daemon connection & initial workspace snapshot containing project "demo".
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s) if s.daemon_connected && s.projects.iter().any(|p| p.name == "demo")
        )
    })
    .await?;

    // Launch a Claude agent detached in the existing project.
    let pane = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::LaunchAgent {
            project,
            tab: None,
            name: Some("worker".to_owned()),
            agent: AgentKind::Claude,
            prompt: None,
            model: None,
            effort: None,
            permission: CronPermission::Standard,
            cwd: None,
        },
    )? {
        ServerMessage::AgentLaunched { pane, .. } => pane.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    // 1. Live `working` state arrives over SSE.
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::AgentStatus { session, agent, status }
                if *session == pane.0 && agent == "claude" && status == "working"
        )
    })
    .await?;

    // 2. Step agent into `waiting-shells`: SSE emits `waiting-shells` and MUST NOT emit a done alert.
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::PtyInput {
            session: pane,
            data: b"\n".to_vec(),
        },
    )?;
    sse.wait_for(|ev| match ev {
        SseEvent::DoneAlert(_) => panic!("WaitingShells must not emit a done alert"),
        SseEvent::AgentStatus { session, status, .. } => {
            *session == pane.0 && status == "waiting-shells"
        }
        _ => false,
    })
    .await?;
    assert!(hub.snapshot().alerts.is_empty());

    // 3. Step agent into `idle`: SSE emits `done_alert`.
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::PtyInput {
            session: pane,
            data: b"\n".to_vec(),
        },
    )?;
    let alert = match sse
        .wait_for(|ev| matches!(ev, SseEvent::DoneAlert(a) if a.session == pane.0))
        .await?
    {
        SseEvent::DoneAlert(a) => a,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    assert_eq!(alert.agent, "claude");
    assert_eq!(alert.status, "idle");

    // 4. Acknowledge the alert via POST /api/alerts/ack with valid Origin.
    let ack_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/alerts/ack")
                .header(header::HOST, "trm.ts.net")
                .header(header::ORIGIN, "https://trm.ts.net")
                .header(header::CONTENT_TYPE, "application/json")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::from(format!(r#"{{"id":{}}}"#, alert.id)))?,
        )
        .await?;
    assert_eq!(ack_res.status(), StatusCode::NO_CONTENT);
    sse.wait_for(|ev| matches!(ev, SseEvent::AlertAcked { id } if *id == Some(alert.id)))
        .await?;

    let ws_res = app
        .oneshot(
            Request::builder()
                .uri("/api/workspace")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::empty())?,
        )
        .await?;
    let ws: WorkspaceSnapshot =
        serde_json::from_slice(&ws_res.into_body().collect().await?.to_bytes())?;
    assert!(ws.alerts.is_empty());

    // 5. Killing trm-daemon surfaces `daemon_status { connected: false }` cleanly over SSE.
    daemon.kill_now();
    sse.wait_for(|ev| matches!(ev, SseEvent::DaemonStatus { connected: false, .. }))
        .await?;

    // 6. Restarting trm-daemon reconnects automatically, keeps previously running panes stopped
    //    (never calling Attach), and emits `daemon_status { connected: true }` + fresh snapshot.
    daemon.restart()?;
    sse.wait_for(|ev| matches!(ev, SseEvent::DaemonStatus { connected: true, .. }))
        .await?;
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s)
                if s.daemon_connected
                    && s.panes.iter().any(|p| p.id == pane.0 && !p.running && p.foreground_cmd.is_none())
        )
    })
    .await?;

    // 7. Shutting down DaemonHub terminates the active SSE stream cleanly without hanging.
    hub.shutdown();
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while sse.body.frame().await.is_some() {}
    })
    .await;
    assert!(ended.is_ok(), "SSE stream must close promptly on shutdown");
    Ok(())
}
