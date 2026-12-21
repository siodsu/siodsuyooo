//! Native, ring-based embedded client core (the non-post-quantum subset of
//! `shoes`), running in-process instead of spawning the `shoes` binary.
//!
//! This is the protocol subset that does **not** require the `cfal/*` forks or
//! AWS-LC (`ML-KEM`/`ML-DSA`): Direct dialing, SOCKS5, HTTP CONNECT, Trojan
//! and VLESS (without `vision`), over TCP, TLS (`ring`), gRPC and HTTPUpgrade.
//! REALITY, VMess, Shadowsocks, XHTTP, Hysteria2 and VLESS-vision remain on the
//! external `shoes` process runner.
//!
//! The entry points are [`outbound::connect_node`] (builds a byte stream to a
//! node for a given target) and [`tunnel::LocalProxy`] (a local SOCKS5
//! listener that forwards through a node on the daemon's runtime).

pub mod http_connect;
pub mod outbound;
pub mod socks5;
pub mod tls;
pub mod trojan;
pub mod tunnel;
pub mod vless;

use std::fmt;
use std::io;

pub use outbound::connect_node;
pub use outbound::supports_node;
pub use tunnel::{LocalProxy, TrafficSnapshot};

/// Target of a connection: the destination the client wants to reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

/// Failure while building an outbound connection to a node.
#[derive(Debug)]
pub enum OutboundError {
    Io(io::Error),
    /// The node requires a protocol/transport handled by the `shoes` process
    /// engine (REALITY, VMess, Shadowsocks, XHTTP, Hysteria2, VLESS-vision).
    Unsupported(String),
    /// The node or target is malformed.
    Invalid(String),
}

impl fmt::Display for OutboundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OutboundError::Io(error) => write!(f, "outbound I/O error: {error}"),
            OutboundError::Unsupported(message) => write!(f, "unsupported node: {message}"),
            OutboundError::Invalid(message) => write!(f, "invalid node: {message}"),
        }
    }
}

impl std::error::Error for OutboundError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            OutboundError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for OutboundError {
    fn from(error: io::Error) -> Self {
        OutboundError::Io(error)
    }
}

impl From<crate::stream_transport::TransportError> for OutboundError {
    fn from(error: crate::stream_transport::TransportError) -> Self {
        match error {
            crate::stream_transport::TransportError::Io(error) => OutboundError::Io(error),
            crate::stream_transport::TransportError::Unsupported(message) => {
                OutboundError::Unsupported(message)
            }
        }
    }
}
