//! Background daemon logic: owns the engine process, persisted state,
//! failover supervision and the TV pairing listener.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use engine::{
    ClientEmulation, DeviceInfo, EngineError, EngineRunner, PersistedState, ProfileMetadata,
    RouteMode as EngineRouteMode, RoutingConfig, RuleAction as EngineRuleAction,
    RuleMatcher as EngineRuleMatcher, RuleSpec as EngineRuleSpec, TunSettings,
    generate_config_with_tun, load_source_with_emulation,
};
use ipc::{
    AutoSelectMode, AutoSwitched, Command, ConnectionPhase, DaemonConnection, EmulationMode,
    ErrorCode, ErrorPayload, Event, IpcError, NodeDown, NodeId, NodePingUpdated, NodeSummary,
    PingStatus, ProfileInfo, Request, ResponsePayload, RouteMode, RuleAction, RuleMatcher,
    RuleSpec, RulesSummary, SetAutoSelect, StatusChanged, StatusSnapshot, SubscriptionSummary,
    TrafficQuota, TrafficTick, TvPairSuccess, TvPairingStarted,
};
use tokio::sync::broadcast;

use crate::balancer::{self, Balancer};
use crate::notify;
use crate::rules::FilterScenario;
use crate::tun::{self, TunConfig, TunDns, TunHandle};
use crate::tv_pair::{self, TvReceiver};
use crate::watchdog::{self, Verdict, Watchdog, WatchdogAction, WatchdogConfig};

/// How often traffic counters are sampled and pushed to the UI.
pub const TRAFFIC_TICK_INTERVAL: Duration = Duration::from_secs(1);
/// How often the active tunnel's latency/jitter is measured (when connected
/// through the embedded `LocalProxy`).
pub const LATENCY_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
/// Capacity of the event broadcast channel; slow UI clients lag and resync
/// from the latest status event instead of blocking the daemon.
const EVENT_CHANNEL_CAPACITY: usize = 64;

struct CoreState {
    persisted: PersistedState,
    phase: ConnectionPhase,
    since_unix: u64,
    connected_since: Option<Instant>,
    engine_pid: Option<u32>,
    /// Node the running engine was started with (differs from selected when
    /// disconnected or after a selection change without connect).
    active_node: Option<NodeId>,
    /// In-process embedded tunnel (None when using the external `shoes` child).
    native: Option<engine::NativeProxy>,
    /// TUN interception task forwarding system traffic to `native`.
    tun: Option<TunHandle>,
    rx_bytes: u64,
    tx_bytes: u64,
    last_rx_sample: u64,
    last_tx_sample: u64,
    last_sample_at: Option<Instant>,
}

struct Inner {
    /// Serialises engine process start/stop. Held across `.await` points.
    engine: tokio::sync::Mutex<EngineRunner>,
    /// Serialises lifecycle transitions (connect/disconnect/switch/failover).
    lifecycle: tokio::sync::Mutex<()>,
    /// Short-lived critical sections only; never held across `.await`.
    state: Mutex<CoreState>,
    events: broadcast::Sender<Event>,
    data_dir: PathBuf,
    engine_config_path: PathBuf,
    /// Legacy bind hint kept for API compatibility (pairing now uses an
    /// ephemeral port chosen by `tiny_http`).
    _pair_bind: String,
    pairing_serial: AtomicU64,
    /// Cancel flag of the currently active TV pairing receiver.
    pairing_cancel: Mutex<Option<Arc<AtomicBool>>>,
    tun: TunSettings,
    /// Persistent device identity sent to B2B subscription panels.
    device: DeviceInfo,
    /// Active filtering scenario + measured latency per node.
    balancer: Mutex<Balancer>,
    /// Traffic-hang watchdog state machine.
    watchdog: Mutex<Watchdog>,
    /// Whether to start TUN interception for embedded tunnels (`--tun`).
    tun_mode: AtomicBool,
    /// Preferred work mode from UI settings ("Сеть"): true = TUN, false = proxy.
    work_mode_tun: AtomicBool,
    /// Local HTTP bridge backing the automatic Windows system proxy.
    #[cfg(windows)]
    http_proxy: Mutex<Option<engine::HttpProxy>>,
}

impl Inner {
    fn lock_state(&self) -> MutexGuard<'_, CoreState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Handle to the daemon; cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct Daemon {
    inner: Arc<Inner>,
}

impl Daemon {
    /// Creates a daemon bound to `data_dir` (created if needed), loading any
    /// previously persisted state.
    pub fn new(
        data_dir: PathBuf,
        engine_bin: Option<PathBuf>,
        pair_bind: String,
    ) -> Result<Self, EngineError> {
        std::fs::create_dir_all(&data_dir)?;
        let persisted = engine::load_state(&data_dir)?;
        let device = DeviceInfo::load_or_create(&data_dir)?;
        let runner = match engine_bin {
            Some(bin) => EngineRunner::new(bin),
            None => EngineRunner::from_env(),
        };
        let (events, _initial_receiver) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let engine_config_path = data_dir.join("engine.yaml");
        Ok(Self {
            inner: Arc::new(Inner {
                engine: tokio::sync::Mutex::new(runner),
                lifecycle: tokio::sync::Mutex::new(()),
                state: Mutex::new(CoreState {
                    persisted,
                    phase: ConnectionPhase::Disconnected,
                    since_unix: now_unix(),
                    connected_since: None,
                    engine_pid: None,
                    active_node: None,
                    native: None,
                    tun: None,
                    rx_bytes: 0,
                    tx_bytes: 0,
                    last_rx_sample: 0,
                    last_tx_sample: 0,
                    last_sample_at: None,
                }),
                events,
                data_dir,
                engine_config_path,
                _pair_bind: pair_bind,
                pairing_serial: AtomicU64::new(0),
                pairing_cancel: Mutex::new(None),
                tun: TunSettings::default(),
                device,
                balancer: Mutex::new(Balancer::default()),
                watchdog: Mutex::new(Watchdog::default()),
                tun_mode: AtomicBool::new(false),
                work_mode_tun: AtomicBool::new(false),
                #[cfg(windows)]
                http_proxy: Mutex::new(None),
            }),
        })
    }

    /// Enables or disables TUN interception for embedded tunnels.
    pub fn set_tun_mode(&self, enabled: bool) {
        self.inner.tun_mode.store(enabled, Ordering::Relaxed);
    }

    /// Spawns the periodic traffic sampling, watchdog, latency measurement and
    /// engine supervision tasks.
    pub fn spawn_background_tasks(&self) {
        let daemon = self.clone();
        tokio::spawn(async move {
            let mut traffic = tokio::time::interval(TRAFFIC_TICK_INTERVAL);
            traffic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut latency = tokio::time::interval(LATENCY_REFRESH_INTERVAL);
            latency.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip the immediate first latency tick.
            latency.tick().await;
            loop {
                tokio::select! {
                    _ = traffic.tick() => daemon.tick().await,
                    _ = latency.tick() => {
                        let _ = daemon.refresh_latency(balancer::DEFAULT_SAMPLES).await;
                    }
                }
            }
        });
    }

    /// Replaces the active server-filtering scenario used by the balancer.
    #[allow(dead_code)]
    pub fn set_scenario(&self, scenario: FilterScenario) {
        self.inner
            .balancer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_scenario(scenario);
    }

    /// Returns a copy of the active filtering scenario.
    #[allow(dead_code)]
    pub fn scenario(&self) -> FilterScenario {
        self.inner
            .balancer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .scenario()
            .clone()
    }

    // ------------------------------------------------------------------
    // Public facade for embedded (non-IPC) hosts such as `android-jni`.
    // ------------------------------------------------------------------

    /// Starts the tunnel on `node_id`.
    pub async fn connect(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_connect(node_id).await
    }

