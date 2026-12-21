//! Length-prefixed framing for the IPC transport.
//!
//! Wire format (all integers big-endian / network byte order):
//!
//! ```text
//! +----------------------+---------------------------+
//! | length: u32 (4 bytes)| payload: [u8; length]    |
//! +----------------------+---------------------------+
//! ```
//!
//! * `length` is a fixed-width `u32` (never `usize`) so 32-bit and 64-bit
//!   peers interoperate.
//! * `length == 0` and `length > MAX_FRAME_BYTES` are protocol errors.
//! * Payload decoding yields zero-copy [`Bytes`] slices of the read buffer.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};

use crate::error::IpcError;

/// Size of the length prefix on the wire, in bytes.
pub const LENGTH_PREFIX_BYTES: usize = 4;

/// Maximum accepted payload size (1 MiB). Control messages are tiny; the cap
/// protects both processes from a malicious or desynchronised peer.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024;

/// Appends one length-prefixed frame (`u32` big-endian length + payload) to
/// `dst`.
pub fn encode_frame(payload: &[u8], dst: &mut BytesMut) -> Result<(), IpcError> {
    let len = u32::try_from(payload.len()).map_err(|_| IpcError::FrameTooLarge {
        len: u32::MAX,
        max: MAX_FRAME_BYTES,
    })?;
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len,
            max: MAX_FRAME_BYTES,
        });
    }
    dst.reserve(LENGTH_PREFIX_BYTES + payload.len());
    dst.put_u32(len); // big-endian by default
    dst.put_slice(payload);
    Ok(())
}

/// Attempts to take one complete frame out of `src`.
///
/// Returns `Ok(None)` if more bytes are needed. On success the returned
/// [`Bytes`] is split off the front of `src` without copying the payload, and
/// the length prefix has been consumed.
pub fn decode_frame(src: &mut BytesMut) -> Result<Option<Bytes>, IpcError> {
    if src.len() < LENGTH_PREFIX_BYTES {
        return Ok(None);
    }
    let mut len_bytes = [0u8; LENGTH_PREFIX_BYTES];
    len_bytes.copy_from_slice(&src[..LENGTH_PREFIX_BYTES]);
    let len = u32::from_be_bytes(len_bytes);

    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge {
            len,
            max: MAX_FRAME_BYTES,
        });
    }

    let total = LENGTH_PREFIX_BYTES + len as usize;
    if src.len() < total {
        // Ask the transport for the remaining bytes of this frame so the
        // buffer grows in one step instead of per read.
        src.reserve(total - src.len());
        return Ok(None);
    }

    src.advance(LENGTH_PREFIX_BYTES);
    let payload = src.split_to(len as usize).freeze();
    Ok(Some(payload))
}

/// [`tokio_util::codec`] codec that applies [`encode_frame`] / [`decode_frame`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameCodec;

impl Decoder for FrameCodec {
    type Item = Bytes;
    type Error = IpcError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_frame(src)
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(src)? {
            Some(frame) => Ok(Some(frame)),
            // Clean EOF exactly on a frame boundary.
            None if src.is_empty() => Ok(None),
            // EOF in the middle of a length prefix or payload.
            None => Err(IpcError::Closed),
        }
    }
}

impl Encoder<Bytes> for FrameCodec {
    type Error = IpcError;

    fn encode(&mut self, item: Bytes, dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_frame(&item, dst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_multiple_frames() {
        let mut buf = BytesMut::new();
        encode_frame(b"first", &mut buf).unwrap();
        encode_frame(b"second", &mut buf).unwrap();

        // Exact wire representation: big-endian u32 length + payload.
        assert_eq!(&buf[..4], &[0, 0, 0, 5]);
        assert_eq!(&buf[4..9], b"first");
        assert_eq!(&buf[9..13], &[0, 0, 0, 6]);
        assert_eq!(&buf[13..19], b"second");

        let first = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(&first[..], b"first");
        let second = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(&second[..], b"second");
        assert!(buf.is_empty());
        assert!(decode_frame(&mut buf).unwrap().is_none());
    }

    #[test]
    fn partial_frames_wait_for_more_bytes() {
        let mut frame = BytesMut::new();
        encode_frame(b"hello world", &mut frame).unwrap();

        let mut partial = BytesMut::new();
        for &byte in &frame[..3] {
            partial.extend_from_slice(&[byte]);
            assert!(decode_frame(&mut partial).unwrap().is_none());
        }
        // Feed the rest one byte at a time; nothing is produced early.
        for &byte in &frame[3..frame.len() - 1] {
            partial.extend_from_slice(&[byte]);
            assert!(decode_frame(&mut partial).unwrap().is_none());
        }
        partial.extend_from_slice(&frame[frame.len() - 1..]);
        let payload = decode_frame(&mut partial).unwrap().unwrap();
        assert_eq!(&payload[..], b"hello world");
        assert!(partial.is_empty());
    }

    #[test]
    fn zero_length_is_rejected() {
        let mut buf = BytesMut::from(&[0u8, 0, 0, 0][..]);
        let err = decode_frame(&mut buf).unwrap_err();
        assert!(matches!(err, IpcError::EmptyFrame));
        assert!(encode_frame(b"", &mut BytesMut::new()).is_err());
    }

    #[test]
    fn oversized_frame_is_rejected_without_allocating() {
        let too_big = MAX_FRAME_BYTES + 1;
        let mut buf = BytesMut::from(&too_big.to_be_bytes()[..]);
        let err = decode_frame(&mut buf).unwrap_err();
        assert!(matches!(
            err,
            IpcError::FrameTooLarge { len, max } if len == too_big && max == MAX_FRAME_BYTES
        ));
        // Header stays untouched so the caller can tear the connection down.
        assert_eq!(buf.len(), 4);

        let payload = vec![0u8; MAX_FRAME_BYTES as usize + 1];
        let err = encode_frame(&payload, &mut BytesMut::new()).unwrap_err();
        assert!(matches!(err, IpcError::FrameTooLarge { .. }));
    }

    #[test]
    fn maximum_frame_is_accepted() {
        let payload = vec![0xABu8; MAX_FRAME_BYTES as usize];
        let mut buf = BytesMut::new();
        encode_frame(&payload, &mut buf).unwrap();
        let decoded = decode_frame(&mut buf).unwrap().unwrap();
        assert_eq!(decoded.len(), payload.len());
        assert!(decoded.iter().all(|&b| b == 0xAB));
    }
}
