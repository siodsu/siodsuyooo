//! TV pairing handshake.
//!
//! `core-daemon` opens a short-lived TCP listener and shows a 6-digit code.
//! The TV application connects to the daemon's LAN address, sends one line
//!
//! ```text
//! PAIR <code> <device name>\n
//! ```
//!
//! and receives `OK <device_id>\n` when the code matches (or
//! `ERR invalid_code\n` / `ERR bad_request\n` otherwise). The listener stays
//! open until a device pairs successfully or the code expires; a wrong code
//! does not abort the session so a user can retry on the TV.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use crate::error::{EngineError, EngineResult};

/// Default validity of a pairing code.
pub const DEFAULT_TTL_SECS: u64 = 300;
/// Maximum time to wait for a single client to send its request line.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REQUEST_BYTES: usize = 512;
const MAX_DEVICE_NAME_BYTES: usize = 64;

/// Device that completed pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDevice {
    pub device_name: String,
    pub device_id: String,
    /// Peer address of the paired TV, `ip:port`.
    pub endpoint: String,
}

/// A bound pairing listener that has not completed yet.
#[derive(Debug)]
pub struct PairingStart {
    pub code: String,
    pub port: u16,
    pub expires_at_unix: u64,
    listener: TcpListener,
    ttl: Duration,
}