    /// Stops the tunnel.
    pub async fn disconnect(&self) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_disconnect().await
    }

    /// Switches the active node.
    pub async fn switch_node(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_switch_node(node_id).await
    }

    /// Refreshes the subscription from `url`.
    pub async fn update_subscription(
        &self,
        url: String,
    ) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_update_sub(url).await
    }

    /// Applies a client emulation mode.
    pub async fn set_emulation(
        &self,
        mode: EmulationMode,
    ) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_set_emulation(mode).await
    }

    /// Applies a balancer filtering scenario.
    pub async fn set_auto_select(
        &self,
        input: SetAutoSelect,
    ) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_set_auto_select(input).await
    }

    /// Stores the work mode (system proxy vs TUN) selected in the UI.
    pub async fn set_work_mode(&self, tun: bool) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_set_work_mode(tun).await
    }

    /// Starts a TV pairing session (local HTTP receiver + QR payload).
    pub async fn start_tv_pair(&self) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_start_tv_pair().await
    }

    /// Starts a background Google-services latency test for every node.
    pub async fn ping_all_nodes(&self) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_ping_all_nodes().await
    }

    /// Starts a background Google-services latency test for one node.
    pub async fn ping_single_node(
        &self,
        node_id: NodeId,
    ) -> Result<ResponsePayload, ErrorPayload> {
        self.handle_ping_single_node(node_id).await
    }

    /// Current daemon status snapshot.
    pub fn status(&self) -> StatusSnapshot {
        self.status_snapshot()
    }

    /// Address of the embedded local SOCKS5 proxy, when the tunnel is running
    /// in-process (`LocalProxy`). `None` while disconnected or using the
    /// external `shoes` process.
    pub fn local_proxy_addr(&self) -> Option<std::net::SocketAddr> {
        let state = self.inner.lock_state();
        state.native.as_ref().map(|proxy| proxy.local_addr)
    }

    /// Measures latency and jitter through the active embedded tunnel
    /// (`https://gstatic.com`) and records the result for the active node.
    pub async fn refresh_latency(
        &self,
        samples: u32,
    ) -> Result<balancer::LatencyStats, EngineError> {
        let (proxy, node_id) = {
            let state = self.inner.lock_state();
            if state.phase != ConnectionPhase::Connected {
                return Err(EngineError::http("not connected"));
            }
            let proxy = state
                .native
                .as_ref()
                .map(|proxy| proxy.local_addr)
                .ok_or_else(|| EngineError::http("active tunnel is not embedded"))?;
            let node_id = state
                .active_node
                .ok_or_else(|| EngineError::http("no active node"))?;
            (proxy, node_id)
        };
        let stats = balancer::measure_tunnel(proxy, samples).await?;
        self.inner
            .balancer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record(node_id, stats);
        Ok(stats)
    }

    /// Stops the engine process. Called on daemon shutdown.
    pub async fn shutdown(&self) {
        let _lifecycle = self.inner.lifecycle.lock().await;
        if let Some(cancel) = self
            .inner
            .pairing_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            cancel.store(true, Ordering::Relaxed);
        }
        self.stop_native();
        self.reset_watchdog();
        let mut engine = self.inner.engine.lock().await;
        engine.stop().await;
        drop(engine);
        let mut state = self.inner.lock_state();
        state.phase = ConnectionPhase::Disconnected;
        state.since_unix = now_unix();
        state.connected_since = None;
        state.engine_pid = None;
        state.active_node = None;
        state.rx_bytes = 0;
        state.tx_bytes = 0;
        state.last_rx_sample = 0;
        state.last_tx_sample = 0;
        state.last_sample_at = None;
    }

    fn reset_watchdog(&self) {
        self.inner
            .watchdog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .reset();
    }

    /// Stops and drops any running TUN interception and in-process tunnel.
    fn stop_native(&self) {
        let (native, tun) = {
            let mut state = self.inner.lock_state();
            (state.native.take(), state.tun.take())
        };
        if let Some(tun) = tun {
            tun.stop();
        }
        if let Some(proxy) = native {
            proxy.shutdown();
        }
        self.disable_system_routing();
    }

    /// Automatically routes system traffic after a successful connection.
    ///
    /// On Windows the WinINet system proxy is pointed at a local HTTP bridge
    /// that forwards through the tunnel's SOCKS5 listener (unless TUN is
    /// active). On Linux/Android routing is handled by the TUN stack.
    async fn enable_system_routing(&self, socks_addr: std::net::SocketAddr) {
        let tun_selected = self.inner.work_mode_tun.load(Ordering::Relaxed);
        #[cfg(windows)]
        {
            let tun_active = {
                let state = self.inner.lock_state();
                state.tun.is_some()
            };
            if tun_selected && tun_active {
                return;
            }
            if tun_selected && !tun_active {
                eprintln!(
                    "core-daemon: TUN is not active on this host; using the Windows system proxy for routing"
                );
            }
            match engine::HttpProxy::start(socks_addr).await {
                Ok(bridge) => {
                    let http_addr = bridge.local_addr;
                    {
                        let mut slot = self
                            .inner
                            .http_proxy
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *slot = Some(bridge);
                    }
                    crate::system_proxy::enable(&http_addr.to_string());
                }
                Err(error) => {
                    eprintln!("core-daemon: cannot start local HTTP proxy bridge: {error}");
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (socks_addr, tun_selected);
        }
    }

    /// Restores the previous Windows system proxy settings (no-op elsewhere).
    fn disable_system_routing(&self) {
        #[cfg(windows)]
        {
            let bridge = self
                .inner
                .http_proxy
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(bridge) = bridge {
                bridge.shutdown();
            }
            crate::system_proxy::disable();
        }
    }

    /// Serves one connected UI client until it disconnects.
    pub async fn serve_connection(&self, mut conn: DaemonConnection) {
        let mut event_rx = self.inner.events.subscribe();
        if conn.send_event(self.current_status_event()).await.is_err() {
            return;
        }

        loop {
            let wake = {
                tokio::select! {
                    biased;
                    request = conn.recv_request() => Wake::Request(request),
                    event = event_rx.recv() => Wake::Event(event),
                }
            };

            match wake {
                Wake::Request(Ok(Some(request))) => {
                    let id = request.id;
                    let outcome = self.dispatch(request.command).await;
                    let sent = match outcome {
                        Ok(payload) => conn.respond_ok(id, payload).await,
                        Err(error) => conn.respond_err(id, error).await,
                    };
                    if sent.is_err() {
                        break;
                    }
                }
                Wake::Request(Ok(None)) => break,
                Wake::Request(Err(_)) => break,
                Wake::Event(Ok(event)) => {
                    if conn.send_event(event).await.is_err() {
                        break;
                    }
                }
                Wake::Event(Err(broadcast::error::RecvError::Lagged(_skipped))) => {
                    // The client missed events; a fresh full status lets it
                    // resynchronise. Traffic ticks are stateless anyway.
                    if conn
                        .send_event(self.current_status_event())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Wake::Event(Err(broadcast::error::RecvError::Closed)) => break,
            }
        }
    }

    async fn dispatch(&self, command: Command) -> Result<ResponsePayload, ErrorPayload> {
        match command {
            Command::Connect(command) => self.handle_connect(command.node_id).await,
            Command::Disconnect(_) => self.handle_disconnect().await,
            Command::SwitchNode(command) => self.handle_switch_node(command.node_id).await,
            Command::UpdateSub(command) => self.handle_update_sub(command.url).await,
            Command::SetRules(command) => self.handle_set_rules(command.mode, command.rules).await,
            Command::GetStatus(_) => Ok(ResponsePayload::Status(self.status_snapshot())),
            Command::StartTvPair(_) => self.handle_start_tv_pair().await,
            Command::SetEmulation(command) => {
                self.handle_set_emulation(command.emulation).await
            }
            Command::SetAutoSelect(input) => self.handle_set_auto_select(input).await,
            Command::PingAllNodes(_) => self.handle_ping_all_nodes().await,
            Command::PingSingleNode(command) => self.handle_ping_single_node(command.node_id).await,
            Command::SetWorkMode(command) => self.handle_set_work_mode(command.tun).await,
        }
    }

    /// Stores the work mode selected in the UI settings ("Сеть").
    async fn handle_set_work_mode(&self, tun: bool) -> Result<ResponsePayload, ErrorPayload> {
        self.inner.work_mode_tun.store(tun, Ordering::Relaxed);
        Ok(ResponsePayload::Ack)
    }

    // -----------------------------------------------------------------------
    // Google-services latency tests
    // -----------------------------------------------------------------------

    /// Starts a background Google latency test for every node (4 concurrent
    /// probes at a time). Each node's result is pushed as `NodePingUpdated`.
    async fn handle_ping_all_nodes(&self) -> Result<ResponsePayload, ErrorPayload> {
        let nodes: Vec<engine::Node> = {
            let state = self.inner.lock_state();
            state.persisted.nodes.clone()
        };
        if nodes.is_empty() {
            return Err(ErrorPayload::new(
                ErrorCode::NoNodesAvailable,
                "no nodes to ping",
            ));
        }
        let daemon = self.clone();
        tokio::spawn(async move {
            let semaphore = Arc::new(tokio::sync::Semaphore::new(balancer::PING_CONCURRENCY));
            let mut tasks = tokio::task::JoinSet::new();
            for node in nodes {
                let daemon = daemon.clone();
                let semaphore = Arc::clone(&semaphore);
                tasks.spawn(async move {
                    let Ok(_permit) = semaphore.acquire().await else {
                        return;
                    };
                    let result = daemon.ping_node(&node).await;
                    daemon.record_ping(node.id, &result);
                    daemon.emit(Event::NodePingUpdated(NodePingUpdated {
                        node_id: node.id,
                        latency_ms: result.latency_ms,
                        status: result.status,
                    }));
                });
            }
            while tasks.join_next().await.is_some() {}
        });
        Ok(ResponsePayload::Ack)
    }

    /// Starts a background Google latency test for one node.
    async fn handle_ping_single_node(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        let node = {
            let state = self.inner.lock_state();
            state.persisted.node(node_id).cloned()
        };
        let Some(node) = node else {
            return Err(ErrorPayload::new(
                ErrorCode::NodeNotFound,
                format!("node {node_id} not found"),
            ));
        };
        let daemon = self.clone();
        tokio::spawn(async move {
            let result = daemon.ping_node(&node).await;
            daemon.record_ping(node.id, &result);
            daemon.emit(Event::NodePingUpdated(NodePingUpdated {
                node_id: node.id,
                latency_ms: result.latency_ms,
                status: result.status,
            }));
        });
        Ok(ResponsePayload::Ack)
    }

    /// Pings `node`: reuses the active embedded tunnel when this is the active
    /// node, otherwise starts a temporary lightweight tunnel on an ephemeral
    /// local port for the duration of the measurement.
    async fn ping_node(&self, node: &engine::Node) -> balancer::PingResult {
        let active_proxy = {
            let state = self.inner.lock_state();
            if state.phase == ConnectionPhase::Connected && state.active_node == Some(node.id) {
                state.native.as_ref().map(|proxy| proxy.local_addr)
            } else {
                None
            }
        };
        if let Some(proxy) = active_proxy {
            balancer::ping_google_services_via_proxy(proxy).await
        } else {
            balancer::ping_google_services(node).await
        }
    }

    /// Records a successful Google ping in the balancer metrics.
    fn record_ping(&self, node_id: NodeId, result: &balancer::PingResult) {
        if result.status == PingStatus::Ok {
            if let Some(ping_ms) = result.latency_ms {
                let stats = balancer::LatencyStats {
                    ping_ms,
                    jitter_ms: 0,
                    samples: u32::try_from(balancer::GOOGLE_PING_TARGETS.len()).unwrap_or(4),
                };
                self.inner
                    .balancer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .record(node_id, stats);
            }
        }
    }

    /// Updates the client emulation mode used for subscription requests.
    async fn handle_set_emulation(
        &self,
        emulation: EmulationMode,
    ) -> Result<ResponsePayload, ErrorPayload> {
        let engine_mode = ipc_emulation_to_engine(&emulation);
        let mut state = self.inner.lock_state();
        state.persisted.emulation = engine_mode;
        let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
        drop(state);
        save_result.map_err(engine_error_to_payload)?;
        Ok(ResponsePayload::Ack)
    }

    /// Applies a balancer filtering scenario ("Выбирай между..." / "Не
    /// подключаюсь к...").
    async fn handle_set_auto_select(
        &self,
        input: SetAutoSelect,
    ) -> Result<ResponsePayload, ErrorPayload> {
        let scenario = match input.mode {
            AutoSelectMode::Off => FilterScenario::exclude(),
            AutoSelectMode::PreferOnly => {
                let whitelist = string_refs(&input.whitelist);
                let mut scenario = FilterScenario::prefer_only().with_countries(&whitelist);
                if let Some(limit) = input.max_ping_ms {
                    scenario = scenario.with_max_ping_ms(limit);
                }
                scenario
            }
            AutoSelectMode::Exclude => {
                let locations = string_refs(&input.excluded_locations);
                let substrings = string_refs(&input.excluded_substrings);
                let protocols = string_refs(&input.excluded_protocols);
                let mut scenario = FilterScenario::exclude()
                    .with_countries(&locations)
                    .with_name_substrings(&substrings)
                    .with_protocols(&protocols);
                if let Some(limit) = input.max_ping_ms {
                    scenario = scenario.with_max_ping_ms(limit);
                }
                scenario
            }
        };
        self.set_scenario(scenario);
        Ok(ResponsePayload::Ack)
    }

    // -----------------------------------------------------------------------
    // Command handlers
    // -----------------------------------------------------------------------

    async fn handle_connect(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        {
            let state = self.inner.lock_state();
            if state.phase == ConnectionPhase::Connected && state.active_node == Some(node_id) {
                return Ok(ResponsePayload::Ack);
            }
        }
        self.start_engine_locked(node_id).await
    }

    async fn handle_disconnect(&self) -> Result<ResponsePayload, ErrorPayload> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        self.stop_engine_locked().await;
        Ok(ResponsePayload::Ack)
    }

    async fn handle_switch_node(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        let _lifecycle = self.inner.lifecycle.lock().await;
        let (active, already_on_node) = {
            let state = self.inner.lock_state();
            if state.persisted.node(node_id).is_none() {
                return Err(ErrorPayload::new(
                    ErrorCode::NodeNotFound,
                    format!("node {node_id} not found"),
                ));
            }
            (
                matches!(
                    state.phase,
                    ConnectionPhase::Connected | ConnectionPhase::Connecting
                ),
                state.phase == ConnectionPhase::Connected && state.active_node == Some(node_id),
            )
        };

        if active {
            if already_on_node {
                return Ok(ResponsePayload::Ack);
            }
            self.start_engine_locked(node_id).await?;
        } else {
            let mut state = self.inner.lock_state();
            state.persisted.selected_node = Some(node_id);
            let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
            drop(state);
            save_result.map_err(engine_error_to_payload)?;
            self.emit_current_status();
        }
        Ok(ResponsePayload::Ack)
    }

    async fn handle_update_sub(&self, url: String) -> Result<ResponsePayload, ErrorPayload> {
        let source = url.trim().to_owned();
        if source.is_empty() {
            return Err(ErrorPayload::new(
                ErrorCode::InvalidArgument,
                "subscription URL must not be empty",
            ));
        }
        let emulation = {
            let state = self.inner.lock_state();
            state.persisted.emulation.clone()
        };
        let loaded = load_source_with_emulation(&source, &self.inner.device, &emulation)
            .await
            .map_err(|error| {
                ErrorPayload::new(ErrorCode::SubscriptionFailed, error.to_string())
            })?;
        let profile_metadata = loaded.profile;
        let parsed = engine::parse_subscription(&loaded.body).map_err(|error| {
            ErrorPayload::new(ErrorCode::SubscriptionFailed, error.to_string())
        })?;

        let (node_count, selected_node, restart_target) = {
            let _lifecycle = self.inner.lifecycle.lock().await;
            let mut state = self.inner.lock_state();
            let count = state.persisted.apply_subscription(&source, parsed);
            state
                .persisted
                .apply_profile(&source, profile_metadata, now_unix());
            let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
            if let Err(error) = save_result {
                return Err(engine_error_to_payload(error));
            }
            let selected = state.persisted.selected_node;
            // If the running engine used a node that this subscription
            // replaced, move it onto the freshly selected node.
            let restart = if state.phase == ConnectionPhase::Connected {
                match state.active_node {
                    Some(active) if state.persisted.node(active).is_none() => selected,
                    _ => None,
                }
            } else {
                None
            };
            (count, selected, restart)
        };

        if let Some(target) = restart_target {
            let _lifecycle = self.inner.lifecycle.lock().await;
            let _ = self.start_engine_locked(target).await;
        }

        Ok(ResponsePayload::SubscriptionUpdated(SubscriptionSummary {
            node_count,
            selected_node,
            source,
        }))
    }

    async fn handle_set_rules(
        &self,
        mode: RouteMode,
        rules: Vec<RuleSpec>,
    ) -> Result<ResponsePayload, ErrorPayload> {
        let routing = convert_routing(mode, &rules)?;
        let rule_count = u32::try_from(rules.len()).unwrap_or(u32::MAX);

        let restart_target = {
            let _lifecycle = self.inner.lifecycle.lock().await;
            let mut state = self.inner.lock_state();
            state.persisted.routing = routing;
            let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
            if let Err(error) = save_result {
                return Err(engine_error_to_payload(error));
            }
            if state.phase == ConnectionPhase::Connected {
                state.active_node.or(state.persisted.selected_node)
            } else {
                None
            }
        };

        if let Some(target) = restart_target {
            let _lifecycle = self.inner.lifecycle.lock().await;
            let _ = self.start_engine_locked(target).await;
        }

        Ok(ResponsePayload::RulesUpdated(RulesSummary {
            mode,
            rule_count,
        }))
    }

    async fn handle_start_tv_pair(&self) -> Result<ResponsePayload, ErrorPayload> {
        // Cancel any previous receiver so its port is closed immediately.
        if let Some(previous) = self
            .inner
            .pairing_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            previous.store(true, Ordering::Relaxed);
        }

        let receiver = TvReceiver::start(tv_pair::DEFAULT_TTL_SECS)
            .map_err(|error| ErrorPayload::new(ErrorCode::PairingFailed, error.to_string()))?;
        let started = TvPairingStarted {
            code: receiver.token.clone(),
            port: receiver.port,
            expires_at_unix: receiver.expires_at_unix,
            qr_payload: Some(receiver.qr_payload.clone()),
            local_ip: Some(receiver.local_ip.to_string()),
        };
        let cancel = receiver.cancel_flag();
        *self
            .inner
            .pairing_cancel
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cancel);

        let serial = self
            .inner
            .pairing_serial
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        eprintln!("core-daemon: TV pairing ready: {}", receiver.qr_payload);

        let daemon = self.clone();
        tokio::spawn(async move {
            if let Ok(received) = receiver.wait().await {
                if daemon.inner.pairing_serial.load(Ordering::SeqCst) == serial {
                    daemon.apply_tv_subscription(received).await;
                }
            }
        });
        Ok(ResponsePayload::TvPairingStarted(started))
    }

    /// Applies the subscription delivered by the phone/PC over TV pairing and
    /// emits `TvPairSuccess`.
    async fn apply_tv_subscription(&self, received: tv_pair::ReceivedSubscription) {
        const SOURCE: &str = "tv-pair";
        let trimmed = received.payload.trim();
        let body = if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("file://")
        {
            let emulation = {
                let state = self.inner.lock_state();
                state.persisted.emulation.clone()
            };
            match load_source_with_emulation(trimmed, &self.inner.device, &emulation).await {
                Ok(loaded) => loaded.body,
                Err(error) => {
                    eprintln!("core-daemon: TV pairing source error: {error}");
                    return;
                }
            }
        } else {
            received.payload.clone()
        };

        let parsed = match engine::parse_subscription(&body) {
            Ok(nodes) => nodes,
            Err(error) => {
                eprintln!("core-daemon: TV pairing subscription error: {error}");
                return;
            }
        };

        let _lifecycle = self.inner.lifecycle.lock().await;
        {
            let mut state = self.inner.lock_state();
            state.persisted.apply_subscription(SOURCE, parsed);
            if let Err(error) = engine::save_state(&self.inner.data_dir, &state.persisted) {
                eprintln!("core-daemon: TV pairing save error: {error}");
            }
        }
        self.emit(Event::TvPairSuccess(TvPairSuccess {
            device_name: received.device_name,
            device_id: received.device_id,
            endpoint: Some(received.peer.to_string()),
            paired_at_unix: now_unix(),
        }));
    }

    // -----------------------------------------------------------------------
    // Engine lifecycle (callers must hold `inner.lifecycle`)
    // -----------------------------------------------------------------------

    async fn start_engine_locked(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        self.stop_native();
        self.reset_watchdog();
        let node = {
            let state = self.inner.lock_state();
            state.persisted.node(node_id).cloned().ok_or_else(|| {
                ErrorPayload::new(ErrorCode::NodeNotFound, format!("node {node_id} not found"))
            })?
        };
        if engine::supports_native_node(&node) {
            self.start_native_locked(node_id).await
        } else {
            self.start_process_locked(node_id).await
        }
    }

    /// Starts the in-process tunnel for a node: a local SOCKS5 proxy forwarding
    /// straight through the node (ring subset or embedded `shoes` backend).
    async fn start_native_locked(
        &self,
        node_id: NodeId,
    ) -> Result<ResponsePayload, ErrorPayload> {
        let persisted = {
            let mut state = self.inner.lock_state();
            state.persisted.selected_node = Some(node_id);
            let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
            if let Err(error) = save_result {
                return Err(engine_error_to_payload(error));
            }
            state.phase = ConnectionPhase::Connecting;
            state.since_unix = now_unix();
            state.connected_since = None;
            state.active_node = Some(node_id);
            state.native = None;
            reset_traffic(&mut state);
            state.persisted.clone()
        };
        self.emit_current_status();

        match engine::NativeProxy::start(&persisted, node_id).await {
            Ok(proxy) => {
                let local_addr = proxy.local_addr;
                // Optional TUN interception (Linux): forward all system traffic
                // through the embedded local SOCKS5 proxy.
                let tun_handle = if self.inner.tun_mode.load(Ordering::Relaxed) && tun::tun_supported()
                {
                    let config = TunConfig {
                        local_proxy: local_addr,
                        ipv6_enabled: false,
                        bypass: vec![
                            "10.0.0.0/8".to_owned(),
                            "172.16.0.0/12".to_owned(),
                            "192.168.0.0/16".to_owned(),
                            "127.0.0.0/8".to_owned(),
                        ],
                        dns: TunDns::Virtual,
                        setup_routes: true,
                    };
                    match tun::start_tun(config).await {
                        Ok(handle) => {
                            eprintln!(
                                "core-daemon: TUN interception active, forwarding to {local_addr}"
                            );
                            Some(handle)
                        }
                        Err(error) => {
                            eprintln!(
                                "core-daemon: TUN mode unavailable, falling back to SOCKS5 only: {error}"
                            );
                            None
                        }
                    }
                } else {
                    None
                };
                {
                    let mut state = self.inner.lock_state();
                    state.phase = ConnectionPhase::Connected;
                    state.since_unix = now_unix();
                    state.connected_since = Some(Instant::now());
                    state.engine_pid = None;
                    state.active_node = Some(node_id);
                    state.native = Some(proxy);
                    state.tun = tun_handle;
                    reset_traffic(&mut state);
                }
                eprintln!("core-daemon: embedded tunnel listening on {local_addr}");
                self.emit_current_status();
                self.enable_system_routing(local_addr).await;
                Ok(ResponsePayload::Ack)
            }
            Err(error) => {
                {
                    let mut state = self.inner.lock_state();
                    state.phase = ConnectionPhase::Failed;
                    state.since_unix = now_unix();
                    state.connected_since = None;
                    state.engine_pid = None;
                    state.active_node = None;
                    state.native = None;
                    state.tun = None;
                }
                self.emit_current_status();
                Err(ErrorPayload::new(
                    ErrorCode::EngineUnavailable,
                    error.to_string(),
                ))
            }
        }
    }

    /// Starts the external `shoes` child process (used for the subset the
    /// embedded core does not cover: REALITY, VMess, Shadowsocks, XHTTP,
    /// Hysteria2, VLESS-vision).
    async fn start_process_locked(&self, node_id: NodeId) -> Result<ResponsePayload, ErrorPayload> {
        let yaml = {
            let state = self.inner.lock_state();
            if state.persisted.node(node_id).is_none() {
                return Err(ErrorPayload::new(
                    ErrorCode::NodeNotFound,
                    format!("node {node_id} not found"),
                ));
            }
            generate_config_with_tun(&state.persisted, node_id, &self.inner.tun)
                .map_err(engine_error_to_payload)?
        };

        {
            let mut state = self.inner.lock_state();
            state.persisted.selected_node = Some(node_id);
            let save_result = engine::save_state(&self.inner.data_dir, &state.persisted);
            if let Err(error) = save_result {
                return Err(engine_error_to_payload(error));
            }
            state.phase = ConnectionPhase::Connecting;
            state.since_unix = now_unix();
            state.connected_since = None;
            state.active_node = Some(node_id);
            reset_traffic(&mut state);
        }
        self.emit_current_status();

        if let Err(error) = write_private_file(&self.inner.engine_config_path, yaml.as_bytes()) {
            {
                let mut state = self.inner.lock_state();
                state.phase = ConnectionPhase::Failed;
                state.since_unix = now_unix();
                state.connected_since = None;
                state.engine_pid = None;
                state.active_node = None;
            }
            self.emit_current_status();
            return Err(ErrorPayload::new(
                ErrorCode::Internal,
                format!("cannot write engine config: {error}"),
            ));
        }

        let mut engine = self.inner.engine.lock().await;
        engine.stop().await;
        let start_result = engine.start(&self.inner.engine_config_path).await;
        drop(engine);

        match start_result {
            Ok(pid) => {
                {
                    let mut state = self.inner.lock_state();
                    state.phase = ConnectionPhase::Connected;
                    state.since_unix = now_unix();
                    state.connected_since = Some(Instant::now());
                    state.engine_pid = Some(pid);
                    state.active_node = Some(node_id);
                    reset_traffic(&mut state);
                }
                self.emit_current_status();
                Ok(ResponsePayload::Ack)
            }
            Err(error) => {
                {
                    let mut state = self.inner.lock_state();
                    state.phase = ConnectionPhase::Failed;
                    state.since_unix = now_unix();
                    state.connected_since = None;
                    state.engine_pid = None;
                    state.active_node = None;
                }
                self.emit_current_status();
                Err(engine_error_to_payload(error))
            }
        }
    }

    async fn stop_engine_locked(&self) {
        self.stop_native();
        self.reset_watchdog();

        let phase = {
            let state = self.inner.lock_state();
            state.phase
        };
        if phase == ConnectionPhase::Disconnected {
            // Make sure no stray child survived (e.g. after an error path).
            let mut engine = self.inner.engine.lock().await;
            engine.stop().await;
            return;
        }

        if phase != ConnectionPhase::Disconnecting {
            {
                let mut state = self.inner.lock_state();
                state.phase = ConnectionPhase::Disconnecting;
                state.since_unix = now_unix();
            }
            self.emit_current_status();
        }

        let mut engine = self.inner.engine.lock().await;
        engine.stop().await;
        drop(engine);

        {
            let mut state = self.inner.lock_state();
            state.phase = ConnectionPhase::Disconnected;
            state.since_unix = now_unix();
            state.connected_since = None;
            state.engine_pid = None;
            state.active_node = None;
            reset_traffic(&mut state);
        }
        self.emit_current_status();
    }

    // -----------------------------------------------------------------------
    // Supervision: periodic tick, traffic, failover
    // -----------------------------------------------------------------------

    async fn tick(&self) {
        // 1. Crash detection for the external engine process.
        let (phase, active_node) = {
            let state = self.inner.lock_state();
            (state.phase, state.active_node)
        };
        if phase == ConnectionPhase::Connected && active_node.is_some() {
            let exit = match self.inner.engine.try_lock() {
                Ok(mut engine) => match engine.poll_exit() {
                    Ok(Some(status)) => Some(Ok(status)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error.to_string())),
                },
                // A lifecycle operation currently owns the engine; check on
                // the next tick.
                Err(_) => None,
            };
            if let Some(exit) = exit {
                self.handle_unexpected_engine_exit(active_node, exit).await;
                return;
            }
        }

        // 2. Traffic sampling: embedded tunnel counters or `/proc/<pid>/io`.
        let (phase, pid, native, connected_since, last_rx, last_tx, last_at, active_node) = {
            let state = self.inner.lock_state();
            (
                state.phase,
                state.engine_pid,
                state
                    .native
                    .as_ref()
                    .map(|proxy| (proxy.local_addr, proxy.traffic())),
                state.connected_since,
                state.last_rx_sample,
                state.last_tx_sample,
                state.last_sample_at,
                state.active_node,
            )
        };
        if phase != ConnectionPhase::Connected {
            self.reset_watchdog();
            return;
        }
        let Some(connected_since) = connected_since else {
            return;
        };

        let now = Instant::now();
        let sample = match native {
            Some((_, traffic)) => Some((traffic.rx_bytes, traffic.tx_bytes)),
            None => pid.and_then(sample_process_io),
        };

        let mut state = self.inner.lock_state();
        if state.phase != ConnectionPhase::Connected
            || state.connected_since != Some(connected_since)
        {
            return;
        }

        let elapsed = now
            .saturating_duration_since(last_at.unwrap_or(connected_since))
            .as_secs_f64()
            .max(0.001);
        let (delta_rx, delta_tx, raw_rx, raw_tx) = match sample {
            Some((sample_rx, sample_tx)) => {
                // Counters are cumulative; guard against resets.
                let rx = if sample_rx >= last_rx {
                    sample_rx - last_rx
                } else {
                    sample_rx
                };
                let tx = if sample_tx >= last_tx {
                    sample_tx - last_tx
                } else {
                    sample_tx
                };
                (rx, tx, sample_rx, sample_tx)
            }
            None => (0, 0, last_rx, last_tx),
        };

        state.rx_bytes = state.rx_bytes.saturating_add(delta_rx);
        state.tx_bytes = state.tx_bytes.saturating_add(delta_tx);
        state.last_rx_sample = raw_rx;
        state.last_tx_sample = raw_tx;
        state.last_sample_at = Some(now);

        let event = TrafficTick {
            rx_bytes: state.rx_bytes,
            tx_bytes: state.tx_bytes,
            rx_rate_bps: (delta_rx as f64 / elapsed) as u64,
            tx_rate_bps: (delta_tx as f64 / elapsed) as u64,
            uptime_secs: connected_since.elapsed().as_secs(),
        };
        let watchdog_tx = state.tx_bytes;
        let watchdog_rx = state.rx_bytes;
        drop(state);
        self.emit(Event::TrafficTick(event));

        // 3. Traffic-hang watchdog (embedded tunnel exposes a local SOCKS
        // proxy through which the control requests can probe).
        if let Some((proxy_addr, _)) = native {
            if let Some(node_id) = active_node {
                let action = self
                    .inner
                    .watchdog
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .observe(watchdog_tx, watchdog_rx);
                if let WatchdogAction::Check { .. } = action {
                    let daemon = self.clone();
                    tokio::spawn(async move {
                        let config = WatchdogConfig::default();
                        let verdict = watchdog::verify(
                            proxy_addr,
                            watchdog::DEFAULT_PROBE_HOST,
                            watchdog::DEFAULT_PROBE_PORT,
                            watchdog::DEFAULT_PROBE_PATH,
                            &config,
                        )
                        .await;
                        daemon.finish_watchdog_check(node_id, verdict).await;
                    });
                }
            }
        } else {
            self.reset_watchdog();
        }
    }

    /// Reports a watchdog verdict; a confirmed server failure triggers
    /// auto-switching to the best node of the active scenario.
    async fn finish_watchdog_check(&self, node_id: NodeId, verdict: Verdict) {
        self.inner
            .watchdog
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record_result(verdict);
        if verdict == Verdict::ServerDown {
            let reason = "tunnel hang: TX active while RX stayed at zero; 2 tunnel probes failed and the direct probe succeeded".to_owned();
            self.handle_watchdog_failure(node_id, reason).await;
        }
    }

    /// Confirmed server failure: emits `NodeDown`, switches to the best node
    /// according to the active scenario and emits `AutoSwitched`.
    async fn handle_watchdog_failure(&self, failed_node: NodeId, reason: String) {
        let _lifecycle = self.inner.lifecycle.lock().await;
        let (failed_name, candidates) = {
            let state = self.inner.lock_state();
            if state.phase != ConnectionPhase::Connected || state.active_node != Some(failed_node) {
                return;
            }
            let failed_name = state
                .persisted
                .node_name(failed_node)
                .unwrap_or("unknown node")
                .to_owned();
            let candidates = self
                .inner
                .balancer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .ranked(&state.persisted.nodes, Some(failed_node));
            (failed_name, candidates)
        };

        self.emit(Event::NodeDown(NodeDown {
            node_id: failed_node,
            node_name: failed_name.clone(),
            reason: reason.clone(),
            at_unix: now_unix(),
        }));
        notify::node_down(&failed_name, &reason);
        self.reset_watchdog();

        for candidate in candidates {
            let candidate_name = {
                let state = self.inner.lock_state();
                state
                    .persisted
                    .node_name(candidate)
                    .unwrap_or("unknown node")
                    .to_owned()
            };
            match self.start_engine_locked(candidate).await {
                Ok(_) => {
                    notify::auto_switched(&failed_name, &candidate_name, &reason);
                    self.emit(Event::AutoSwitched(AutoSwitched {
                        from_node: Some(failed_node),
                        from_node_name: Some(failed_name),
                        to_node: candidate,
                        to_node_name: candidate_name,
                        reason,
                    }));
                    return;
                }
                Err(error) => {
                    self.emit(Event::NodeDown(NodeDown {
                        node_id: candidate,
                        node_name: candidate_name,
                        reason: format!("automatic failover failed: {}", error.message),
                        at_unix: now_unix(),
                    }));
                }
            }
        }

        // No acceptable node left: tear the tunnel down cleanly.
        self.stop_engine_locked().await;
    }

    async fn handle_unexpected_engine_exit(
        &self,
        active_node: Option<NodeId>,
        exit: Result<std::process::ExitStatus, String>,
    ) {
        let _lifecycle = self.inner.lifecycle.lock().await;

        let (failed_node, failed_name, reason) = {
            let state = self.inner.lock_state();
            if state.phase != ConnectionPhase::Connected {
                return;
            }
            let Some(node_id) = active_node.or(state.persisted.selected_node) else {
                return;
            };
            let node_name = state
                .persisted
                .node_name(node_id)
                .unwrap_or("unknown node")
                .to_owned();
            let reason = match exit {
                Ok(status) => format!("engine process exited unexpectedly ({status})"),
                Err(error) => format!("engine process check failed: {error}"),
            };
            (node_id, node_name, reason)
        };

        {
            let mut state = self.inner.lock_state();
            state.phase = ConnectionPhase::Failed;
            state.since_unix = now_unix();
            state.connected_since = None;
            state.engine_pid = None;
            state.active_node = None;
            reset_traffic(&mut state);
        }
        self.emit(Event::NodeDown(NodeDown {
            node_id: failed_node,
            node_name: failed_name.clone(),
            reason: reason.clone(),
            at_unix: now_unix(),
        }));
        notify::node_down(&failed_name, &reason);
        self.emit_current_status();

        for candidate in self.failover_candidates(failed_node) {
            let candidate_name = {
                let state = self.inner.lock_state();
                state
                    .persisted
                    .node_name(candidate)
                    .unwrap_or("unknown node")
                    .to_owned()
            };
            match self.start_engine_locked(candidate).await {
                Ok(_) => {
                    notify::auto_switched(&failed_name, &candidate_name, &reason);
                    self.emit(Event::AutoSwitched(AutoSwitched {
                        from_node: Some(failed_node),
                        from_node_name: Some(failed_name),
                        to_node: candidate,
                        to_node_name: candidate_name,
                        reason: reason.clone(),
                    }));
                    return;
                }
                Err(error) => {
                    self.emit(Event::NodeDown(NodeDown {
                        node_id: candidate,
                        node_name: candidate_name,
                        reason: format!("automatic failover failed: {}", error.message),
                        at_unix: now_unix(),
                    }));
                }
            }
        }
    }

    fn failover_candidates(&self, failed: NodeId) -> Vec<NodeId> {
        let state = self.inner.lock_state();
        let total = state.persisted.nodes.len();
        let mut candidates = Vec::with_capacity(total.saturating_sub(1));
        let mut cursor = failed;
        for _ in 0..total.saturating_sub(1) {
            let Some(next) = state.persisted.fallback_after(cursor) else {
                break;
            };
            if next == failed || candidates.contains(&next) {
                break;
            }
            candidates.push(next);
            cursor = next;
        }
        candidates
    }

    // -----------------------------------------------------------------------
    // Events & snapshots
    // -----------------------------------------------------------------------

    fn emit(&self, event: Event) {
        // Fails only when no UI is connected, which is fine.
        let _ = self.inner.events.send(event);
    }

    fn current_status_event(&self) -> Event {
        let (phase, node_id, node_name, route_mode, since_unix) = {
            let state = self.inner.lock_state();
            let node_id = state.persisted.selected_node;
            let node_name = node_id
                .and_then(|id| state.persisted.node_name(id))
                .map(str::to_owned);
            (
                state.phase,
                node_id,
                node_name,
                ipc_route_mode(state.persisted.routing.mode),
                state.since_unix,
            )
        };
        Event::StatusChanged(StatusChanged {
            phase,
            node_id,
            node_name,
            route_mode,
            since_unix,
        })
    }

    fn emit_current_status(&self) {
        let event = self.current_status_event();
        self.emit(event);
    }

    fn status_snapshot(&self) -> StatusSnapshot {
        let state = self.inner.lock_state();
        let selected = state.persisted.selected_node;
        let nodes = state
            .persisted
            .nodes
            .iter()
            .map(|node| NodeSummary {
                id: node.id,
                name: node.name.clone(),
                protocol: node.protocol.display_name().to_owned(),
            })
            .collect();
        let (uptime_secs, rx_bytes, tx_bytes) = match (state.phase, state.connected_since) {
            (ConnectionPhase::Connected, Some(since)) => {
                (since.elapsed().as_secs(), state.rx_bytes, state.tx_bytes)
            }
            _ => (0, 0, 0),
        };
        StatusSnapshot {
            phase: state.phase,
            node_id: selected,
            node_name: selected
                .and_then(|id| state.persisted.node_name(id))
                .map(str::to_owned),
            route_mode: ipc_route_mode(state.persisted.routing.mode),
            since_unix: state.since_unix,
            uptime_secs,
            rx_bytes,
            tx_bytes,
            nodes,
            profile: ipc_profile(&state.persisted.profile),
            emulation: engine_emulation_to_ipc(&state.persisted.emulation),
            daemon_version: crate::branding::APP_VERSION.to_owned(),
        }
    }
}

