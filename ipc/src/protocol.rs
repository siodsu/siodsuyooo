//! Typed wire protocol shared by `ui-client` and `core-daemon`.
//!
//! * UI -> daemon: [`Request`] carrying a [`Command`].
//! * daemon -> UI: [`DaemonMessage`], either a [`Response`] to a request id or
//!   an unsolicited [`Event`].
//!
//! Every integer that crosses the IPC boundary has a fixed width (`u16`/`u32`/
//! `u64`) so the protocol behaves identically on 32-bit and 64-bit targets.
//! Messages are serialised as JSON inside the length-prefixed frames provided
//! by [`crate::frame`].

use serde::{Deserialize, Serialize};

/// Stable identifier of a proxy node (subscription entry).
pub type NodeId = u32;
/// Identifier used to match a [`Response`] to the [`Request`] that caused it.
pub type RequestId = u32;

// ---------------------------------------------------------------------------
// Commands: UI -> daemon
// ---------------------------------------------------------------------------

/// Starts the tunnel using the node with the given id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connect {
    pub node_id: NodeId,
}

/// Stops the tunnel, keeping the last selected node and settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disconnect {}

/// Switches the active node. If the tunnel is running it is restarted on the
/// new node; otherwise only the selection changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchNode {
    pub node_id: NodeId,
}

/// Refreshes the node list from a subscription source.
///
/// `url` may be `https://`/`http://` URL, a `file://` URL, or a local path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSub {
    pub url: String,
}

/// Replaces the routing configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRules {
    pub mode: RouteMode,
    pub rules: Vec<RuleSpec>,
}

/// Requests a full [`StatusSnapshot`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetStatus {}

/// Starts a TV pairing session. The pairing token, port and QR payload are
/// returned in [`ResponsePayload::TvPairingStarted`]; completion is reported
/// asynchronously via [`Event::TvPairSuccess`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartTvPair {}

/// Client emulation mode for subscription requests ("spoofing").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum EmulationMode {
    /// Send this application's own name/version.
    #[default]
    Native,
    /// Mimic the Happ client.
    Happ,
    /// Mimic the v2RayTun client.
    #[serde(rename = "v2raytun")]
    V2RayTun,
    /// Mimic the Hiddify client.
    Hiddify,
    /// Custom `User-Agent` string.
    Custom {
        #[serde(default)]
        user_agent: String,
    },
}

impl EmulationMode {
    /// Human-readable preset name.
    pub fn label(&self) -> &'static str {
        match self {
            EmulationMode::Native => "Native",
            EmulationMode::Happ => "Happ",
            EmulationMode::V2RayTun => "v2RayTun",
            EmulationMode::Hiddify => "Hiddify",
            EmulationMode::Custom { .. } => "Custom",
        }
    }
}

/// Selects the client emulation used for subscription requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetEmulation {
    pub emulation: EmulationMode,
}

/// Automatic node selection mode ("Автовыбор").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutoSelectMode {
    /// No scenario (all nodes allowed).
    #[default]
    Off,
    /// Choose only between whitelisted locations/tags.
    PreferOnly,
    /// Do not connect to excluded nodes.
    Exclude,
}

/// Configures the balancer filtering scenario.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAutoSelect {
    pub mode: AutoSelectMode,
    /// Whitelist of locations/tags/countries for [`AutoSelectMode::PreferOnly`].
    #[serde(default)]
    pub whitelist: Vec<String>,
    /// Excluded locations/tags/countries for [`AutoSelectMode::Exclude`].
    #[serde(default)]
    pub excluded_locations: Vec<String>,
    /// Excluded case-insensitive name substrings.
    #[serde(default)]
    pub excluded_substrings: Vec<String>,
    /// Excluded protocol names/aliases (e.g. `shadowsocks`, `ss`).
    #[serde(default)]
    pub excluded_protocols: Vec<String>,
    /// Maximum allowed measured ping in milliseconds.
    #[serde(default)]
    pub max_ping_ms: Option<u32>,
}

/// Selects how system traffic is routed on the next connection: `tun = false`
/// uses the system proxy (automatic on Windows), `tun = true` prefers TUN.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetWorkMode {
    pub tun: bool,
}

