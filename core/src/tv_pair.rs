//! TV pairing: a tiny HTTP receiver (TV side) and a subscription sender
//! (phone/PC side).
//!
//! The receiver binds `tiny_http` on an ephemeral port, generates a one-time
//! token and the QR payload (`http://<local-ip>:<port>/tv?token=<token>`),
//! and renders the QR code with `qrcode`. When the phone/PC POSTs the
//! subscription to `/tv?token=...`, the receiver answers `200 OK`, returns the
//! subscription to the caller and **closes the port automatically** (the
//! server is dropped). Wrong tokens are rejected without closing the port, and
//! the listener also expires after a TTL or when cancelled.

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

/// How long a pairing receiver stays open without a subscription.
pub const DEFAULT_TTL_SECS: u64 = 300;
/// Maximum accepted subscription body.
const MAX_SUBSCRIPTION_BYTES: usize = 2 * 1024 * 1024;

/// Pairing failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvPairError {
    Bind(String),
    Io(String),
    Qr(String),
    Expired,
    Cancelled,
    Closed,
    Http(String),
    InvalidTarget(String),
}

impl std::fmt::Display for TvPairError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TvPairError::Bind(message) => write!(f, "cannot bind TV pairing server: {message}"),
            TvPairError::Io(message) => write!(f, "TV pairing I/O error: {message}"),
            TvPairError::Qr(message) => write!(f, "cannot render QR code: {message}"),
            TvPairError::Expired => write!(f, "TV pairing token expired"),
            TvPairError::Cancelled => write!(f, "TV pairing cancelled"),
            TvPairError::Closed => write!(f, "TV pairing receiver closed unexpectedly"),
            TvPairError::Http(message) => write!(f, "TV pairing HTTP error: {message}"),
            TvPairError::InvalidTarget(message) => write!(f, "invalid TV target: {message}"),
        }
    }
}

impl std::error::Error for TvPairError {}

/// Subscription received from a phone/PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedSubscription {
    pub device_name: String,
    pub device_id: String,
    /// Raw subscription text (share links / Base64) or a subscription URL.
    pub payload: String,
    /// Address of the sending device.
    pub peer: SocketAddr,
}

/// Where a phone/PC should send the subscription: local IP + port + token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvTarget {
    pub ip: IpAddr,
    pub port: u16,
    pub token: String,
}

impl TvTarget {
    /// URL encoded into the QR code.
    pub fn uri(&self) -> String {
        format!(
            "http://{}/tv?token={}",
            SocketAddr::new(self.ip, self.port),
            self.token
        )
    }

    /// Parses a QR payload / receiver URL back into a target.
    pub fn from_uri(uri: &str) -> Result<Self, TvPairError> {
        let rest = uri
            .trim()
            .strip_prefix("http://")
            .ok_or_else(|| TvPairError::InvalidTarget("URI must start with http://".into()))?;
        let (authority, path) = match rest.split_once('/') {
            Some((authority, path)) => (authority, path),
            None => (rest, ""),
        };
        let (ip_str, port_str) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (ip, tail) = bracketed
                .split_once(']')
                .ok_or_else(|| TvPairError::InvalidTarget("malformed IPv6 authority".into()))?;
            let port = tail
                .strip_prefix(':')
                .ok_or_else(|| TvPairError::InvalidTarget("missing port".into()))?;
            (ip, port)
        } else {
            authority
                .rsplit_once(':')
                .ok_or_else(|| TvPairError::InvalidTarget("missing port".into()))?
        };
        let ip: IpAddr = ip_str
            .parse()
            .map_err(|_| TvPairError::InvalidTarget(format!("invalid IP `{ip_str}`")))?;
        let port: u16 = port_str
            .parse()
            .map_err(|_| TvPairError::InvalidTarget(format!("invalid port `{port_str}`")))?;
        let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
        let token = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find_map(|(key, value)| {
                if key.eq_ignore_ascii_case("token") && !value.is_empty() {
                    Some(value.to_owned())
                } else {
                    None
                }
            })
            .ok_or_else(|| TvPairError::InvalidTarget("missing token".into()))?;
        Ok(Self { ip, port, token })
    }
}

