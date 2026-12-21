//! In-process transport assembly: from a [`Node`] (the `NodeConfig` of the
//! design docs) to a boxed byte stream, without spawning the `shoes` binary.
//!
//! Layering mirrors the vendored `shoes` engine:
//!
//! ```text
//! TCP socket  ->  (TLS/REALITY carrier)  ->  transport  ->  protocol handler
//! ```
//!
//! This module owns the carrier (TCP) and the two transports `shoes` does not
//! implement natively — [`transport_http_upgrade`] and [`transport_grpc`].
//! TLS/REALITY wrapping and the VLESS/Trojan/WebSocket/XHTTP/Hysteria2
//! handlers live in the vendored `shoes` sources and are applied by the
//! embedding layer once those modules are wired in (see `engine` crate docs).

use std::fmt;
use std::io;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

use crate::model::{Node, TransportOptions, XhttpMode};

/// Combined stream trait: a tokio full-duplex byte stream that is `Send` and
/// `Unpin` (so it can be boxed and moved across task boundaries).
pub trait IoStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> IoStream for T {}

/// Erased full-duplex byte stream handed to protocol handlers.
pub type BoxedIoStream = Box<dyn IoStream>;

/// Failures while assembling the transport layer.
#[derive(Debug)]
pub enum TransportError {
    Io(io::Error),
    /// The transport requires a native `shoes` handler not yet wired into the
    /// standalone carrier layer (e.g. WebSocket, XHTTP, Hysteria2).
    Unsupported(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Io(error) => write!(f, "transport I/O error: {error}"),
            TransportError::Unsupported(message) => write!(f, "unsupported transport: {message}"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TransportError::Io(error) => Some(error),
            TransportError::Unsupported(_) => None,
        }
    }
}

impl From<io::Error> for TransportError {
    fn from(error: io::Error) -> Self {
        TransportError::Io(error)
    }
}

/// Formats `host:port` as an HTTP authority, bracketing IPv6 literals.
pub fn format_authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Opens the carrier socket (plain TCP) for `node`.
///
/// TLS/REALITY wrapping is applied by the embedding layer before this socket
/// is handed to [`wrap_transport`], because the transport protocols run
/// *inside* the TLS carrier in the `shoes` layering.
pub async fn open_carrier(node: &Node) -> Result<BoxedIoStream, TransportError> {
    let stream = TcpStream::connect((node.server.as_str(), node.port)).await?;
    Ok(Box::new(stream))
}

/// Applies the node's transport wrapper to an established carrier stream.
pub async fn wrap_transport(
    io: BoxedIoStream,
    node: &Node,
) -> Result<BoxedIoStream, TransportError> {
    let authority = format_authority(&node.server, node.port);
    match &node.transport {
        TransportOptions::Tcp => Ok(io),
        TransportOptions::HttpUpgrade { path, .. } => {
            let upgraded = crate::transport_http_upgrade::upgrade(io, &authority, path).await?;
            Ok(Box::new(upgraded))
        }
        TransportOptions::Grpc {
            service_name,
            authority: grpc_authority,
            ..
        } => {
            let authority = grpc_authority.as_deref().unwrap_or(&authority);
            let stream = crate::transport_grpc::connect(io, authority, service_name).await?;
            Ok(Box::new(stream))
        }
        other => Err(TransportError::Unsupported(format!(
            "{other:?} is handled by the vendored shoes handlers, not the standalone carrier layer"
        ))),
    }
}