/// Measures real end-to-end latency to Google services for every node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingAllNodes {}

/// Measures real end-to-end latency to Google services for one node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingSingleNode {
    pub node_id: NodeId,
}

/// Outcome of a Google-services latency probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PingStatus {
    /// At least one probe succeeded; `latency_ms` holds the median latency.
    Ok,
    /// Every probe hit the timeout.
    Timeout,
    /// Probes failed with an error (reason included).
    Error(String),
}

/// Every command `ui-client` can send to `core-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum Command {
    Connect(Connect),
    Disconnect(Disconnect),
    SwitchNode(SwitchNode),
    UpdateSub(UpdateSub),
    SetRules(SetRules),
    GetStatus(GetStatus),
    StartTvPair(StartTvPair),
    SetEmulation(SetEmulation),
    SetAutoSelect(SetAutoSelect),
    PingAllNodes(PingAllNodes),
    PingSingleNode(PingSingleNode),
    SetWorkMode(SetWorkMode),
}

impl Command {
    pub fn connect(node_id: NodeId) -> Self {
        Command::Connect(Connect { node_id })
    }

    pub fn disconnect() -> Self {
        Command::Disconnect(Disconnect {})
    }

    pub fn switch_node(node_id: NodeId) -> Self {
        Command::SwitchNode(SwitchNode { node_id })
    }

    pub fn update_sub(url: impl Into<String>) -> Self {
        Command::UpdateSub(UpdateSub { url: url.into() })
    }

    pub fn set_rules(mode: RouteMode, rules: Vec<RuleSpec>) -> Self {
        Command::SetRules(SetRules { mode, rules })
    }

    pub fn get_status() -> Self {
        Command::GetStatus(GetStatus {})
    }

    pub fn start_tv_pair() -> Self {
        Command::StartTvPair(StartTvPair {})
    }

    pub fn set_emulation(emulation: EmulationMode) -> Self {
        Command::SetEmulation(SetEmulation { emulation })
    }

    pub fn set_auto_select(input: SetAutoSelect) -> Self {
        Command::SetAutoSelect(input)
    }

    pub fn ping_all_nodes() -> Self {
        Command::PingAllNodes(PingAllNodes {})
    }

    pub fn ping_single_node(node_id: NodeId) -> Self {
        Command::PingSingleNode(PingSingleNode { node_id })
    }

    pub fn set_work_mode(tun: bool) -> Self {
        Command::SetWorkMode(SetWorkMode { tun })
    }
}

impl From<Connect> for Command {
    fn from(value: Connect) -> Self {
        Command::Connect(value)
    }
}

impl From<Disconnect> for Command {
    fn from(value: Disconnect) -> Self {
        Command::Disconnect(value)
    }
}

impl From<SwitchNode> for Command {
    fn from(value: SwitchNode) -> Self {
        Command::SwitchNode(value)
    }
}

impl From<UpdateSub> for Command {
    fn from(value: UpdateSub) -> Self {
        Command::UpdateSub(value)
    }
}

impl From<SetRules> for Command {
    fn from(value: SetRules) -> Self {
        Command::SetRules(value)
    }
}

impl From<GetStatus> for Command {
    fn from(value: GetStatus) -> Self {
        Command::GetStatus(value)
    }
}

impl From<StartTvPair> for Command {
    fn from(value: StartTvPair) -> Self {
        Command::StartTvPair(value)
    }
}

impl From<SetEmulation> for Command {
    fn from(value: SetEmulation) -> Self {
        Command::SetEmulation(value)
    }
}

impl From<SetAutoSelect> for Command {
    fn from(value: SetAutoSelect) -> Self {
        Command::SetAutoSelect(value)
    }
}

impl From<PingAllNodes> for Command {
    fn from(value: PingAllNodes) -> Self {
        Command::PingAllNodes(value)
    }
}

impl From<PingSingleNode> for Command {
    fn from(value: PingSingleNode) -> Self {
        Command::PingSingleNode(value)
    }
}