/// TV-side receiver: tiny HTTP server with a one-time token and QR data.
pub struct TvReceiver {
    pub token: String,
    pub port: u16,
    pub local_ip: IpAddr,
    pub qr_payload: String,
    pub qr_text: String,
    pub expires_at_unix: u64,
    cancel: Arc<AtomicBool>,
    result: oneshot::Receiver<Result<ReceivedSubscription, TvPairError>>,
}

struct ReceiverMeta {
    token: String,
    port: u16,
    local_ip: IpAddr,
    qr_payload: String,
    qr_text: String,
    expires_at_unix: u64,
}

impl TvReceiver {
    /// Starts the micro-HTTP receiver on a free port and renders the QR code.
    /// Blocks only for the short socket bind; the server itself runs on a
    /// dedicated thread.
    pub fn start(ttl_secs: u64) -> Result<Self, TvPairError> {
        let ttl_secs = ttl_secs.max(1);
        let (meta_tx, meta_rx) = std::sync::mpsc::sync_channel::<Result<ReceiverMeta, TvPairError>>(1);
        let (result_tx, result_rx) = oneshot::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);

        std::thread::Builder::new()
            .name("tv-pair".to_owned())
            .spawn(move || {
                let outcome = run_receiver(ttl_secs, &thread_cancel, &meta_tx);
                let _ = result_tx.send(outcome);
            })
            .map_err(|error| TvPairError::Io(error.to_string()))?;

        let meta = match meta_rx.recv() {
            Ok(Ok(meta)) => meta,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(TvPairError::Closed),
        };
        Ok(Self {
            token: meta.token,
            port: meta.port,
            local_ip: meta.local_ip,
            qr_payload: meta.qr_payload,
            qr_text: meta.qr_text,
            expires_at_unix: meta.expires_at_unix,
            cancel,
            result: result_rx,
        })
    }

    /// Handle that can stop the receiver early (e.g. a new pairing started).
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// Target (local IP + port + token) a phone/PC should use.
    pub fn target(&self) -> TvTarget {
        TvTarget {
            ip: self.local_ip,
            port: self.port,
            token: self.token.clone(),
        }
    }

    /// Waits for the phone/PC to send the subscription or for expiry/cancel.
    pub async fn wait(self) -> Result<ReceivedSubscription, TvPairError> {
        self.result.await.map_err(|_| TvPairError::Closed)?
    }
}

