//! gRPC transport (v2ray `grpc` / `gun` mode) over HTTP/2 using the `h2`
//! crate.
//!
//! A single HTTP/2 stream carries a full-duplex byte channel. Each logical
//! "message" uses the `application/grpc` framing — a 1-byte compression flag
//! (always `0`) followed by a big-endian `u32` message length, then the
//! payload — and the two directions are framed independently.
//!
//! The resulting [`GrpcStream`] implements [`AsyncRead`] + [`AsyncWrite`], so
//! it can be handed to a VLESS/Trojan handler exactly like a raw socket.
//! Outbound writes are buffered and emitted as length-prefixed messages on
//! flush; inbound messages are de-framed transparently, so the caller only
//! ever sees the raw byte stream.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::{Buf, Bytes, BytesMut};
use h2::RecvStream;
use h2::SendStream;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Inbound messages larger than this are rejected (memory guard). gRPC allows
/// up to 4 GiB, but tunneled traffic is carried in small messages.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// Outbound messages are capped so the write buffer stays bounded between
/// flushes (important for the daemon's 15 MB memory budget).
const WRITE_CHUNK_BYTES: usize = 64 * 1024;
const FRAME_HEADER_BYTES: usize = 5;

/// Full-duplex byte stream over a gRPC-over-HTTP/2 bidirectional stream.
pub struct GrpcStream {
    send: SendStream<Bytes>,
    recv: RecvStream,
    /// Pending outbound bytes not yet framed as a message.
    write_buf: BytesMut,
    /// Raw inbound DATA not yet de-framed into complete messages.
    frame_buf: BytesMut,
    /// Current inbound message payload being delivered to the reader.
    read_buf: Bytes,
    read_offset: usize,
    write_closed: bool,
}

impl GrpcStream {
    pub(crate) fn new(send: SendStream<Bytes>, recv: RecvStream) -> Self {
        Self {
            send,
            recv,
            write_buf: BytesMut::new(),
            frame_buf: BytesMut::new(),
            read_buf: Bytes::new(),
            read_offset: 0,
            write_closed: false,
        }
    }

    /// Sends the pending write buffer as one gRPC message (if any).
    fn poll_send_buffered(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_buf.is_empty() {
            return Poll::Ready(Ok(()));
        }

        let frame_len = FRAME_HEADER_BYTES + self.write_buf.len();
        if self.send.capacity() < frame_len {
            self.send.reserve_capacity(frame_len);
            match self.send.poll_capacity(cx) {
                Poll::Ready(Some(Ok(_))) => {}
                Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(h2_io_error(error))),
                Poll::Ready(None) => {
                    return Poll::Ready(Err(broken_pipe("grpc send stream was closed")));
                }
                Poll::Pending => return Poll::Pending,
            }
        }

        let payload = self.write_buf.split().freeze();
        let mut frame = BytesMut::with_capacity(FRAME_HEADER_BYTES + payload.len());
        frame.extend_from_slice(&[0u8]); // compression flag: uncompressed
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        self.send
            .send_data(frame.freeze(), false)
            .map_err(h2_io_error)?;
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for GrpcStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            // Serve any buffered message payload first.
            if this.read_offset < this.read_buf.len() {
                let remaining = this.read_buf.len() - this.read_offset;
                let n = remaining.min(buf.remaining());
                buf.put_slice(&this.read_buf[this.read_offset..this.read_offset + n]);
                this.read_offset += n;
                return Poll::Ready(Ok(()));
            }
            this.read_buf = Bytes::new();
            this.read_offset = 0;

            // Try to de-frame the next complete message already buffered.
            if this.frame_buf.len() >= FRAME_HEADER_BYTES {
                let msg_len = u32::from_be_bytes([
                    this.frame_buf[1],
                    this.frame_buf[2],
                    this.frame_buf[3],
                    this.frame_buf[4],
                ]) as usize;
                if msg_len > MAX_MESSAGE_BYTES {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("grpc message too large: {msg_len} bytes"),
                    )));
                }
                if this.frame_buf.len() >= FRAME_HEADER_BYTES + msg_len {
                    this.frame_buf.advance(FRAME_HEADER_BYTES);
                    let payload = this.frame_buf.split_to(msg_len).freeze();
                    if !payload.is_empty() {
                        this.read_buf = payload;
                        this.read_offset = 0;
                        continue;
                    }
                    continue; // zero-length message: skip
                }
            }

            // Need more DATA from the HTTP/2 stream.
            match std::task::ready!(this.recv.poll_data(cx)) {
                Some(Ok(data)) => {
                    let len = data.len();
                    this.frame_buf.extend_from_slice(&data);
                    this.recv
                        .flow_control()
                        .release_capacity(len)
                        .map_err(h2_io_error)?;
                }
                Some(Err(error)) => return Poll::Ready(Err(h2_io_error(error))),
                None => {
                    if !this.frame_buf.is_empty() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated grpc frame at end of stream",
                        )));
                    }
                    // Clean EOF: zero bytes read.
                    return Poll::Ready(Ok(()));
                }
            }
        }
    }
}

