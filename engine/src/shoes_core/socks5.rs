//! SOCKS5 — both the outbound client (`connect`) and the inbound server
//! (`accept`), implemented from the RFC without external dependencies.

use std::io;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::shoes_core::Target;
use crate::stream_transport::BoxedIoStream;

const SOCKS_VERSION: u8 = 0x05;

/// Establishes a SOCKS5 connection to `io` (a connection to the proxy server)
/// and asks it to reach `target`. Returns the stream ready for raw traffic.
pub async fn connect(
    mut io: BoxedIoStream,
    target: &Target,
    username: Option<&str>,
    password: Option<&str>,
) -> io::Result<BoxedIoStream> {
    // Method negotiation: offer no-auth and (optionally) user/pass.
    let methods: Vec<u8> = if username.is_some() {
        vec![0x00, 0x02]
    } else {
        vec![0x00]
    };
    let mut greeting = Vec::with_capacity(2 + methods.len());
    greeting.push(SOCKS_VERSION);
    greeting.push(methods.len() as u8);
    greeting.extend_from_slice(&methods);
    io.write_all(&greeting).await?;

    let mut selection = [0u8; 2];
    io.read_exact(&mut selection).await?;
    if selection[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad SOCKS5 greeting reply"));
    }
    match selection[1] {
        0x00 => {}
        0x02 => userpass_auth(&mut io, username, password).await?,
        0xFF => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "SOCKS5 server offered no acceptable auth method",
            ));
        }
        other => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("SOCKS5 server selected unknown method {other}"),
            ));
        }
    }

    // CONNECT request.
    let mut request = Vec::with_capacity(4 + 1 + 255 + 2);
    request.push(SOCKS_VERSION);
    request.push(0x01); // CONNECT
    request.push(0x00); // reserved
    push_address(&mut request, &target.host);
    request.extend_from_slice(&target.port.to_be_bytes());
    io.write_all(&request).await?;

    // Reply: [ver, rep, rsv, atyp, bnd.addr..., bnd.port]
    let mut head = [0u8; 4];
    io.read_exact(&mut head).await?;
    if head[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad SOCKS5 reply version"));
    }
    if head[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("SOCKS5 connect failed with reply code {}", head[1]),
        ));
    }
    // Drain the bound address + port so the stream is aligned with raw data.
    let _bound = read_address(&mut io, head[3]).await?;
    let mut port = [0u8; 2];
    io.read_exact(&mut port).await?;
    let _ = u16::from_be_bytes(port);

    Ok(io)
}

/// Inbound side: performs the greeting + CONNECT handshake on a client
/// connection and returns the requested target. On success the stream is
/// ready for raw bidirectional traffic.
pub async fn accept(stream: &mut TcpStream) -> io::Result<Target> {
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await?;
    if greeting[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a SOCKS5 client"));
    }
    let method_count = greeting[1] as usize;
    let mut methods = vec![0u8; method_count];
    stream.read_exact(&mut methods).await?;

    if !methods.contains(&0x00) {
        stream.write_all(&[SOCKS_VERSION, 0xFF]).await?;
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "client does not support no-auth",
        ));
    }
    stream.write_all(&[SOCKS_VERSION, 0x00]).await?;

    let mut request = [0u8; 4];
    stream.read_exact(&mut request).await?;
    if request[0] != SOCKS_VERSION {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad SOCKS5 request version"));
    }
    if request[1] != 0x01 {
        // Only CONNECT is supported.
        let reply = [SOCKS_VERSION, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
        stream.write_all(&reply).await?;
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "only SOCKS5 CONNECT is supported",
        ));
    }

    let host = read_address(stream, request[3]).await?;
    let mut port = [0u8; 2];
    stream.read_exact(&mut port).await?;
    let port = u16::from_be_bytes(port);

    // Success: bound address 0.0.0.0:0.
    stream
        .write_all(&[SOCKS_VERSION, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;
    Ok(Target { host, port })
}

async fn userpass_auth(
    io: &mut BoxedIoStream,
    username: Option<&str>,
    password: Option<&str>,
) -> io::Result<()> {
    let username = username.unwrap_or("");
    let password = password.unwrap_or("");
    let mut request = Vec::with_capacity(3 + username.len() + password.len());
    request.push(0x01);
    request.push(username.len() as u8);
    request.extend_from_slice(username.as_bytes());
    request.push(password.len() as u8);
    request.extend_from_slice(password.as_bytes());
    io.write_all(&request).await?;

    let mut reply = [0u8; 2];
    io.read_exact(&mut reply).await?;
    if reply[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SOCKS5 user/pass authentication failed",
        ));
    }
    Ok(())
}

