//! Child-process stdio transports (`wsl.exe` / `ssh.exe` running `trm-daemon connect`)
//! with redirected pipes. No pseudo-console is involved; the pipes carry `trm-proto` frames only.

use std::{
    io::{self, Read},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc::channel},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::askpass::Answers;

/// How `ssh` proves who the user is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum SshAuth {
    /// The password of the account; it is kept apart from this configuration.
    Password,
    /// The keys and agent of OpenSSH on Windows, or of the one in WSL.
    Key { via_wsl: bool },
}

/// An SSH server and the account to use there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshServer {
    /// Address or, with a key, also an alias of `~/.ssh/config`.
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub auth: SshAuth,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("cannot start {program}: {source}")]
    Spawn {
        program: &'static str,
        source: io::Error,
    },
    #[error("{program} was started without its {pipe} pipe")]
    MissingPipe {
        program: &'static str,
        pipe: &'static str,
    },
    #[error("invalid SSH host {host:?}: {reason}")]
    InvalidHost { host: String, reason: &'static str },
    #[error("invalid SSH user {user:?}: {reason}")]
    InvalidUser { user: String, reason: &'static str },
    #[error("cannot find this program to answer ssh.exe: {0}")]
    Askpass(io::Error),
    #[error("invalid remote WSL argument {value:?}: {reason}")]
    InvalidRemoteArg { value: String, reason: &'static str },
}

/// High-level category for SSH transport failures reported on stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshFailureKind {
    /// The host shows another key than the one known for it.
    HostKeyChanged,
    HostKey,
    Auth,
    DaemonNotFound,
    Unreachable,
    Unknown,
}

impl SshFailureKind {
    /// Classifies OpenSSH / remote shell stderr text without modifying any host config.
    pub fn classify(stderr: &str) -> Self {
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("remote host identification has changed") || lower.contains("offending") {
            Self::HostKeyChanged
        } else if lower.contains("host key verification failed")
            || lower.contains("no matching host key")
        {
            Self::HostKey
        } else if lower.contains("permission denied")
            || lower.contains("authentication failed")
            || lower.contains("too many authentication failures")
            || lower.contains("no more authentication methods")
        {
            Self::Auth
        } else if lower.contains("command not found")
            || lower.contains("not found")
            || lower.contains("no such file or directory")
            || lower.contains("cannot execute")
        {
            Self::DaemonNotFound
        } else if lower.contains("connection refused")
            || lower.contains("could not resolve hostname")
            || lower.contains("connection timed out")
            || lower.contains("network is unreachable")
            || lower.contains("no route to host")
            || lower.contains("connection reset")
            || lower.contains("broken pipe")
        {
            Self::Unreachable
        } else {
            Self::Unknown
        }
    }

    /// Actionable hint shown to the user for SSH failures.
    pub fn hint(self, server: &SshServer) -> Option<String> {
        let host = &server.host;
        match self {
            Self::HostKeyChanged => Some(format!(
                "the key of `{host}` is not the one it had before; if that computer was reinstalled, run `ssh-keygen -R {host}` and connect again, otherwise do not trust it"
            )),
            Self::HostKey => Some(format!(
                "host key rejected; run `ssh {host}` once in a terminal to verify and accept it"
            )),
            Self::Auth => Some(match server.auth {
                SshAuth::Password => format!(
                    "`{host}` did not accept the user and password; edit this daemon to correct them, or use an SSH key if that server does not allow passwords"
                ),
                SshAuth::Key { .. } => format!(
                    "`{host}` did not accept your SSH key; check that it is authorized there and, if it has a passphrase, loaded in ssh-agent"
                ),
            }),
            Self::DaemonNotFound => Some(
                "remote `trm-daemon` was not found; check the Daemon binary path in the Daemons panel"
                    .to_owned(),
            ),
            Self::Unreachable => Some(format!(
                "could not reach `{host}`; check the address, that the computer is on, and that its SSH server runs and its firewall lets it through"
            )),
            Self::Unknown => None,
        }
    }
}

/// A running `wsl.exe` or `ssh.exe` child running `trm-daemon connect`.
/// Dropping the guard stops the child, which closes the pipes; the daemon and its shells keep running.
pub struct StdioTransport {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub guard: ChildGuard,
}

pub struct ChildGuard {
    child: Arc<Mutex<Child>>,
    /// Until it is collected.
    stderr: Option<ChildStderr>,
}

/// Ends the child from another thread, while its guard's owner is blocked reading from it.
#[derive(Clone)]
pub struct ChildKiller(Arc<Mutex<Child>>);

impl ChildKiller {
    pub fn kill(&self) {
        // It fails only if the child already ended.
        let _ = lock(&self.0).kill();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long to wait for the rest of a dead child's stderr.
const STDERR_LIMIT: Duration = Duration::from_secs(1);

/// What a dead child left in `stderr`. A helper that outlives it (the `ssh` of a `ProxyJump`)
/// keeps the pipe open, so its end may never come.
fn read_what_is_left(mut stderr: ChildStderr) -> Vec<u8> {
    let text = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&text);
    let (done, ended) = channel::<()>();
    thread::spawn(move || {
        let _done = done;
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = stderr.read(&mut chunk) {
            lock(&kept).extend_from_slice(&chunk[..n]);
        }
    });
    // Either the pipe ended or the time is up; both leave in `text` what there is.
    let _ = ended.recv_timeout(STDERR_LIMIT);
    std::mem::take(&mut *lock(&text))
}

impl StdioTransport {
    #[cfg(all(test, windows))]
    pub fn spawn_for_test(command: Command) -> Result<Self, TransportError> {
        spawn_command("cmd.exe", command)
    }

    /// Spawns `wsl.exe` targeting an optional specific distro.
    /// `daemon_path` is the path of `trm-daemon` as seen from inside WSL:
    /// `wsl.exe -e` does not run a login shell, so `PATH` lookups cannot be relied on.
    /// `socket` selects a daemon other than the default one.
    pub fn spawn_wsl_distro(
        distro: Option<&str>,
        daemon_path: &str,
        socket: Option<&str>,
    ) -> Result<Self, TransportError> {
        let command = build_wsl_command(distro, daemon_path, socket);
        spawn_command("wsl.exe", command)
    }

    /// Spawns `ssh.exe` (or `wsl.exe -e ssh` for the keys in WSL) to bridge stdio to a remote
    /// `trm-daemon connect`. `answers` is what `ssh.exe` gets when it asks something.
    /// When `wsl_distro` is `Some`, invokes `wsl.exe -d <distro> -e <daemon_path> connect`
    /// for remote Windows SSH servers running WSL2.
    pub fn spawn_ssh(
        server: &SshServer,
        answers: &Answers,
        wsl_distro: Option<&str>,
        daemon_path: &str,
        socket: Option<&str>,
    ) -> Result<Self, TransportError> {
        let args = build_ssh_args(server, wsl_distro, daemon_path, socket)?;
        if server.auth == (SshAuth::Key { via_wsl: true }) {
            let mut command = Command::new("wsl.exe");
            command.args(["-e", "ssh"]).args(args);
            spawn_command("wsl.exe", command)
        } else {
            let mut command = Command::new("ssh.exe");
            command.args(args);
            answers
                .attach(&mut command)
                .map_err(TransportError::Askpass)?;
            spawn_command("ssh.exe", command)
        }
    }
}

pub fn validate_ssh_server(server: &SshServer) -> Result<(), TransportError> {
    validate_ssh_host(&server.host)?;
    let invalid = |user: &str, reason| {
        Err(TransportError::InvalidUser {
            user: user.to_owned(),
            reason,
        })
    };
    match server.user.as_deref() {
        None if server.auth == SshAuth::Password => {
            invalid("", "signing in with a password needs a user")
        }
        Some(user) if user.is_empty() || user.starts_with('-') => {
            invalid(user, "it cannot be empty or start with '-'")
        }
        Some(user) if user.chars().any(|c| c.is_whitespace() || c.is_control()) => {
            invalid(user, "it cannot contain whitespace or control characters")
        }
        _ => Ok(()),
    }
}

pub fn validate_ssh_host(host: &str) -> Result<(), TransportError> {
    if host.is_empty() {
        return Err(TransportError::InvalidHost {
            host: host.to_owned(),
            reason: "host cannot be empty",
        });
    }
    if host.starts_with('-') {
        return Err(TransportError::InvalidHost {
            host: host.to_owned(),
            reason: "host cannot start with '-'",
        });
    }
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(TransportError::InvalidHost {
            host: host.to_owned(),
            reason: "host cannot contain whitespace or control characters",
        });
    }
    Ok(())
}

/// Validates an argument interpolated into a Windows `cmd.exe` remote command line.
/// Rejects shell metacharacters so `wsl.exe -d <distro> -e <daemon> connect` cannot be injected.
fn validate_cmd_arg(value: &str, allow_leading_dash: bool) -> Result<(), TransportError> {
    if value.is_empty() {
        return Err(TransportError::InvalidRemoteArg {
            value: value.to_owned(),
            reason: "value cannot be empty",
        });
    }
    if !allow_leading_dash && value.starts_with('-') {
        return Err(TransportError::InvalidRemoteArg {
            value: value.to_owned(),
            reason: "value cannot start with '-'",
        });
    }
    let is_safe = |c: char| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | ':' | '@' | '~')
    };
    if !value.chars().all(is_safe) {
        return Err(TransportError::InvalidRemoteArg {
            value: value.to_owned(),
            reason: "contains characters unsafe for remote cmd.exe",
        });
    }
    Ok(())
}

