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
    AgentKind, ClientMessage, CronPermission, PROTOCOL_VERSION, Placement, ServerMessage,
    SessionId, read_frame, write_frame,
};
use trm_web::{
    api::{
        AgentModelDto, ApiErrorBody, LaunchAgentResponse, PaneChatDto, SseEvent, WorkspaceSnapshot,
    },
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
        Self::start_with_scripts(FEED_AGENT_SCRIPT, FEED_AGENT_SCRIPT)
    }

    fn start_with_scripts(
        claude_script: &str,
        agy_script: &str,
    ) -> Result<Self, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir)?;
        for (name, script) in [("claude", claude_script), ("agy", agy_script)] {
            let p = bin_dir.join(name);
            fs::write(&p, script)?;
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

/// Fake `claude` / `agy` script that handles `agy models`, records its `TRM_SESSION_TOKEN` to
/// `$HOME/token-<name>`, records invocation args to `$HOME/args-<name>`, and stays running.
const LAUNCH_AND_CHAT_SCRIPT: &str = r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf 'Fetching available models...\n\ngemini-4-neon-high\tGemini Neon (High)\n'
  exit 0
fi
name=$(basename "$0")
printf '%s\n' "$@" > "$HOME/args-$name"
printf '%s' "$TRM_SESSION_TOKEN" > "$HOME/token-$name"
trap 'printf "GOT_SIGINT\n"; sleep 30' INT
printf '● Ready (%s)\n' "$name"
while true; do
  sleep 1
done
"#;

/// Interactive prompt script (bracketed paste `?2004h`) testing idle placeholder, half-typed draft,
/// forced send, open approval dialog, and SIGINT trap.
const PROMPT_AND_STOP_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
printf '\033[?2004h'
rule='────────────────────────────────────────'

# Stage 1: idle prompt with DIM placeholder.
printf '\033[2J\033[H\r\n%s\r\n\033[39m❯ \033[2mTry "write a test"\033[22m\r\n%s\r\n\033[3;3H' "$rule" "$rule"
python3 -c '
import os
buf = bytearray()
while True:
    b = os.read(0, 1)
    if not b:
        break
    buf.extend(b)
    if buf.endswith(b"\x1b[201~\r"):
        break
open(os.environ["HOME"] + "/stage1.bin", "wb").write(buf)
'

# Stage 2: half-typed user draft inside the input box.
printf '\033[2J\033[H\r\n%s\r\n❯ half typed draft\r\n%s\r\n\033[3;19H' "$rule" "$rule"
python3 -c '
import os
buf = bytearray()
while True:
    b = os.read(0, 1)
    if not b:
        break
    buf.extend(b)
    if buf.endswith(b"\x1b[201~\r"):
        break
open(os.environ["HOME"] + "/stage2.bin", "wb").write(buf)
'

# Stage 3: open approval dialog (must refuse SendPrompt even with force=true) and trap SIGINT.
trap 'printf "INT_RECEIVED" > "$HOME/got-sigint"' INT
printf '\033[2J\033[HDo you want to proceed?\r\n> 1. Yes\r\n  2. No\r\n'
while true; do
  sleep 1
done
"#;

fn post_json(uri: &str, body: impl Into<Body>) -> Result<Request<Body>, axum::http::Error> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::HOST, "trm.ts.net")
        .header(header::ORIGIN, "https://trm.ts.net")
        .header("sec-fetch-site", "same-origin")
        .header(header::CONTENT_TYPE, "application/json")
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .body(body.into())
}

fn get_authed(uri: &str) -> Result<Request<Body>, axum::http::Error> {
    Request::builder()
        .uri(uri)
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .body(Body::empty())
}

async fn read_json<T: serde::de::DeserializeOwned>(
    res: axum::response::Response,
) -> Result<T, Box<dyn Error>> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

