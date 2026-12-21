//! Unified in-process local SOCKS5 proxy handle.
//!
//! [`NativeProxy`] runs either the ring-based [`LocalProxy`] (protocol subset:
//! Direct/SOCKS5/HTTP CONNECT/Trojan/VLESS-over-TCP/gRPC/HTTPUpgrade) or, with
//! the `full-crypto` feature, the embedded vendored `shoes` engine (REALITY,
//! XHTTP, Hysteria2, VMess, Shadowsocks, VLESS-vision, WebSocket).

use std::net::SocketAddr;

use crate::error::{EngineError, EngineResult};
use crate::model::{Node, NodeId, PersistedState};
use crate::shoes_core::{LocalProxy, TrafficSnapshot, supports_node};

enum Backend {
    Ring(LocalProxy),
    #[cfg(feature = "full-crypto")]
    Full(crate::full_backend::EmbeddedEngine),
}

/// A running in-process local SOCKS5 proxy for one node.
pub struct NativeProxy {
    /// Local SOCKS5 listen address (`127.0.0.1:<ephemeral>`).
    pub local_addr: SocketAddr,
    backend: Backend,
}

impl NativeProxy {
    /// Starts the best available in-process backend for `node_id`.
    pub async fn start(state: &PersistedState, node_id: NodeId) -> EngineResult<Self> {
        let node: Node = state.node(node_id).cloned().ok_or_else(|| {
            EngineError::Config(format!("node {node_id} not found"))
        })?;

        if supports_node(&node) {
            let proxy = LocalProxy::start(node).await?;
            return Ok(Self {
                local_addr: proxy.local_addr,
                backend: Backend::Ring(proxy),
            });
        }

        #[cfg(feature = "full-crypto")]
        {
            let engine = crate::full_backend::EmbeddedEngine::start_for(state, node_id).await?;
            let local_addr = engine.local_addr();
            Ok(Self {
                local_addr,
                backend: Backend::Full(engine),
            })
        }

        #[cfg(not(feature = "full-crypto"))]
        {
            let _ = state;
            Err(EngineError::EngineUnavailable(format!(
                "node {} ({}) needs the native `full-crypto` engine feature (REALITY/XHTTP/Hysteria2/VMess/Shadowsocks/VLESS-vision)",
                node.id,
                node.protocol.display_name(),
            )))
        }
    }

    /// Cumulative traffic counters of the tunnel (zero for the embedded backend).
    pub fn traffic(&self) -> TrafficSnapshot {
        match &self.backend {
            Backend::Ring(proxy) => proxy.traffic(),
            #[cfg(feature = "full-crypto")]
            Backend::Full(_) => TrafficSnapshot::default(),
        }
    }

    /// Signals the proxy to stop.
    pub fn shutdown(&self) {
        match &self.backend {
            Backend::Ring(proxy) => proxy.shutdown(),
            #[cfg(feature = "full-crypto")]
            Backend::Full(engine) => engine.shutdown(),
        }
    }

    /// Whether the proxy background task has finished.
    pub fn is_finished(&self) -> bool {
        match &self.backend {
            Backend::Ring(proxy) => proxy.is_finished(),
            #[cfg(feature = "full-crypto")]
            Backend::Full(engine) => engine.is_finished(),
        }
    }
}
