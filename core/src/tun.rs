//! TUN traffic interception.
//!
//! On Linux the daemon can transparently capture all system traffic through a
//! `/dev/net/tun` device using `tun2proxy` (userspace TCP/IP stack + route
//! setup). On Android the TUN file descriptor is already opened by
//! `VpnService`, so [`start_tun_with_fd`] drives `tun2proxy` over that fd
//! without opening `/dev/net/tun` manually and without closing the fd (the
//! system owns it). In both cases traffic is forwarded to the embedded local
//! SOCKS5 proxy of the active node.

use std::net::SocketAddr;

use tokio::task::JoinHandle;

/// DNS strategy for the TUN stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TunDns {
    /// Fake-IP virtual DNS (default).
    #[default]
    Virtual,
    /// Resolve directly / rely on DNS server bypass.
    Direct,
    /// Send DNS queries over TCP.
    OverTcp,
}

/// TUN interception configuration.
#[derive(Debug, Clone)]
pub struct TunConfig {
    /// Local SOCKS5 proxy the TUN stack forwards traffic to.
    pub local_proxy: SocketAddr,
    /// Enable IPv6 forwarding.
    pub ipv6_enabled: bool,
    /// CIDR strings that bypass the tunnel (e.g. LAN / RF subnets).
    pub bypass: Vec<String>,
    pub dns: TunDns,
    /// Configure system routes / DNS (requires root-like privileges; ignored
    /// on Android where `VpnService` owns routing).
    pub setup_routes: bool,
}

/// Handle to a running TUN interception task.
pub struct TunHandle {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    cancel: tun2proxy::CancellationToken,
    join: JoinHandle<()>,
}

impl TunHandle {
    /// Stops the TUN stack. On Android this cancels `tun2proxy`, which drops
    /// the userspace device without closing the (system-owned) TUN fd.
    pub fn stop(&self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        self.cancel.cancel();
    }

    /// Whether the TUN task has finished.
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

/// Whether TUN interception is available on this build/host (Linux `/dev/net/tun`).
pub fn tun_supported() -> bool {
    cfg!(target_os = "linux") && std::path::Path::new("/dev/net/tun").exists()
}

/// Builds the common `tun2proxy` arguments.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn build_args(config: &TunConfig) -> Result<tun2proxy::Args, String> {
    use tun2proxy::{ArgDns, Args, ProxyParameters};

    let mut args = Args::default();
    let proxy_url = format!("socks5://{}", config.local_proxy);
    args.proxy = ProxyParameters::try_from(proxy_url.as_str())
        .map_err(|error| format!("invalid local proxy url: {error}"))?;
    args.ipv6_enabled = config.ipv6_enabled;
    args.dns = match config.dns {
        TunDns::Virtual => ArgDns::Virtual,
        TunDns::Direct => ArgDns::Direct,
        TunDns::OverTcp => ArgDns::OverTcp,
    };
    args.bypass = config
        .bypass
        .iter()
        .filter_map(|entry| entry.parse().ok())
        .collect();
    args.mtu = tun2proxy::DEFAULT_MTU;
    Ok(args)
}

/// Starts TUN interception forwarding to `config.local_proxy` (Linux / Android).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub async fn start_tun(config: TunConfig) -> Result<TunHandle, String> {
    use tun2proxy::CancellationToken;

    let mut args = build_args(&config)?;
    args.setup = config.setup_routes;

    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let join = tokio::spawn(async move {
        if let Err(error) =
            tun2proxy::general_run_async(args, tun2proxy::DEFAULT_MTU, false, task_cancel).await
        {
            eprintln!("core-daemon: tun2proxy stopped: {error}");
        }
    });
    Ok(TunHandle { cancel, join })
}

/// Starts TUN interception over an already-open TUN file descriptor (Android:
/// the fd comes from `VpnService.establish()`).
///
/// `setup_routes` is ignored (VpnService owns routing); `close_fd_on_drop` is
/// `false` so the system-owned fd is never closed by `tun2proxy`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub async fn start_tun_with_fd(
    config: TunConfig,
    fd: i32,
) -> Result<TunHandle, String> {
    use tun2proxy::CancellationToken;

    let mut args = build_args(&config)?;
    args.tun_fd = Some(fd);
    args.close_fd_on_drop = Some(false);
    // Routing is handled by `VpnService`; do not run any route/socket setup.
    args.setup = false;

    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let join = tokio::spawn(async move {
        if let Err(error) =
            tun2proxy::general_run_async(args, tun2proxy::DEFAULT_MTU, false, task_cancel).await
        {
            eprintln!("core-daemon: tun2proxy (fd) stopped: {error}");
        }
    });
    Ok(TunHandle { cancel, join })
}

/// TUN interception is only implemented on Linux / Android.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub async fn start_tun(_config: TunConfig) -> Result<TunHandle, String> {
    Err("TUN mode is supported on Linux (/dev/net/tun) and Android (VpnService fd) only".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn non_linux_reports_unsupported() {
        #[cfg(not(target_os = "linux"))]
        {
            let config = TunConfig {
                local_proxy: "127.0.0.1:1080".parse().unwrap(),
                ipv6_enabled: false,
                bypass: vec!["10.0.0.0/8".into()],
                dns: TunDns::Virtual,
                setup_routes: true,
            };
            assert!(!tun_supported());
            let error = match start_tun(config).await {
                Ok(_) => panic!("TUN must be unavailable on non-Linux"),
                Err(error) => error,
            };
            assert!(error.contains("Linux"));
        }
        #[cfg(target_os = "linux")]
        {
            // Availability depends on /dev/net/tun existing in the test environment.
            let _ = tun_supported();
        }
    }
}