enum Wake {
    Request(Result<Option<Request>, IpcError>),
    Event(Result<Event, broadcast::error::RecvError>),
}

fn reset_traffic(state: &mut CoreState) {
    state.rx_bytes = 0;
    state.tx_bytes = 0;
    state.last_rx_sample = 0;
    state.last_tx_sample = 0;
    state.last_sample_at = None;
}

fn ipc_route_mode(mode: EngineRouteMode) -> RouteMode {
    match mode {
        EngineRouteMode::Rules => RouteMode::Rules,
        EngineRouteMode::Global => RouteMode::Global,
        EngineRouteMode::Direct => RouteMode::Direct,
    }
}

fn ipc_profile(profile: &ProfileMetadata) -> ProfileInfo {
    ProfileInfo {
        title: profile.title.clone(),
        userinfo: profile.userinfo.map(|info| TrafficQuota {
            upload: info.upload,
            download: info.download,
            total: info.total,
            expire_unix: info.expire_unix,
        }),
        update_interval_hours: profile.update_interval_hours,
        support_url: profile.support_url.clone(),
        web_page_url: profile.web_page_url.clone(),
        source: profile.source.clone(),
        updated_at_unix: profile.updated_at_unix,
    }
}

fn ipc_emulation_to_engine(mode: &EmulationMode) -> ClientEmulation {
    match mode {
        EmulationMode::Native => ClientEmulation::Native,
        EmulationMode::Happ => ClientEmulation::Happ,
        EmulationMode::V2RayTun => ClientEmulation::V2RayTun,
        EmulationMode::Hiddify => ClientEmulation::Hiddify,
        EmulationMode::Custom { user_agent } => ClientEmulation::Custom {
            user_agent: user_agent.clone(),
        },
    }
}

