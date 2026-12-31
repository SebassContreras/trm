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
    SessionId, UsageGroup, UsageWindow, UsageWindowKind, read_frame, write_frame,
};
use trm_web::{
    api::{
        AgentModelDto, AgentUsageDto, ApiErrorBody, CommandRunDto, CommandRunStatusDto, CronJobDto,
        CronOverviewDto, CronRunDto, DaemonListDto, GitStatusDto, LaunchAgentResponse, PaneChatDto,
        ProcessDto, PushConfigDto, RunCronResponse, SnippetDto, SseEvent, WorkspaceSnapshot,
    },
    daemon::{DaemonHub, DaemonTarget},
    push::{PushEventKind, PushPayload, PushService},
    security::{STRICT_CSP, SecurityConfig, TAILSCALE_FUNNEL_REQUEST, TAILSCALE_USER_LOGIN},
    server::{
        bind_private_unix_socket, build_router, build_router_with_services,
        build_router_with_stores,
    },
    snippets::SnippetStores,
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

    // Models endpoint: claude & agy succeed; unknown agent is rejected with 400.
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
        .oneshot(get_authed("/api/agents/unknown-agent/models")?)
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

    // Reject unknown agent launch (400) and unknown project (404).
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(r#"{{"project":{},"agent":"unknown-agent"}}"#, project.0),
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

const DRAFT_CLAUDE_SCRIPT: &str = r#"#!/bin/sh
stty -echo
printf '\033[2J\033[H'
printf '────────\n❯ half typed draft\n────────\n  ⏵⏵ auto mode on\n'
IFS= read -r line
printf '%s\n' "$line" > "${HOME}/saved-prompt.txt"
sleep 5
"#;

#[tokio::test]
async fn mob_s6_prompts_commands_and_processes() -> TestResult {
    let daemon = DaemonGuard::start_with_scripts(DRAFT_CLAUDE_SCRIPT, FEED_AGENT_SCRIPT)?;
    let root = daemon.dir.path().join("proj");
    fs::create_dir_all(&root)?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "tools-proj".to_owned(),
            root: root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected reply: {other:?}").into()),
    };

    let state_dir = daemon.dir.path().join("web-state");
    fs::create_dir_all(&state_dir)?;
    let stores = SnippetStores::load_dir(&state_dir);

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router_with_stores(hub.clone(), SecurityConfig::new(OWNER)?, stores);

    // Launch a Claude pane whose screen displays a half-typed draft.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(r#"{{"project":{},"agent":"claude"}}"#, project.id.0),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let launched: LaunchAgentResponse = read_json(res).await?;

    // Wait for daemon workspace snapshot to include the pane.
    let sse_res = app.clone().oneshot(get_authed("/api/events")?).await?;
    assert_eq!(sse_res.status(), StatusCode::OK);
    let mut sse = SseReader::new(sse_res.into_body());
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s)
                if s.daemon_connected && s.panes.iter().any(|p| p.id == launched.pane.id)
        )
    })
    .await?;
    // Wait for draft line to render on the daemon's VT (no bare sleep race).
    wait_for_chat(&app, launched.pane.id, |c| {
        c.fallback_screen
            .as_ref()
            .is_some_and(|lines| lines.iter().any(|l| l.contains("half typed draft")))
    })
    .await?;

    // Missing prompt/command/run return 404 cleanly.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/prompts/999/send",
            format!(r#"{{"session":{},"force":false}}"#, launched.pane.id),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/commands/999/run",
            format!(r#"{{"project":{}}}"#, project.id.0),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = app
        .clone()
        .oneshot(post_json("/api/command-runs/999/kill", "{}")?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 1. Prompts CRUD + safe-send guard.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/prompts",
            r#"{"title":"Ship it","text":"ship-saved-prompt"}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let prompt: SnippetDto = read_json(res).await?;

    let res = app.clone().oneshot(get_authed("/api/prompts")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let prompts: Vec<SnippetDto> = read_json(res).await?;
    assert_eq!(prompts.len(), 1);

    // Update prompt via PUT.
    let put_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/prompts/{}", prompt.id))
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .header(header::HOST, "trm.tail.ts.net")
        .header(header::ORIGIN, "https://trm.tail.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"title":"Ship it v2","text":"ship-saved-prompt"}"#,
        ))?;
    let res = app.clone().oneshot(put_req).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let updated_prompt: SnippetDto = read_json(res).await?;
    assert_eq!(updated_prompt.title, "Ship it v2");

    // Safe send refuses while draft is detected.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/prompts/{}/send", prompt.id),
            format!(r#"{{"session":{},"force":false}}"#, launched.pane.id),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("draft_detected"));

    // Forcing bypasses the draft check and delivers the prompt.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/prompts/{}/send", prompt.id),
            format!(r#"{{"session":{},"force":true}}"#, launched.pane.id),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        wait_for_file(&daemon.dir.path().join("saved-prompt.txt"))
            .await?
            .trim(),
        "ship-saved-prompt"
    );

    // Delete prompt.
    let del_req = Request::builder()
        .method(Method::DELETE)
        .uri(format!("/api/prompts/{}", prompt.id))
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .header(header::HOST, "trm.tail.ts.net")
        .header(header::ORIGIN, "https://trm.tail.ts.net")
        .body(Body::empty())?;
    let res = app.clone().oneshot(del_req).await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    // 2. Commands CRUD + RunCommand launch + status/output read + KillCommand.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/commands",
            r#"{"title":"Echo","text":"echo hello-from-mob-s6"}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let echo_cmd: SnippetDto = read_json(res).await?;

    // Update command via PUT.
    let put_cmd = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/commands/{}", echo_cmd.id))
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .header(header::HOST, "trm.tail.ts.net")
        .header(header::ORIGIN, "https://trm.tail.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"title":"Echo v2","text":"echo hello-from-mob-s6"}"#,
        ))?;
    let res = app.clone().oneshot(put_cmd).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let updated_cmd: SnippetDto = read_json(res).await?;
    assert_eq!(updated_cmd.title, "Echo v2");

    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/commands/{}/run", echo_cmd.id),
            format!(r#"{{"project":{}}}"#, project.id.0),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let echo_run: CommandRunDto = read_json(res).await?;

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let res = app.clone().oneshot(get_authed("/api/command-runs")?).await?;
        let runs: Vec<CommandRunDto> = read_json(res).await?;
        if let Some(found) = runs.iter().find(|r| r.id == echo_run.id)
            && found.status != CommandRunStatusDto::Running
        {
            assert_eq!(found.status, CommandRunStatusDto::Succeeded);
            assert_eq!(found.exit_code, Some(0));
            assert!(found.output.contains("hello-from-mob-s6"));
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for echo command run".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Long-running command can be killed.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/commands",
            r#"{"title":"Sleeper","text":"sleep 30"}"#,
        )?)
        .await?;
    let sleep_cmd: SnippetDto = read_json(res).await?;
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/commands/{}/run", sleep_cmd.id),
            format!(r#"{{"project":{}}}"#, project.id.0),
        )?)
        .await?;
    let sleep_run: CommandRunDto = read_json(res).await?;
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/command-runs/{}/kill", sleep_run.id),
            "{}",
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let res = app.clone().oneshot(get_authed("/api/command-runs")?).await?;
        let runs: Vec<CommandRunDto> = read_json(res).await?;
        if let Some(found) = runs.iter().find(|r| r.id == sleep_run.id)
            && found.status != CommandRunStatusDto::Running
        {
            assert_eq!(found.status, CommandRunStatusDto::Failed);
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for killed command run".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 3. Processes list + kill error handling + kill active session.
    let res = app.clone().oneshot(get_authed("/api/processes")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let procs: Vec<ProcessDto> = read_json(res).await?;
    assert!(procs.iter().any(|p| p.session == launched.pane.id));

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/processes/kill",
            r#"{"target":"bogus","id":1}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Daemon treats killing an already-gone session or cron_run idempotently.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/processes/kill",
            r#"{"target":"session","id":999999}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/processes/kill",
            r#"{"target":"cron_run","id":999999}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/processes/kill",
            format!(r#"{{"target":"session","id":{}}}"#, launched.pane.id),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    hub.shutdown();
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(), Box<dyn Error>> {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "trm test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "trm test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(format!("git {:?} failed", args).into());
    }
    Ok(())
}

#[tokio::test]
async fn mob_s7_git_readonly_crons_usage_and_daemon_switcher() -> TestResult {
    // 1. Spin up two real daemons (alpha & beta) + one offline target.
    let daemon_a =
        DaemonGuard::start_with_scripts(LAUNCH_AND_CHAT_SCRIPT, LAUNCH_AND_CHAT_SCRIPT)?;
    let daemon_b = DaemonGuard::start()?;

    let git_root = daemon_a.dir.path().join("git-proj");
    fs::create_dir_all(&git_root)?;
    run_git(&git_root, &["init", "-b", "main"])?;
    fs::write(git_root.join("README.md"), "hello\n")?;
    run_git(&git_root, &["add", "README.md"])?;
    run_git(&git_root, &["commit", "-m", "initial"])?;
    // Create one stash entry.
    fs::write(git_root.join("README.md"), "stashed\n")?;
    run_git(&git_root, &["stash", "push", "-m", "wip"])?;
    // Create one staged change and one untracked file.
    fs::write(git_root.join("README.md"), "staged\n")?;
    run_git(&git_root, &["add", "README.md"])?;
    fs::write(git_root.join("notes.txt"), "untracked\n")?;

    let plain_root = daemon_a.dir.path().join("plain-proj");
    fs::create_dir_all(&plain_root)?;

    let git_project = match daemon_rpc(
        &daemon_a.socket,
        &ClientMessage::CreateProject {
            name: "alpha-git".to_owned(),
            root: git_root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    let plain_project = match daemon_rpc(
        &daemon_a.socket,
        &ClientMessage::CreateProject {
            name: "alpha-plain".to_owned(),
            root: plain_root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let beta_root = daemon_b.dir.path().join("beta-proj");
    fs::create_dir_all(&beta_root)?;
    let _beta_project = match daemon_rpc(
        &daemon_b.socket,
        &ClientMessage::CreateProject {
            name: "beta-node".to_owned(),
            root: beta_root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start_with_targets(vec![
        DaemonTarget {
            id: "alpha".to_owned(),
            name: "Alpha".to_owned(),
            kind: "local".to_owned(),
            socket: daemon_a.socket.clone(),
        },
        DaemonTarget {
            id: "beta".to_owned(),
            name: "Beta".to_owned(),
            kind: "ssh".to_owned(),
            socket: daemon_b.socket.clone(),
        },
        DaemonTarget {
            id: "offline".to_owned(),
            name: "Offline".to_owned(),
            kind: "ssh".to_owned(),
            socket: daemon_a.dir.path().join("missing.sock"),
        },
    ]);
    let app = build_router(hub.clone(), SecurityConfig::new(OWNER)?);

    let sse_res = app.clone().oneshot(get_authed("/api/events")?).await?;
    assert_eq!(sse_res.status(), StatusCode::OK);
    let mut sse = SseReader::new(sse_res.into_body());
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s)
                if s.daemon_connected && s.projects.iter().any(|p| p.name == "alpha-git")
        )
    })
    .await?;

    // 2. Git summary (strictly read-only).
    let res = app
        .clone()
        .oneshot(get_authed(&format!("/api/projects/{}/git", git_project.id.0))?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let git: GitStatusDto = read_json(res).await?;
    assert_eq!(git.branch.as_deref(), Some("main"));
    let summary = git.summary.ok_or("expected git summary")?;
    assert_eq!(summary.stash, 1);
    assert_eq!(summary.dirty_count, 2);
    assert!(git.changes.iter().any(|c| c.path == "README.md" && c.staged.as_deref() == Some("modified")));
    assert!(git.changes.iter().any(|c| c.path == "notes.txt" && c.unstaged.as_deref() == Some("untracked")));

    let res = app
        .clone()
        .oneshot(get_authed(&format!("/api/projects/{}/git", plain_project.id.0))?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let err: ApiErrorBody = read_json(res).await?;
    assert_eq!(err.code.as_deref(), Some("not_a_git_repo"));

    // Invalid numeric ?session= query returns 400.
    let res = app
        .clone()
        .oneshot(get_authed(&format!(
            "/api/projects/{}/git?session=notanumber",
            git_project.id.0
        ))?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // No mutating Git routes exist.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/projects/{}/git/commit", git_project.id.0),
            r#"{"message":"nope"}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 3. Cron CRUD (project & global), pause/resume, run, runs, validation.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/crons",
            r#"{"project":null,"name":"bad-global","schedule":"every 10m","mode":"persistent-pane","command":{"kind":"shell","command":"echo hi"}}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/crons",
            r#"{"project":null,"name":"bad-sched","schedule":"not a schedule","mode":"background","command":{"kind":"shell","command":"echo hi"}}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/crons",
            r#"{"project":null,"name":"global-echo","schedule":"every 30m","mode":"background","command":{"kind":"shell","command":"echo global-cron-ok"}}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let global_job: CronJobDto = read_json(res).await?;
    assert!(global_job.project.is_none());
    assert!(global_job.enabled);

    let res = app
        .clone()
        .oneshot(post_json(
            "/api/crons",
            format!(
                r#"{{"project":{},"name":"proj-echo","schedule":"every 15m","mode":"background","command":{{"kind":"shell","command":"echo proj-cron-ok"}}}}"#,
                git_project.id.0
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let proj_job: CronJobDto = read_json(res).await?;
    assert_eq!(proj_job.project, Some(git_project.id.0));

    let res = app.clone().oneshot(get_authed("/api/crons")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let overview: CronOverviewDto = read_json(res).await?;
    assert!(!overview.timezone.is_empty());
    assert_eq!(overview.jobs.len(), 2);

    // Edit job.
    let put_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("/api/crons/{}", proj_job.id))
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .header(header::HOST, "trm.tail.ts.net")
        .header(header::ORIGIN, "https://trm.tail.ts.net")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"name":"proj-echo-v2","schedule":"every 20m","mode":"background","command":{"kind":"shell","command":"echo proj-cron-v2"}}"#,
        ))?;
    let res = app.clone().oneshot(put_req).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let updated: CronJobDto = read_json(res).await?;
    assert_eq!(updated.name, "proj-echo-v2");

    // Pause then resume.
    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/crons/{}/toggle", proj_job.id),
            r#"{"enabled":false}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let paused: CronJobDto = read_json(res).await?;
    assert!(!paused.enabled);

    let res = app
        .clone()
        .oneshot(post_json(
            &format!("/api/crons/{}/toggle", proj_job.id),
            r#"{"enabled":true}"#,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let resumed: CronJobDto = read_json(res).await?;
    assert!(resumed.enabled);

    // Trigger manual run and verify completion.
    let res = app
        .clone()
        .oneshot(post_json(&format!("/api/crons/{}/run", proj_job.id), "{}")?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let triggered: RunCronResponse = read_json(res).await?;

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let res = app
            .clone()
            .oneshot(get_authed(&format!(
                "/api/crons/runs?job={}&limit=5",
                proj_job.id
            ))?)
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        let runs: Vec<CronRunDto> = read_json(res).await?;
        if let Some(found) = runs.iter().find(|r| r.id == triggered.run)
            && found.status != "running"
        {
            assert_eq!(found.status, "succeeded");
            assert_eq!(found.exit_code, Some(0));
            assert!(found.summary.contains("proj-cron-v2"));
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for cron run".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Delete global job.
    let del_req = Request::builder()
        .method(Method::DELETE)
        .uri(format!("/api/crons/{}", global_job.id))
        .header(TAILSCALE_USER_LOGIN, OWNER)
        .header(header::HOST, "trm.tail.ts.net")
        .header(header::ORIGIN, "https://trm.tail.ts.net")
        .body(Body::empty())?;
    let res = app.clone().oneshot(del_req).await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    // 4. Usage read endpoint returns populated plan limits reported to the daemon.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(r#"{{"project":{},"agent":"agy"}}"#, git_project.id.0),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let usage_pane: LaunchAgentResponse = read_json(res).await?;
    let agy_tok = wait_for_file(&daemon_a.dir.path().join("token-agy")).await?;
    daemon_send_and_sync(
        &daemon_a.socket,
        &ClientMessage::AgentStatusLine {
            session: SessionId(usage_pane.pane.id),
            token: agy_tok,
            agent: Some(AgentKind::Agy),
            status_line: None,
            usage: vec![UsageGroup {
                name: "Gemini".to_owned(),
                windows: vec![UsageWindow {
                    kind: UsageWindowKind::Session,
                    remaining_percent: 72,
                    resets_at: Some(1_800_000_000),
                }],
            }],
        },
    )?;
    let res = app.clone().oneshot(get_authed("/api/usage")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let usage: Vec<AgentUsageDto> = read_json(res).await?;
    assert!(usage.iter().any(|u| {
        u.agent == "agy"
            && u.groups.iter().any(|g| {
                g.name == "Gemini"
                    && g.windows
                        .iter()
                        .any(|w| w.kind == "session" && w.remaining_percent == 72)
            })
    }));

    // 5. Daemons switcher + error handling.
    let res = app.clone().oneshot(get_authed("/api/daemons")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let list: DaemonListDto = read_json(res).await?;
    assert_eq!(list.active_id, "alpha");
    assert_eq!(list.daemons.len(), 3);

    let res = app
        .clone()
        .oneshot(post_json("/api/daemons/select", r#"{"id":"does-not-exist"}"#)?)
        .await?;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    let res = app
        .clone()
        .oneshot(post_json("/api/daemons/select", r#"{"id":"   "}"#)?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Switch to beta node and observe live workspace switch over SSE.
    let res = app
        .clone()
        .oneshot(post_json("/api/daemons/select", r#"{"id":"beta"}"#)?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let switched: DaemonListDto = read_json(res).await?;
    assert_eq!(switched.active_id, "beta");

    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s)
                if s.daemon_id == "beta"
                    && s.daemon_connected
                    && s.projects.iter().any(|p| p.name == "beta-node")
        )
    })
    .await?;

    // RPCs now target beta (which has zero cron jobs, unlike alpha).
    let res = app.clone().oneshot(get_authed("/api/crons")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let beta_crons: CronOverviewDto = read_json(res).await?;
    assert!(beta_crons.jobs.is_empty());

    // Switch to offline node and observe graceful disconnected status.
    let res = app
        .clone()
        .oneshot(post_json("/api/daemons/select", r#"{"id":"offline"}"#)?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    sse.wait_for(|ev| matches!(ev, SseEvent::DaemonStatus { connected: false, .. }))
        .await?;

    hub.shutdown();
    Ok(())
}

const OPENCODE_TEST_SCRIPT: &str = r#"#!/bin/sh
if [ "$1" = "models" ]; then
  printf 'Loading models...\nopencode/big-pickle\nopenrouter/test-model\n'
  exit 0
fi
printf '%s' "$TRM_SESSION_TOKEN" > "${HOME}/oc-token.txt"
printf '%s' "$OPENCODE_CLI_CONFIG_CONTENT" > "${HOME}/oc-config.json"
stty -echo
printf '\033[2J\033[HOpenCode TUI ready\n┃  Build · Big Pickle OpenCode\n╹▀▀▀▀▀▀▀\n  tab agents  ctrl+p commands\n'
sleep 30
"#;

#[tokio::test]
async fn mob_s8_opencode_launch_models_and_structured_chat() -> TestResult {
    let mut daemon = DaemonGuard::start()?;
    let oc_bin = daemon.dir.path().join("bin/opencode");
    fs::write(&oc_bin, OPENCODE_TEST_SCRIPT)?;
    fs::set_permissions(&oc_bin, fs::Permissions::from_mode(0o755))?;

    let root = daemon.dir.path().join("oc-proj");
    fs::create_dir_all(&root)?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "oc-project".to_owned(),
            root: root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router(hub.clone(), SecurityConfig::new(OWNER)?);

    // 1. Models endpoint lists OpenCode models.
    let res = app
        .clone()
        .oneshot(get_authed("/api/agents/opencode/models")?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let models: Vec<AgentModelDto> = read_json(res).await?;
    assert!(models.iter().any(|m| m.id == "opencode/big-pickle"));

    // 2. Unsupported OpenCode TUI options (plan mode, model, effort) return 400.
    for body in [
        format!(
            r#"{{"project":{},"agent":"opencode","permission":"plan"}}"#,
            project.id.0
        ),
        format!(
            r#"{{"project":{},"agent":"opencode","model":"opencode/big-pickle"}}"#,
            project.id.0
        ),
        format!(
            r#"{{"project":{},"agent":"opencode","effort":"high"}}"#,
            project.id.0
        ),
    ] {
        let res = app
            .clone()
            .oneshot(post_json("/api/agents/launch", body)?)
            .await?;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    // 3. Valid OpenCode launch succeeds and injects plugin config with `transcriptDir`.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/agents/launch",
            format!(
                r#"{{"project":{},"agent":"opencode","name":"oc-chat","permission":"auto"}}"#,
                project.id.0
            ),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::CREATED);
    let launched: LaunchAgentResponse = read_json(res).await?;

    let oc_token = wait_for_file(&daemon.dir.path().join("oc-token.txt")).await?;
    let oc_cfg = wait_for_file(&daemon.dir.path().join("oc-config.json")).await?;
    assert!(
        oc_cfg.contains("transcriptDir"),
        "expected transcriptDir in OPENCODE_CLI_CONFIG_CONTENT, got: {oc_cfg}"
    );

    let sse_res = app.clone().oneshot(get_authed("/api/events")?).await?;
    let mut sse = SseReader::new(sse_res.into_body());
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::Snapshot(s)
                if s.daemon_connected && s.panes.iter().any(|p| p.id == launched.pane.id)
        )
    })
    .await?;

    // Before a transcript exists, chat degrades cleanly to fallback_screen.
    let res = app
        .clone()
        .oneshot(get_authed(&format!("/api/panes/{}/chat", launched.pane.id))?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let fallback: PaneChatDto = read_json(res).await?;
    assert!(fallback.entries.is_empty());
    assert!(fallback.fallback_screen.is_some());

    // 4. Write an OpenCode plugin transcript (with malformed line + multipart tools) and
    //    register its session_id via AgentSession.
    let oc_dir = daemon.dir.path().join("state/opencode-transcripts");
    fs::create_dir_all(&oc_dir)?;
    fs::write(
        oc_dir.join("oc-sess-42.jsonl"),
        concat!(
            "{corrupt json line\n",
            r#"{"role":"user","parts":[{"type":"text","text":"Audit routes"}]}"#, "\n",
            r#"{"info":{"role":"assistant"},"parts":[{"type":"tool","tool":"grep","state":{"status":"completed","input":{"pattern":"api"}}},{"type":"text","text":"All routes look clean."}]}"#, "\n",
        ),
    )?;
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::AgentSession {
            session: SessionId(launched.pane.id),
            token: oc_token,
            session_id: "oc-sess-42".to_owned(),
        },
    )?;

    let res = app
        .clone()
        .oneshot(get_authed(&format!("/api/panes/{}/chat", launched.pane.id))?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let chat: PaneChatDto = read_json(res).await?;
    assert_eq!(chat.agent.as_deref(), Some("opencode"));
    assert!(chat.fallback_screen.is_none());
    assert_eq!(chat.entries.len(), 3);
    assert_eq!(chat.entries[0].role, "user");
    assert_eq!(chat.entries[0].text, "Audit routes");
    assert_eq!(chat.entries[1].role, "tool");
    assert_eq!(chat.entries[1].tool_name.as_deref(), Some("grep"));
    assert_eq!(chat.entries[2].role, "assistant");
    assert_eq!(chat.entries[2].text, "All routes look clean.");

    // 5. Restart daemon so the OpenCode pane is stopped; reading chat must still return its
    //    persisted transcript without restarting the pane.
    daemon.restart()?;
    let stopped_chat = wait_for_chat(&app, launched.pane.id, |c| c.entries.len() == 3).await?;
    assert_eq!(stopped_chat.agent.as_deref(), Some("opencode"));
    let panes = match daemon_rpc(&daemon.socket, &ClientMessage::ListPanes)? {
        ServerMessage::Panes { panes } => panes,
        other => return Err(format!("unexpected: {other:?}").into()),
    };
    let oc_pane = panes
        .iter()
        .find(|p| p.id.0 == launched.pane.id)
        .ok_or("opencode pane missing after restart")?;
    assert!(!oc_pane.running, "reading stopped OpenCode chat must not restart pane");

    hub.shutdown();
    Ok(())
}

#[tokio::test]
async fn mob_s5_web_push_subscription_lifecycle_minimal_payload_dedup_and_410_cleanup() -> TestResult
{
    use axum::{Router, body::Bytes, http::HeaderMap, routing::post};
    use base64ct::{Base64UrlUnpadded, Encoding as _};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use web_push_native::p256::SecretKey;

    // 1. Start a local mock Web Push server with `/ok` (201) and `/gone` (410).
    let client_secret = SecretKey::from_slice(&[42u8; 32])?;
    let client_auth = [11u8; 16];
    let p256dh = Base64UrlUnpadded::encode_string(&client_secret.public_key().to_sec1_bytes());
    let auth_b64 = Base64UrlUnpadded::encode_string(&client_auth);

    let received: Arc<Mutex<Vec<(String, PushPayload, serde_json::Value)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let received_ok = received.clone();
    let secret_for_handler = client_secret.clone();

    let mock_push = Router::new()
        .route(
            "/ok",
            post(move |headers: HeaderMap, body: Bytes| {
                let received = received_ok.clone();
                let sk = secret_for_handler.clone();
                async move {
                    let auth_hdr = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    let enc_hdr = headers
                        .get(header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if enc_hdr != "aes128gcm" || !auth_hdr.starts_with("vapid t=") {
                        return StatusCode::BAD_REQUEST;
                    }
                    let Ok(plain) = web_push_native::decrypt(body.to_vec(), &sk, &client_auth)
                    else {
                        return StatusCode::BAD_REQUEST;
                    };
                    let Ok(raw_json) = serde_json::from_slice::<serde_json::Value>(&plain) else {
                        return StatusCode::BAD_REQUEST;
                    };
                    let Ok(payload) = serde_json::from_value::<PushPayload>(raw_json.clone())
                    else {
                        return StatusCode::BAD_REQUEST;
                    };
                    received
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((auth_hdr, payload, raw_json));
                    StatusCode::CREATED
                }
            }),
        )
        .route("/gone", post(|| async { StatusCode::GONE }));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_push).await;
    });

    // 2. Start daemon with FEED_AGENT_SCRIPT (claude) and WEB_APPROVAL_CLAUDE_SCRIPT (agy slot used
    //    only to test waiting-approval transition cleanly via claude-like screen).
    let daemon = DaemonGuard::start_with_scripts(FEED_AGENT_SCRIPT, WEB_APPROVAL_CLAUDE_SCRIPT)?;
    let root = daemon.dir.path().join("push-proj");
    fs::create_dir_all(&root)?;
    let project = match daemon_rpc(
        &daemon.socket,
        &ClientMessage::CreateProject {
            name: "push-project".to_owned(),
            root: root.to_string_lossy().into_owned(),
        },
    )? {
        ServerMessage::ProjectCreated { project } => project,
        other => return Err(format!("unexpected: {other:?}").into()),
    };

    let state_dir = daemon.dir.path().join("web-push-state");
    fs::create_dir_all(&state_dir)?;
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700))?;
    let push_svc = PushService::load_dir_allow_local_http(&state_dir, OWNER)?;

    let hub = DaemonHub::start(daemon.socket.clone());
    let app = build_router_with_services(
        hub.clone(),
        SecurityConfig::new(OWNER)?,
        SnippetStores::in_memory(),
        push_svc.clone(),
    );

    // 3. Check config & subscription validation.
    let res = app.clone().oneshot(get_authed("/api/push/config")?).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let cfg: PushConfigDto = read_json(res).await?;
    assert!(cfg.enabled);
    assert!(!cfg.vapid_public_key.is_empty());
    assert_eq!(cfg.subscription_count, 0);

    // Bad key -> 400.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/push/subscribe",
            format!(r#"{{"endpoint":"http://{addr}/ok","p256dh":"bad","auth":"bad"}}"#),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Subscribe both `/ok` and `/gone`.
    let ok_ep = format!("http://{addr}/ok");
    let gone_ep = format!("http://{addr}/gone");
    for ep in [&ok_ep, &gone_ep] {
        let res = app
            .clone()
            .oneshot(post_json(
                "/api/push/subscribe",
                format!(r#"{{"endpoint":"{ep}","p256dh":"{p256dh}","auth":"{auth_b64}"}}"#),
            )?)
            .await?;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(push_svc.subscription_count(), 2);

    // Wait for daemon connection before launching agent.
    let sse_res = app.clone().oneshot(get_authed("/api/events")?).await?;
    let mut sse = SseReader::new(sse_res.into_body());
    sse.wait_for(|ev| matches!(ev, SseEvent::Snapshot(s) if s.daemon_connected))
        .await?;

    // 4. Launch FEED_AGENT_SCRIPT: Working -> WaitingShells (must NOT emit done push!) -> Idle (emits done push!).
    let launched: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(r#"{{"project":{},"agent":"claude","name":"feed-push"}}"#, project.id.0),
            )?)
            .await?,
    )
    .await?;

    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::AgentStatus { session, status, .. }
                if *session == launched.pane.id && status == "working"
        )
    })
    .await?;

    // Advance from Working -> WaitingShells.
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::PtyInput {
            session: SessionId(launched.pane.id),
            data: b"\n".to_vec(),
        },
    )?;
    sse.wait_for(|ev| {
        matches!(
            ev,
            SseEvent::AgentStatus { session, status, .. }
                if *session == launched.pane.id && status == "waiting-shells"
        )
    })
    .await?;
    // Advance from WaitingShells -> Idle (DoneAlert -> Web Push!).
    // Because the dispatcher processes events in order, receiving exactly 1 Done push proves
    // WaitingShells emitted zero notifications (no bare sleep race needed).
    daemon_send_and_sync(
        &daemon.socket,
        &ClientMessage::PtyInput {
            session: SessionId(launched.pane.id),
            data: b"\n".to_vec(),
        },
    )?;

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let count = received
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        if count >= 1 {
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for done Web Push delivery".into());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    {
        let items = received
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(items.len(), 1, "WaitingShells must never emit a push");
        let (auth_hdr, payload, raw_json) = &items[0];
        assert!(auth_hdr.contains(&cfg.vapid_public_key));
        assert_eq!(payload.kind, PushEventKind::Done);
        assert_eq!(payload.daemon_id, "local");
        assert_eq!(payload.session, launched.pane.id);
        assert_eq!(payload.project, "push-project");
        assert_eq!(payload.agent, "claude");
        // Verify minimal payload keys ONLY (no prompt/transcript/body/secret fields).
        let obj = raw_json.as_object().ok_or("payload must be JSON object")?;
        assert_eq!(obj.len(), 7);
        for key in ["kind", "daemon_id", "session", "project", "tab", "pane", "agent"] {
            assert!(obj.contains_key(key), "missing key {key}");
        }
    }

    // 5. Verify the 410 Gone subscription was automatically cleaned up!
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if push_svc.subscription_count() == 1 {
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for 410 Gone subscription cleanup".into());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 6. Launch an agent entering WaitingApproval and verify push arrives with minimal metadata.
    let appr: LaunchAgentResponse = read_json(
        app.clone()
            .oneshot(post_json(
                "/api/agents/launch",
                format!(r#"{{"project":{},"agent":"agy","name":"appr-push"}}"#, project.id.0),
            )?)
            .await?,
    )
    .await?;

    let deadline = Instant::now() + TIMEOUT;
    loop {
        let has_appr = received
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|(_, p, _)| {
                p.kind == PushEventKind::WaitingApproval && p.session == appr.pane.id
            });
        if has_appr {
            break;
        }
        if Instant::now() >= deadline {
            return Err("timed out waiting for WaitingApproval Web Push delivery".into());
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Verify no approval body/command ("git status") leaked into push payload.
    {
        let items = received
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, _, raw) = items
            .iter()
            .find(|(_, p, _)| p.kind == PushEventKind::WaitingApproval)
            .ok_or("missing WaitingApproval push")?;
        let text = raw.to_string();
        assert!(!text.contains("git status"));
        assert!(!text.contains("Bash command"));
    }

    // 7. Unsubscribe removes the remaining endpoint cleanly.
    let res = app
        .clone()
        .oneshot(post_json(
            "/api/push/unsubscribe",
            format!(r#"{{"endpoint":"{ok_ep}"}}"#),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(push_svc.subscription_count(), 0);

    mock_handle.abort();
    hub.shutdown();
    Ok(())
}
