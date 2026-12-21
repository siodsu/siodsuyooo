//! VLESS outbound client (TCP, no `vision`, no encryption).

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::shoes_core::Target;
use crate::stream_transport::BoxedIoStream;

const COMMAND_TCP: u8 = 0x01;
const ADDR_IPV4: u8 = 0x01;
const ADDR_DOMAIN: u8 = 0x02;
const ADDR_IPV6: u8 = 0x03;

/// Sends the VLESS request header and reads the 2-byte response, returning
/// the stream ready for raw traffic.
pub async fn connect(
    mut io: BoxedIoStream,
    user_id: &str,
    target: &Target,
) -> io::Result<BoxedIoStream> {
    let uuid = parse_uuid(user_id)?;

    let mut header = Vec::with_capacity(24 + target.host.len());
    header.push(0x00); // version
    header.extend_from_slice(&uuid);
    header.push(0x00); // addons length (none)
    header.push(COMMAND_TCP);
    header.extend_from_slice(&target.port.to_be_bytes());
    push_address(&mut header, &target.host);

    io.write_all(&header).await?;

    // Response: [version][addons-length][addons...]. For plain VLESS this is
    // exactly two bytes; tolerate and drain any addons.
    let mut response = [0u8; 2];
    io.read_exact(&mut response).await?;
    let addons_len = response[1] as usize;
    if addons_len > 0 {
        let mut addons = vec![0u8; addons_len];
        io.read_exact(&mut addons).await?;
    }
    Ok(io)
}

fn push_address(buf: &mut Vec<u8>, host: &str) {
    match host.parse::<Ipv4Addr>() {
        Ok(ip) => {
            buf.push(ADDR_IPV4);
            buf.extend_from_slice(&ip.octets());
        }
        Err(_) => match host.parse::<Ipv6Addr>() {
            Ok(ip) => {
                buf.push(ADDR_IPV6);
                buf.extend_from_slice(&ip.octets());
            }
            Err(_) => {
                buf.push(ADDR_DOMAIN);
                buf.push(host.len() as u8);
                buf.extend_from_slice(host.as_bytes());
            }
        },
    }
}

/// Parses a canonical UUID string into its 16 raw bytes.
pub(crate) fn parse_uuid(user_id: &str) -> io::Result<[u8; 16]> {
    let compact: String = user_id.chars().filter(|ch| *ch != '-').collect();
    if compact.len() != 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid VLESS user_id `{user_id}`"),
        ));
    }
    let mut out = [0u8; 16];
    for (index, chunk) in compact.as_bytes().chunks_exact(2).enumerate() {
        let high = hex_nibble(chunk[0])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid UUID hex"))?;
        let low = hex_nibble(chunk[1])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid UUID hex"))?;
        out[index] = (high << 4) | low;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn vless_sends_request_header_and_waits_response() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Parse the header the server would receive.
            let mut version = [0u8; 1];
            stream.read_exact(&mut version).await.unwrap();
            assert_eq!(version[0], 0x00);
            let mut uuid = [0u8; 16];
            stream.read_exact(&mut uuid).await.unwrap();
            assert_eq!(
                uuid,
                parse_uuid("11111111-2222-3333-4444-555555555555").unwrap()
            );
            let mut addons_len = [0u8; 1];
            stream.read_exact(&mut addons_len).await.unwrap();
            assert_eq!(addons_len[0], 0x00);
            let mut command = [0u8; 1];
            stream.read_exact(&mut command).await.unwrap();
            assert_eq!(command[0], 0x01);
            let mut port = [0u8; 2];
            stream.read_exact(&mut port).await.unwrap();
            assert_eq!(u16::from_be_bytes(port), 443);
            let mut atyp = [0u8; 1];
            stream.read_exact(&mut atyp).await.unwrap();
            assert_eq!(atyp[0], 0x02);
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.unwrap();
            let mut host = vec![0u8; len[0] as usize];
            stream.read_exact(&mut host).await.unwrap();
            assert_eq!(host, b"example.com");

            // Reply 2 bytes and echo.
            stream.write_all(&[0x00, 0x00]).await.unwrap();
            let mut buf = [0u8; 32];
            let n = stream.read(&mut buf).await.unwrap();
            stream.write_all(&buf[..n]).await.unwrap();
        });

        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut stream = connect(
            Box::new(tcp),
            "11111111-2222-3333-4444-555555555555",
            &Target {
                host: "example.com".into(),
                port: 443,
            },
        )
        .await
        .unwrap();
        stream.write_all(b"vless-data").await.unwrap();
        let mut out = [0u8; 10];
        stream.read_exact(&mut out).await.unwrap();
        assert_eq!(&out, b"vless-data");
    }

    #[test]
    fn parses_uuids() {
        let uuid = parse_uuid("11111111-2222-3333-4444-555555555555").unwrap();
        assert_eq!(uuid[0], 0x11);
        assert_eq!(uuid[15], 0x55);
        assert!(parse_uuid("not-a-uuid").is_err());
        assert!(parse_uuid("11111111").is_err());
    }
}
