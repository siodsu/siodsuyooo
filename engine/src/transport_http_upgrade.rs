//! HTTPUpgrade transport (`type=httpupgrade`) over HTTP/1.1 using `hyper`.
//!
//! The client sends:
//!
//! ```text
//! GET <path> HTTP/1.1
//! Connection: Upgrade
//! Upgrade: websocket
//! ```
//!
//! and, once the server answers `101 Switching Protocols`, the connection is
//! handed back as a raw byte stream ([`hyper::upgrade::Upgraded`]) that can be
//! fed directly to a VLESS/Trojan handler.

use std::io;

use bytes::Bytes;
use http_body_util::Empty;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};

/// Performs an HTTP/1.1 upgrade handshake over `io` and returns the raw
/// upgraded stream (wrapped in [`TokioIo`] so it exposes tokio's
/// `AsyncRead`/`AsyncWrite`).
///
/// `authority` is the `Host` header value (e.g. `example.com:443`); `path` is
/// the request path (e.g. `/upgrade`).
pub async fn upgrade<I>(io: I, authority: &str, path: &str) -> io::Result<TokioIo<Upgraded>>
where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(
        TokioIo::new(io),
    )
    .await
    .map_err(io_error)?;
    // The connection future completes once the upgrade is handed off.
    // `with_upgrades()` enables hyper's higher-level upgrade API.
    let connection = connection.with_upgrades();
    tokio::spawn(async move {
        let _ = connection.await;
    });

    let uri = format!("http://{authority}{}", normalize_path(path));
    let request = http::Request::builder()
        .method(http::Method::GET)
        .uri(uri)
        .header(http::header::HOST, authority)
        .header(http::header::CONNECTION, "Upgrade")
        .header(http::header::UPGRADE, "websocket")
        .body(Empty::<Bytes>::new())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;

    let response = sender.send_request(request).await.map_err(io_error)?;
    if response.status() != http::StatusCode::SWITCHING_PROTOCOLS {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "HTTPUpgrade server did not switch protocols (HTTP {})",
                response.status()
            ),
        ));
    }

    let upgraded = hyper::upgrade::on(response).await.map_err(io_error)?;
    // The request half is no longer needed; the Upgraded owns the socket.
    drop(sender);
    Ok(TokioIo::new(upgraded))
}

fn normalize_path(path: &str) -> String {
    if path.is_empty() {
        "/".to_owned()
    } else if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::convert::Infallible;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// HTTP/1.1 server that accepts the upgrade on `/up` and echoes bytes.
    async fn upgrade_echo_server(listener: TcpListener) {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(_) => return,
            };
            tokio::spawn(async move {
                let service = hyper::service::service_fn(
                    |req: hyper::Request<hyper::body::Incoming>| async move {
                        let is_upgrade = req.uri().path() == "/up"
                            && req
                                .headers()
                                .get(hyper::header::UPGRADE)
                                .is_some_and(|value| value == "websocket");
                        if is_upgrade {
                            tokio::spawn(async move {
                                if let Ok(upgraded) = hyper::upgrade::on(req).await {
                                    let upgraded = hyper_util::rt::TokioIo::new(upgraded);
                                    let (mut read, mut write) = tokio::io::split(upgraded);
                                    let _ = tokio::io::copy(&mut read, &mut write).await;
                                }
                            });
                            Ok::<_, Infallible>(
                                hyper::Response::builder()
                                    .status(hyper::StatusCode::SWITCHING_PROTOCOLS)
                                    .header(hyper::header::CONNECTION, "Upgrade")
                                    .header(hyper::header::UPGRADE, "websocket")
                                    .body(Empty::<Bytes>::new())
                                    .unwrap(),
                            )
                        } else {
                            Ok::<_, Infallible>(
                                hyper::Response::builder()
                                    .status(hyper::StatusCode::NOT_FOUND)
                                    .body(Empty::<Bytes>::new())
                                    .unwrap(),
                            )
                        }
                    },
                );
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    }

    #[tokio::test]
    async fn http_upgrade_yields_raw_echo_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(upgrade_echo_server(listener));

        let tcp = TcpStream::connect(addr).await.unwrap();
        let authority = format!("127.0.0.1:{}", addr.port());
        let mut upgraded = upgrade(tcp, &authority, "/up").await.expect("upgrade");

        upgraded.write_all(b"hello upgrade").await.unwrap();
        upgraded.flush().await.unwrap();
        let mut buf = [0u8; 13];
        upgraded.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello upgrade");

        upgraded.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn http_upgrade_rejects_non_101_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let service = hyper::service::service_fn(
                |_req: hyper::Request<hyper::body::Incoming>| async move {
                    Ok::<_, Infallible>(
                        hyper::Response::builder()
                            .status(hyper::StatusCode::NOT_FOUND)
                            .body(Empty::<Bytes>::new())
                            .unwrap(),
                    )
                },
            );
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let authority = format!("127.0.0.1:{}", addr.port());
        let error = upgrade(tcp, &authority, "/up").await.unwrap_err();
        assert!(error.to_string().contains("404"), "error: {error}");
    }

    #[test]
    fn normalize_path_adds_leading_slash() {
        assert_eq!(normalize_path(""), "/");
        assert_eq!(normalize_path("/up"), "/up");
        assert_eq!(normalize_path("up"), "/up");
    }
}
