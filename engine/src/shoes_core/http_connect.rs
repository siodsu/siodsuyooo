//! HTTP CONNECT outbound proxy client.

use std::io;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::shoes_core::Target;
use crate::stream_transport::BoxedIoStream;

const MAX_RESPONSE_HEAD_BYTES: usize = 8192;

/// Establishes a tunnel through an HTTP proxy using `CONNECT`. Returns the
/// stream aligned to raw tunneled traffic.
pub async fn connect(
    mut io: BoxedIoStream,
    target: &Target,
    username: Option<&str>,
    password: Option<&str>,
) -> io::Result<BoxedIoStream> {
    let authority = format!("{}:{}", target.host, target.port);
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let (Some(username), Some(password)) = (username, password) {
        let token = B64.encode(format!("{username}:{password}"));
        request.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    request.push_str("\r\n");
    io.write_all(request.as_bytes()).await?;

    // Read the response head byte-by-byte up to "\r\n\r\n" so no tunneled
    // bytes are consumed.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        io.read_exact(&mut byte).await?;
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
        if head.len() > MAX_RESPONSE_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP CONNECT response header too large",
            ));
        }
    }

    let head = String::from_utf8_lossy(&head);
    let status = head
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP CONNECT response"))?;
    if status != "200" {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("HTTP CONNECT failed with status {status}"),
        ));
    }
    Ok(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn http_connect_establishes_tunnel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read request head.
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                stream.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&head);
            assert!(text.starts_with("CONNECT example.com:8443 HTTP/1.1\r\n"), "{text}");
            stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
            let mut buf = [0u8; 32];
            let n = stream.read(&mut buf).await.unwrap();
            stream.write_all(&buf[..n]).await.unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connect(
            Box::new(tcp),
            &Target {
                host: "example.com".into(),
                port: 8443,
            },
            None,
            None,
        )
        .await
        .unwrap();

        stream.write_all(b"hi").await.unwrap();
        let mut out = [0u8; 2];
        stream.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"hi");
    }

    #[tokio::test]
    async fn http_connect_rejects_non_200() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                stream.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let error = match connect(
            Box::new(tcp),
            &Target {
                host: "example.com".into(),
                port: 80,
            },
            None,
            None,
        )
        .await
        {
            Ok(_) => panic!("expected a non-200 error"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("403"), "error: {error}");
    }
}