fn run_receiver(
    ttl_secs: u64,
    cancel: &Arc<AtomicBool>,
    meta_tx: &std::sync::mpsc::SyncSender<Result<ReceiverMeta, TvPairError>>,
) -> Result<ReceivedSubscription, TvPairError> {
    let server = match tiny_http::Server::http(("0.0.0.0", 0)) {
        Ok(server) => server,
        Err(error) => {
            let message = error.to_string();
            let _ = meta_tx.send(Err(TvPairError::Bind(message.clone())));
            return Err(TvPairError::Bind(message));
        }
    };
    let port = server
        .server_addr()
        .to_ip()
        .map(|address| address.port())
        .filter(|port| *port != 0)
        .ok_or_else(|| TvPairError::Bind("OS did not assign a port".into()))?;

    let token = generate_token();
    let local_ip = local_ip();
    let qr_payload = TvTarget {
        ip: local_ip,
        port,
        token: token.clone(),
    }
    .uri();
    let qr_text = match render_qr(&qr_payload) {
        Ok(text) => text,
        Err(error) => {
            let _ = meta_tx.send(Err(error.clone()));
            return Err(error);
        }
    };
    let expires_at_unix = unix_now().saturating_add(ttl_secs);
    if meta_tx
        .send(Ok(ReceiverMeta {
            token: token.clone(),
            port,
            local_ip,
            qr_payload,
            qr_text,
            expires_at_unix,
        }))
        .is_err()
    {
        return Err(TvPairError::Cancelled);
    }

    let deadline = Instant::now() + Duration::from_secs(ttl_secs);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(TvPairError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(TvPairError::Expired);
        }
        match server.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(mut request)) => {
                let method = request.method().as_str().to_ascii_uppercase();
                let url = request.url().to_owned();
                let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
                let peer = request
                    .remote_addr()
                    .copied()
                    .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));

                if path.trim_end_matches('/') != "/tv" {
                    let _ = request.respond(
                        tiny_http::Response::from_string("not found").with_status_code(404u16),
                    );
                    continue;
                }
                if method != "POST" {
                    let _ = request.respond(
                        tiny_http::Response::from_string("method not allowed")
                            .with_status_code(405u16),
                    );
                    continue;
                }
                let token_ok = query
                    .split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .any(|(key, value)| key.eq_ignore_ascii_case("token") && value == token);
                if !token_ok {
                    let _ = request.respond(
                        tiny_http::Response::from_string("invalid token")
                            .with_status_code(403u16),
                    );
                    continue;
                }

                let mut body = Vec::new();
                if let Err(error) = request
                    .as_reader()
                    .take((MAX_SUBSCRIPTION_BYTES + 1) as u64)
                    .read_to_end(&mut body)
                {
                    let _ = request.respond(
                        tiny_http::Response::from_string(format!("bad request: {error}"))
                            .with_status_code(400u16),
                    );
                    continue;
                }
                if body.len() > MAX_SUBSCRIPTION_BYTES {
                    let _ = request.respond(
                        tiny_http::Response::from_string("payload too large")
                            .with_status_code(413u16),
                    );
                    continue;
                }
                let payload = match String::from_utf8(body) {
                    Ok(text) if !text.trim().is_empty() => text,
                    _ => {
                        let _ = request.respond(
                            tiny_http::Response::from_string("empty or non-UTF-8 subscription")
                                .with_status_code(400u16),
                        );
                        continue;
                    }
                };
                let device_name = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("X-Device-Name"))
                    .map(|header| header.value.as_str().trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "TV".to_owned());

                // Accept: reply 200 and stop (dropping `server` closes the port).
                let _ = request.respond(
                    tiny_http::Response::from_string("OK").with_status_code(200u16),
                );
                let device_id = format!("tv-{:08x}", fnv1a(device_name.as_bytes()) as u32);
                return Ok(ReceivedSubscription {
                    device_name,
                    device_id,
                    payload,
                    peer,
                });
            }
            Ok(None) => continue,
            Err(error) => return Err(TvPairError::Io(error.to_string())),
        }
    }
}

