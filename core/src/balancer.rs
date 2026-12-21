//! Latency/jitter measurement through the active embedded tunnel and best-node
//! selection by the active [`FilterScenario`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use engine::{EngineError, LocalProxy, Node, NodeId, probe};
use ipc::PingStatus;

use crate::rules::FilterScenario;

/// Probe target used for end-to-end latency/jitter measurement.
pub const TARGET_HOST: &str = "gstatic.com";
pub const TARGET_PORT: u16 = 443;
pub const TARGET_PATH: &str = "/generate_204";
/// Number of HTTPS requests averaged into one measurement.
pub const DEFAULT_SAMPLES: u32 = 3;

/// Google services probed for real end-to-end latency (host, path).
pub const GOOGLE_PING_TARGETS: [(&'static str, &'static str); 4] = [
    ("gstatic.com", "/generate_204"),
    ("google.com", "/"),
    ("youtube.com", "/"),
    ("googleapis.com", "/"),
];
/// Timeout of a single Google HTTPS probe.
pub const GOOGLE_PING_TIMEOUT: Duration = Duration::from_millis(3000);
/// Maximum number of nodes pinged concurrently.
pub const PING_CONCURRENCY: usize = 4;

/// Result of a Google-services latency measurement for one node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PingResult {
    /// Median latency in milliseconds (`None` when every probe failed).
    pub latency_ms: Option<u32>,
    pub status: PingStatus,
}

/// Median of the supplied durations, in milliseconds.
fn median_ms(durations: &[Duration]) -> u32 {
    if durations.is_empty() {
        return 0;
    }
    let mut values: Vec<u32> = durations
        .iter()
        .map(|duration| u32::try_from(duration.as_millis()).unwrap_or(u32::MAX))
        .collect();
    values.sort_unstable();
    let mid = values.len() / 2;
    if values.len() % 2 == 0 {
        ((u64::from(values[mid - 1]) + u64::from(values[mid])) / 2) as u32
    } else {
        values[mid]
    }
}

enum ProbeOutcome {
    Ok(Duration),
    Timeout,
    Error(String),
}

/// Measures real end-to-end latency to Google services through `proxy` (a
/// local SOCKS5 endpoint backed by an active or temporary tunnel).
///
/// The four Google probes are sent concurrently as real HTTPS GET requests
/// (TLS/REALITY/XHTTP/gRPC session setup + HTTP response) with a 3 second
/// timeout each; the returned latency is the median of the successful probes.
pub async fn ping_google_services_via_proxy(proxy: SocketAddr) -> PingResult {
    let mut set = tokio::task::JoinSet::new();
    for (host, path) in GOOGLE_PING_TARGETS {
        set.spawn(async move {
            let probe = probe::probe_https_through_socks(proxy, host, TARGET_PORT, path);
            match tokio::time::timeout(GOOGLE_PING_TIMEOUT, probe).await {
                Ok(Ok(duration)) => ProbeOutcome::Ok(duration),
                Ok(Err(error)) => ProbeOutcome::Error(format!("{host}: {error}")),
                Err(_) => ProbeOutcome::Timeout,
            }
        });
    }

    let mut durations = Vec::new();
    let mut timeouts = 0u32;
    let mut last_error: Option<String> = None;
    while let Some(joined) = set.join_next().await {
        match joined {
            Ok(ProbeOutcome::Ok(duration)) => durations.push(duration),
            Ok(ProbeOutcome::Timeout) => timeouts += 1,
            Ok(ProbeOutcome::Error(reason)) => last_error = Some(reason),
            Err(join_error) => last_error = Some(format!("ping task failed: {join_error}")),
        }
    }

    if !durations.is_empty() {
        return PingResult {
            latency_ms: Some(median_ms(&durations)),
            status: PingStatus::Ok,
        };
    }
    if timeouts > 0 {
        return PingResult {
            latency_ms: None,
            status: PingStatus::Timeout,
        };
    }
    PingResult {
        latency_ms: None,
        status: PingStatus::Error(
            last_error.unwrap_or_else(|| "no Google probe completed".to_owned()),
        ),
    }
}

/// Brings up a temporary in-process tunnel for `node` on an ephemeral local
/// port and measures real end-to-end latency to Google services through it.
pub async fn ping_google_services(node: &Node) -> PingResult {
    let proxy = match LocalProxy::start(node.clone()).await {
        Ok(proxy) => proxy,
        Err(error) => {
            return PingResult {
                latency_ms: None,
                status: PingStatus::Error(format!("temporary tunnel failed: {error}")),
            };
        }
    };
    let result = ping_google_services_via_proxy(proxy.local_addr).await;
    proxy.shutdown();
    result
}