fn encode_claude_project_dir(cwd: &str) -> String {
    cwd.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

async fn wait_for_file(path: &Path) -> Result<String, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(content) = fs::read_to_string(path)
            && !content.is_empty()
        {
            return Ok(content);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {}", path.display()).into());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn wait_for_chat(
    app: &axum::Router,
    pane_id: u64,
    mut pred: impl FnMut(&PaneChatDto) -> bool,
) -> Result<PaneChatDto, Box<dyn Error>> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let res = app
            .clone()
            .oneshot(get_authed(&format!("/api/panes/{pane_id}/chat"))?)
            .await?;
        if res.status() == StatusCode::OK {
            let chat: PaneChatDto = read_json(res).await?;
            if pred(&chat) {
                return Ok(chat);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for chat predicate on pane {pane_id}").into());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test]
async fn launch_agent_and_models_endpoints_work_for_claude_and_agy() -> TestResult {
    let daemon = DaemonGuard::start_with_scripts(LAUNCH_AND_CHAT_SCRIPT, LAUNCH_AND_CHAT_SCRIPT)?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "alpha".to_owned(),
            root: daemon.dir.path().to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), security()?);

    // Models endpoint: claude & agy succeed; opencode is rejected with 400.
    let res = app
        .clone()
        .oneshot(get_authed("/api/agents/claude/models")?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let claude_models: Vec<AgentModelDto> = read_json(res).await?;
    assert!(claude_models.iter().any(|m| m.id == "sonnet"));

    let res = app
        .clone()
        .oneshot(get_authed("/api/agents/agy/models")?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let agy_models: Vec<AgentModelDto> = read_json(res).await?;
    assert!(agy_models.iter().any(|m| m.id == "gemini-4-neon-high"));

    let res = app
        .clone()
        .oneshot(get_authed("/api/agents/opencode/models")?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Reject missing Origin on launch (403).
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/agents/launch")
                .header(header::HOST, "trm.ts.net")
                .header(header::CONTENT_TYPE, "application/json")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::from(format!(
                    r#"{{"project":{},"agent":"claude"}}"#,
                    project.0
                )))?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Reject opencode launch (400) and unknown project (404).
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(r#"{{"project":{},"agent":"opencode"}}"#, project.0),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            r#"{"project":99999,"agent":"claude"}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Launch Claude and agy in existing project.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(
                r#"{{"project":{},"agent":"claude","name":"fix-auth","model":"sonnet","effort":"high","permission":"accept-edits","prompt":"Check login"}}"#,
                project.0
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let claude_launched: LaunchAgentResponse = read_json(res).await?;
    assert_eq!(claude_launched.pane.name, "fix-auth");

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(
                r#"{{"project":{},"agent":"agy","name":"docs","model":"gemini-4-neon-high","permission":"plan"}}"#,
                project.0
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let agy_launched: LaunchAgentResponse = read_json(res).await?;
    assert_eq!(agy_launched.pane.name, "docs");

    // Both tokens and exact CLI arguments are written by the spawned agents.
    let _ = wait_for_file(&daemon.dir.path().join("token-claude")).await?;
    let _ = wait_for_file(&daemon.dir.path().join("token-agy")).await?;
    let claude_args = wait_for_file(&daemon.dir.path().join("args-claude")).await?;
    assert!(claude_args.lines().any(|l| l == "sonnet"), "{claude_args}");
    assert!(claude_args.lines().any(|l| l == "high"), "{claude_args}");
    assert!(
        claude_args.lines().any(|l| l == "acceptEdits"),
        "{claude_args}"
    );
    assert!(
        claude_args.lines().any(|l| l == "Check login"),
        "{claude_args}"
    );
    let agy_args = wait_for_file(&daemon.dir.path().join("args-agy")).await?;
    assert!(
        agy_args.lines().any(|l| l == "gemini-4-neon-high"),
        "{agy_args}"
    );
    assert!(agy_args.lines().any(|l| l == "plan"), "{agy_args}");

    // Oversized prompt is rejected cleanly before daemon RPC.
    let huge = "a".repeat(70 * 1024);
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/prompt", claude_launched.pane.id),
            format!(r#"{{"text":"{huge}","force":false}}"#),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    hub.shutdown();
    Ok(())
}

#[tokio::test]
async fn chat_endpoint_reads_claude_and_agy_transcripts_shell_fallback_and_never_starts_stopped_panes()
-> TestResult {
    let mut daemon =
        DaemonGuard::start_with_scripts(LAUNCH_AND_CHAT_SCRIPT, LAUNCH_AND_CHAT_SCRIPT)?;
    let root = daemon.dir.path().to_string_lossy().into_owned();
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "chatproj".to_owned(),
            root: root.clone(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), security()?);

    // 1. Launch Claude + agy panes via REST.
    let claude_res: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(r#"{{"project":{},"agent":"claude","name":"c1"}}"#, project.0),
            )?)
            .await?,
    )
    .await?;
    let agy_res: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(r#"{{"project":{},"agent":"agy","name":"a1"}}"#, project.0),
            )?)
            .await?,
    )
    .await?;

    let claude_tok = wait_for_file(&daemon.dir.path().join("token-claude")).await?;
    let agy_tok = wait_for_file(&daemon.dir.path().join("token-agy")).await?;

    // Register session IDs just as statusline/hooks do in production.
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::AgentSession {
            session: SessionId(claude_res.pane.id),
            token: claude_tok,
            session_id: "claude-sess-01".to_owned(),
        },
    )?;
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::AgentSession {
            session: SessionId(agy_res.pane.id),
            token: agy_tok,
            session_id: "agy-conv-01".to_owned(),
        },
    )?;

    // Write realistic Claude JSONL under $HOME/.claude/projects/<encoded>/claude-sess-01.jsonl
    let claude_dir = daemon
        .dir
        .path()
        .join(".claude/projects")
        .join(encode_claude_project_dir(&root));
    fs::create_dir_all(&claude_dir)?;
    let claude_jsonl = [
        r#"{"type":"user","timestamp":"2026-01-01T10:00:00Z","message":{"role":"user","content":"Run tests"}}"#,
        r#"{"type":"assistant","timestamp":"2026-01-01T10:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Running cargo test now."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}"#,
        r#"{"type":"user","timestamp":"2026-01-01T10:00:02Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"1 test failed"}]}}"#,
        "partial trailing line {",
    ]
    .join("\n");
    fs::write(claude_dir.join("claude-sess-01.jsonl"), claude_jsonl)?;

    // Write realistic agy JSONL under $HOME/.gemini/antigravity-cli/brain/agy-conv-01/.system_generated/logs/transcript.jsonl
    let agy_dir = daemon
        .dir
        .path()
        .join(".gemini/antigravity-cli/brain/agy-conv-01/.system_generated/logs");
    fs::create_dir_all(&agy_dir)?;
    let agy_jsonl = [
        r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-01-01T11:00:00Z","content":"<USER_REQUEST>\nSummarize repo\n</USER_REQUEST>"}"#,
        r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-01-01T11:00:01Z","content":"Reading Cargo.toml.","tool_calls":[{"name":"read_file","args":{"Path":"Cargo.toml"}}]}"#,
        r#"{"source":"MODEL","type":"GENERIC","created_at":"2026-01-01T11:00:02Z","exit_code":1,"content":"permission denied"}"#,
    ]
    .join("\n");
    fs::write(agy_dir.join("transcript.jsonl"), agy_jsonl)?;

    // Verify Claude chat transcript via REST.
    let claude_chat = wait_for_chat(&app, claude_res.pane.id, |c| c.entries.len() == 3).await?;
    assert_eq!(claude_chat.agent.as_deref(), Some("claude"));
    assert!(claude_chat.fallback_screen.is_none());
    assert_eq!(claude_chat.entries[0].role, "user");
    assert_eq!(claude_chat.entries[0].text, "Run tests");
    assert_eq!(claude_chat.entries[1].role, "assistant");
    assert_eq!(claude_chat.entries[2].role, "tool");
    assert_eq!(claude_chat.entries[2].tool_name.as_deref(), Some("Bash"));
    assert!(claude_chat.entries[2].is_error);

    // Verify agy chat transcript via REST.
    let agy_chat = wait_for_chat(&app, agy_res.pane.id, |c| c.entries.len() == 3).await?;
    assert_eq!(agy_chat.agent.as_deref(), Some("agy"));
    assert!(agy_chat.fallback_screen.is_none());
    assert_eq!(agy_chat.entries[0].role, "user");
    assert_eq!(agy_chat.entries[0].text, "Summarize repo");
    assert_eq!(agy_chat.entries[1].role, "assistant");
    assert_eq!(agy_chat.entries[2].role, "tool");
    assert_eq!(agy_chat.entries[2].tool_name.as_deref(), Some("read_file"));
    assert!(agy_chat.entries[2].is_error);

    // 2. Plain running shell pane returns read-only fallback_screen.
    let shell_tab = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateTab {
            project,
            title: "shell".to_owned(),
        },
    )? {
        ServerMessage::TabCreated { tab } => tab.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    let shell_pane = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreatePane {
            tab: shell_tab,
            name: Some("sh1".to_owned()),
            cols: 80,
            rows: 24,
            placement: Placement::Beside,
            command: Some(vec![
                "/bin/sh".to_owned(),
                "-c".to_owned(),
                "echo SHELL_E2E_MARKER; sleep 30".to_owned(),
            ]),
            cwd: None,
        },
    )? {
        ServerMessage::PaneCreated { pane, .. } => pane.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let shell_chat = wait_for_chat(&app, shell_pane.0, |c| {
        c.fallback_screen
            .as_ref()
            .is_some_and(|lines| lines.iter().any(|l| l.contains("SHELL_E2E_MARKER")))
    })
    .await?;
    assert!(shell_chat.agent.is_none());
    assert!(shell_chat.entries.is_empty());

    // 3. Restart daemon so all panes are stopped; reading chat MUST NOT start any pane!
    daemon.restart()?;
    // Wait until daemon is reachable again.
    let stopped_claude = wait_for_chat(&app, claude_res.pane.id, |c| c.entries.len() == 3).await?;
    assert_eq!(stopped_claude.agent.as_deref(), Some("claude"));

    let stopped_shell_res = app
        .clone()
        .oneshot(get_authed(&format!("/api/panes/{}/chat", shell_pane.0))?)
        .await?;
    assert_eq!(stopped_shell_res.status(), StatusCode::OK);
    let stopped_shell: PaneChatDto = read_json(stopped_shell_res).await?;
    assert!(stopped_shell.entries.is_empty());
    assert!(stopped_shell.fallback_screen.is_none());

    // Confirm via daemon ListPanes that neither pane was started by reading chat.
    let panes = match daemon_rpc(&daemon.socket, &ClientMessage::ListPanes)? {
        ServerMessage::Panes { panes } => panes,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    for p in &panes {
        assert!(
            !p.running,
            "GET /api/panes/{{id}}/chat must never start stopped pane {}",
            p.id.0
        );
    }

    hub.shutdown();
    Ok(())
}

#[tokio::test]
async fn prompt_send_guards_draft_and_dialog_and_stop_interrupts_or_kills() -> TestResult {
    let daemon =
        DaemonGuard::start_with_scripts(PROMPT_AND_STOP_SCRIPT, PROMPT_AND_STOP_SCRIPT)?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "promptproj".to_owned(),
            root: daemon.dir.path().to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), security()?);

    let launched: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(
                    r#"{{"project":{},"agent":"claude","name":"guard"}}"#,
                    project.0
                ),
            )?)
            .await?,
    )
    .await?;
    let pane_id = launched.pane.id;

    // Wait for Stage 1 (idle DIM placeholder) to render.
    let _ = wait_for_chat(&app, pane_id, |c| {
        c.fallback_screen
            .as_ref()
            .is_some_and(|lines| lines.iter().any(|l| l.contains("write a test")))
    })
    .await?;

    // 1. Multi-line prompt succeeds on idle placeholder.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/prompt"),
            r#"{"text":"line one\nline two","force":false}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let stage1 = wait_for_file(&daemon.dir.path().join("stage1.bin")).await?;
    assert_eq!(stage1, "\x1b[200~line one\rline two\x1b[201~\r");

    // Wait for Stage 2 (half-typed draft) to render.
    let _ = wait_for_chat(&app, pane_id, |c| {
        c.fallback_screen
            .as_ref()
            .is_some_and(|lines| lines.iter().any(|l| l.contains("half typed draft")))
    })
    .await?;

    // 2. Half-typed draft is refused with 409 draft_detected + preview when force=false.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/prompt"),
            r#"{"text":"override prompt","force":false}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("draft_detected"));
    assert!(
        err.preview
            .as_deref()
            .is_some_and(|p| p.contains("half typed draft")),
        "{err:?}"
    );

    // 3. Explicit force=true overrides draft and delivers prompt.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/prompt"),
            r#"{"text":"override prompt","force":true}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let stage2 = wait_for_file(&daemon.dir.path().join("stage2.bin")).await?;
    assert_eq!(stage2, "\x1b[200~override prompt\x1b[201~\r");

    // Wait for Stage 3 (open approval dialog) to render.
    let _ = wait_for_chat(&app, pane_id, |c| {
        c.fallback_screen
            .as_ref()
            .is_some_and(|lines| lines.iter().any(|l| l.contains("Do you want to proceed?")))
    })
    .await?;

    // 4. Open approval dialog refuses SendPrompt even with force=true.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/prompt"),
            r#"{"text":"please continue","force":true}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("prompt_dialog_open"));

    // 5. Graceful stop (force=false) sends SIGINT.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/stop"),
            r#"{"force":false}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let sigint = wait_for_file(&daemon.dir.path().join("got-sigint")).await?;
    assert_eq!(sigint, "INT_RECEIVED");

    // 6. Force kill (force=true) terminates the session completely.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{pane_id}/stop"),
            r#"{"force":true}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let panes = match daemon_rpc(&daemon.socket, &ClientMessage::ListPanes)? {
            ServerMessage::Panes { panes } => panes,
            other => return Err(format!("unexpected: {other:?}").into()),
        };
        if !panes.iter().any(|p| p.id.0 == pane_id) {
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for killed pane to stop running".into());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    hub.shutdown();
    Ok(())
}

