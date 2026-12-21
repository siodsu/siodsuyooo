//! TUN interception on Windows via `wintun` (through `tun2proxy`).
//!
//! Enabled with `--features tun`. `tun2proxy` creates a `wintun` adapter
//! (`tun::Configuration` with a device GUID on Windows) and forwards packets
//! to the given local SOCKS5 proxy. The `wintun.dll` driver must be placed
//! next to the executable at runtime.

use std::net::SocketAddr;

use tokio::task::JoinHandle;

/// Handle to a running TUN interception task.
pub struct TunHandle {
    cancel: tun2proxy::CancellationToken,
    join: JoinHandle<()>,
}

impl TunHandle {
    /// Stops the TUN stack and tears down the wintun adapter.
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    /// Whether the TUN task has finished.
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

/// Starts TUN interception forwarding to the local SOCKS5 `proxy`.
pub async fn start_tun(proxy: SocketAddr) -> Result<TunHandle, String> {
    use tun2proxy::{Args, CancellationToken, ProxyParameters};

    let mut args = Args::default();
    args.proxy = ProxyParameters::try_from(format!("socks5://{proxy}").as_str())
        .map_err(|error| format!("invalid local proxy url: {error}"))?;
    // Routing / DNS setup is performed by tun2proxy on Windows.
    args.setup = true;
    args.mtu = tun2proxy::DEFAULT_MTU;

    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let join = tokio::spawn(async move {
        if let Err(error) =
            tun2proxy::general_run_async(args, tun2proxy::DEFAULT_MTU, false, task_cancel).await
        {
            eprintln!("app-windows: tun2proxy stopped: {error}");
        }
    });
    Ok(TunHandle { cancel, join })
}