fn string_refs(values: &[String]) -> Vec<&str> {
    values.iter().map(String::as_str).collect()
}

fn engine_emulation_to_ipc(mode: &ClientEmulation) -> EmulationMode {
    match mode {
        ClientEmulation::Native => EmulationMode::Native,
        ClientEmulation::Happ => EmulationMode::Happ,
        ClientEmulation::V2RayTun => EmulationMode::V2RayTun,
        ClientEmulation::Hiddify => EmulationMode::Hiddify,
        ClientEmulation::Custom { user_agent } => EmulationMode::Custom {
            user_agent: user_agent.clone(),
        },
    }
}

fn engine_error_to_payload(error: EngineError) -> ErrorPayload {
    let code = match &error {
        EngineError::EngineUnavailable(_) | EngineError::EngineExited(_) => {
            ErrorCode::EngineUnavailable
        }
        EngineError::Config(_) | EngineError::Parse(_) => ErrorCode::InvalidArgument,
        EngineError::Subscription(_) | EngineError::Http(_) => ErrorCode::SubscriptionFailed,
        EngineError::Pairing(_) => ErrorCode::PairingFailed,
        EngineError::Io(_) | EngineError::Store(_) => ErrorCode::Internal,
    };
    ErrorPayload::new(code, error.to_string())
}

