//! Trojan outbound client (over an already-established TLS stream).

use std::io;

use sha2::{Digest, Sha224};
use tokio::io::AsyncWriteExt;

use crate::shoes_core::Target;
use crate::stream_transport::BoxedIoStream;

/// Sends the Trojan request header (hex SHA-224 of the password + CRLF + the
/// target + CRLF) and returns the stream ready for raw traffic.
pub async fn connect(
    mut io: BoxedIoStream,
    password: &str,
    target: &Target,
) -> io::Result<BoxedIoStream> {
    let digest = Sha224::digest(password.as_bytes());
    let mut header = String::with_capacity(64 + target.host.len());
    for byte in &digest {
        header.push_str(&format!("{byte:02x}"));
    }
    header.push_str("\r\n");
    header.push_str(&target.host);
    header.push(':');
    header.push_str(&target.port.to_string());
    header.push_str("\r\n");

    io.write_all(header.as_bytes()).await?;
    Ok(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn trojan_sends_sha224_password_and_target() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected = {
            let digest = Sha224::digest(b"secret");
            let mut hex = String::new();
            for byte in &digest {
                hex.push_str(&format!("{byte:02x}"));
            }
            hex
        };
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read one line = hex digest, next line = target.
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while !line.ends_with(b"\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                line.push(byte[0]);
            }
            assert_eq!(&line[..line.len() - 2], expected.as_bytes());
            let mut target_line = Vec::new();
            while !target_line.ends_with(b"\r\n") {
                stream.read_exact(&mut byte).await.unwrap();
                target_line.push(byte[0]);
            }
            assert_eq!(&target_line[..target_line.len() - 2], b"example.com:443");
            stream.write_all(b"ok").await.unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connect(
            Box::new(tcp),
            "secret",
            &Target {
                host: "example.com".into(),
                port: 443,
            },
        )
        .await
        .unwrap();
        let mut out = [0u8; 2];
        stream.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"ok");
    }
}