/// Renders one Claude permission dialog, records the byte received, and clears to idle.
const WEB_APPROVAL_CLAUDE_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
rule='────────────────────────────────────────'
printf '\033[2J\033[H%s\r\n Bash command\r\n   git status\r\n Do you want to proceed?\r\n ❯ 1. Yes\r\n   2. No\r\n' "$rule"
python3 -c '
import os
open(os.environ["HOME"] + "/web-approval.txt", "wb").write(os.read(0, 1))
'
printf '\033[2J\033[H● Done.\r\n%s\r\n❯\r\n%s\r\n' "$rule" "$rule"
sleep 30
"#;

/// Renders a permission-like dialog under `agy`; must never expose `pending_approval`.
const WEB_APPROVAL_AGY_SCRIPT: &str = r#"#!/bin/sh
stty -echo -icanon -icrnl
printf '\033[2J\033[HDo you want to proceed?\r\n> 1. Yes\r\n  2. No\r\n'
sleep 30
"#;

#[tokio::test]
async fn approval_sse_and_rest_endpoint_support_claude_reject_stale_and_block_agy() -> TestResult {
    let daemon = DaemonGuard::start_with_scripts(
        WEB_APPROVAL_CLAUDE_SCRIPT,
        WEB_APPROVAL_AGY_SCRIPT,
    )?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "approvals".to_owned(),
            root: daemon.dir.path().to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project.id,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), security()?);

    // Open SSE stream before launching agents.
    let sse_res = app.clone().oneshot(get_authed("/api/events")?).await?;
    assert_eq!(sse_res.status(), StatusCode::OK);
    let mut sse = SseReader::new(sse_res.into_body());
    sse.wait_for(|ev| matches!(ev, SseEvent::Snapshot(s) if s.daemon_connected))
        .await?;

    // Launch both Claude and agy in the project.
    let claude_pane: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(
                    r#"{{"project":{},"agent":"claude","name":"c-appr"}}"#,
                    project.0
                ),
            )?)
            .await?,
    )
    .await?;
    let agy_pane: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(r#"{{"project":{},"agent":"agy","name":"a-wait"}}"#, project.0),
            )?)
            .await?,
    )
    .await?;

    // 1. SSE delivers structured `approval_changed` for Claude.
    let approval = match sse
        .wait_for(|ev| {
            matches!(
                ev,
                SseEvent::ApprovalChanged { session, approval: Some(_) }
                    if *session == claude_pane.pane.id
            )
        })
        .await?
    {
        SseEvent::ApprovalChanged {
            approval: Some(a), ..
        } => a,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    assert_eq!(approval.kind, "permission");
    assert_eq!(approval.options.len(), 2);

    // Missing Origin is rejected with 403.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/panes/{}/approval", claude_pane.pane.id))
                .header(header::HOST, "trm.ts.net")
                .header(header::CONTENT_TYPE, "application/json")
                .header(TAILSCALE_USER_LOGIN, OWNER)
                .body(Body::from(format!(
                    r#"{{"fingerprint":"{}","option_index":0}}"#,
                    approval.fingerprint
                )))?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Empty fingerprint and oversized answer text fail cleanly with 400 before RPC.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/approval", claude_pane.pane.id),
            r#"{"fingerprint":"","option_index":0}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let big_answer = "x".repeat(5000);
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/approval", claude_pane.pane.id),
            format!(
                r#"{{"fingerprint":"{}","option_index":0,"text":"{big_answer}"}}"#,
                approval.fingerprint
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Valid Origin approves Claude -> 204 No Content and delivers "1" to PTY.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/approval", claude_pane.pane.id),
            format!(
                r#"{{"fingerprint":"{}","option_index":0}}"#,
                approval.fingerprint
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        wait_for_file(&daemon.dir.path().join("web-approval.txt")).await?,
        "1"
    );

    // Duplicate/stale request returns 409 with code `approval_stale`.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/approval", claude_pane.pane.id),
            format!(
                r#"{{"fingerprint":"{}","option_index":0}}"#,
                approval.fingerprint
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("approval_stale"));

    // 2. Wait for agy to reach `waiting-approval`: workspace MUST have `pending_approval: None`
    //    and POST /approval MUST fail with 409 `approval_unsupported`.
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::AgentStatus { session, agent, status }
                if *session == agy_pane.pane.id && agent == "agy" && status == "waiting-approval"
        )
    })
    .await?;
    let ws_res = app.clone().oneshot(get_authed("/api/workspace")?).await?;
    let ws: WorkspaceSnapshot = read_json(ws_res).await?;
    let agy_dto = ws
        .panes
        .iter()
        .find(|p| p.id == agy_pane.pane.id)
        .ok_or("agy pane missing from workspace")?;
    assert!(agy_dto.pending_approval.is_none());

    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/panes/{}/approval", agy_pane.pane.id),
            r#"{"fingerprint":"0000000000000000","option_index":0}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("approval_unsupported"));

    hub.shutdown();
    Ok(())
}