/// Binds a pairing listener on `bind_addr` (e.g. `0.0.0.0:0` for LAN pairing
/// or `127.0.0.1:0` for local-only pairing) and creates a fresh code.
pub async fn start_pairing(bind_addr: &str, ttl_secs: u64) -> EngineResult<PairingStart> {
    let ttl_secs = ttl_secs.max(1);
    let listener = TcpListener::bind(bind_addr).await.map_err(|error| {
        EngineError::pairing(format!("cannot bind pairing listener on {bind_addr}: {error}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| EngineError::pairing(format!("cannot read pairing address: {error}")))?
        .port();
    let code = generate_pair_code(random_seed());
    Ok(PairingStart {
        code,
        port,
        expires_at_unix: now_unix().saturating_add(ttl_secs),
        listener,
        ttl: Duration::from_secs(ttl_secs),
    })
}

impl PairingStart {
    /// Waits for a TV to pair or for the code to expire.
    pub async fn run(self) -> EngineResult<PairedDevice> {
        let Self {
            code,
            listener,
            ttl,
            ..
        } = self;
        let deadline = Instant::now() + ttl;
        let expiry = tokio::time::sleep_until(deadline);
        tokio::pin!(expiry);

        loop {
            let (stream, peer) = tokio::select! {
                biased;
                _ = &mut expiry => {
                    return Err(EngineError::pairing("pairing code expired without a device"));
                }
                accepted = listener.accept() => accepted.map_err(|error| {
                    EngineError::pairing(format!("pairing listener failed: {error}"))
                })?,
            };

            if let Ok(Some((device_name, device_id))) = handle_connection(stream, &code).await {
                return Ok(PairedDevice {
                    device_name,
                    device_id,
                    endpoint: peer.to_string(),
                });
            }
            // Wrong code, malformed request or broken connection: keep waiting
            // until the pairing code expires.
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    expected_code: &str,
) -> std::io::Result<Option<(String, String)>> {
    let request = match tokio::time::timeout(REQUEST_TIMEOUT, read_request_line(&mut stream)).await
    {
        Ok(Ok(line)) => line,
        _ => {
            let _ = stream.write_all(b"ERR bad_request\n").await;
            let _ = stream.shutdown().await;
            return Ok(None);
        }
    };

    let Some((request_code, device_name)) = parse_pair_request(&request) else {
        let _ = stream.write_all(b"ERR bad_request\n").await;
        let _ = stream.shutdown().await;
        return Ok(None);
    };

    if request_code != expected_code {
        let _ = stream.write_all(b"ERR invalid_code\n").await;
        let _ = stream.shutdown().await;
        return Ok(None);
    }

    let device_id = format!("tv-{:08x}", fnv1a(device_name.as_bytes()) as u32);
    stream
        .write_all(format!("OK {device_id}\n").as_bytes())
        .await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(Some((device_name, device_id)))
}

async fn read_request_line(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buffer = Vec::with_capacity(64);
    let mut chunk = [0u8; 128];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.contains(&b'\n') || buffer.len() >= MAX_REQUEST_BYTES {
            break;
        }
    }
    let end = buffer
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(buffer.len());
    Ok(String::from_utf8_lossy(&buffer[..end]).trim().to_owned())
}

/// Parses `PAIR <6 digits> <device name>`.
fn parse_pair_request(line: &str) -> Option<(String, String)> {
    let mut parts = line.splitn(3, ' ');
    let command = parts.next()?;
    if !command.eq_ignore_ascii_case("PAIR") {
        return None;
    }
    let code = parts.next()?.trim();
    let device_name = parts.next()?.trim();
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if device_name.is_empty()
        || device_name.len() > MAX_DEVICE_NAME_BYTES
        || device_name.chars().any(char::is_control)
    {
        return None;
    }
    Some((code.to_owned(), device_name.to_owned()))
}

/// Formats a 6-digit pairing code from `seed`.
pub fn generate_pair_code(seed: u64) -> String {
    format!("{:06}", mix(seed) % 1_000_000)
}

/// Best-effort entropy for pairing codes: wall clock, process id and stack
/// address (ASLR). Codes are short-lived and bound to a single listener.
pub fn random_seed() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let stack_marker = 0u8;
    let address = std::ptr::addr_of!(stack_marker) as usize as u64;
    mix(now ^ pid.rotate_left(17) ^ address.rotate_left(41))
}

/// Current Unix timestamp in whole seconds.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn mix(mut value: u64) -> u64 {
    // SplitMix64 finalizer.
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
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

    #[test]
    fn pair_code_is_always_six_digits() {
        assert_eq!(generate_pair_code(0).len(), 6);
        for seed in [0u64, 1, 42, 999_999, 1_000_000, u64::MAX] {
            let code = generate_pair_code(seed);
            assert_eq!(code.len(), 6);
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        }
    }

    #[test]
    fn parses_pair_requests() {
        assert_eq!(
            parse_pair_request("PAIR 123456 Living room TV"),
            Some(("123456".into(), "Living room TV".into()))
        );
        assert_eq!(parse_pair_request("PAIR 12345 Name"), None);
        assert_eq!(parse_pair_request("PAIR abcdef Name"), None);
        assert_eq!(parse_pair_request("PAIR 123456 "), None);
        assert_eq!(parse_pair_request("JOIN 123456 Name"), None);
        assert_eq!(parse_pair_request("PAIR 123456 bad\nname"), None);
    }

    #[tokio::test]
    async fn wrong_code_keeps_session_open_and_right_code_pairs() {
        let session = start_pairing("127.0.0.1:0", 5).await.expect("bind");
        let code = session.code.clone();
        let port = session.port;
        let run = tokio::spawn(async move { session.run().await });

        // Wrong code first.
        let wrong_code = if code == "000000" { "000001" } else { "000000" };
        let mut wrong = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        wrong
            .write_all(format!("PAIR {wrong_code} Intruder\n").as_bytes())
            .await
            .unwrap();
        let mut reply = [0u8; 64];
        let read = wrong.read(&mut reply).await.unwrap();
        assert_eq!(&reply[..read], b"ERR invalid_code\n");
        drop(wrong);

        // Correct code on a fresh connection.
        let mut right = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        right
            .write_all(format!("PAIR {code} Living room TV\n").as_bytes())
            .await
            .unwrap();
        let read = right.read(&mut reply).await.unwrap();
        let response = String::from_utf8_lossy(&reply[..read]).into_owned();
        assert!(response.starts_with("OK tv-"), "response: {response}");
        let device_id = response.trim().trim_start_matches("OK ").to_owned();

        let paired = tokio::time::timeout(Duration::from_secs(2), run)
            .await
            .expect("pairing completed in time")
            .expect("task join")
            .expect("pairing succeeded");
        assert_eq!(paired.device_name, "Living room TV");
        assert_eq!(paired.device_id, device_id);
        assert!(paired.endpoint.starts_with("127.0.0.1:"));
        assert!(paired.device_id.starts_with("tv-"));
    }

    #[tokio::test]
    async fn pairing_expires_without_device() {
        let session = start_pairing("127.0.0.1:0", 1).await.expect("bind");
        let result = tokio::time::timeout(Duration::from_secs(3), session.run())
            .await
            .expect("expiry fired in time");
        match result {
            Err(EngineError::Pairing(message)) => assert!(message.contains("expired")),
            other => panic!("unexpected pairing result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_bind_address_is_reported() {
        let result = start_pairing("256.256.256.256:0", 5).await;
        assert!(matches!(result, Err(EngineError::Pairing(_))));
    }
}