/// Aggregated latency and jitter of a node in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencyStats {
    pub ping_ms: u32,
    pub jitter_ms: u32,
    pub samples: u32,
}

impl LatencyStats {
    /// Computes the average latency and the mean absolute difference between
    /// consecutive samples (jitter). Returns `None` for an empty slice.
    pub fn from_samples(samples: &[Duration]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let values: Vec<u32> = samples
            .iter()
            .map(|duration| u32::try_from(duration.as_millis()).unwrap_or(u32::MAX))
            .collect();
        let total: u64 = values.iter().map(|value| u64::from(*value)).sum();
        let ping_ms = (total / values.len() as u64) as u32;
        let jitter_ms = if values.len() < 2 {
            0
        } else {
            let differences: u64 = values
                .windows(2)
                .map(|pair| u64::from(pair[0].abs_diff(pair[1])))
                .sum();
            (differences / (values.len() as u64 - 1)) as u32
        };
        Some(Self {
            ping_ms,
            jitter_ms,
            samples: values.len() as u32,
        })
    }
}

/// Measures latency and jitter **through the active tunnel**: opens `samples`
/// fresh connections through the local SOCKS5 proxy of the embedded
/// `LocalProxy` and performs an HTTPS GET to `https://gstatic.com/generate_204`
/// each time.
pub async fn measure_tunnel(proxy: SocketAddr, samples: u32) -> Result<LatencyStats, EngineError> {
    let count = samples.clamp(1, 10);
    let mut durations = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let duration = tokio::time::timeout(
            probe::DEFAULT_PROBE_TIMEOUT,
            probe::probe_https_through_socks(proxy, TARGET_HOST, TARGET_PORT, TARGET_PATH),
        )
        .await
        .map_err(|_| EngineError::http("latency probe through the tunnel timed out"))??;
        durations.push(duration);
    }
    LatencyStats::from_samples(&durations)
        .ok_or_else(|| EngineError::http("no latency samples collected"))
}

/// Chooses nodes according to a [`FilterScenario`] and their measured latency.
#[derive(Debug, Default)]
pub struct Balancer {
    scenario: FilterScenario,
    metrics: HashMap<NodeId, LatencyStats>,
}

impl Balancer {
    pub fn new(scenario: FilterScenario) -> Self {
        Self {
            scenario,
            metrics: HashMap::new(),
        }
    }

    pub fn scenario(&self) -> &FilterScenario {
        &self.scenario
    }

    pub fn set_scenario(&mut self, scenario: FilterScenario) {
        self.scenario = scenario;
    }

    /// Stores the latest measurement for `node_id`.
    pub fn record(&mut self, node_id: NodeId, stats: LatencyStats) {
        self.metrics.insert(node_id, stats);
    }

    pub fn metrics(&self, node_id: NodeId) -> Option<LatencyStats> {
        self.metrics.get(&node_id).copied()
    }

    pub fn clear_metrics(&mut self) {
        self.metrics.clear();
    }

    /// Whether `node` passes the active scenario with its measured ping.
    pub fn allows(&self, node: &Node) -> bool {
        let ping_ms = self.metrics.get(&node.id).map(|stats| stats.ping_ms);
        self.scenario.allows(node, ping_ms)
    }

    /// Allowed nodes (excluding `exclude`) ranked best-first by measured ping,
    /// then jitter, then id. Unmeasured nodes sort after measured ones.
    pub fn ranked(&self, nodes: &[Node], exclude: Option<NodeId>) -> Vec<NodeId> {
        let mut ranked: Vec<(u32, u32, NodeId)> = nodes
            .iter()
            .filter(|node| Some(node.id) != exclude && self.allows(node))
            .map(|node| {
                let (ping, jitter) = self
                    .metrics
                    .get(&node.id)
                    .map(|stats| (stats.ping_ms, stats.jitter_ms))
                    .unwrap_or((u32::MAX, u32::MAX));
                (ping, jitter, node.id)
            })
            .collect();
        ranked.sort_unstable();
        ranked.into_iter().map(|(_, _, id)| id).collect()
    }