impl From<SetWorkMode> for Command {
    fn from(value: SetWorkMode) -> Self {
        Command::SetWorkMode(value)
    }
}

// ---------------------------------------------------------------------------
// Routing rules used by `SetRules`
// ---------------------------------------------------------------------------

/// How traffic is routed overall.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMode {
    /// Evaluate `rules` in order, falling back to proxy.
    #[default]
    Rules,
    /// Always use the active node.
    Global,
    /// Bypass the proxy entirely.
    Direct,
}

/// Traffic matcher of a single [`RuleSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatcher {
    /// Exact domain match, e.g. `example.com`.
    Domain(String),
    /// Domain and all of its subdomains, e.g. `example.com`.
    DomainSuffix(String),
    /// Substring anywhere in the domain.
    DomainKeyword(String),
    /// IPv4/IPv6 CIDR, e.g. `10.0.0.0/8`.
    IpCidr(String),
    /// Country code, e.g. `RU`.
    GeoIp(String),
    /// Destination port (TCP and UDP).
    Port(u16),
    /// Matches everything (terminal rule).
    MatchAll,
}

/// Action taken when a [`RuleSpec`] matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    Proxy,
    Direct,
    Reject,
}

/// One routing rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub matcher: RuleMatcher,
    pub action: RuleAction,
}

// ---------------------------------------------------------------------------
// Events: daemon -> UI (unsolicited pushed notifications)
// ---------------------------------------------------------------------------

/// Connection lifecycle phase reported in status snapshots and events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionPhase {
    Disconnected,
    Connecting,
    Connected,
    Disconnecting,
    Failed,
}

/// Tunnel state transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusChanged {
    pub phase: ConnectionPhase,
    /// Node currently selected (may be `None` when disconnected).
    pub node_id: Option<NodeId>,
    pub node_name: Option<String>,
    pub route_mode: RouteMode,
    /// Unix timestamp (seconds) when this state was entered.
    pub since_unix: u64,
}

/// The active node failed (engine exited or health check failed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDown {
    pub node_id: NodeId,
    pub node_name: String,
    pub reason: String,
    /// Unix timestamp (seconds).
    pub at_unix: u64,
}

/// The daemon automatically moved the tunnel to another node after a failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoSwitched {
    pub from_node: Option<NodeId>,
    pub from_node_name: Option<String>,
    pub to_node: NodeId,
    pub to_node_name: String,
    pub reason: String,
}

/// Periodic traffic counters (cumulative since the tunnel was connected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficTick {
    /// Bytes received from the network since connect.
    pub rx_bytes: u64,
    /// Bytes sent to the network since connect.
    pub tx_bytes: u64,
    /// Instantaneous receive rate, bytes per second.
    pub rx_rate_bps: u64,
    /// Instantaneous transmit rate, bytes per second.
    pub tx_rate_bps: u64,
    /// Seconds since the tunnel entered [`ConnectionPhase::Connected`].
    pub uptime_secs: u64,
}

/// A TV device completed pairing using the code from `StartTvPair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvPairSuccess {
    pub device_name: String,
    pub device_id: String,
    /// Address of the pairing endpoint the TV connected to, if known.
    pub endpoint: Option<String>,
    pub paired_at_unix: u64,
}

/// Latency probe result for one node, pushed as soon as the node finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodePingUpdated {
    pub node_id: NodeId,
    /// Median latency in milliseconds (`None` for timeouts/errors).
    pub latency_ms: Option<u32>,
    pub status: PingStatus,
}

/// Every event `core-daemon` can push to `ui-client`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "snake_case")]
pub enum Event {
    StatusChanged(StatusChanged),
    NodeDown(NodeDown),
    AutoSwitched(AutoSwitched),
    TrafficTick(TrafficTick),
    TvPairSuccess(TvPairSuccess),
    NodePingUpdated(NodePingUpdated),
}

impl Event {
    /// Short variant name, useful for logs.
    pub fn name(&self) -> &'static str {
        match self {
            Event::StatusChanged(_) => "StatusChanged",
            Event::NodeDown(_) => "NodeDown",
            Event::AutoSwitched(_) => "AutoSwitched",
            Event::TrafficTick(_) => "TrafficTick",
            Event::TvPairSuccess(_) => "TvPairSuccess",
            Event::NodePingUpdated(_) => "NodePingUpdated",
        }
    }
}

