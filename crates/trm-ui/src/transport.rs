//! Child-process stdio transports (`wsl.exe` / `ssh.exe` running `trm-daemon connect`)
//! with redirected pipes. No pseudo-console is involved; the pipes carry `trm-proto` frames only.

use std::{
    io::{self, Read},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc::channel},
    thread,
    time::Duration,
};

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
    #[error("invalid remote WSL argument {value:?}: {reason}")]
    InvalidRemoteArg { value: String, reason: &'static str },
}

/// High-level category for SSH transport failures reported on stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshFailureKind {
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
        if lower.contains("host key verification failed")
            || lower.contains("remote host identification has changed")
            || lower.contains("no matching host key")
            || lower.contains("offending")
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
    pub fn hint(self, host: &str) -> Option<String> {
        match self {
            Self::HostKey => Some(format!(
                "host key rejected; run `ssh {host}` once in a terminal to verify and accept it"
            )),
            Self::Auth => Some(format!(
                "SSH authentication failed; verify your key is loaded in ssh-agent for `{host}`"
            )),
            Self::DaemonNotFound => Some(
                "remote `trm-daemon` was not found; check the Daemon binary path in the Daemons panel"
                    .to_owned(),
            ),
            Self::Unreachable => Some(format!(
                "could not reach `{host}`; check network connectivity and ~/.ssh/config"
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

    /// Spawns `ssh.exe` (or `wsl.exe -e ssh` when `via_wsl` is true) to bridge stdio to a remote
    /// `trm-daemon connect`.
    /// When `wsl_distro` is `Some`, invokes `wsl.exe -d <distro> -e <daemon_path> connect`
    /// for remote Windows SSH servers running WSL2.
    /// Relies on OpenSSH config (`~/.ssh/config`), keys, and agent.
    pub fn spawn_ssh(
        host: &str,
        wsl_distro: Option<&str>,
        via_wsl: bool,
        daemon_path: &str,
        socket: Option<&str>,
    ) -> Result<Self, TransportError> {
        let args = build_ssh_args(host, wsl_distro, daemon_path, socket)?;
        if via_wsl {
            let mut command = Command::new("wsl.exe");
            command.args(["-e", "ssh"]).args(args);
            spawn_command("wsl.exe", command)
        } else {
            let mut command = Command::new("ssh.exe");
            command.args(args);
            spawn_command("ssh.exe", command)
        }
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
    host: &str,
    wsl_distro: Option<&str>,
    daemon_path: &str,
    socket: Option<&str>,
) -> Result<Vec<String>, TransportError> {
    validate_ssh_host(host)?;
    let remote = match wsl_distro.filter(|d| !d.is_empty()) {
        Some(distro) => build_ssh_wsl_remote_command(distro, daemon_path, socket)?,
        None => build_ssh_remote_command(daemon_path, socket),
    };
    Ok(vec![
        "-T".to_owned(),
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "StrictHostKeyChecking=yes".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=15".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
        "--".to_owned(),
        host.to_owned(),
        remote,
    ])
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

    #[test]
    fn ssh_args_reject_unsafe_hosts() {
        assert!(build_ssh_args("", None, "trm-daemon", None).is_err());
        assert!(build_ssh_args("-oProxyCommand=id", None, "trm-daemon", None).is_err());
        assert!(build_ssh_args("user@host extra", None, "trm-daemon", None).is_err());
        assert!(build_ssh_args("host\nline", None, "trm-daemon", None).is_err());

        let args = build_ssh_args("dev-server", None, "trm-daemon", None);
        assert!(args.is_ok());
        if let Ok(args) = args {
            assert!(args.contains(&"-T".to_owned()));
            assert!(args.contains(&"BatchMode=yes".to_owned()));
            assert!(args.contains(&"StrictHostKeyChecking=yes".to_owned()));
            assert!(args.contains(&"ServerAliveInterval=15".to_owned()));
            assert!(args.contains(&"ServerAliveCountMax=3".to_owned()));
            assert!(args.contains(&"--".to_owned()));
            assert!(args.contains(&"dev-server".to_owned()));
        }

        let wsl_args = build_ssh_args("srv-des", Some("Debian"), "/usr/local/bin/trm-daemon", None);
        assert!(wsl_args.is_ok());
        if let Ok(args) = wsl_args {
            assert_eq!(
                args.last().map(String::as_str),
                Some("wsl.exe -d Debian -e /usr/local/bin/trm-daemon connect")
            );
        }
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
