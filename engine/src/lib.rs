//! # engine
//!
//! Adapter around the vendored `shoes` network engine (`Vendor/shoes`):
//!
//! * [`model`] — nodes, protocols, security/transport layers, routing rules,
//!   subscription profile metadata and the persisted daemon state;
//! * [`subscription`] — share-link and Base64 subscription parsing
//!   (`vless://`, `vmess://`, `trojan://`, `ss://`, `hy2://`, `socks://`,
//!   `http://`);
//! * [`deeplink`] — application deep links (`<scheme>://import?url=...`,
//!   `<scheme>://connect?url=...`);
//! * [`device`] — persistent device identity sent to B2B panels;
//! * [`fetch`] — loading subscription payloads from files or HTTP(S), with
//!   device headers and profile metadata headers;
//! * [`config`] — generation of `shoes`-compatible YAML for the active node
//!   and routing policy;
//! * [`runner`] — supervision of the external `shoes` child process;
//! * [`embedded`] — compact in-process tunnel runtime (1–2 worker threads);
//! * [`stream_transport`] — carrier + transport assembly from a [`Node`]
//!   (the `NodeConfig` of the design docs) to a boxed byte stream;
//! * [`transport_http_upgrade`] / [`transport_grpc`] — HTTPUpgrade and gRPC
//!   transports over `hyper`/`h2`, exposed as `AsyncRead + AsyncWrite`;
//! * [`shoes_core`] — native ring-based outbound core (SOCKS5/HTTP/Trojan/
//!   VLESS-no-vision) plus a local SOCKS5 inbound;
//! * [`pairing`] — short-lived TV pairing listener;
//! * [`store`] — atomic persistence of state and credentials.
//!
//! Dependency versions (`tokio`, `rustls`, `serde`, ...) are pinned at the
//! workspace root to match `Vendor/shoes/Cargo.toml`, so the daemon and the
//! vendored engine stay ABI/feature-compatible.
//!
//! ## Embedded engine (vendoring `Vendor/shoes`)
//!
//! The tunnel now runs in-process through [`shoes_core`], a ring-based native
//! core for the protocol subset that does **not** need the `cfal/*` forks or
//! AWS-LC post-quantum crypto. Layering follows `shoes`:
//!
//! ```text
//! TCP -> (TLS ring) -> transport (TCP/gRPC/HTTPUpgrade) -> protocol
//! ```
//!
//! * [`shoes_core::outbound::connect_node`] builds a byte stream to a node for
//!   a target (`Direct`, SOCKS5, HTTP CONNECT, Trojan, VLESS-without-vision);
//! * [`shoes_core::tunnel::LocalProxy`] is a local SOCKS5 inbound that
//!   forwards each connection through the node;
//! * [`embedded::TunnelRuntime`] hosts the stack on 1–2 worker threads.
//!
//! The fork/PQ subset (REALITY, VMess, Shadowsocks, XHTTP, Hysteria2,
//! VLESS-vision) still falls back to the external `shoes` child via
//! [`runner::EngineRunner`], because it depends on `aws-lc-rs` (ML-KEM /
//! ML-DSA) and the `cfal/rustls` fork — which cannot be built in this
//! sandbox (no `cmake`/`nasm`) and have no `ring` equivalent.

#[allow(dead_code)]
pub mod branding;
pub mod config;
pub mod deeplink;
pub mod device;
pub mod embedded;
pub mod error;
pub mod fetch;
#[cfg(feature = "full-crypto")]
pub mod full_backend;
pub mod http_proxy;
pub mod model;
mod native;
pub mod pairing;
pub mod probe;
pub mod runner;
pub mod shoes_core;
pub mod store;
pub mod stream_transport;
pub mod subscription;
pub mod transport_grpc;
pub mod transport_http_upgrade;

pub use config::{
    PROXY_GROUP_NAME, TunSettings, chain_name, generate_config, generate_config_with_tun,
    generate_embedded_config, node_expressible,
};
pub use deeplink::{DeepLink, parse_deep_link, parse_deep_link_with_scheme};
pub use device::{DeviceInfo, HEADER_APP_VERSION, HEADER_DEVICE_OS, HEADER_HWID};
pub use embedded::{MAX_WORKER_THREADS, TunnelRuntime, DEFAULT_WORKER_THREADS};
pub use error::{EngineError, EngineResult};
pub use http_proxy::HttpProxy;
pub use fetch::{
    HttpUrl, LoadedSource, fetch_bytes, fetch_subscription, fetch_subscription_with_emulation,
    fetch_text, load_source, load_source_with_device, load_source_with_emulation,
    metadata_from_headers, parse_profile_title, parse_subscription_userinfo,
    parse_update_interval_hours, subscription_headers,
};
pub use model::*;
pub use native::NativeProxy;
pub use pairing::{PairedDevice, PairingStart, start_pairing};
pub use runner::EngineRunner;
pub use shoes_core::{LocalProxy, OutboundError, Target, TrafficSnapshot, connect_node, supports_node};
pub use store::{load as load_state, save as save_state, state_path};
pub use stream_transport::{
    BoxedIoStream, TransportError, format_authority, open_carrier, wrap_transport,
    xhttp_mode_name,
};
pub use subscription::{parse_subscription, parse_uri};
pub use transport_grpc::GrpcStream;

/// Whether `node` can be served in-process: either by the ring-based subset
/// or, with the `full-crypto` feature, by the embedded vendored `shoes` engine.
pub fn supports_native_node(node: &model::Node) -> bool {
    if supports_node(node) {
        return true;
    }
    #[cfg(feature = "full-crypto")]
    {
        node_expressible(node)
    }
    #[cfg(not(feature = "full-crypto"))]
    {
        let _ = node;
        false
    }
}