    /// Best allowed node according to the active scenario.
    pub fn best(&self, nodes: &[Node], exclude: Option<NodeId>) -> Option<NodeId> {
        self.ranked(nodes, exclude).into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::model::{Protocol, Security, TransportOptions};

    fn node(id: u32, name: &str) -> Node {
        Node {
            id,
            name: name.into(),
            protocol: Protocol::Vless {
                user_id: "uuid".into(),
                vision: false,
            },
            server: "example.com".into(),
            port: 443,
            security: Security::None,
            transport: TransportOptions::Tcp,
            fingerprint: None,
            source: None,
        }
    }

    #[test]
    fn latency_stats_compute_ping_and_jitter() {
        let samples = [
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(30),
        ];
        let stats = LatencyStats::from_samples(&samples).unwrap();
        assert_eq!(stats.ping_ms, 20);
        assert_eq!(stats.jitter_ms, 10);
        assert_eq!(stats.samples, 3);

        let single = LatencyStats::from_samples(&[Duration::from_millis(42)]).unwrap();
        assert_eq!(single.ping_ms, 42);
        assert_eq!(single.jitter_ms, 0);
        assert_eq!(single.samples, 1);

        assert!(LatencyStats::from_samples(&[]).is_none());

        // Uneven differences: |10-40|=30, |40-40|=0 -> mean 15.
        let uneven = LatencyStats::from_samples(&[
            Duration::from_millis(10),
            Duration::from_millis(40),
            Duration::from_millis(40),
        ])
        .unwrap();
        assert_eq!(uneven.ping_ms, 30);
        assert_eq!(uneven.jitter_ms, 15);
    }

    #[test]
    fn balancer_ranks_by_ping_then_jitter_then_id_and_skips_excluded() {
        let nodes = vec![
            node(1, "Frankfurt DE"),
            node(2, "Amsterdam NL"),
            node(3, "Paris FR"),
            node(4, "Frankfurt 2 DE"),
        ];
        let scenario = FilterScenario::exclude().with_countries(&["DE"]);
        let mut balancer = Balancer::new(scenario);

        // Frankfurt nodes are excluded by the scenario.
        assert!(!balancer.allows(&nodes[0]));
        assert!(balancer.allows(&nodes[1]));

        // Measurement: node 2 = 90ms/10ms, node 3 = 30ms/5ms.
        balancer.record(
            2,
            LatencyStats {
                ping_ms: 90,
                jitter_ms: 10,
                samples: 3,
            },
        );
        balancer.record(
            3,
            LatencyStats {
                ping_ms: 30,
                jitter_ms: 5,
                samples: 3,
            },
        );

        assert_eq!(balancer.ranked(&nodes, None), vec![3, 2]);
        assert_eq!(balancer.best(&nodes, None), Some(3));
        // Excluding the best node falls through to the next best.
        assert_eq!(balancer.best(&nodes, Some(3)), Some(2));
        assert_eq!(balancer.ranked(&nodes, Some(3)), vec![2]);
    }

    #[test]
    fn balancer_prefer_only_uses_whitelist_and_ping_limit() {
        let nodes = vec![
            node(1, "Frankfurt premium"),
            node(2, "Amsterdam free"),
            node(3, "Paris premium"),
        ];
        let scenario = FilterScenario::prefer_only()
            .with_tags(&["premium"])
            .with_max_ping_ms(100);
        let mut balancer = Balancer::new(scenario);

        // No metrics yet: unknown ping passes; only premium tags allowed.
        assert_eq!(balancer.ranked(&nodes, None), vec![1, 3]);

        // Node 1 measured slow -> excluded by max_ping; node 3 fast.
        balancer.record(
            1,
            LatencyStats {
                ping_ms: 180,
                jitter_ms: 10,
                samples: 1,
            },
        );
        balancer.record(
            3,
            LatencyStats {
                ping_ms: 50,
                jitter_ms: 2,
                samples: 1,
            },
        );
        assert_eq!(balancer.best(&nodes, None), Some(3));

        // Tie-breaking: equal ping, lower jitter wins.
        balancer.record(
            1,
            LatencyStats {
                ping_ms: 50,
                jitter_ms: 20,
                samples: 1,
            },
        );
        assert_eq!(balancer.best(&nodes, None), Some(3));
        balancer.record(
            1,
            LatencyStats {
                ping_ms: 50,
                jitter_ms: 1,
                samples: 1,
            },
        );
        assert_eq!(balancer.best(&nodes, None), Some(1));
    }

    #[test]
    fn google_ping_targets_and_median() {
        assert_eq!(GOOGLE_PING_TARGETS.len(), 4);
        assert!(GOOGLE_PING_TARGETS.iter().any(|(host, _)| *host == "gstatic.com"));
        assert!(GOOGLE_PING_TARGETS.iter().any(|(host, _)| *host == "google.com"));
        assert!(GOOGLE_PING_TARGETS.iter().any(|(host, _)| *host == "youtube.com"));
        assert!(GOOGLE_PING_TARGETS.iter().any(|(host, _)| *host == "googleapis.com"));
        assert_eq!(median_ms(&[]), 0);
        assert_eq!(median_ms(&[Duration::from_millis(40)]), 40);
        assert_eq!(
            median_ms(&[
                Duration::from_millis(10),
                Duration::from_millis(90),
                Duration::from_millis(30),
            ]),
            30
        );
        assert_eq!(
            median_ms(&[
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(30),
                Duration::from_millis(40),
            ]),
            25
        );
    }
}
