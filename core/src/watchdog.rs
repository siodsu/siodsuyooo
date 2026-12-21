//! Traffic-hang watchdog.
//!
//! If the tunnel uploads data (`TX` grows) while nothing comes back (`RX`
//! stays at zero) for several consecutive ticks, the watchdog runs a health
//! check: **2 control requests through the tunnel + 1 direct request bypassing
//! the tunnel**. The direct request distinguishes a dead server from a lost
//! network: if the direct probe fails too, the network is down and no failover
//! is triggered.

use std::net::SocketAddr;
use std::time::Duration;

use engine::probe;

pub const DEFAULT_PROBE_HOST: &str = "gstatic.com";
pub const DEFAULT_PROBE_PORT: u16 = 443;
pub const DEFAULT_PROBE_PATH: &str = "/generate_204";

/// Watchdog tuning.
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// Minimum upload delta between two ticks to count as "TX is going".
    pub min_tx_delta: u64,
    /// Consecutive stalled ticks before probing starts.
    pub stall_ticks: u32,
    /// Number of control requests through the tunnel (default 2).
    pub tunnel_probes: u32,
    /// Timeout for a single probe.
    pub probe_timeout: Duration,
    /// Ticks to wait after a completed check before probing again.
    pub cooldown_ticks: u32,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            min_tx_delta: 1,
            stall_ticks: 2,
            tunnel_probes: 2,
            probe_timeout: probe::DEFAULT_PROBE_TIMEOUT,
            cooldown_ticks: 30,
        }
    }
}

/// Result of feeding one traffic sample into the watchdog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogAction {
    Idle,
    /// A hang is suspected; the caller should start [`verify`] and report the
    /// verdict through [`Watchdog::record_result`].
    Check { tx_delta: u64 },
}

/// Result of the tunnel/direct control requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// At least one tunnel probe succeeded: the tunnel is alive.
    Healthy,
    /// The direct probe also failed: the network is down, not the server.
    NetworkDown,
    /// Tunnel probes failed while the direct probe succeeded: server failure.
    ServerDown,
}

/// State machine that turns traffic counter samples into hang checks.
#[derive(Debug)]
pub struct Watchdog {
    config: WatchdogConfig,
    last_tx: u64,
    last_rx: u64,
    stall_ticks: u32,
    cooldown_ticks: u32,
    checking: bool,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self::new(WatchdogConfig::default())
    }
}

impl Watchdog {
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config,
            last_tx: 0,
            last_rx: 0,
            stall_ticks: 0,
            cooldown_ticks: 0,
            checking: false,
        }
    }

    pub fn config(&self) -> &WatchdogConfig {
        &self.config
    }

    /// Forgets the previous sample and any pending check (call on connect or
    /// disconnect).
    pub fn reset(&mut self) {
        self.last_tx = 0;
        self.last_rx = 0;
        self.stall_ticks = 0;
        self.cooldown_ticks = 0;
        self.checking = false;
    }

    pub fn is_checking(&self) -> bool {
        self.checking
    }

    /// Feeds cumulative `(tx_bytes, rx_bytes)` counters for one tick.
    pub fn observe(&mut self, tx_bytes: u64, rx_bytes: u64) -> WatchdogAction {
        let tx_delta = tx_bytes.saturating_sub(self.last_tx);
        let rx_delta = rx_bytes.saturating_sub(self.last_rx);
        self.last_tx = tx_bytes;
        self.last_rx = rx_bytes;

        if self.checking {
            return WatchdogAction::Idle;
        }
        if self.cooldown_ticks > 0 {
            self.cooldown_ticks -= 1;
            self.stall_ticks = 0;
            return WatchdogAction::Idle;
        }

        if tx_delta >= self.config.min_tx_delta && rx_delta == 0 {
            self.stall_ticks = self.stall_ticks.saturating_add(1);
        } else {
            self.stall_ticks = 0;
        }

        if self.stall_ticks >= self.config.stall_ticks.max(1) {
            self.stall_ticks = 0;
            self.checking = true;
            WatchdogAction::Check { tx_delta }
        } else {
            WatchdogAction::Idle
        }
    }

    /// Reports the verdict of a completed check and starts the cooldown.
    pub fn record_result(&mut self, verdict: Verdict) {
        self.checking = false;
        self.cooldown_ticks = self.config.cooldown_ticks;
        if verdict != Verdict::ServerDown {
            self.stall_ticks = 0;
        }
    }
}