fn build_wsl_command(distro: Option<&str>, daemon_path: &str, socket: Option<&str>) -> Command {
    let mut command = Command::new("wsl.exe");
    if let Some(distro) = distro.filter(|d| !d.is_empty()) {
        command.args(["-d", distro]);
    }
    if daemon_path.contains('/') {
        command
            .args(["-e", daemon_path, "connect"])
            .args(socket.into_iter().flat_map(|path| ["--socket", path]));
    } else {
        // `wsl.exe -e` skips ~/.cargo/bin and ~/.local/bin; include them via POSIX sh.
        command
            .args([
                "-e",
                "sh",
                "-c",
                r#"PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH" exec "$@""#,
                "_",
                daemon_path,
                "connect",
            ])
            .args(socket.into_iter().flat_map(|path| ["--socket", path]));
    }
    command
}

fn build_ssh_args(
    server: &SshServer,
    wsl_distro: Option<&str>,
    daemon_path: &str,
    socket: Option<&str>,
) -> Result<Vec<String>, TransportError> {
    validate_ssh_server(server)?;
    let remote = match wsl_distro.filter(|d| !d.is_empty()) {
        Some(distro) => build_ssh_wsl_remote_command(distro, daemon_path, socket)?,
        None => build_ssh_remote_command(daemon_path, socket),
    };
    let mut args = vec!["-T".to_owned()];
    let options: &[&str] = match server.auth {
        SshAuth::Password => {
            // The password is for this server alone: `~/.ssh/config` could add a jump host that
            // would ask for its own and get this one.
            args.extend(["-F".to_owned(), "none".to_owned()]);
            &[
                "StrictHostKeyChecking=ask",
                "PubkeyAuthentication=no",
                "PreferredAuthentications=password,keyboard-interactive",
                "NumberOfPasswordPrompts=1",
            ]
        }
        SshAuth::Key { via_wsl: false } => &[
            "StrictHostKeyChecking=ask",
            "PasswordAuthentication=no",
            "KbdInteractiveAuthentication=no",
            "NumberOfPasswordPrompts=1",
        ],
        // The `ssh` in WSL cannot ask this program, so it must not ask at all.
        SshAuth::Key { via_wsl: true } => &["BatchMode=yes", "StrictHostKeyChecking=yes"],
    };
    for option in options
        .iter()
        .chain(&["ServerAliveInterval=15", "ServerAliveCountMax=3"])
    {
        args.extend(["-o".to_owned(), (*option).to_owned()]);
    }
    if let Some(user) = &server.user {
        args.extend(["-l".to_owned(), user.clone()]);
    }
    if let Some(port) = server.port {
        args.extend(["-p".to_owned(), port.to_string()]);
    }
    args.extend(["--".to_owned(), server.host.clone(), remote]);
    Ok(args)
}