/// Canonical native `shoes` name of an XHTTP mode (kebab-case).
///
/// Our [`XhttpMode`] values map 1:1 to `shoes`' own `XhttpMode` enum, so the
/// embedding passes them straight through with no conversion loss.
pub fn xhttp_mode_name(mode: XhttpMode) -> &'static str {
    mode.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Protocol, Security, TransportOptions, XhttpMode};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn formats_authority_for_ipv4_and_ipv6() {
        assert_eq!(format_authority("example.com", 443), "example.com:443");
        assert_eq!(format_authority("2001:db8::1", 443), "[2001:db8::1]:443");
        assert_eq!(format_authority("[::1]", 8080), "[::1]:8080");
    }

    #[test]
    fn xhttp_modes_map_to_native_names() {
        assert_eq!(xhttp_mode_name(XhttpMode::Auto), "auto");
        assert_eq!(xhttp_mode_name(XhttpMode::PacketUp), "packet-up");
        assert_eq!(xhttp_mode_name(XhttpMode::StreamUp), "stream-up");
        assert_eq!(xhttp_mode_name(XhttpMode::StreamOne), "stream-one");
    }

    fn node(port: u16, transport: TransportOptions) -> Node {
        Node {
            id: 1,
            name: "test".into(),
            protocol: Protocol::Vless {
                user_id: "uuid".into(),
                vision: false,
            },
            server: "127.0.0.1".into(),
            port,
            security: Security::None,
            transport,
            fingerprint: None,
            source: None,
        }
    }

    #[tokio::test]
    async fn wrap_transport_grpc_over_carrier() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // A minimal gRPC echo server (see transport_grpc tests for full logic).
        // Each request is handled in its own task so the `connection` future
        // keeps driving the HTTP/2 I/O.
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut connection = h2::server::handshake(stream).await.unwrap();
            while let Some(Ok((request, mut respond))) = connection.accept().await {
                tokio::spawn(async move {
                    let response = http::Response::builder().status(200).body(()).unwrap();
                    let mut send = match respond.send_response(response, false) {
                        Ok(send) => send,
                        Err(_) => return,
                    };
                    let mut recv = request.into_body();
                    while let Some(Ok(data)) = recv.data().await {
                        if send.send_data(data, false).is_err() {
                            return;
                        }
                    }
                    let _ = send.send_data(bytes::Bytes::new(), true);
                });
            }
        });

        let node = node(
            addr.port(),
            TransportOptions::Grpc {
                service_name: "TestService".into(),
                authority: None,
                multi_mode: false,
            },
        );
        let carrier = open_carrier(&node).await.unwrap();
        let mut stream = wrap_transport(carrier, &node).await.unwrap();

        stream.write_all(b"over-grpc").await.unwrap();
        stream.flush().await.unwrap();
        let mut buf = [0u8; 9];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"over-grpc");
        stream.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn wrap_transport_http_upgrade_over_carrier() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let service = hyper::service::service_fn(
                |req: hyper::Request<hyper::body::Incoming>| async move {
                    tokio::spawn(async move {
                        if let Ok(upgraded) = hyper::upgrade::on(req).await {
                            let upgraded = hyper_util::rt::TokioIo::new(upgraded);
                            let (mut r, mut w) = tokio::io::split(upgraded);
                            let _ = tokio::io::copy(&mut r, &mut w).await;
                        }
                    });
                    Ok::<_, std::convert::Infallible>(
                        hyper::Response::builder()
                            .status(101)
                            .header(hyper::header::CONNECTION, "Upgrade")
                            .header(hyper::header::UPGRADE, "websocket")
                            .body(http_body_util::Empty::<bytes::Bytes>::new())
                            .unwrap(),
                    )
                },
            );
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });

        let node = node(
            addr.port(),
            TransportOptions::HttpUpgrade {
                path: "/up".into(),
                host: None,
            },
        );
        let carrier = open_carrier(&node).await.unwrap();
        let mut stream = wrap_transport(carrier, &node).await.unwrap();

        stream.write_all(b"over-upgrade").await.unwrap();
        stream.flush().await.unwrap();
        let mut buf = [0u8; 12];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"over-upgrade");
        stream.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn wrap_transport_rejects_unhandled_native_transports() {
        // A local listener provides a real carrier; the transport layer must
        // reject XHTTP before any protocol handshake.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let node = node(
            port,
            TransportOptions::Xhttp {
                path: "/x".into(),
                host: None,
                mode: XhttpMode::Auto,
            },
        );
        let carrier = open_carrier(&node).await.unwrap();
        let error = match wrap_transport(carrier, &node).await {
            Ok(_) => panic!("expected an unsupported transport error"),
            Err(error) => error,
        };
        assert!(matches!(error, TransportError::Unsupported(_)));
        assert!(error.to_string().contains("Xhttp"));
    }

    #[tokio::test]
    async fn open_carrier_fails_on_unreachable_host() {
        let node = node(1, TransportOptions::Tcp);
        assert!(open_carrier(&node).await.is_err());
    }
}