fn non_empty_rule_value(value: &str, matcher: &str) -> Result<String, ErrorPayload> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(ErrorPayload::new(
            ErrorCode::InvalidArgument,
            format!("{matcher} rule value must not be empty"),
        ))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn convert_routing(mode: RouteMode, rules: &[RuleSpec]) -> Result<RoutingConfig, ErrorPayload> {
    let engine_mode = match mode {
        RouteMode::Rules => EngineRouteMode::Rules,
        RouteMode::Global => EngineRouteMode::Global,
        RouteMode::Direct => EngineRouteMode::Direct,
    };

    let mut converted = Vec::with_capacity(rules.len());
    for rule in rules {
        let matcher = match &rule.matcher {
            RuleMatcher::Domain(value) => {
                EngineRuleMatcher::Domain(non_empty_rule_value(value, "domain")?)
            }
            RuleMatcher::DomainSuffix(value) => {
                EngineRuleMatcher::DomainSuffix(non_empty_rule_value(value, "domain_suffix")?)
            }
            RuleMatcher::DomainKeyword(value) => {
                EngineRuleMatcher::DomainKeyword(non_empty_rule_value(value, "domain_keyword")?)
            }
            RuleMatcher::IpCidr(value) => {
                EngineRuleMatcher::IpCidr(non_empty_rule_value(value, "ip_cidr")?)
            }
            RuleMatcher::Port(port) => EngineRuleMatcher::Port(*port),
            RuleMatcher::MatchAll => EngineRuleMatcher::MatchAll,
            RuleMatcher::GeoIp(_) => {
                return Err(ErrorPayload::new(
                    ErrorCode::InvalidArgument,
                    "geoip rules are not supported by the bundled engine configuration",
                ));
            }
        };
        let action = match rule.action {
            RuleAction::Proxy => EngineRuleAction::Proxy,
            RuleAction::Direct => EngineRuleAction::Direct,
            RuleAction::Reject => EngineRuleAction::Reject,
        };
        converted.push(EngineRuleSpec { matcher, action });
    }

    Ok(RoutingConfig {
        mode: engine_mode,
        rules: converted,
    })
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?
    };

    #[cfg(not(unix))]
    let mut file = std::fs::File::create(path)?;

    file.write_all(bytes)?;
    file.sync_all()
}