/// Builds a `cmd.exe`-safe remote command targeting WSL2 on a Windows SSH server.
fn build_ssh_wsl_remote_command(
    distro: &str,
    daemon_path: &str,
    socket: Option<&str>,
) -> Result<String, TransportError> {
    validate_cmd_arg(distro, false)?;
    validate_cmd_arg(daemon_path, false)?;
    let mut cmd = format!("wsl.exe -d {distro} -e {daemon_path} connect");
    if let Some(path) = socket.filter(|s| !s.is_empty()) {
        validate_cmd_arg(path, false)?;
        cmd.push_str(" --socket ");
        cmd.push_str(path);
    }
    Ok(cmd)
}

/// Builds a POSIX-shell-safe remote command string for `ssh.exe`.
/// Non-interactive SSH shells often skip `~/.cargo/bin` and `~/.local/bin`, so add them
/// when `daemon_path` is a bare command name.
fn build_ssh_remote_command(daemon_path: &str, socket: Option<&str>) -> String {
    let mut parts = vec![shell_quote(daemon_path), "connect".to_owned()];
    if let Some(path) = socket.filter(|s| !s.is_empty()) {
        parts.push("--socket".to_owned());
        parts.push(shell_quote(path));
    }
    let exec_cmd = format!("exec {}", parts.join(" "));
    if daemon_path.contains('/') {
        exec_cmd
    } else {
        format!(r#"PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH" {exec_cmd}"#)
    }
}

/// Single-quotes a string for safe inclusion in a POSIX `sh` command line.
fn shell_quote(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_owned();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn spawn_command(program: &'static str, mut command: Command) -> Result<StdioTransport, TransportError> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    no_console_window(&mut command);

    let mut child = command
        .spawn()
        .map_err(|source| TransportError::Spawn { program, source })?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let mut guard_less = child;
        let _ = guard_less.kill();
        let _ = guard_less.wait();
        return Err(TransportError::MissingPipe {
            program,
            pipe: "stdin/stdout/stderr",
        });
    };
    Ok(StdioTransport {
        stdin,
        stdout,
        guard: ChildGuard {
            child: Arc::new(Mutex::new(child)),
            stderr: Some(stderr),
        },
    })
}

impl ChildGuard {
    pub fn killer(&self) -> ChildKiller {
        ChildKiller(Arc::clone(&self.child))
    }

    /// Stops the child and returns whatever it wrote to stderr, for diagnostics.
    /// `wsl.exe` prints its own errors as UTF-16, so NUL bytes are dropped.
    pub fn stop_and_collect_stderr(&mut self) -> String {
        let kill = lock(&self.child).kill();
        let wait = lock(&self.child).wait();
        let raw = self.stderr.take().map(read_what_is_left).unwrap_or_default();
        let text: String = String::from_utf8_lossy(&raw)
            .chars()
            .filter(|c| *c != '\0')
            .collect();
        let mut notes = vec![text.trim().to_owned()];
        if let Err(e) = kill {
            notes.push(format!("kill failed: {e}"));
        }
        if let Err(e) = wait {
            notes.push(format!("wait failed: {e}"));
        }
        notes.retain(|n| !n.is_empty());
        notes.join("; ")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Closing the UI must not leave a wsl.exe or ssh.exe behind. The daemon itself keeps running.
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(windows)]
fn no_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_console_window(_command: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_handles_special_chars() {
        assert_eq!(shell_quote("trm-daemon"), "'trm-daemon'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("$(id)"), "'$(id)'");
    }

    #[test]
    fn ssh_remote_command_quotes_args_and_handles_path() {
        assert_eq!(
            build_ssh_remote_command("trm-daemon", None),
            r#"PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH" exec 'trm-daemon' connect"#
        );
        assert_eq!(
            build_ssh_remote_command("/usr/local/bin/trm-daemon", Some("/tmp/my sock.sock")),
            "exec '/usr/local/bin/trm-daemon' connect --socket '/tmp/my sock.sock'"
        );
    }

    fn server(host: &str, auth: SshAuth) -> SshServer {
        SshServer {
            host: host.to_owned(),
            user: Some("ana".to_owned()),
            port: None,
            auth,
        }
    }

    #[test]
    fn ssh_args_reject_unsafe_hosts_and_users() {
        let key = SshAuth::Key { via_wsl: false };
        for host in ["", "-oProxyCommand=id", "host extra", "host\nline"] {
            assert!(build_ssh_args(&server(host, key), None, "trm-daemon", None).is_err());
        }
        for user in ["", "-oProxyCommand=id", "ana extra"] {
            let mut server = server("host", key);
            server.user = Some(user.to_owned());
            assert!(build_ssh_args(&server, None, "trm-daemon", None).is_err());
        }
        let mut nobody = server("host", SshAuth::Password);
        nobody.user = None;
        assert!(build_ssh_args(&nobody, None, "trm-daemon", None).is_err());
        nobody.auth = key;
        assert!(build_ssh_args(&nobody, None, "trm-daemon", None).is_ok());
    }

    #[test]
    fn ssh_args_follow_the_way_to_sign_in() -> Result<(), TransportError> {
        let args = |auth| build_ssh_args(&server("box", auth), None, "trm-daemon", None);

        let password = args(SshAuth::Password)?.join(" ");
        assert!(password.contains("-F none"));
        assert!(password.contains("PubkeyAuthentication=no"));
        assert!(password.contains("StrictHostKeyChecking=ask"));
        assert!(!password.contains("BatchMode"));

        let key = args(SshAuth::Key { via_wsl: false })?.join(" ");
        assert!(!key.contains("-F none"));
        assert!(key.contains("PasswordAuthentication=no"));
        assert!(key.contains("StrictHostKeyChecking=ask"));

        let wsl = args(SshAuth::Key { via_wsl: true })?.join(" ");
        assert!(wsl.contains("BatchMode=yes"));
        assert!(wsl.contains("StrictHostKeyChecking=yes"));

        let mut custom = server("box", SshAuth::Password);
        custom.port = Some(2222);
        let custom = build_ssh_args(&custom, Some("Debian"), "/usr/local/bin/trm-daemon", None)?;
        assert_eq!(
            custom[custom.len() - 7..],
            [
                "-l",
                "ana",
                "-p",
                "2222",
                "--",
                "box",
                "wsl.exe -d Debian -e /usr/local/bin/trm-daemon connect"
            ]
        );
        Ok(())
    }

    #[test]
    fn ssh_wsl_remote_command_rejects_cmd_metacharacters() {
        assert!(build_ssh_wsl_remote_command("Debian&calc", "trm-daemon", None).is_err());
        assert!(build_ssh_wsl_remote_command("Debian", "trm-daemon|id", None).is_err());
        assert!(build_ssh_wsl_remote_command("Debian", "trm-daemon", Some("%TEMP%\\s")).is_err());
        assert!(build_ssh_wsl_remote_command("Debian", "-flag", None).is_err());
        assert!(build_ssh_wsl_remote_command("Ubuntu-24.04", "/usr/local/bin/trm-daemon", Some("/tmp/trm.sock")).is_ok());
    }

    #[test]
    fn ssh_failure_kind_classifies_common_stderr() {
        assert_eq!(
            SshFailureKind::classify("Host key verification failed."),
            SshFailureKind::HostKey
        );
        assert_eq!(
            SshFailureKind::classify(
                "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed."
            ),
            SshFailureKind::HostKeyChanged
        );
        assert_eq!(
            SshFailureKind::classify("user@host: Permission denied (publickey)."),
            SshFailureKind::Auth
        );
        assert_eq!(
            SshFailureKind::classify("sh: 1: trm-daemon: not found"),
            SshFailureKind::DaemonNotFound
        );
        assert_eq!(
            SshFailureKind::classify("ssh: connect to host foo port 22: Connection refused"),
            SshFailureKind::Unreachable
        );
        assert_eq!(
            SshFailureKind::classify("some unexpected diagnostic"),
            SshFailureKind::Unknown
        );
    }
}
