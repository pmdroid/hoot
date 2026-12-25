use std::fmt;
use std::io;

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Why a frame could not be read or written.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    /// The stream ended inside a frame.
    Truncated,
    /// The length prefix is zero.
    Empty,
    /// The length prefix is larger than the limit. Nothing was allocated.
    TooLarge {
        len: usize,
        max: usize,
    },
    /// The frame is not valid JSON of the expected shape.
    Malformed(serde_json::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "transport error: {error}"),
            Self::Truncated => f.write_str("the stream ended inside a frame"),
            Self::Empty => f.write_str("empty frame"),
            Self::TooLarge { len, max } => {
                write!(f, "frame of {len} bytes is over the {max} limit")
            }
            Self::Malformed(error) => write!(f, "malformed frame: {error}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Encodes one frame: a four-byte big-endian length, then the JSON.
pub fn encode_frame<T: Serialize>(message: &T, max: usize) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(message).map_err(FrameError::Malformed)?;
    if body.len() > max || body.len() > u32::MAX as usize {
        return Err(FrameError::TooLarge {
            len: body.len(),
            max,
        });
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decodes the JSON body of one frame.
pub fn decode_frame<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    serde_json::from_slice(body).map_err(FrameError::Malformed)
}

/// Writes one frame and flushes it.
pub async fn write_frame<W, T>(writer: &mut W, message: &T, max: usize) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = encode_frame(message, max)?;
    writer.write_all(&bytes).await.map_err(FrameError::Io)?;
    writer.flush().await.map_err(FrameError::Io)
}

/// Reads the body of one frame. Returns `None` when the stream ends cleanly
/// between frames. The length is checked against `max` before any buffer is
/// allocated for the body.
pub async fn read_frame_bytes<R>(reader: &mut R, max: usize) -> Result<Option<Vec<u8>>, FrameError>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 4];
    let mut filled = 0;
    while filled < header.len() {
        let read = reader
            .read(&mut header[filled..])
            .await
            .map_err(FrameError::Io)?;
        if read == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(FrameError::Truncated)
            };
        }
        filled += read;
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > max {
        return Err(FrameError::TooLarge { len, max });
    }
    let mut body = vec![0u8; len];
    match reader.read_exact(&mut body).await {
        Ok(_) => Ok(Some(body)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Err(FrameError::Truncated),
        Err(error) => Err(FrameError::Io(error)),
    }
}

/// Reads and decodes one frame. Returns `None` on a clean end of stream.
pub async fn read_frame<R, T>(reader: &mut R, max: usize) -> Result<Option<T>, FrameError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    match read_frame_bytes(reader, max).await? {
        Some(body) => decode_frame(&body).map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HostFrame, MAX_FRAME_BYTES, Request};

    #[tokio::test]
    async fn round_trip_and_clean_end() {
        let frame = HostFrame {
            id: 1,
            request: Request::Ping {},
        };
        let mut bytes = encode_frame(&frame, MAX_FRAME_BYTES).unwrap();
        bytes.extend(encode_frame(&frame, MAX_FRAME_BYTES).unwrap());
        let mut reader = bytes.as_slice();
        for _ in 0..2 {
            let got: HostFrame = read_frame(&mut reader, MAX_FRAME_BYTES)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got, frame);
        }
        assert!(
            read_frame::<_, HostFrame>(&mut reader, MAX_FRAME_BYTES)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn truncated_header_and_body() {
        let mut reader: &[u8] = &[0, 0];
        assert!(matches!(
            read_frame_bytes(&mut reader, 16).await,
            Err(FrameError::Truncated)
        ));
        let mut reader: &[u8] = &[0, 0, 0, 10, b'{'];
        assert!(matches!(
            read_frame_bytes(&mut reader, 16).await,
            Err(FrameError::Truncated)
        ));
    }

    #[tokio::test]
    async fn oversized_empty_and_malformed() {
        let mut reader: &[u8] = &[0xff, 0xff, 0xff, 0xff];
        assert!(matches!(
            read_frame_bytes(&mut reader, MAX_FRAME_BYTES).await,
            Err(FrameError::TooLarge { .. })
        ));
        let mut reader: &[u8] = &[0, 0, 0, 0];
        assert!(matches!(
            read_frame_bytes(&mut reader, 16).await,
            Err(FrameError::Empty)
        ));
        let mut reader: &[u8] = &[0, 0, 0, 3, b'{', b'x', b'}'];
        assert!(matches!(
            read_frame::<_, HostFrame>(&mut reader, 16).await,
            Err(FrameError::Malformed(_))
        ));
    }

    #[test]
    fn encoding_refuses_oversized_messages() {
        let frame = HostFrame {
            id: 1,
            request: Request::Ping {},
        };
        assert!(matches!(
            encode_frame(&frame, 4),
            Err(FrameError::TooLarge { .. })
        ));
    }
}