/// Approximate network traffic of the engine process.
///
/// On Linux `/proc/<pid>/io` exposes `rchar`/`wchar`, the number of bytes
/// read/written through syscalls, which includes socket I/O of the engine
/// process. Other platforms report no sample (ticks keep flowing with zero
/// rates); a future engine integration can replace this function with the
/// engine's own counters.
#[cfg(target_os = "linux")]
fn sample_process_io(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?;
    let mut read_chars = None;
    let mut write_chars = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("rchar:") {
            read_chars = value.trim().parse::<u64>().ok();
        } else if let Some(value) = line.strip_prefix("wchar:") {
            write_chars = value.trim().parse::<u64>().ok();
        }
    }
    Some((read_chars?, write_chars?))
}

#[cfg(not(target_os = "linux"))]
fn sample_process_io(_pid: u32) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipc::{Command, Event, RuleAction, RuleMatcher, RuleSpec};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn temp_data_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "myproxy-core-test-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn sample_subscription_file(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "myproxy-core-sub-{}-{tag}.txt",
            std::process::id()
        ));
        let content = [
            "vless://11111111-2222-3333-4444-555555555555@one.example.com:443?security=tls&sni=one.example.com#One",
            "trojan://secret@two.example.com:443#Two",
            "ss://YWVzLTI1Ni1nY206cGFzcw==@three.example.com:8388#Three",
        ]
        .join("\n");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn rule(matcher: RuleMatcher, action: RuleAction) -> RuleSpec {
        RuleSpec { matcher, action }
    }

    #[tokio::test]
    async fn subscription_status_and_rules_flow() {
        let data_dir = temp_data_dir("flow");
        let sub_path = sample_subscription_file("flow");
        let daemon = Daemon::new(
            data_dir.clone(),
            Some(PathBuf::from("myproxy-missing-engine-for-flow-test")),
            "127.0.0.1:0".to_owned(),
        )
        .unwrap();

        // Empty status before any subscription.
        let initial = daemon.status_snapshot();
        assert_eq!(initial.phase, ConnectionPhase::Disconnected);
        assert!(initial.nodes.is_empty());
        assert_eq!(initial.daemon_version, crate::branding::APP_VERSION);

        // UpdateSub from a local file.
        let payload = daemon
            .handle_update_sub(sub_path.to_str().unwrap().to_owned())
            .await
            .expect("subscription updated");
        match payload {
            ResponsePayload::SubscriptionUpdated(summary) => {
                assert_eq!(summary.node_count, 3);
                assert_eq!(summary.selected_node, Some(1));
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        let status = daemon.status_snapshot();
        assert_eq!(status.nodes.len(), 3);
        assert_eq!(status.nodes[0].name, "One");
        assert_eq!(status.nodes[0].protocol, "VLESS");
        assert_eq!(status.nodes[1].protocol, "Trojan");
        assert_eq!(status.nodes[2].protocol, "Shadowsocks");

        // SwitchNode while disconnected only changes selection.
        daemon.handle_switch_node(2).await.expect("switched");
        assert_eq!(daemon.status_snapshot().node_id, Some(2));
        assert!(matches!(
            daemon.handle_switch_node(999).await,
            Err(error) if error.code == ErrorCode::NodeNotFound
        ));

        // SetRules persists and validates.
        let payload = daemon
            .handle_set_rules(
                RouteMode::Rules,
                vec![
                    rule(
                        RuleMatcher::DomainSuffix("example.com".into()),
                        RuleAction::Direct,
                    ),
                    rule(RuleMatcher::DomainKeyword("ads".into()), RuleAction::Reject),
                ],
            )
            .await
            .expect("rules set");
        match payload {
            ResponsePayload::RulesUpdated(summary) => {
                assert_eq!(summary.rule_count, 2);
                assert_eq!(summary.mode, RouteMode::Rules);
            }
            other => panic!("unexpected payload: {other:?}"),
        }
        assert_eq!(daemon.status_snapshot().route_mode, RouteMode::Rules);

        // GeoIp is rejected explicitly instead of being silently dropped.
        let geo_error = daemon
            .handle_set_rules(
                RouteMode::Rules,
                vec![rule(RuleMatcher::GeoIp("RU".into()), RuleAction::Direct)],
            )
            .await
            .unwrap_err();
        assert_eq!(geo_error.code, ErrorCode::InvalidArgument);

        // Empty matcher values are rejected.
        let empty_error = daemon
            .handle_set_rules(
                RouteMode::Rules,
                vec![rule(RuleMatcher::Domain("  ".into()), RuleAction::Proxy)],
            )
            .await
            .unwrap_err();
        assert_eq!(empty_error.code, ErrorCode::InvalidArgument);

        // A VLESS-over-TLS node is covered by the embedded core and connects
        // in-process without an external binary.
        daemon.handle_connect(1).await.expect("native connect");
        let status = daemon.status_snapshot();
        assert_eq!(status.phase, ConnectionPhase::Connected);
        assert_eq!(status.node_id, Some(1));
        assert_eq!(status.node_name.as_deref(), Some("One"));

        // Disconnect returns to Disconnected.
        daemon.handle_disconnect().await.expect("disconnect");
        assert_eq!(daemon.status_snapshot().phase, ConnectionPhase::Disconnected);

        // A Shadowsocks node is not covered by the embedded core: it needs the
        // external engine, which is missing here.
        let ss_error = daemon.handle_connect(3).await.unwrap_err();
        assert_eq!(ss_error.code, ErrorCode::EngineUnavailable);
        assert_eq!(daemon.status_snapshot().phase, ConnectionPhase::Failed);
        daemon.handle_disconnect().await.expect("disconnect");
        assert_eq!(daemon.status_snapshot().phase, ConnectionPhase::Disconnected);

        // State persisted on disk: recreate daemon and verify nodes survive.
        drop(daemon);
        let reloaded = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        let status = reloaded.status_snapshot();
        assert_eq!(status.nodes.len(), 3);
        // The last connect attempt (node 3, Shadowsocks) persisted its selection.
        assert_eq!(status.node_id, Some(3));
        assert_eq!(status.route_mode, RouteMode::Rules);
        drop(reloaded);

        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_file(&sub_path);
    }

    #[tokio::test]
    async fn update_sub_rejects_empty_source() {
        let data_dir = temp_data_dir("empty-sub");
        let daemon = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        let error = daemon.handle_update_sub("   ".into()).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);

        let error = daemon
            .handle_update_sub("file:///definitely/not/here/sub.txt".into())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::SubscriptionFailed);
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn tv_pairing_emits_success_event() {
        use std::net::{IpAddr, Ipv4Addr};

        let data_dir = temp_data_dir("tvpair");
        let daemon = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        let mut events = daemon.inner.events.subscribe();

        let payload = daemon
            .handle_start_tv_pair()
            .await
            .expect("pairing started");
        let started = match payload {
            ResponsePayload::TvPairingStarted(started) => started,
            other => panic!("unexpected payload: {other:?}"),
        };
        assert!(!started.code.is_empty());
        assert!(started.port > 0);
        assert!(started.expires_at_unix >= now_unix());
        assert!(started
            .qr_payload
            .as_deref()
            .is_some_and(|qr| qr.contains(&started.code)));

        // Phone/PC sends the subscription over the local IP + one-time token.
        let target = crate::tv_pair::TvTarget {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: started.port,
            token: started.code.clone(),
        };
        let subscription = "vless://11111111-2222-3333-4444-555555555555@tv.example.com:443?security=tls#TVNode\ntrojan://pass@tv2.example.com:443#TVNode2";
        crate::tv_pair::send_subscription(&target, subscription, "Bedroom TV")
            .await
            .expect("subscription sent");

        let event = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.expect("event channel open") {
                    Event::TvPairSuccess(success) => break success,
                    _ => continue,
                }
            }
        })
        .await
        .expect("TvPairSuccess arrived in time");
        assert_eq!(event.device_name, "Bedroom TV");
        assert!(event.device_id.starts_with("tv-"));
        assert!(event
            .endpoint
            .as_deref()
            .is_some_and(|endpoint| endpoint.starts_with("127.0.0.1:")));
        assert!(event.paired_at_unix >= now_unix());

        // The subscription nodes were imported and persisted.
        let status = daemon.status_snapshot();
        assert_eq!(status.nodes.len(), 2);
        assert!(status.nodes.iter().any(|node| node.name == "TVNode"));

        // The receiver port is closed automatically after pairing (the tiny_http
        // accept thread exits asynchronously, so poll for it).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if tokio::net::TcpStream::connect(("127.0.0.1", started.port))
                .await
                .is_err()
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "pairing port must close after pairing"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn watchdog_failure_auto_switches_to_best_node() {
        let data_dir = temp_data_dir("watchdog");
        std::fs::create_dir_all(&data_dir).unwrap();
        let sub_path = data_dir.join("sub.txt");
        std::fs::write(
            &sub_path,
            "socks5://127.0.0.1:1#Socks%20A\nsocks5://127.0.0.1:2#Socks%20B\n",
        )
        .unwrap();
        let daemon = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        daemon
            .handle_update_sub(sub_path.to_str().unwrap().to_owned())
            .await
            .expect("subscription updated");

        // Prefer only "Socks" nodes and make node 2 the fastest by latency.
        daemon.set_scenario(
            crate::rules::FilterScenario::prefer_only().with_tags(&["Socks"]),
        );
        {
            let mut balancer = daemon
                .inner
                .balancer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            balancer.record(
                1,
                crate::balancer::LatencyStats {
                    ping_ms: 120,
                    jitter_ms: 5,
                    samples: 3,
                },
            );
            balancer.record(
                2,
                crate::balancer::LatencyStats {
                    ping_ms: 30,
                    jitter_ms: 2,
                    samples: 3,
                },
            );
        }

        daemon.handle_connect(1).await.expect("connect node 1");
        let status = daemon.status_snapshot();
        assert_eq!(status.phase, ConnectionPhase::Connected);
        assert_eq!(status.node_id, Some(1));

        let mut events = daemon.inner.events.subscribe();
        // Feed the confirmed-failure verdict the watchdog produces.
        daemon
            .finish_watchdog_check(1, crate::watchdog::Verdict::ServerDown)
            .await;

        let mut node_down = false;
        let mut switched = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while switched.is_none() && tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), events.recv()).await {
                Ok(Ok(Event::NodeDown(down))) if down.node_id == 1 => node_down = true,
                Ok(Ok(Event::AutoSwitched(auto))) => switched = Some(auto),
                _ => {}
            }
        }
        assert!(node_down, "NodeDown event must be emitted");
        let switched = switched.expect("AutoSwitched event must be emitted");
        assert_eq!(switched.from_node, Some(1));
        assert_eq!(switched.from_node_name.as_deref(), Some("Socks A"));
        assert_eq!(switched.to_node, 2);
        assert_eq!(switched.to_node_name, "Socks B");

        let status = daemon.status_snapshot();
        assert_eq!(status.phase, ConnectionPhase::Connected);
        assert_eq!(status.node_id, Some(2));
        assert_eq!(status.node_name.as_deref(), Some("Socks B"));

        daemon.handle_disconnect().await.expect("disconnect");
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn dispatch_covers_all_commands() {
        let data_dir = temp_data_dir("dispatch");
        let daemon = Daemon::new(
            data_dir.clone(),
            Some(PathBuf::from("myproxy-missing-engine-for-dispatch-test")),
            "127.0.0.1:0".to_owned(),
        )
        .unwrap();

        let status = daemon.dispatch(Command::get_status()).await.unwrap();
        assert!(matches!(status, ResponsePayload::Status(_)));

        let ack = daemon.dispatch(Command::disconnect()).await.unwrap();
        assert_eq!(ack, ResponsePayload::Ack);

        let error = daemon.dispatch(Command::connect(1)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::NodeNotFound);

        let error = daemon
            .dispatch(Command::switch_node(5))
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NodeNotFound);

        let payload = daemon.dispatch(Command::start_tv_pair()).await.unwrap();
        assert!(matches!(payload, ResponsePayload::TvPairingStarted(_)));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn http_subscription_metadata_is_persisted_and_exposed_in_status() {
        use tokio::net::TcpListener;

        let data_dir = temp_data_dir("profile-meta");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = "vless://uuid@meta.example.com:443?security=tls&sni=meta.example.com&fp=chrome&type=xhttp&path=%2Fx&mode=auto#MetaNode";

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let mut request = Vec::new();
            loop {
                let read = stream.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let text = String::from_utf8_lossy(&request);
            assert!(text.contains("X-HWID: "), "request headers: {text}");
            assert!(
                text.contains(&format!("X-Device-OS: {}\r\n", engine::device::device_os())),
                "request headers: {text}"
            );
            assert!(
                text.contains(&format!(
                    "X-App-Version: {}\r\n",
                    crate::branding::APP_VERSION
                )),
                "request headers: {text}"
            );

            let response = format!(
                "HTTP/1.1 200 OK\r\nProfile-Title: Premium%20Panel\r\nSubscription-Userinfo: upload=1024; download=2048; total=1048576; expire=1800000000\r\nProfile-Update-Interval: 12\r\nSupport-Url: https://t.me/support\r\nProfile-Web-Page-Url: https://panel.example.com/me\r\nContent-Type: text/plain\r\n\r\n{payload}"
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let daemon = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        let source = format!("http://{addr}/sub?token=abc");
        daemon
            .handle_update_sub(source.clone())
            .await
            .expect("subscription updated");
        server.await.unwrap();

        let status = daemon.status_snapshot();
        assert_eq!(status.nodes.len(), 1);
        assert_eq!(status.nodes[0].name, "MetaNode");
        assert_eq!(status.nodes[0].protocol, "VLESS");
        assert_eq!(status.profile.title.as_deref(), Some("Premium Panel"));
        let quota = status.profile.userinfo.expect("traffic quota");
        assert_eq!(quota.upload, 1024);
        assert_eq!(quota.download, 2048);
        assert_eq!(quota.total, 1_048_576);
        assert_eq!(quota.expire_unix, Some(1_800_000_000));
        assert_eq!(quota.used(), 3072);
        assert_eq!(quota.remaining(), 1_048_576 - 3072);
        assert!(!quota.is_unlimited());
        assert_eq!(status.profile.update_interval_hours, Some(12));
        assert_eq!(
            status.profile.support_url.as_deref(),
            Some("https://t.me/support")
        );
        assert_eq!(
            status.profile.web_page_url.as_deref(),
            Some("https://panel.example.com/me")
        );
        assert_eq!(status.profile.source.as_deref(), Some(source.as_str()));
        assert!(status.profile.updated_at_unix > 0);

        // Profile metadata and the generated HWID survive a daemon restart.
        drop(daemon);
        assert!(data_dir.join(engine::device::HWID_FILE_NAME).exists());
        let reloaded = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        let status = reloaded.status_snapshot();
        assert_eq!(status.profile.title.as_deref(), Some("Premium Panel"));
        assert_eq!(status.profile.userinfo.unwrap().total, 1_048_576);
        assert_eq!(
            status.profile.support_url.as_deref(),
            Some("https://t.me/support")
        );
        drop(reloaded);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn emulation_and_scenario_commands_are_applied() {
        let data_dir = temp_data_dir("settings");
        let daemon = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();

        assert_eq!(daemon.status_snapshot().emulation, EmulationMode::Native);

        let ack = daemon
            .dispatch(Command::set_emulation(EmulationMode::Happ))
            .await
            .unwrap();
        assert_eq!(ack, ResponsePayload::Ack);
        assert_eq!(daemon.status_snapshot().emulation, EmulationMode::Happ);

        let custom = EmulationMode::Custom {
            user_agent: "MyUA/1.0".into(),
        };
        daemon
            .dispatch(Command::set_emulation(custom.clone()))
            .await
            .unwrap();
        assert_eq!(daemon.status_snapshot().emulation, custom);

        // Emulation persists across daemon restarts.
        drop(daemon);
        let reloaded = Daemon::new(data_dir.clone(), None, "127.0.0.1:0".to_owned()).unwrap();
        assert_eq!(reloaded.status_snapshot().emulation, custom);

        // PreferOnly scenario from the UI builder.
        reloaded
            .dispatch(Command::set_auto_select(SetAutoSelect {
                mode: AutoSelectMode::PreferOnly,
                whitelist: vec!["Frankfurt".into(), "premium".into()],
                excluded_locations: vec![],
                excluded_substrings: vec![],
                excluded_protocols: vec![],
                max_ping_ms: Some(120),
            }))
            .await
            .unwrap();
        let scenario = reloaded.scenario();
        assert_eq!(scenario.mode, crate::rules::ScenarioMode::PreferOnly);
        assert_eq!(scenario.countries, vec!["Frankfurt", "premium"]);
        assert_eq!(scenario.max_ping_ms, Some(120));

        // Exclude scenario from the UI builder.
        reloaded
            .dispatch(Command::set_auto_select(SetAutoSelect {
                mode: AutoSelectMode::Exclude,
                whitelist: vec![],
                excluded_locations: vec!["DE".into()],
                excluded_substrings: vec!["test".into()],
                excluded_protocols: vec!["ss".into()],
                max_ping_ms: Some(200),
            }))
            .await
            .unwrap();
        let scenario = reloaded.scenario();
        assert_eq!(scenario.mode, crate::rules::ScenarioMode::Exclude);
        assert_eq!(scenario.countries, vec!["DE"]);
        assert_eq!(scenario.name_substrings, vec!["test"]);
        assert_eq!(scenario.protocols, vec!["ss"]);
        assert_eq!(scenario.max_ping_ms, Some(200));

        // Off resets to the permissive default scenario.
        reloaded
            .dispatch(Command::set_auto_select(SetAutoSelect::default()))
            .await
            .unwrap();
        assert_eq!(reloaded.scenario(), crate::rules::FilterScenario::exclude());

        drop(reloaded);
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