/// Classifies a completed check from the direct probe and tunnel probe results.
///
/// Any successful tunnel probe means the tunnel is healthy. Otherwise the
/// direct probe decides: failing direct probe -> network is down; succeeding
/// direct probe -> the server is down.
pub fn classify(direct_ok: bool, tunnel_successes: u32, tunnel_probes: u32) -> Verdict {
    if tunnel_probes > 0 && tunnel_successes >= 1 {
        return Verdict::Healthy;
    }
    if !direct_ok {
        return Verdict::NetworkDown;
    }
    Verdict::ServerDown
}

/// Runs the health check: `config.tunnel_probes` (default 2) control requests
/// through `proxy` and, only if all of them fail, one direct request bypassing
/// the tunnel.
pub async fn verify(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    path: &str,
    config: &WatchdogConfig,
) -> Verdict {
    let probes = config.tunnel_probes.max(1);
    let mut tunnel_successes = 0u32;
    for _ in 0..probes {
        let ok = tokio::time::timeout(
            config.probe_timeout,
            probe::probe_https_through_socks(proxy, host, port, path),
        )
        .await
        .map(|result| result.is_ok())
        .unwrap_or(false);
        if ok {
            tunnel_successes += 1;
        }
    }
    if tunnel_successes >= 1 {
        return classify(true, tunnel_successes, probes);
    }

    let direct_ok = tokio::time::timeout(
        config.probe_timeout,
        probe::probe_https_direct(host, port, path),
    )
    .await
    .map(|result| result.is_ok())
    .unwrap_or(false);
    classify(direct_ok, tunnel_successes, probes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast_config() -> WatchdogConfig {
        WatchdogConfig {
            min_tx_delta: 1,
            stall_ticks: 2,
            tunnel_probes: 2,
            probe_timeout: Duration::from_millis(5),
            cooldown_ticks: 2,
        }
    }

    #[test]
    fn detects_tx_growing_while_rx_stays_zero() {
        let mut watchdog = Watchdog::new(fast_config());
        // Tick 1: upload grows, no download -> first stall.
        assert_eq!(watchdog.observe(100, 0), WatchdogAction::Idle);
        // Tick 2: upload grows again, download still zero -> check.
        assert_eq!(watchdog.observe(250, 0), WatchdogAction::Check { tx_delta: 150 });
        assert!(watchdog.is_checking());
        // While the check is running, further samples are ignored.
        assert_eq!(watchdog.observe(400, 0), WatchdogAction::Idle);
    }

    #[test]
    fn download_traffic_or_idle_tx_resets_the_stall_counter() {
        let mut watchdog = Watchdog::new(fast_config());
        assert_eq!(watchdog.observe(100, 0), WatchdogAction::Idle); // stall 1
        assert_eq!(watchdog.observe(200, 5), WatchdogAction::Idle); // rx arrived -> reset
        assert_eq!(watchdog.observe(300, 5), WatchdogAction::Idle); // stall 1
        assert_eq!(watchdog.observe(300, 5), WatchdogAction::Idle); // tx idle -> reset
        assert_eq!(watchdog.observe(400, 5), WatchdogAction::Idle); // stall 1
        assert_eq!(watchdog.observe(500, 5), WatchdogAction::Check { tx_delta: 100 });
    }

    #[test]
    fn cooldown_prevents_immediate_rechecks_and_reset_clears_state() {
        let mut watchdog = Watchdog::new(fast_config());
        watchdog.observe(100, 0);
        assert!(matches!(
            watchdog.observe(200, 0),
            WatchdogAction::Check { .. }
        ));
        watchdog.record_result(Verdict::NetworkDown);
        assert!(!watchdog.is_checking());

        // Cooldown of 2 ticks: no check even if TX keeps growing without RX.
        assert_eq!(watchdog.observe(300, 0), WatchdogAction::Idle);
        assert_eq!(watchdog.observe(400, 0), WatchdogAction::Idle);
        // After cooldown, two stalled ticks trigger a new check.
        assert_eq!(watchdog.observe(500, 0), WatchdogAction::Idle);
        assert!(matches!(
            watchdog.observe(600, 0),
            WatchdogAction::Check { .. }
        ));

        watchdog.reset();
        assert!(!watchdog.is_checking());
        assert_eq!(watchdog.observe(700, 0), WatchdogAction::Idle);
    }

    #[test]
    fn classify_verdicts() {
        // At least one tunnel probe succeeded -> healthy.
        assert_eq!(classify(false, 1, 2), Verdict::Healthy);
        assert_eq!(classify(true, 2, 2), Verdict::Healthy);
        // Both tunnel probes failed and direct probe failed -> network down.
        assert_eq!(classify(false, 0, 2), Verdict::NetworkDown);
        // Both tunnel probes failed but direct probe works -> server down.
        assert_eq!(classify(true, 0, 2), Verdict::ServerDown);
    }
}
