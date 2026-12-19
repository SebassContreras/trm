//! Slice 0 window: shows the live state of the `wsl.exe` stdio connection to `trm-daemon`.

mod session;
mod transport;

use std::{
    env::{self, VarError},
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui_kit::{
    AppContext as _, Context, IntoElement, ParentElement as _, Render, Styled as _, TaskExt as _,
    Window, WindowOptions, div,
};
use session::{Phase, SessionStatus, SharedStatus};

const DAEMON_PATH_VAR: &str = "TRM_WSL_DAEMON";
const REFRESH: Duration = Duration::from_millis(250);

fn main() {
    let daemon_path = match env::var(DAEMON_PATH_VAR) {
        Ok(path) => path,
        Err(VarError::NotPresent) => "trm-daemon".to_owned(),
        Err(VarError::NotUnicode(_)) => {
            eprintln!("trm-ui: {DAEMON_PATH_VAR} is not valid unicode");
            std::process::exit(2);
        }
    };

    let status: SharedStatus = Arc::new(Mutex::new(SessionStatus::default()));
    session::spawn(daemon_path.clone(), Arc::clone(&status));

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
            cx.new(|cx| ProbeView::new(daemon_path, status, cx))
        })
        .detach_and_log_err(cx);
    });
}

struct ProbeView {
    daemon_path: String,
    status: SharedStatus,
}

impl ProbeView {
    fn new(daemon_path: String, status: SharedStatus, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            daemon_path,
            status,
        }
    }
}

impl Render for ProbeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let s = session::snapshot(&self.status);
        let phase = match s.phase {
            Phase::Connecting => "connecting",
            Phase::Connected => "connected",
            Phase::Failed => "FAILED",
        };
        let ms = |d: Duration| format!("{:.2} ms", d.as_secs_f64() * 1000.0);
        let secs = |t: Option<std::time::Instant>| {
            t.map_or_else(
                || "-".to_owned(),
                |t| format!("{} s", t.elapsed().as_secs()),
            )
        };

        let mut lines = vec![
            "trm — Slice 0 transport probe".to_owned(),
            format!("daemon: wsl.exe -e {} connect", self.daemon_path),
            format!("state: {phase}"),
            format!(
                "daemon pid: {}",
                s.daemon_pid
                    .map_or_else(|| "-".to_owned(), |p| p.to_string())
            ),
            format!(
                "handshake: {}",
                s.handshake.map_or_else(|| "-".to_owned(), ms)
            ),
            format!("connected for: {}", secs(s.connected_at)),
            format!("pings ok: {}", s.pings),
            format!(
                "last rtt: {}",
                s.last_rtt.map_or_else(|| "-".to_owned(), ms)
            ),
            format!("max rtt: {}", ms(s.max_rtt)),
            format!("since last reply: {}", secs(s.last_reply_at)),
        ];
        if let Some(failure) = s.failure {
            lines.push(format!("error: {failure}"));
        }

        lines.into_iter().fold(
            div().size_full().flex().flex_col().gap_1().p_4(),
            |col, line| col.child(line),
        )
    }
}
