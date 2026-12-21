//! Typed JSON messages on top of [`FrameCodec`] over an [`IpcStream`].

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_util::codec::Framed;

use crate::error::{IpcError, IpcResult};
use crate::frame::{FrameCodec, MAX_FRAME_BYTES};
use crate::transport::IpcStream;

/// A single ordered, length-prefixed IPC connection.
///
/// `Connection` is transport-agnostic (Unix socket or Windows named pipe) and
/// only deals with serialisable Rust values; framing lives in [`FrameCodec`].
pub struct Connection {
    framed: Framed<IpcStream, FrameCodec>,
}

impl Connection {
    /// Wraps an established transport stream.
    pub fn new(stream: IpcStream) -> Self {
        Self {
            framed: Framed::new(stream, FrameCodec),
        }
    }

    /// Serialises `value` to JSON and writes it as one length-prefixed frame.
    pub async fn send<T>(&mut self, value: &T) -> IpcResult<()>
    where
        T: Serialize + ?Sized,
    {
        let payload = serde_json::to_vec(value).map_err(IpcError::Encode)?;
        let frame = Bytes::from(payload);
        if frame.is_empty() {
            return Err(IpcError::EmptyFrame);
        }
        if frame.len() > MAX_FRAME_BYTES as usize {
            return Err(IpcError::FrameTooLarge {
                len: u32::try_from(frame.len()).unwrap_or(u32::MAX),
                max: MAX_FRAME_BYTES,
            });
        }
        self.framed.send(frame).await?;
        Ok(())
    }

    /// Reads the next complete frame and deserialises it as `T`.
    ///
    /// Cancel-safe: partially received frames stay buffered inside `Framed`,
    /// so this can be used directly inside `tokio::select!`.
    pub async fn recv<T>(&mut self) -> IpcResult<T>
    where
        T: DeserializeOwned,
    {
        match self.recv_opt::<T>().await? {
            Some(value) => Ok(value),
            None => Err(IpcError::Closed),
        }
    }

    /// Like [`Connection::recv`], but returns `Ok(None)` when the peer closed
    /// the connection cleanly between frames.
    pub async fn recv_opt<T>(&mut self) -> IpcResult<Option<T>>
    where
        T: DeserializeOwned,
    {
        match self.framed.next().await {
            None => Ok(None),
            Some(Ok(frame)) => {
                let value = serde_json::from_slice(&frame).map_err(IpcError::Decode)?;
                Ok(Some(value))
            }
            Some(Err(error)) => Err(error),
        }
    }

    /// Unwraps the connection back into its raw stream.
    pub fn into_inner(self) -> IpcStream {
        self.framed.into_inner()
    }
}