fn push_address(buf: &mut Vec<u8>, host: &str) {
    match host.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => {
            buf.push(0x01);
            buf.extend_from_slice(&ip.octets());
        }
        Err(_) => match host.parse::<std::net::Ipv6Addr>() {
            Ok(ip) => {
                buf.push(0x04);
                buf.extend_from_slice(&ip.octets());
            }
            Err(_) => {
                buf.push(0x03);
                let bytes = host.as_bytes();
                buf.push(bytes.len() as u8);
                buf.extend_from_slice(bytes);
            }
        },
    }
}

async fn read_address(io: &mut (impl AsyncReadExt + Unpin), atyp: u8) -> io::Result<String> {
    match atyp {
        0x01 => {
            let mut bytes = [0u8; 4];
            io.read_exact(&mut bytes).await?;
            Ok(std::net::Ipv4Addr::from(bytes).to_string())
        }
        0x03 => {
            let mut len = [0u8; 1];
            io.read_exact(&mut len).await?;
            let mut bytes = vec![0u8; len[0] as usize];
            io.read_exact(&mut bytes).await?;
            String::from_utf8(bytes).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "SOCKS5 domain is not valid UTF-8")
            })
        }
        0x04 => {
            let mut bytes = [0u8; 16];
            io.read_exact(&mut bytes).await?;
            Ok(std::net::Ipv6Addr::from(bytes).to_string())
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown SOCKS5 address type {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Minimal SOCKS5 server used to exercise the client half.
    async fn fake_socks5_server(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        // Greeting: [5, 1, 0] -> reply [5, 0]
        let mut greeting = [0u8; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [0x05, 0x01, 0x00]);
        stream.write_all(&[0x05, 0x00]).await.unwrap();

        // CONNECT request: read header, addr, port.
        let mut head = [0u8; 4];
        stream.read_exact(&mut head).await.unwrap();
        assert_eq!(&head[..3], &[0x05, 0x01, 0x00]);
        let host = read_address(&mut stream, head[3]).await.unwrap();
        let mut port = [0u8; 2];
        stream.read_exact(&mut port).await.unwrap();
        let port = u16::from_be_bytes(port);
        assert_eq!(host, "example.com");
        assert_eq!(port, 443);

        // Success reply, then echo.
        stream
            .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        let mut buf = [0u8; 64];
        let n = stream.read(&mut buf).await.unwrap();
        stream.write_all(&buf[..n]).await.unwrap();
    }

    #[tokio::test]
    async fn socks5_client_connects_and_exchanges() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(fake_socks5_server(listener));

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connect(
            Box::new(tcp),
            &Target {
                host: "example.com".into(),
                port: 443,
            },
            None,
            None,
        )
        .await
        .unwrap();

        stream.write_all(b"ping").await.unwrap();
        let mut out = [0u8; 4];
        stream.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"ping");
    }

    #[tokio::test]
    async fn socks5_server_accepts_connect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let target = accept(&mut stream).await.unwrap();
            assert_eq!(target.host, "127.0.0.1");
            assert_eq!(target.port, 8080);
            let mut buf = [0u8; 8];
            let n = stream.read(&mut buf).await.unwrap();
            stream.write_all(&buf[..n]).await.unwrap();
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        // Greeting + CONNECT to 127.0.0.1:8080.
        client.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
        let mut sel = [0u8; 2];
        client.read_exact(&mut sel).await.unwrap();
        assert_eq!(sel, [0x05, 0x00]);
        let mut req = vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1];
        req.extend_from_slice(&8080u16.to_be_bytes());
        client.write_all(&req).await.unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply[1], 0x00);

        client.write_all(b"data!").await.unwrap();
        let mut out = [0u8; 5];
        client.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"data!");

        server.await.unwrap();
    }
}
