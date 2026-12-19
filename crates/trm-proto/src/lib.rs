//! OS-free, UI-free wire protocol shared by `trm-ui` and `trm-daemon`.
//!
//! A frame is a `u32` big-endian payload length followed by a `postcard`-encoded message.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Bumped on every incompatible wire change. Checked in the `Hello` handshake.
pub const PROTOCOL_VERSION: u16 = 1;

/// Largest accepted payload; larger frames are rejected before allocating.
pub const MAX_FRAME_LEN: u32 = 4 * 1024 * 1024;

const HEADER_LEN: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Must be the first message on every connection.
    Hello {
        version: u16,
    },
    Ping {
        seq: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    Hello { version: u16, daemon_pid: u32 },
    Pong { seq: u64 },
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
