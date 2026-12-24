//! The connection to the daemon: one way to send, and one way to ask.

use std::{
    io::BufReader,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use trm_proto::{ClientMessage, PROTOCOL_VERSION, ServerMessage, read_frame, write_frame};

use crate::CtlError;

/// Where the daemon listens: `--socket`, else `$TRM_SOCKET` (set inside every pane), else the
/// default location.
pub fn socket_path(flag: Option<PathBuf>) -> Result<PathBuf, CtlError> {
    if let Some(path) = flag {
        return Ok(path);
    }
    if let Some(path) = std::env::var_os("TRM_SOCKET").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME")
        .ok_or_else(|| CtlError::Usage("HOME is not set; pass --socket".to_owned()))?;
    Ok(PathBuf::from(home).join(".local/state/trm/daemon.sock"))
}

/// What [`Conn::request`] takes from the answer: `answer!(ServerMessage::Tabs { tabs } => tabs)`.
#[macro_export]
macro_rules! answer {
    ($expected:pat => $value:expr) => {
        |message| match message {
            $expected => Ok($value),
            other => Err(Box::new(other)),
        }
    };
}

pub struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Conn {
    /// Connects to the socket of `--socket` or the default one.
    pub fn connect(flag: Option<PathBuf>) -> Result<Self, CtlError> {
        Self::open(&socket_path(flag)?)
    }

    pub fn open(socket: &Path) -> Result<Self, CtlError> {
        let unreachable = |source| CtlError::Unreachable {
            path: socket.to_path_buf(),
            source,
        };
        let stream = UnixStream::connect(socket).map_err(unreachable)?;
        let writer = stream.try_clone().map_err(unreachable)?;
        let mut conn = Self {
            reader: BufReader::new(stream),
            writer,
        };
        conn.request(
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
            answer!(ServerMessage::Hello { .. } => ()),
        )?;
        Ok(conn)
    }

    pub fn send(&mut self, message: &ClientMessage) -> Result<(), CtlError> {
        Ok(write_frame(&mut self.writer, message)?)
    }

    pub fn recv(&mut self) -> Result<ServerMessage, CtlError> {
        read_frame::<ServerMessage, _>(&mut self.reader)?.ok_or(CtlError::Closed)
    }

    /// Sends `message` and returns what `expected` (see [`answer!`]) takes from its answer.
    pub fn request<T>(
        &mut self,
        message: &ClientMessage,
        expected: impl Fn(ServerMessage) -> Result<T, Box<ServerMessage>>,
    ) -> Result<T, CtlError> {
        self.send(message)?;
        loop {
            let received = match self.recv()? {
                ServerMessage::Error(e) => return Err(e.into()),
                received => received,
            };
            match expected(received) {
                Ok(value) => return Ok(value),
                Err(other) if is_news(&other) => {}
                Err(other) => return Err(CtlError::Unexpected(format!("{other:?}"))),
            }
        }
    }

    /// Waits until the daemon has processed everything sent so far and reports the first error
    /// it raised on the way (input is fire-and-forget on the wire).
    pub fn flush(&mut self) -> Result<(), CtlError> {
        self.request(
            &ClientMessage::Ping { seq: 0 },
            answer!(ServerMessage::Pong { .. } => ()),
        )
    }
}

/// What the daemon sends without being asked, so it can arrive between a request and its answer.
fn is_news(message: &ServerMessage) -> bool {
    matches!(
        message,
        ServerMessage::PtyOutput { .. }
            | ServerMessage::Snapshot { .. }
            | ServerMessage::SessionExited { .. }
            | ServerMessage::LaunchFailed { .. }
            | ServerMessage::AgentStatus { .. }
            | ServerMessage::AgentStatusLineChanged { .. }
            | ServerMessage::AgentUsage { .. }
            | ServerMessage::PaneGitChanged { .. }
            | ServerMessage::ProcessesSurvived { .. }
            | ServerMessage::FsChanged { .. }
    )
}

#[cfg(test)]
mod tests {
    use trm_proto::{AgentKind, AgentStatus, FrameError, SessionId};

    use super::*;

    /// The daemon tells a connection about its panes at any moment, also between a request and
    /// its answer.
    #[test]
    fn news_that_arrive_before_an_answer_are_not_the_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let session = SessionId(1);
        let news = [
            ServerMessage::AgentStatus {
                session,
                agent: AgentKind::Claude,
                status: AgentStatus::Working,
            },
            ServerMessage::PaneGitChanged { session, git: None },
            ServerMessage::ProcessesSurvived { processes: vec![] },
        ];
        let hello = ServerMessage::Hello {
            version: PROTOCOL_VERSION,
            daemon_pid: 1,
        };
        let answers = [
            ServerMessage::Projects { projects: vec![] },
            ServerMessage::Tabs { tabs: vec![] },
            ServerMessage::Panes { panes: vec![] },
        ];
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let daemon = std::thread::spawn(move || -> Result<(), FrameError> {
            let (mut stream, _) = listener.accept()?;
            read_frame::<ClientMessage, _>(&mut stream)?;
            write_frame(&mut stream, &hello)?;
            for answer in answers {
                read_frame::<ClientMessage, _>(&mut stream)?;
                for message in news.iter().chain([&answer]) {
                    write_frame(&mut stream, message)?;
                }
            }
            Ok(())
        });
        assert!(Conn::open(&socket)?.workspace()?.panes.is_empty());
        daemon.join().map_err(|_| "the fake daemon panicked")??;
        Ok(())
    }
}