// ---------------------------------------------------------------------------
// Request / Response / payloads
// ---------------------------------------------------------------------------

/// Envelope sent by the UI for every command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: RequestId,
    pub command: Command,
}

impl Request {
    pub fn new(id: RequestId, command: Command) -> Self {
        Self { id, command }
    }
}

/// Machine-readable error category returned in [`ErrorPayload`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidArgument,
    NotConnected,
    AlreadyConnected,
    NodeNotFound,
    NoNodesAvailable,
    SubscriptionFailed,
    EngineUnavailable,
    PairingFailed,
    Internal,
}

/// Application-level error returned by the daemon in a [`Response`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
}

impl ErrorPayload {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Compact description of a node in a [`StatusSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSummary {
    pub id: NodeId,
    pub name: String,
    /// Human readable protocol name, e.g. `VLESS`, `Shadowsocks`.
    pub protocol: String,
}

/// Traffic quota reported by the subscription server through the
/// `Subscription-Userinfo` HTTP header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficQuota {
    /// Bytes uploaded according to the server.
    pub upload: u64,
    /// Bytes downloaded according to the server.
    pub download: u64,
    /// Total traffic allowance in bytes; `0` means unlimited.
    pub total: u64,
    /// Expiry as a Unix timestamp in seconds; `None` means no expiry.
    pub expire_unix: Option<u64>,
}

impl TrafficQuota {
    /// Traffic used so far (`upload + download`), saturating on overflow.
    pub fn used(&self) -> u64 {
        self.upload.saturating_add(self.download)
    }

    /// Remaining traffic allowance, or `0` when the quota is unlimited.
    pub fn remaining(&self) -> u64 {
        if self.total == 0 {
            0
        } else {
            self.total.saturating_sub(self.used())
        }
    }

    /// True when the server did not report a finite limit (`total == 0`).
    pub fn is_unlimited(&self) -> bool {
        self.total == 0
    }
}

/// Subscription profile metadata parsed from HTTP response headers and
/// persisted by `core-daemon`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInfo {
    /// `Profile-Title` after `base64:` / URL-decoding.
    pub title: Option<String>,
    /// Remaining/used traffic and expiry from `Subscription-Userinfo`.
    pub userinfo: Option<TrafficQuota>,
    /// Refresh interval in hours from `Profile-Update-Interval`.
    pub update_interval_hours: Option<u32>,
    /// Support link from `Support-Url`.
    pub support_url: Option<String>,
    /// Web page link from `Profile-Web-Page-Url`.
    pub web_page_url: Option<String>,
    /// Subscription source the metadata came from.
    pub source: Option<String>,
    /// Unix timestamp (seconds) when the profile was last refreshed.
    pub updated_at_unix: u64,
}

/// Complete daemon state returned for `GetStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub phase: ConnectionPhase,
    pub node_id: Option<NodeId>,
    pub node_name: Option<String>,
    pub route_mode: RouteMode,
    pub since_unix: u64,
    pub uptime_secs: u64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub nodes: Vec<NodeSummary>,
    /// Subscription profile metadata (title, quota, expiry, support links).
    #[serde(default)]
    pub profile: ProfileInfo,
    /// Active client emulation mode for subscription requests.
    #[serde(default)]
    pub emulation: EmulationMode,
    /// Version of the daemon (from `branding.toml`).
    pub daemon_version: String,
}

/// Summary returned after `UpdateSub`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionSummary {
    pub node_count: u32,
    pub selected_node: Option<NodeId>,
    pub source: String,
}

/// Summary returned after `SetRules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesSummary {
    pub mode: RouteMode,
    pub rule_count: u32,
}

/// Information returned after `StartTvPair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvPairingStarted {
    /// One-time pairing token / code.
    pub code: String,
    /// Local TCP port of the pairing listener.
    pub port: u16,
    /// Unix timestamp (seconds) after which the code is no longer valid.
    pub expires_at_unix: u64,
    /// Payload encoded into the pairing QR code (receiver URL with token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qr_payload: Option<String>,
    /// Local IP advertised to the phone/PC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_ip: Option<String>,
}

