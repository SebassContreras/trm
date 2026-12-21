//! Child-process stdio transport: `wsl.exe -e <trm-daemon> connect` with redirected pipes.
//! No pseudo-console is involved; the pipes carry `trm-proto` frames only.

use std::{
    io::{self, Read},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio},
};

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("cannot start wsl.exe: {0}")]
    Spawn(io::Error),
    #[error("wsl.exe was started without its {0} pipe")]
    MissingPipe(&'static str),
}

/// A running `wsl.exe -e trm-daemon connect`. Dropping the guard stops the child, which
/// closes the pipes; the daemon and its shells keep running.
pub struct StdioTransport {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub guard: ChildGuard,
}

pub struct ChildGuard {
    child: Child,
    stderr: ChildStderr,
}

impl StdioTransport {
    /// `daemon_path` is the path of `trm-daemon` as seen from inside WSL:
    /// `wsl.exe -e` does not run a login shell, so `PATH` lookups cannot be relied on.
    /// `socket` selects a daemon other than the default one.
    pub fn spawn_wsl(daemon_path: &str, socket: Option<&str>) -> Result<Self, TransportError> {
        let mut command = Command::new("wsl.exe");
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        no_console_window(&mut command);

        let mut child = command.spawn().map_err(TransportError::Spawn)?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let mut guard_less = child;
            let _ = guard_less.kill();
            let _ = guard_less.wait();
            return Err(TransportError::MissingPipe("stdin/stdout/stderr"));
        };
        Ok(Self {
            stdin,
            stdout,
            guard: ChildGuard { child, stderr },
        })
    }
}

impl ChildGuard {
    /// Stops the child and returns whatever it wrote to stderr, for diagnostics.
    /// `wsl.exe` prints its own errors as UTF-16, so NUL bytes are dropped.
    pub fn stop_and_collect_stderr(&mut self) -> String {
        let kill = self.child.kill();
        let wait = self.child.wait();
        let mut raw = Vec::new();
        let read = self.stderr.read_to_end(&mut raw);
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
        if let Err(e) = read {
            notes.push(format!("stderr unreadable: {e}"));
        }
        notes.retain(|n| !n.is_empty());
        notes.join("; ")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Closing the UI must not leave a wsl.exe behind. The daemon itself keeps running.
        let _ = self.child.kill();
        let _ = self.child.wait();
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
