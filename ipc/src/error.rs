//! Transport-agnostic error types produced by the IPC layer.

use std::fmt;
use std::io;

use crate::protocol::ErrorPayload;

/// Result alias used across the `ipc` crate.
pub type IpcResult<T> = Result<T, IpcError>;

/// Low-level IPC failure (framing, transport, serialisation, remote status).
#[derive(Debug)]
pub enum IpcError {
    /// Operating-system level error from the socket / named pipe.
    Io(io::Error),
    /// The peer sent a frame larger than [`crate::frame::MAX_FRAME_BYTES`].
    FrameTooLarge { len: u32, max: u32 },
    /// A zero-length frame is never valid.
    EmptyFrame,
    /// The message could not be serialised to JSON.
    Encode(serde_json::Error),
    /// The payload was not valid JSON for the expected type (usually a
    /// protocol version mismatch between UI and daemon).
    Decode(serde_json::Error),
    /// The peer closed the connection cleanly.
    Closed,
    /// The endpoint kind does not match the current platform.
    UnsupportedEndpoint,
    /// The daemon answered the request with an application-level error.
    Remote(ErrorPayload),
    /// The connection could not be established after all retries.
    ConnectFailed {
        endpoint: String,
        attempts: u32,
        last: io::Error,
    },
}

impl IpcError {
    /// Returns the application error if this is [`IpcError::Remote`].
    pub fn as_remote(&self) -> Option<&ErrorPayload> {
        match self {
            IpcError::Remote(payload) => Some(payload),
            _ => None,
        }
    }

    /// True when the error simply means "the other side closed the stream".
    pub fn is_closed(&self) -> bool {
        match self {
            IpcError::Closed => true,
            IpcError::Io(error) => matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ),
            _ => false,
        }
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IpcError::Io(error) => write!(f, "ipc transport error: {error}"),
            IpcError::FrameTooLarge { len, max } => {
                write!(f, "ipc frame of {len} bytes exceeds limit of {max} bytes")
            }
            IpcError::EmptyFrame => write!(f, "ipc frame payload is empty"),
            IpcError::Encode(error) => write!(f, "failed to encode ipc message: {error}"),
            IpcError::Decode(error) => write!(f, "failed to decode ipc message: {error}"),
            IpcError::Closed => write!(f, "ipc connection closed by peer"),
            IpcError::UnsupportedEndpoint => {
                write!(f, "ipc endpoint is not supported on this platform")
            }
            IpcError::Remote(payload) => {
                write!(f, "daemon rejected request ({:?}): {}", payload.code, payload.message)
            }
            IpcError::ConnectFailed {
                endpoint,
                attempts,
                last,
            } => write!(
                f,
                "could not connect to daemon at {endpoint} after {attempts} attempt(s): {last}"
            ),
        }
    }
}

impl std::error::Error for IpcError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IpcError::Io(error) => Some(error),
            IpcError::Encode(error) | IpcError::Decode(error) => Some(error),
            IpcError::ConnectFailed { last, .. } => Some(last),
            _ => None,
        }
    }
}

impl From<io::Error> for IpcError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            IpcError::Closed
        } else {
            IpcError::Io(error)
        }
    }
}

impl From<serde_json::Error> for IpcError {
    fn from(error: serde_json::Error) -> Self {
        IpcError::Encode(error)
    }
}