impl AsyncWrite for GrpcStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.write_closed {
            return Poll::Ready(Err(broken_pipe("grpc stream is closed for writing")));
        }
        if this.write_buf.len() >= WRITE_CHUNK_BYTES {
            // Drain the full buffer before accepting more, keeping memory
            // bounded; a short write of 0 would spin, so we wait here.
            std::task::ready!(this.poll_send_buffered(cx))?;
        }
        let space = WRITE_CHUNK_BYTES - this.write_buf.len();
        let take = buf.len().min(space);
        this.write_buf.extend_from_slice(&buf[..take]);
        Poll::Ready(Ok(take))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().poll_send_buffered(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(this.poll_send_buffered(cx))?;
        if !this.write_closed {
            this.write_closed = true;
            this.send
                .send_data(Bytes::new(), true)
                .map_err(h2_io_error)?;
        }
        Poll::Ready(Ok(()))
    }
}

/// Opens a gRPC transport over `io` (a raw TCP or TLS stream).
///
/// `authority` is the `:authority` used in the HTTP/2 request (e.g.
/// `example.com:443`); `service_name` is the gRPC service name (the request
/// path component).
pub async fn connect<I>(io: I, authority: &str, service_name: &str) -> io::Result<GrpcStream>
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut client, connection) = h2::client::handshake(io).await.map_err(h2_io_error)?;
    // Drive the HTTP/2 connection in the background.
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let path = service_name.trim_matches('/');
    let uri = if path.is_empty() {
        format!("http://{authority}/")
    } else {
        format!("http://{authority}/{path}")
    };
    let request = http::Request::builder()
        .method(http::Method::POST)
        .uri(&uri)
        .header(http::header::CONTENT_TYPE, "application/grpc")
        .body(())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;

    let (response_future, send) = client.send_request(request, false).map_err(h2_io_error)?;
    // No further requests are needed; dropping the client handle lets the
    // connection finish once this stream is done.
    drop(client);

    let response = response_future.await.map_err(h2_io_error)?;
    if !response.status().is_success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("grpc server returned HTTP {}", response.status()),
        ));
    }
    Ok(GrpcStream::new(send, response.into_body()))
}

fn h2_io_error(error: h2::Error) -> io::Error {
    io::Error::other(error)
}

fn broken_pipe(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// Minimal gRPC-over-h2 echo server: de-frames incoming messages and
    /// echoes them back as messages.
    async fn grpc_echo_server(listener: TcpListener) {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let mut connection = match h2::server::handshake(stream).await {
                    Ok(connection) => connection,
                    Err(_) => return,
                };
                while let Some(Ok((request, respond))) = connection.accept().await {
                    tokio::spawn(async move {
                        echo_request(request, respond).await;
                    });
                }
            });
        }
    }

    async fn echo_request(request: http::Request<h2::RecvStream>, mut respond: h2::server::SendResponse<Bytes>) {
        let response = http::Response::builder().status(200).body(()).unwrap();
        let mut send = match respond.send_response(response, false) {
            Ok(send) => send,
            Err(_) => return,
        };
        let mut recv = request.into_body();
        let mut frame_buf = BytesMut::new();
        loop {
            match recv.data().await {
                None => break,
                Some(Ok(data)) => frame_buf.extend_from_slice(&data),
                Some(Err(_)) => break,
            }
            while frame_buf.len() >= FRAME_HEADER_BYTES {
                let msg_len = u32::from_be_bytes([
                    frame_buf[1],
                    frame_buf[2],
                    frame_buf[3],
                    frame_buf[4],
                ]) as usize;
                if frame_buf.len() < FRAME_HEADER_BYTES + msg_len {
                    break;
                }
                let frame = frame_buf.split_to(FRAME_HEADER_BYTES + msg_len).freeze();
                if send.send_data(frame, false).is_err() {
                    return;
                }
            }
        }
        let _ = send.send_data(Bytes::new(), true);
    }

    #[tokio::test]
    async fn grpc_stream_echoes_framed_messages() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(grpc_echo_server(listener));

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connect(tcp, "127.0.0.1", "TestService").await.unwrap();

        // Two writes flushed together become one message.
        stream.write_all(b"hello ").await.unwrap();
        stream.write_all(b"world").await.unwrap();
        stream.flush().await.unwrap();

        let mut out = vec![0u8; 11];
        stream.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"hello world");

        // A second message round-trips independently.
        stream.write_all(b"ping").await.unwrap();
        stream.flush().await.unwrap();
        let mut out2 = [0u8; 4];
        stream.read_exact(&mut out2).await.unwrap();
        assert_eq!(&out2, b"ping");

        stream.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn grpc_stream_reports_http_error_status() {
        // A plain HTTP/1.1 server that is not an h2 endpoint: the handshake
        // will fail, which is fine; instead exercise the status path with a
        // real h2 server that rejects the request.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut connection = h2::server::handshake(stream).await.unwrap();
            while let Some(Ok((_request, mut respond))) = connection.accept().await {
                let response = http::Response::builder().status(404).body(()).unwrap();
                let _ = respond.send_response(response, true);
            }
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let error = match connect(tcp, "127.0.0.1", "TestService").await {
            Ok(_) => panic!("expected a connection error"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("404"), "error: {error}");
    }

    #[test]
    fn grpc_stream_is_send_and_unpin() {
        fn assert_send<T: Send>() {}
        fn assert_unpin<T: Unpin>() {}
        assert_send::<GrpcStream>();
        assert_unpin::<GrpcStream>();
    }
}
