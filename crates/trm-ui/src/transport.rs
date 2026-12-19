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

pub struct StdioTransport {
    child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    stderr: ChildStderr,
}

impl StdioTransport {
    /// `daemon_path` is the path of `trm-daemon` as seen from inside WSL:
    /// `wsl.exe -e` does not run a login shell, so `PATH` lookups cannot be relied on.
    pub fn spawn_wsl(daemon_path: &str) -> Result<Self, TransportError> {
        let mut command = Command::new("wsl.exe");
        command
            .args(["-e", daemon_path, "connect"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        no_console_window(&mut command);

        let mut child = command.spawn().map_err(TransportError::Spawn)?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TransportError::MissingPipe("stdin/stdout/stderr"));
        };
        Ok(Self {
            child,
            stdin,
            stdout,
            stderr,
        })
    }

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
        let mut notes = Vec::new();
        if let Err(e) = kill {
            notes.push(format!("kill failed: {e}"));
        }
        if let Err(e) = wait {
            notes.push(format!("wait failed: {e}"));
        }
        if let Err(e) = read {
            notes.push(format!("stderr unreadable: {e}"));
        }
        notes.insert(0, text.trim().to_owned());
        notes.retain(|n| !n.is_empty());
        notes.join("; ")
    }
}

impl Drop for StdioTransport {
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
