//! End-to-end HTTPS latency probes used by the balancer and the traffic
//! watchdog (`https://gstatic.com/generate_204` by default).
//!
//! Probes use the same `ring`-based TLS client as the embedded core, either
//! directly (bypassing the tunnel, to tell a dead server from a lost network)
//! or through the local SOCKS5 proxy of the active [`crate::LocalProxy`].

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::error::{EngineError, EngineResult};
use crate::shoes_core::{Target, socks5, tls};

/// Default timeout for a single HTTPS probe.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Measures one HTTPS GET to `https://{host}:{port}{path}` bypassing any tunnel.
pub async fn probe_https_direct(host: &str, port: u16, path: &str) -> EngineResult<Duration> {
    let tcp = TcpStream::connect((host, port)).await.map_err(EngineError::Io)?;
    let stream = tls::connect_tcp(tcp, host, false)
        .await
        .map_err(EngineError::Io)?;
    http_get_latency(stream, host, path)
        .await
        .map_err(EngineError::Io)
}

/// Measures one HTTPS GET through the local SOCKS5 tunnel at `proxy`.
pub async fn probe_https_through_socks(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    path: &str,
) -> EngineResult<Duration> {
    let tcp = TcpStream::connect(proxy).await.map_err(EngineError::Io)?;
    let target = Target {
        host: host.to_owned(),
        port,
    };
    let tunneled = socks5::connect(Box::new(tcp), &target, None, None)
        .await
        .map_err(EngineError::Io)?;
    let stream = tls::wrap_tls(tunneled, host, false)
        .await
        .map_err(EngineError::Io)?;
    http_get_latency(stream, host, path)
        .await
        .map_err(EngineError::Io)
}

/// Sends `GET {path} HTTP/1.1` over `stream` and returns the time until the
/// first response bytes arrive. Fails if the peer closes or sends non-HTTP.
pub async fn http_get_latency<S>(mut stream: S, host: &str, path: &str) -> io::Result<Duration>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {}/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        crate::branding::APP_NAME,
        crate::branding::APP_VERSION,
    );
    let started = Instant::now();
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    let mut buffer = [0u8; 512];
    let read = stream.read(&mut buffer).await?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "probe returned no data",
        ));
    }
    if !buffer[..read].starts_with(b"HTTP/") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "probe response is not an HTTP response",
        ));
    }
    Ok(started.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn http_get_latency_measures_local_http_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let read = stream.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..read]);
            assert!(request.starts_with("GET /generate_204 HTTP/1.1\r\n"));
            assert!(request.contains("Host: gstatic.com\r\n"));
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let latency = http_get_latency(tcp, "gstatic.com", "/generate_204")
            .await
            .expect("probe succeeds");
        assert!(latency < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn http_get_latency_rejects_empty_and_non_http_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // First connection: close immediately.
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
            // Second connection: send garbage.
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf).await;
            stream.write_all(b"NOT TLS").await.unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        assert!(http_get_latency(tcp, "example.com", "/").await.is_err());

        let tcp = TcpStream::connect(addr).await.unwrap();
        assert!(http_get_latency(tcp, "example.com", "/").await.is_err());
    }
}