/// Successful response payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ResponsePayload {
    /// Generic acknowledgement (`Connect`, `Disconnect`, `SwitchNode`).
    Ack,
    Status(StatusSnapshot),
    SubscriptionUpdated(SubscriptionSummary),
    RulesUpdated(RulesSummary),
    TvPairingStarted(TvPairingStarted),
}

/// Answer to a specific [`Request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<ResponsePayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

impl Response {
    pub fn ok(id: RequestId, payload: ResponsePayload) -> Self {
        Self {
            id,
            ok: true,
            payload: Some(payload),
            error: None,
        }
    }

    pub fn err(id: RequestId, error: ErrorPayload) -> Self {
        Self {
            id,
            ok: false,
            payload: None,
            error: Some(error),
        }
    }

    /// Converts the envelope into the result it represents.
    pub fn into_result(self) -> Result<ResponsePayload, ErrorPayload> {
        if self.ok {
            Ok(self.payload.unwrap_or(ResponsePayload::Ack))
        } else {
            Err(self.error.unwrap_or_else(|| {
                ErrorPayload::new(ErrorCode::Internal, "daemon returned an error without details")
            }))
        }
    }
}

/// Message pushed by the daemon on a connection: either a [`Response`] or an
/// [`Event`]. Both travel over the same ordered byte stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "message", content = "body", rename_all = "snake_case")]
pub enum DaemonMessage {
    Response(Response),
    Event(Event),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip_command(command: Command) {
        let json = serde_json::to_string(&command).unwrap();
        let decoded: Command = serde_json::from_str(&json).unwrap();
        assert_eq!(command, decoded);
    }

    fn roundtrip_event(event: Event) {
        let json = serde_json::to_string(&event).unwrap();
        let decoded: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(event, decoded);
    }

