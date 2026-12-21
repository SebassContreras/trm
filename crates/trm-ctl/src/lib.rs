//! Client side of `trm`: talk to the daemon socket and resolve pane selectors.
//! The only dependency on the rest of the workspace is the wire protocol.

use std::{
    io::BufReader,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use trm_proto::{
    ClientMessage, FrameError, PROTOCOL_VERSION, PaneInfo, ProjectInfo, ProtocolError,
    ServerMessage, SessionId, read_frame, write_frame,
};

#[derive(Debug, thiserror::Error)]
pub enum CtlError {
    #[error("cannot reach the trm daemon at {path}: {source} (is trm running?)")]
    Unreachable {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("connection to the daemon failed: {0}")]
    Frame(#[from] FrameError),
    #[error("the daemon closed the connection")]
    Closed,
    #[error("daemon error: {0}")]
    Daemon(#[from] ProtocolError),
    #[error("unexpected answer from the daemon: {0}")]
    Unexpected(String),
    #[error("no pane matches {0:?}")]
    NotFound(String),
    #[error("{selector:?} matches several panes ({candidates}); use a numeric id or project/name")]
    Ambiguous {
        selector: String,
        candidates: String,
    },
    #[error("{0}")]
    Usage(String),
    #[error("timed out")]
    Timeout,
}

impl CtlError {
    /// Stable process exit code, documented in `trm --help`.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) => 2,
            Self::NotFound(_) => 3,
            Self::Timeout => 4,
            _ => 1,
        }
    }
}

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

pub struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_ping: u64,
}

impl Conn {
    pub fn open(socket: &Path) -> Result<Self, CtlError> {
        let stream = UnixStream::connect(socket).map_err(|source| CtlError::Unreachable {
            path: socket.to_path_buf(),
            source,
        })?;
        let writer = stream.try_clone().map_err(|source| CtlError::Unreachable {
            path: socket.to_path_buf(),
            source,
        })?;
        let mut conn = Self {
            reader: BufReader::new(stream),
            writer,
            next_ping: 1,
        };
        conn.send(&ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        })?;
        match conn.recv()? {
            ServerMessage::Hello { .. } => Ok(conn),
            ServerMessage::Error(e) => Err(e.into()),
            other => Err(CtlError::Unexpected(format!("{other:?}"))),
        }
    }

    pub fn send(&mut self, message: &ClientMessage) -> Result<(), CtlError> {
        Ok(write_frame(&mut self.writer, message)?)
    }

    pub fn recv(&mut self) -> Result<ServerMessage, CtlError> {
        read_frame::<ServerMessage, _>(&mut self.reader)?.ok_or(CtlError::Closed)
    }

    /// Sends `request` and returns the first answer that is not live pane traffic.
    pub fn call(&mut self, request: &ClientMessage) -> Result<ServerMessage, CtlError> {
        self.send(request)?;
        loop {
            match self.recv()? {
                ServerMessage::PtyOutput { .. }
                | ServerMessage::Snapshot { .. }
                | ServerMessage::SessionExited { .. } => {}
                ServerMessage::Error(e) => return Err(e.into()),
                answer => return Ok(answer),
            }
        }
    }

    /// Waits until the daemon has processed everything sent so far and reports the first error
    /// it raised on the way (input is fire-and-forget on the wire).
    pub fn flush(&mut self) -> Result<(), CtlError> {
        let seq = self.next_ping;
        self.next_ping += 1;
        self.send(&ClientMessage::Ping { seq })?;
        loop {
            match self.recv()? {
                ServerMessage::Pong { seq: got } if got == seq => return Ok(()),
                ServerMessage::Error(e) => return Err(e.into()),
                _ => {}
            }
        }
    }

    pub fn panes(&mut self) -> Result<Vec<Located>, CtlError> {
        let projects = match self.call(&ClientMessage::ListProjects)? {
            ServerMessage::Projects { projects } => projects,
            other => return Err(CtlError::Unexpected(format!("{other:?}"))),
        };
        let tabs = match self.call(&ClientMessage::ListTabs)? {
            ServerMessage::Tabs { tabs } => tabs,
            other => return Err(CtlError::Unexpected(format!("{other:?}"))),
        };
        let panes = match self.call(&ClientMessage::ListPanes)? {
            ServerMessage::Panes { panes } => panes,
            other => return Err(CtlError::Unexpected(format!("{other:?}"))),
        };
        Ok(panes
            .into_iter()
            .map(|pane| {
                let project = tabs
                    .iter()
                    .find(|tab| tab.id == pane.tab)
                    .and_then(|tab| projects.iter().find(|p| p.id == tab.project))
                    .cloned();
                Located { pane, project }
            })
            .collect())
    }

    /// The pane a selector names.
    pub fn resolve(&mut self, selector: &str) -> Result<Located, CtlError> {
        let all = self.panes()?;
        pick(&all, selector, &std::env::var("TRM_PANE_ID").ok()).cloned()
    }
}

