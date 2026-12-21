//! Outbound connection assembly: `Node` + `Target` -> boxed byte stream.

use tokio::net::TcpStream;

use crate::model::{Node, Protocol, Security, TransportOptions};
use crate::shoes_core::{Target, OutboundError};
use crate::stream_transport::{BoxedIoStream, wrap_transport};

/// Whether `node` can be handled by the embedded (ring-based) core.
pub fn supports_node(node: &Node) -> bool {
    let security_ok = matches!(node.security, Security::None | Security::Tls { .. });
    if !security_ok {
        return false;
    }
    let transport_ok = matches!(
        node.transport,
        TransportOptions::Tcp | TransportOptions::HttpUpgrade { .. } | TransportOptions::Grpc { .. }
    );
    if !transport_ok {
        return false;
    }
    matches!(
        node.protocol,
        Protocol::Vless { vision: false, .. }
            | Protocol::Trojan { .. }
            | Protocol::Socks { .. }
            | Protocol::Http { .. }
    )
}

/// Dials `node` and establishes a byte stream that tunnels to `target`.
pub async fn connect_node(node: &Node, target: &Target) -> Result<BoxedIoStream, OutboundError> {
    let tcp = TcpStream::connect((node.server.as_str(), node.port)).await?;
    let mut io: BoxedIoStream = Box::new(tcp);

    // 1. Security (TLS carrier) — applied first, before the transport.
    io = match &node.security {
        Security::None => io,
        Security::Tls { sni, insecure } => {
            let sni = sni.clone().unwrap_or_else(|| node.server.clone());
            crate::shoes_core::tls::wrap_tls(io, &sni, *insecure).await?
        }
        Security::Reality { .. } => {
            return Err(OutboundError::Unsupported(
                "REALITY requires the shoes process engine".into(),
            ));
        }
    };

    // 2. Transport wrapper (TCP / gRPC / HTTPUpgrade).
    io = wrap_transport(io, node).await?;

    // 3. Payload protocol handshake.
    match &node.protocol {
        Protocol::Vless { user_id, vision: false } => {
            Ok(crate::shoes_core::vless::connect(io, user_id, target).await?)
        }
        Protocol::Vless { .. } => Err(OutboundError::Unsupported(
            "VLESS vision requires the shoes process engine".into(),
        )),
        Protocol::Trojan { password } => {
            Ok(crate::shoes_core::trojan::connect(io, password, target).await?)
        }
        Protocol::Socks { username, password } => {
            Ok(crate::shoes_core::socks5::connect(io, target, username.as_deref(), password.as_deref()).await?)
        }
        Protocol::Http { username, password } => Ok(
            crate::shoes_core::http_connect::connect(io, target, username.as_deref(), password.as_deref())
                .await?,
        ),
        other => Err(OutboundError::Unsupported(format!(
            "{} requires the shoes process engine",
            other.display_name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Security, TransportOptions};

    #[test]
    fn support_matrix_matches_the_embedded_subset() {
        let base = Node {
            id: 1,
            name: "n".into(),
            protocol: Protocol::Trojan {
                password: "p".into(),
            },
            server: "127.0.0.1".into(),
            port: 443,
            security: Security::Tls {
                sni: None,
                insecure: false,
            },
            transport: TransportOptions::Tcp,
            fingerprint: None,
            source: None,
        };

        assert!(supports_node(&base));

        let mut vless = base.clone();
        vless.protocol = Protocol::Vless {
            user_id: "11111111-2222-3333-4444-555555555555".into(),
            vision: false,
        };
        assert!(supports_node(&vless));

        vless.protocol = Protocol::Vless {
            user_id: "11111111-2222-3333-4444-555555555555".into(),
            vision: true,
        };
        assert!(!supports_node(&vless));

        let mut vmess = base.clone();
        vmess.protocol = Protocol::Vmess {
            user_id: "11111111-2222-3333-4444-555555555555".into(),
            cipher: "auto".into(),
        };
        assert!(!supports_node(&vmess));

        let mut reality = base.clone();
        reality.security = Security::Reality {
            public_key: "pk".into(),
            short_id: "sid".into(),
            sni: None,
        };
        assert!(!supports_node(&reality));

        let mut grpc = base.clone();
        grpc.transport = TransportOptions::Grpc {
            service_name: "svc".into(),
            authority: None,
            multi_mode: false,
        };
        assert!(supports_node(&grpc));

        let mut xhttp = base.clone();
        xhttp.transport = TransportOptions::Xhttp {
            path: "/x".into(),
            host: None,
            mode: crate::model::XhttpMode::Auto,
        };
        assert!(!supports_node(&xhttp));

        let mut socks = base;
        socks.security = Security::None;
        socks.protocol = Protocol::Socks {
            username: None,
            password: None,
        };
        assert!(supports_node(&socks));
    }
}
