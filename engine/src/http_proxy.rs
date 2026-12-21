//! Minimal local HTTP proxy that forwards through the in-process SOCKS5
//! tunnel. Used on Windows so the system proxy (WinINet) can transparently
//! route browser/application traffic through the tunnel.

use std::io;
use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// A running local HTTP proxy bridging to `socks_addr`.
pub struct HttpProxy {
    pub local_addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    join: JoinHandle<()>,
}

impl HttpProxy {
    /// Starts the HTTP proxy on an ephemeral `127.0.0.1` port, forwarding every
    /// connection through the local SOCKS5 tunnel at `socks_addr`.
    pub async fn start(socks_addr: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let local_addr = listener.local_addr()?;
        let (shutdown, mut shutdown_rx) = watch::channel(false);
        let join = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            tokio::spawn(handle_client(stream, socks_addr));
                        }
                        Err(_) => continue,
                    },
                }
            }
        });
        Ok(Self {
            local_addr,
            shutdown,
            join,
        })
    }

    /// Signals the accept loop to stop.
    pub fn shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Whether the accept loop has finished.
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

async fn handle_client(mut client: TcpStream, socks_addr: SocketAddr) {
    let Some((head, leftover)) = read_head(&mut client).await else {
        return;
    };
    let head_text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return;
    };

    let is_connect = method.eq_ignore_ascii_case("CONNECT");
    let (host, port, forward_line) = if is_connect {
        let Some((host, port)) = split_host_port(target) else {
            return;
        };
        (host, port, None)
    } else if let Some(rest) = target.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let Some((host, port)) = split_host_port_default(authority, 80) else {
            return;
        };
        (host, port, Some(format!("{method} {path} {version}")))
    } else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };

    let Ok(mut upstream) = connect_via_socks(socks_addr, &host, port).await else {
        let _ = client
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };

    if is_connect {
        if client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .is_err()
        {
            return;
        }
    } else {
        let mut out = String::new();
        out.push_str(forward_line.as_deref().unwrap_or(request_line));
        out.push_str("\r\n");
        for line in lines {
            if line.is_empty() {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:") || lower.starts_with("proxy-authorization:")
            {
                continue;
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        if upstream.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }

    if !leftover.is_empty() && upstream.write_all(&leftover).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

async fn read_head(stream: &mut TcpStream) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..read]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            let head = buf[..pos].to_vec();
            let leftover = buf[pos + 4..].to_vec();
            return Some((head, leftover));
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn split_host_port(authority: &str) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port = rest[end + 1..].strip_prefix(':')?.parse().ok()?;
        Some((host.to_owned(), port))
    } else {
        let (host, port) = authority.rsplit_once(':')?;
        if host.is_empty() {
            return None;
        }
        Some((host.to_owned(), port.parse().ok()?))
    }
}

fn split_host_port_default(authority: &str, default_port: u16) -> Option<(String, u16)> {
    match split_host_port(authority) {
        Some(value) => Some(value),
        None if !authority.is_empty() => Some((authority.to_owned(), default_port)),
        None => None,
    }
}

async fn connect_via_socks(proxy: SocketAddr, host: &str, port: u16) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect(proxy).await?;
    stream.write_all(&[0x05, 0x01, 0x00]).await?;
    let mut greeting = [0u8; 2];
    stream.read_exact(&mut greeting).await?;
    if greeting != [0x05, 0x00] {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socks auth rejected",
        ));
    }
    stream.write_all(&[0x05, 0x01, 0x00]).await?;
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        stream.write_all(&[0x01]).await?;
        stream.write_all(&ip.octets()).await?;
    } else if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        stream.write_all(&[0x04]).await?;
        stream.write_all(&ip.octets()).await?;
    } else {
        let bytes = host.as_bytes();
        if bytes.is_empty() || bytes.len() > 255 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "host length"));
        }
        stream.write_all(&[0x03, bytes.len() as u8]).await?;
        stream.write_all(bytes).await?;
    }
    stream.write_all(&port.to_be_bytes()).await?;
    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).await?;
    if reply[0] != 0x05 || reply[1] != 0x00 {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("socks connect failed: {}", reply[1]),
        ));
    }
    match reply[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut skip = vec![0u8; usize::from(len[0]) + 2];
            stream.read_exact(&mut skip).await?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await?;
        }
        _ => {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad socks reply"));
        }
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn echo_socks5_server(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        stream.write_all(&[0x05, 0x00]).await.unwrap();
        let mut head = [0u8; 4];
        stream.read_exact(&mut head).await.unwrap();
        match head[3] {
            0x01 => {
                let mut b = [0u8; 4];
                stream.read_exact(&mut b).await.unwrap();
            }
            0x03 => {
                let mut len = [0u8; 1];
                stream.read_exact(&mut len).await.unwrap();
                let mut host = vec![0u8; usize::from(len[0])];
                stream.read_exact(&mut host).await.unwrap();
            }
            0x04 => {
                let mut b = [0u8; 16];
                stream.read_exact(&mut b).await.unwrap();
            }
            _ => {}
        }
        let mut port = [0u8; 2];
        stream.read_exact(&mut port).await.unwrap();
        stream
            .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        let mut buf = [0u8; 1024];
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if stream.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    }

    #[test]
    fn parses_authorities() {
        assert_eq!(split_host_port("example.com:443"), Some(("example.com".to_owned(), 443)));
        assert_eq!(split_host_port("[::1]:8443"), Some(("::1".to_owned(), 8443)));
        assert_eq!(split_host_port_default("example.com", 80), Some(("example.com".to_owned(), 80)));
        assert_eq!(split_host_port("nope"), None);
    }

    #[tokio::test]
    async fn http_connect_bridges_through_socks() {
        let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks_listener.local_addr().unwrap();
        tokio::spawn(echo_socks5_server(socks_listener));

        let proxy = HttpProxy::start(socks_addr).await.unwrap();
        let mut client = TcpStream::connect(proxy.local_addr).await.unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut reply = [0u8; 39];
        client.read_exact(&mut reply).await.unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 200"));
        client.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"ping");
        proxy.shutdown();
    }
}