/// A pane together with the project that owns it.
#[derive(Debug, Clone)]
pub struct Located {
    pub pane: PaneInfo,
    pub project: Option<ProjectInfo>,
}

impl Located {
    pub fn project_name(&self) -> &str {
        self.project.as_ref().map_or("", |p| p.name.as_str())
    }
}

/// Resolves `@self`, a numeric id, `name` or `project/name` among `all`.
pub fn pick<'a>(
    all: &'a [Located],
    selector: &str,
    own_id: &Option<String>,
) -> Result<&'a Located, CtlError> {
    let by_id = |id: u64| all.iter().find(|l| l.pane.id == SessionId(id));
    if selector == "@self" {
        let id = own_id
            .as_deref()
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| CtlError::Usage("@self only works inside a trm pane".to_owned()))?;
        return by_id(id).ok_or_else(|| CtlError::NotFound(selector.to_owned()));
    }
    if let Ok(id) = selector.parse::<u64>() {
        return by_id(id).ok_or_else(|| CtlError::NotFound(selector.to_owned()));
    }
    let matches: Vec<&Located> = match selector.split_once('/') {
        Some((project, name)) => all
            .iter()
            .filter(|l| l.project_name() == project && l.pane.name == name)
            .collect(),
        None => all.iter().filter(|l| l.pane.name == selector).collect(),
    };
    match matches.as_slice() {
        [] => Err(CtlError::NotFound(selector.to_owned())),
        [one] => Ok(one),
        many => Err(CtlError::Ambiguous {
            selector: selector.to_owned(),
            candidates: many
                .iter()
                .map(|l| format!("{} = {}/{}", l.pane.id.0, l.project_name(), l.pane.name))
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// Expands `\n \r \t \e \\ \xHH` so scripts can send control keys with `--raw`.
pub fn unescape(text: &str) -> Result<Vec<u8>, CtlError> {
    let bad = |what: &str| CtlError::Usage(format!("bad escape in --raw text: {what}"));
    let mut out = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('n') => out.push(b'\n'),
            Some('r') => out.push(b'\r'),
            Some('t') => out.push(b'\t'),
            Some('e') => out.push(0x1b),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                let byte = Some(&hex)
                    .filter(|h| h.len() == 2)
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| bad(&format!("\\x{hex}")))?;
                out.push(byte);
            }
            Some(other) => return Err(bad(&format!("\\{other}"))),
            None => return Err(bad("trailing backslash")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use trm_proto::{ProjectId, TabId};

    use super::*;

    fn located(id: u64, name: &str, project: &str) -> Located {
        Located {
            pane: PaneInfo {
                id: SessionId(id),
                tab: TabId(1),
                name: name.to_owned(),
                running: true,
                pinned_cells: None,
            },
            project: Some(ProjectInfo {
                id: ProjectId(1),
                name: project.to_owned(),
                root: "/".to_owned(),
            }),
        }
    }

    fn found(selector: &str, own: Option<&str>) -> Result<u64, CtlError> {
        let all = [
            located(1, "shell", "a"),
            located(2, "shell", "b"),
            located(3, "build", "a"),
        ];
        pick(&all, selector, &own.map(str::to_owned)).map(|l| l.pane.id.0)
    }

    #[test]
    fn selectors_resolve_by_id_name_project_and_self() -> Result<(), CtlError> {
        assert_eq!(found("2", None)?, 2);
        assert_eq!(found("build", None)?, 3);
        assert_eq!(found("b/shell", None)?, 2);
        assert_eq!(found("@self", Some("3"))?, 3);
        Ok(())
    }

    #[test]
    fn bad_selectors_are_typed_errors() {
        assert!(matches!(found("9", None), Err(CtlError::NotFound(_))));
        assert!(matches!(found("nope", None), Err(CtlError::NotFound(_))));
        assert!(matches!(
            found("shell", None),
            Err(CtlError::Ambiguous { .. })
        ));
        assert!(matches!(found("@self", None), Err(CtlError::Usage(_))));
        assert_eq!(CtlError::NotFound(String::new()).exit_code(), 3);
        assert_eq!(CtlError::Timeout.exit_code(), 4);
    }

    #[test]
    fn raw_escapes_expand() -> Result<(), CtlError> {
        assert_eq!(unescape("a\\n\\x03\\e[A\\\\")?, b"a\n\x03\x1b[A\\");
        assert!(unescape("\\q").is_err());
        assert!(unescape("\\x4").is_err());
        assert!(unescape("end\\").is_err());
        Ok(())
    }
}