/// Phone/PC side: sends `subscription` to the TV receiver at `target`
/// (`http://<ip>:<port>/tv?token=<token>`).
pub async fn send_subscription(
    target: &TvTarget,
    subscription: &str,
    device_name: &str,
) -> Result<(), TvPairError> {
    let mut stream = tokio::net::TcpStream::connect((target.ip, target.port))
        .await
        .map_err(|error| TvPairError::Io(error.to_string()))?;

    let device_name: String = device_name
        .chars()
        .filter(|ch| *ch != '\r' && *ch != '\n')
        .collect();
    let authority = SocketAddr::new(target.ip, target.port);
    let head = format!(
        "POST /tv?token={} HTTP/1.1\r\nHost: {}\r\nX-Device-Name: {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        target.token,
        authority,
        device_name,
        subscription.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .map_err(|error| TvPairError::Io(error.to_string()))?;
    stream
        .write_all(subscription.as_bytes())
        .await
        .map_err(|error| TvPairError::Io(error.to_string()))?;
    stream
        .flush()
        .await
        .map_err(|error| TvPairError::Io(error.to_string()))?;

    let mut buffer = [0u8; 512];
    let read = stream
        .read(&mut buffer)
        .await
        .map_err(|error| TvPairError::Io(error.to_string()))?;
    if read == 0 {
        return Err(TvPairError::Http("empty response from TV receiver".into()));
    }
    let response = String::from_utf8_lossy(&buffer[..read]);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    if status != "200" {
        return Err(TvPairError::Http(format!(
            "TV receiver rejected the subscription (HTTP {status})"
        )));
    }
    Ok(())
}

/// Renders `payload` as a text QR code (dark modules are `█`).
pub fn render_qr(payload: &str) -> Result<String, TvPairError> {
    let code = qrcode::QrCode::new(payload.as_bytes())
        .map_err(|error| TvPairError::Qr(error.to_string()))?;
    Ok(code.render::<char>().quiet_zone(true).build())
}

/// Best-effort local LAN IP (via a UDP route lookup that sends no packets).
pub fn local_ip() -> IpAddr {
    UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|socket| {
            socket.connect(("8.8.8.8", 80))?;
            socket.local_addr()
        })
        .map(|address| address.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

fn generate_token() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = engine::pairing::random_seed() ^ sequence.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("{:08x}{:08x}", (seed >> 32) as u32, seed as u32)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tiny_http closes its listening socket asynchronously (its accept thread
    /// is woken by a self-connect in `Drop`), so poll until the port is closed.
    async fn wait_port_closed(port: u16) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[test]
    fn target_uri_roundtrip() {
        let target = TvTarget {
            ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
            port: 41234,
            token: "abc123def456".into(),
        };
        let uri = target.uri();
        assert_eq!(uri, "http://192.168.1.50:41234/tv?token=abc123def456");
        assert_eq!(TvTarget::from_uri(&uri).unwrap(), target);

        // Extra query params and IPv6 are handled.
        let v6 = TvTarget {
            ip: "2001:db8::1".parse().unwrap(),
            port: 9000,
            token: "tok".into(),
        };
        let uri = v6.uri();
        assert!(uri.starts_with("http://[2001:db8::1]:9000/tv?token="));
        assert_eq!(TvTarget::from_uri(&uri).unwrap(), v6);
        assert!(TvTarget::from_uri("http://1.2.3.4:80/tv").is_err());
        assert!(TvTarget::from_uri("ftp://1.2.3.4:80/tv?token=x").is_err());
    }

    #[test]
    fn qr_rendering_produces_matrix() {
        let text = render_qr("http://192.168.1.50:41234/tv?token=abc").unwrap();
        assert!(text.contains('█'));
        assert!(text.contains(' '));
        assert!(text.lines().count() > 10);
    }

    #[tokio::test]
    async fn receiver_accepts_subscription_and_closes_port() {
        let receiver = TvReceiver::start(10).expect("receiver starts");
        assert!(receiver.port > 0);
        assert!(!receiver.token.is_empty());
        assert!(receiver.qr_payload.contains(&receiver.token));
        assert!(!receiver.qr_text.is_empty());

        let port = receiver.port;
        let target = TvTarget {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            token: receiver.token.clone(),
        };
        let subscription = "vless://uuid@tv.example.com:443?security=tls#TV";
        send_subscription(&target, subscription, "Living room TV")
            .await
            .expect("subscription accepted");

        let received = tokio::time::timeout(Duration::from_secs(3), receiver.wait())
            .await
            .expect("receiver finished in time")
            .expect("subscription received");
        assert_eq!(received.device_name, "Living room TV");
        assert_eq!(received.payload, subscription);
        assert!(received.device_id.starts_with("tv-"));
        assert!(received.peer.ip().is_loopback());

        // Port is closed automatically after the subscription is accepted.
        assert!(
            wait_port_closed(port).await,
            "pairing port must be closed after pairing"
        );
    }

    #[tokio::test]
    async fn wrong_token_is_rejected_without_closing_receiver() {
        let receiver = TvReceiver::start(10).expect("receiver starts");
        let port = receiver.port;

        let wrong = TvTarget {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            token: "definitely-wrong".into(),
        };
        let error = send_subscription(&wrong, "vless://uuid@host:443#N", "Intruder")
            .await
            .unwrap_err();
        assert!(matches!(error, TvPairError::Http(_)));

        // The receiver is still open for the valid token.
        let right = TvTarget {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
            token: receiver.token.clone(),
        };
        send_subscription(&right, "vless://uuid@host:443#N", "Phone")
            .await
            .expect("valid token accepted");
        let received = tokio::time::timeout(Duration::from_secs(3), receiver.wait())
            .await
            .expect("receiver finished in time")
            .expect("subscription received");
        assert_eq!(received.device_name, "Phone");
    }

    #[tokio::test]
    async fn receiver_can_be_cancelled() {
        let receiver = TvReceiver::start(30).expect("receiver starts");
        receiver.cancel_flag().store(true, Ordering::Relaxed);
        let result = tokio::time::timeout(Duration::from_secs(3), receiver.wait())
            .await
            .expect("cancellation handled in time");
        assert!(matches!(result, Err(TvPairError::Cancelled)));
    }
}
