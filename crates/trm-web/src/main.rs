//! `trm-web`: private Unix-socket HTTP/SSE server behind `tailscale serve`.

use std::{env, path::PathBuf, process::ExitCode};

use clap::Parser;
use trm_web::{
    daemon::{DaemonHub, load_configured_targets},
    push::PushService,
    security::SecurityConfig,
    server::{bind_private_unix_socket, build_router_with_services},
    snippets::SnippetStores,
};

#[derive(Parser)]
#[command(
    name = "trm-web",
    about = "Private Unix-socket HTTP/SSE server and mobile PWA for trm behind tailscale serve."
)]
struct Args {
    /// Expected Tailscale-User-Login of the owner (or set TRM_WEB_OWNER).
    #[arg(long)]
    owner: Option<String>,
    /// Private Unix socket path to listen on (0600 inside a 0700 dir; or set TRM_WEB_SOCKET).
    #[arg(long)]
    listen: Option<PathBuf>,
    /// Unix socket path of trm-daemon (or set TRM_SOCKET).
    #[arg(long)]
    daemon: Option<PathBuf>,
}

/// Matches `trm-daemon`'s default state directory (`$HOME/.local/state/trm`).
fn default_state_dir() -> Result<PathBuf, &'static str> {
    let home = env::var_os("HOME").filter(|v| !v.is_empty()).ok_or(
        "HOME is not set; pass --listen and --daemon explicitly",
    )?;
    Ok(PathBuf::from(home).join(".local/state/trm"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            eprintln!("trm-web: failed to listen for Ctrl+C: {e}");
            std::future::pending::<()>().await;
        }
    };
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                let _ = sig.recv().await;
            }
            Err(e) => {
                eprintln!("trm-web: failed to listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let owner = args
        .owner
        .or_else(|| env::var("TRM_WEB_OWNER").ok())
        .unwrap_or_default();
    let security = match SecurityConfig::new(owner.clone()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("trm-web: {e} (pass --owner or set TRM_WEB_OWNER)");
            return ExitCode::from(2);
        }
    };

    let env_listen = env::var_os("TRM_WEB_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let env_daemon = env::var_os("TRM_SOCKET")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);

    let listen_path = match args.listen.or(env_listen) {
        Some(p) => p,
        None => match default_state_dir() {
            Ok(dir) => dir.join("web.sock"),
            Err(e) => {
                eprintln!("trm-web: {e}");
                return ExitCode::from(2);
            }
        },
    };
    let daemon_path = match args.daemon.or(env_daemon) {
        Some(p) => p,
        None => match default_state_dir() {
            Ok(dir) => dir.join("daemon.sock"),
            Err(e) => {
                eprintln!("trm-web: {e}");
                return ExitCode::from(2);
            }
        },
    };

    let bound = match bind_private_unix_socket(&listen_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("trm-web: cannot bind {}: {e}", listen_path.display());
            return ExitCode::FAILURE;
        }
    };

    let state_dir = listen_path.parent().filter(|p| !p.as_os_str().is_empty());
    let snippets = match state_dir {
        Some(dir) => SnippetStores::load_dir(dir),
        None => SnippetStores::in_memory(),
    };
    let push = match state_dir {
        Some(dir) => match PushService::load_dir(dir, &owner) {
            Ok(svc) => svc,
            Err(e) => {
                eprintln!("trm-web: Web Push disabled because push state failed to load: {e}");
                PushService::disabled()
            }
        },
        None => PushService::disabled(),
    };
    let targets = load_configured_targets(daemon_path.clone(), state_dir);
    let hub = DaemonHub::start_with_targets(targets);
    let app = build_router_with_services(hub.clone(), security, snippets, push);

    eprintln!(
        "trm-web: listening on unix:{} (daemon: {})",
        listen_path.display(),
        daemon_path.display()
    );

    let result = axum::serve(bound.listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            hub.shutdown();
        })
        .await;

    let _ = std::fs::remove_file(&listen_path);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trm-web: server error: {e}");
            ExitCode::FAILURE
        }
    }
}
