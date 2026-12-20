//! OS-free, UI-free wire protocol shared by `trm-ui` and `trm-daemon`.
//!
//! A frame is a `u32` big-endian payload length followed by a `postcard`-encoded message.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Bumped on every incompatible wire change. Checked in the `Hello` handshake.
pub const PROTOCOL_VERSION: u16 = 4;

/// Largest accepted payload; larger frames are rejected before allocating.
pub const MAX_FRAME_LEN: u32 = 4 * 1024 * 1024;

/// Largest `PtyOutput` / `PtyInput` payload, so one pane cannot monopolize a connection.
pub const MAX_PTY_CHUNK: usize = 64 * 1024;

/// Largest `Snapshot` payload. Older scrollback is dropped to fit, never the visible screen.
pub const MAX_SNAPSHOT_LEN: usize = MAX_FRAME_LEN as usize - 4096;

/// Accepted terminal size range, in cells.
pub const MAX_TERMINAL_DIMENSION: u16 = 1000;

const HEADER_LEN: usize = 4;

/// Identifies one daemon-owned shell session; stable across client connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Must be the first message on every connection.
    Hello {
        version: u16,
    },
    Ping {
        seq: u64,
    },
    /// Asks which sessions are alive, so a restarted client can reattach instead of creating.
    ListSessions,
    /// Starts a shell on a new PTY of the given size and attaches this connection to it.
    CreateSession {
        cols: u16,
        rows: u16,
    },
    /// Subscribes to an existing session. The daemon answers `Attached`, then a `Snapshot` of
    /// the current terminal state, then live `PtyOutput` batches.
    Attach {
        session: SessionId,
    },
    /// Stops this connection's output for `session`. The shell keeps running.
    Detach {
        session: SessionId,
    },
    PtyInput {
        session: SessionId,
        data: Vec<u8>,
    },
    Resize {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    Hello {
        version: u16,
        daemon_pid: u32,
    },
    Pong {
        seq: u64,
    },
    /// The live sessions, in ascending id order.
    Sessions {
        sessions: Vec<SessionId>,
    },
    SessionCreated {
        session: SessionId,
    },
    Attached {
        session: SessionId,
    },
    /// One coalesced batch of shell output. `seq` increases by one per batch of a session.
    PtyOutput {
        session: SessionId,
        seq: u64,
        data: Vec<u8>,
    },
    /// The complete terminal state as a self-contained VT byte stream. The receiver resizes its
    /// emulator to `cols` x `rows`, resets it, feeds `data`, and then applies every following
    /// `PtyOutput`. `seq` is the last output batch included. Sent on attach and whenever the
    /// daemon dropped output because this client fell behind.
    Snapshot {
        session: SessionId,
        seq: u64,
        cols: u16,
        rows: u16,
        data: Vec<u8>,
    },
    /// The shell ended. `exit_code` is `None` when it was killed by a signal.
    SessionExited {
        session: SessionId,
        exit_code: Option<i32>,
    },
    Error(ProtocolError),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ProtocolError {
    #[error("protocol version mismatch: server speaks {server}, client speaks {client}")]
    VersionMismatch { server: u16, client: u16 },
    #[error("the first message on a connection must be Hello")]
    HandshakeRequired,
    #[error("unexpected message for the current connection state")]
    UnexpectedMessage,
    #[error("no such session: {session:?}")]
    UnknownSession { session: SessionId },
    #[error("invalid terminal size {cols}x{rows}")]
    InvalidSize { cols: u16, rows: u16 },
    #[error("could not start the shell: {reason}")]
    SessionStartFailed { reason: String },
    #[error("session {session:?} is no longer running")]
    SessionClosed { session: SessionId },
    #[error("PTY payload of {len} bytes exceeds the {MAX_PTY_CHUNK} byte limit")]
    PayloadTooLarge { len: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("I/O error while reading or writing a frame: {0}")]
    Io(#[from] io::Error),
    #[error("could not encode or decode the frame payload: {0}")]
    Codec(#[from] postcard::Error),
    #[error("frame of {len} bytes exceeds the {MAX_FRAME_LEN} byte limit")]
    TooLarge { len: u64 },
}

/// Writes one frame and flushes the writer.
pub fn write_frame<T: Serialize, W: Write>(writer: &mut W, message: &T) -> Result<(), FrameError> {
    let payload = postcard::to_allocvec(message)?;
    let len = u64::try_from(payload.len()).map_err(|_| FrameError::TooLarge { len: u64::MAX })?;
    let len32 = u32::try_from(len)
        .ok()
        .filter(|l| *l <= MAX_FRAME_LEN)
        .ok_or(FrameError::TooLarge { len })?;

    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&len32.to_be_bytes());
    frame.extend_from_slice(&payload);
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Reads one frame. Returns `Ok(None)` on a clean EOF at a frame boundary;
/// EOF in the middle of a frame is an `UnexpectedEof` error.
pub fn read_frame<T: DeserializeOwned, R: Read>(reader: &mut R) -> Result<Option<T>, FrameError> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }

    let len = u32::from_be_bytes(header);
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge {
            len: u64::from(len),
        });
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    Ok(Some(postcard::from_bytes(&payload)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_error(mut wire: &[u8]) -> FrameError {
        match read_frame::<ClientMessage, _>(&mut wire) {
            Err(err) => err,
            Ok(frame) => panic!("expected a frame error, got {frame:?}"),
        }
    }

    #[test]
    fn frames_round_trip_back_to_back() -> Result<(), FrameError> {
        let mut wire = Vec::new();
        write_frame(
            &mut wire,
            &ClientMessage::Hello {
                version: PROTOCOL_VERSION,
            },
        )?;
        write_frame(&mut wire, &ClientMessage::Ping { seq: 7 })?;

        let mut reader = wire.as_slice();
        assert_eq!(
            read_frame::<ClientMessage, _>(&mut reader)?,
            Some(ClientMessage::Hello {
                version: PROTOCOL_VERSION
            })
        );
        assert_eq!(
            read_frame::<ClientMessage, _>(&mut reader)?,
            Some(ClientMessage::Ping { seq: 7 })
        );
        assert_eq!(read_frame::<ClientMessage, _>(&mut reader)?, None);
        Ok(())
    }

    #[test]
    fn session_messages_round_trip() -> Result<(), FrameError> {
        let session = SessionId(9);
        let messages = [
            ClientMessage::CreateSession {
                cols: 120,
                rows: 40,
            },
            ClientMessage::ListSessions,
            ClientMessage::Attach { session },
            ClientMessage::Detach { session },
            ClientMessage::PtyInput {
                session,
                data: b"ls\r".to_vec(),
            },
            ClientMessage::Resize {
                session,
                cols: 80,
                rows: 24,
            },
        ];
        let mut wire = Vec::new();
        for message in &messages {
            write_frame(&mut wire, message)?;
        }
        let mut reader = wire.as_slice();
        for expected in messages {
            assert_eq!(read_frame::<ClientMessage, _>(&mut reader)?, Some(expected));
        }

        let outputs = [
            ServerMessage::PtyOutput {
                session,
                seq: 3,
                data: vec![0x1b, b'[', b'm', 0xff],
            },
            ServerMessage::Snapshot {
                session,
                seq: 3,
                cols: 80,
                rows: 24,
                data: b"\x1b[Hhi".to_vec(),
            },
        ];
        for output in outputs {
            let mut wire = Vec::new();
            write_frame(&mut wire, &output)?;
            assert_eq!(
                read_frame::<ServerMessage, _>(&mut wire.as_slice())?,
                Some(output)
            );
        }
        Ok(())
    }

    #[test]
    fn oversized_length_is_rejected_before_allocating() {
        let mut wire = (MAX_FRAME_LEN + 1).to_be_bytes().to_vec();
        wire.extend_from_slice(&[0; 8]);
        let err = read_error(&wire);
        assert!(matches!(err, FrameError::TooLarge { .. }), "{err}");
    }

    #[test]
    fn truncated_frames_are_errors_not_eof() {
        let mut wire = Vec::new();
        if let Err(e) = write_frame(&mut wire, &ClientMessage::Ping { seq: 1 }) {
            panic!("{e}");
        }
        for cut in 1..wire.len() {
            let err = read_error(&wire[..cut]);
            assert!(
                matches!(&err, FrameError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof),
                "cut at {cut}: {err}"
            );
        }
    }

    #[test]
    fn garbage_payload_is_a_codec_error() {
        let mut wire = 1u32.to_be_bytes().to_vec();
        wire.push(0xff);
        let err = read_error(&wire);
        assert!(matches!(err, FrameError::Codec(_)), "{err}");
    }
}