    #[test]
    fn commands_roundtrip_and_keep_wire_shape() {
        let connect = Command::connect(7);
        let json = serde_json::to_value(&connect).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"command": "connect", "args": {"node_id": 7}})
        );

        roundtrip_command(connect);
        roundtrip_command(Command::disconnect());
        roundtrip_command(Command::switch_node(42));
        roundtrip_command(Command::update_sub("https://example.com/sub"));
        roundtrip_command(Command::set_rules(
            RouteMode::Rules,
            vec![RuleSpec {
                matcher: RuleMatcher::DomainSuffix("example.com".into()),
                action: RuleAction::Proxy,
            }],
        ));
        roundtrip_command(Command::get_status());
        roundtrip_command(Command::start_tv_pair());
        roundtrip_command(Command::set_emulation(EmulationMode::Native));
        roundtrip_command(Command::set_emulation(EmulationMode::Happ));
        roundtrip_command(Command::set_emulation(EmulationMode::V2RayTun));
        roundtrip_command(Command::set_emulation(EmulationMode::Hiddify));
        roundtrip_command(Command::set_emulation(EmulationMode::Custom {
            user_agent: "MyClient/1.0".into(),
        }));
        roundtrip_command(Command::set_auto_select(SetAutoSelect {
            mode: AutoSelectMode::PreferOnly,
            whitelist: vec!["Frankfurt".into(), "premium".into()],
            excluded_locations: vec![],
            excluded_substrings: vec![],
            excluded_protocols: vec![],
            max_ping_ms: Some(150),
        }));
        roundtrip_command(Command::set_auto_select(SetAutoSelect {
            mode: AutoSelectMode::Exclude,
            whitelist: vec![],
            excluded_locations: vec!["DE".into()],
            excluded_substrings: vec!["test".into()],
            excluded_protocols: vec!["ss".into()],
            max_ping_ms: Some(200),
        }));
    }

    #[test]
    fn auto_select_command_wire_shape() {
        let command = Command::set_auto_select(SetAutoSelect {
            mode: AutoSelectMode::Exclude,
            whitelist: vec![],
            excluded_locations: vec!["DE".into()],
            excluded_substrings: vec!["ads".into()],
            excluded_protocols: vec!["ss".into()],
            max_ping_ms: Some(120),
        });
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["command"], "set_auto_select");
        assert_eq!(json["args"]["mode"], "exclude");
        assert_eq!(json["args"]["max_ping_ms"], 120);
    }

    #[test]
    fn emulation_mode_wire_shape_and_labels() {
        assert_eq!(
            serde_json::to_value(Command::set_emulation(EmulationMode::Happ)).unwrap(),
            serde_json::json!({"command": "set_emulation", "args": {"emulation": {"mode": "happ"}}})
        );
        let v2 = serde_json::to_value(Command::set_emulation(EmulationMode::V2RayTun)).unwrap();
        assert_eq!(v2["args"]["emulation"]["mode"], "v2raytun");
        assert_eq!(EmulationMode::Native.label(), "Native");
        assert_eq!(EmulationMode::Happ.label(), "Happ");
        assert_eq!(EmulationMode::V2RayTun.label(), "v2RayTun");
        assert_eq!(EmulationMode::Hiddify.label(), "Hiddify");
        assert_eq!(
            EmulationMode::Custom {
                user_agent: "x".into()
            }
            .label(),
            "Custom"
        );
    }

    #[test]
    fn unit_like_commands_serialise_without_args() {
        let json = serde_json::to_value(Command::disconnect()).unwrap();
        assert_eq!(json, serde_json::json!({"command": "disconnect", "args": {}}));
        let json = serde_json::to_value(Command::get_status()).unwrap();
        assert_eq!(json, serde_json::json!({"command": "get_status", "args": {}}));
    }

    #[test]
    fn set_rules_roundtrips_all_matchers() {
        let rules = vec![
            RuleSpec {
                matcher: RuleMatcher::Domain("exact.example".into()),
                action: RuleAction::Proxy,
            },
            RuleSpec {
                matcher: RuleMatcher::DomainSuffix("example.com".into()),
                action: RuleAction::Proxy,
            },
            RuleSpec {
                matcher: RuleMatcher::DomainKeyword("ads".into()),
                action: RuleAction::Reject,
            },
            RuleSpec {
                matcher: RuleMatcher::IpCidr("10.0.0.0/8".into()),
                action: RuleAction::Direct,
            },
            RuleSpec {
                matcher: RuleMatcher::GeoIp("RU".into()),
                action: RuleAction::Direct,
            },
            RuleSpec {
                matcher: RuleMatcher::Port(443),
                action: RuleAction::Proxy,
            },
            RuleSpec {
                matcher: RuleMatcher::MatchAll,
                action: RuleAction::Proxy,
            },
        ];
        roundtrip_command(Command::set_rules(RouteMode::Rules, rules));
    }

    #[test]
    fn events_roundtrip() {
        roundtrip_event(Event::StatusChanged(StatusChanged {
            phase: ConnectionPhase::Connected,
            node_id: Some(3),
            node_name: Some("Frankfurt".into()),
            route_mode: RouteMode::Rules,
            since_unix: 1_700_000_000,
        }));
        roundtrip_event(Event::NodeDown(NodeDown {
            node_id: 3,
            node_name: "Frankfurt".into(),
            reason: "engine exited with status 1".into(),
            at_unix: 1_700_000_100,
        }));
        roundtrip_event(Event::AutoSwitched(AutoSwitched {
            from_node: Some(3),
            from_node_name: Some("Frankfurt".into()),
            to_node: 4,
            to_node_name: "Amsterdam".into(),
            reason: "node down".into(),
        }));
        roundtrip_event(Event::TrafficTick(TrafficTick {
            rx_bytes: 1024,
            tx_bytes: 2048,
            rx_rate_bps: 512,
            tx_rate_bps: 1024,
            uptime_secs: 60,
        }));
        roundtrip_event(Event::TvPairSuccess(TvPairSuccess {
            device_name: "Living room TV".into(),
            device_id: "tv-001".into(),
            endpoint: Some("192.168.1.20:41000".into()),
            paired_at_unix: 1_700_000_200,
        }));
    }

    #[test]
    fn daemon_messages_roundtrip() {
        let response = DaemonMessage::Response(Response::ok(
            9,
            ResponsePayload::RulesUpdated(RulesSummary {
                mode: RouteMode::Global,
                rule_count: 0,
            }),
        ));
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(serde_json::from_str::<DaemonMessage>(&json).unwrap(), response);

        let event = DaemonMessage::Event(Event::TrafficTick(TrafficTick {
            rx_bytes: 1,
            tx_bytes: 2,
            rx_rate_bps: 3,
            tx_rate_bps: 4,
            uptime_secs: 5,
        }));
        let json = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<DaemonMessage>(&json).unwrap(), event);
    }

    #[test]
    fn response_error_and_ack_shapes() {
        let ack = Response::ok(1, ResponsePayload::Ack);
        let json = serde_json::to_value(&ack).unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(json["payload"]["kind"], "ack");
        assert!(json.get("error").is_none());
        assert!(ack.into_result().is_ok());

        let err = Response::err(
            2,
            ErrorPayload::new(ErrorCode::NodeNotFound, "no node 99"),
        );
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["ok"], false);
        assert_eq!(json["error"]["code"], "node_not_found");
        let decoded: Response = serde_json::from_value(json).unwrap();
        let payload = decoded.into_result().unwrap_err();
        assert_eq!(payload.code, ErrorCode::NodeNotFound);
    }

    #[test]
    fn request_roundtrips() {
        let request = Request::new(11, Command::switch_node(2));
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
    }

    #[test]
    fn traffic_quota_helpers() {
        let quota = TrafficQuota {
            upload: 100,
            download: 250,
            total: 1000,
            expire_unix: Some(1_800_000_000),
        };
        assert_eq!(quota.used(), 350);
        assert_eq!(quota.remaining(), 650);
        assert!(!quota.is_unlimited());

        let unlimited = TrafficQuota {
            upload: 10,
            download: 20,
            total: 0,
            expire_unix: None,
        };
        assert_eq!(unlimited.used(), 30);
        assert_eq!(unlimited.remaining(), 0);
        assert!(unlimited.is_unlimited());

        let over = TrafficQuota {
            upload: 900,
            download: 900,
            total: 1000,
            expire_unix: None,
        };
        assert_eq!(over.remaining(), 0);
    }

    #[test]
    fn status_snapshot_with_profile_roundtrips() {
        let snapshot = StatusSnapshot {
            phase: ConnectionPhase::Disconnected,
            node_id: Some(1),
            node_name: Some("Frankfurt".into()),
            route_mode: RouteMode::Rules,
            since_unix: 1_700_000_000,
            uptime_secs: 0,
            rx_bytes: 0,
            tx_bytes: 0,
            nodes: vec![NodeSummary {
                id: 1,
                name: "Frankfurt".into(),
                protocol: "VLESS".into(),
            }],
            profile: ProfileInfo {
                title: Some("My VPN".into()),
                userinfo: Some(TrafficQuota {
                    upload: 1024,
                    download: 2048,
                    total: 100_000,
                    expire_unix: Some(1_800_000_000),
                }),
                update_interval_hours: Some(24),
                support_url: Some("https://t.me/support".into()),
                web_page_url: Some("https://example.com/profile".into()),
                source: Some("https://example.com/sub".into()),
                updated_at_unix: 1_700_000_100,
            },
            emulation: EmulationMode::Happ,
            daemon_version: "0.1.0".into(),
        };
        let json = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(serde_json::from_str::<StatusSnapshot>(&json).unwrap(), snapshot);

        // Older daemons that did not send `profile` still deserialize.
        let legacy = serde_json::json!({
            "phase": "disconnected",
            "node_id": null,
            "node_name": null,
            "route_mode": "rules",
            "since_unix": 0,
            "uptime_secs": 0,
            "rx_bytes": 0,
            "tx_bytes": 0,
            "nodes": [],
            "daemon_version": "0.1.0"
        });
        let decoded: StatusSnapshot = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.profile, ProfileInfo::default());
        assert_eq!(decoded.emulation, EmulationMode::Native);
    }
}
