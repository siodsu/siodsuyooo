//! Application-level proxy model: nodes, transports, security and routing.

use serde::{Deserialize, Serialize};

/// Stable identifier of a node, unique within the persisted state.
pub type NodeId = u32;

/// Payload protocol of a proxy node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Protocol {
    Vless {
        user_id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        vision: bool,
    },
    Vmess {
        user_id: String,
        cipher: String,
    },
    Trojan {
        password: String,
    },
    Shadowsocks {
        method: String,
        password: String,
    },
    Socks {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    Http {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        username: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<String>,
    },
    /// Hysteria2 (`hy2://`, `hysteria2://`). Native QUIC protocol: TLS is
    /// built into the QUIC handshake, so no separate security wrapper is used.
    Hysteria2 {
        password: String,
        /// Salamander obfuscation password (`obfs=salamander&obfs-password=...`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        obfs_password: Option<String>,
        /// Port hopping range (`mport=443,20000-30000`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hopping_ports: Option<String>,
    },
}

impl Protocol {
    /// Human readable protocol name for UI listings.
    pub fn display_name(&self) -> &'static str {
        match self {
            Protocol::Vless { .. } => "VLESS",
            Protocol::Vmess { .. } => "VMess",
            Protocol::Trojan { .. } => "Trojan",
            Protocol::Shadowsocks { .. } => "Shadowsocks",
            Protocol::Socks { .. } => "SOCKS5",
            Protocol::Http { .. } => "HTTP",
            Protocol::Hysteria2 { .. } => "Hysteria2",
        }
    }

    /// Transport security implied by the protocol when the subscription does
    /// not specify one explicitly (Trojan always runs over TLS).
    pub fn default_security(&self) -> Security {
        match self {
            Protocol::Trojan { .. } => Security::Tls {
                sni: None,
                insecure: false,
            },
            _ => Security::None,
        }
    }
}

/// TLS / REALITY layer wrapping the payload protocol.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Security {
    #[default]
    None,
    Tls {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sni: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        insecure: bool,
    },
    Reality {
        public_key: String,
        #[serde(default)]
        short_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sni: Option<String>,
    },
}

/// Mode of the XHTTP transport (matches `shoes`/Xray naming).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum XhttpMode {
    #[default]
    Auto,
    PacketUp,
    StreamUp,
    StreamOne,
}

impl XhttpMode {
    /// Canonical Xray/shoes name of the mode.
    pub fn as_str(self) -> &'static str {
        match self {
            XhttpMode::Auto => "auto",
            XhttpMode::PacketUp => "packet-up",
            XhttpMode::StreamUp => "stream-up",
            XhttpMode::StreamOne => "stream-one",
        }
    }
}

/// Inner transport used to reach the proxy server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TransportOptions {
    #[default]
    Tcp,
    WebSocket {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// HTTPUpgrade transport (`type=httpupgrade`).
    HttpUpgrade {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// XHTTP / SplitHTTP transport (`type=xhttp` / `splithttp`).
    Xhttp {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default)]
        mode: XhttpMode,
    },
    /// gRPC transport (`type=grpc`).
    Grpc {
        #[serde(default)]
        service_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        authority: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        multi_mode: bool,
    },
}

/// One proxy node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub name: String,
    pub protocol: Protocol,
    pub server: String,
    pub port: u16,
    #[serde(default)]
    pub security: Security,
    #[serde(default)]
    pub transport: TransportOptions,
    /// uTLS fingerprint requested by the share link (`fp=chrome`,
    /// `fp=firefox`, `fp=random`, ...). Kept for reference/UI; the current
    /// `shoes` config schema selects its own TLS client hello.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Subscription source this node came from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Overall routing strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMode {
    /// Evaluate `rules` in order, then fall back to the proxy.
    #[default]
    Rules,
    /// Send everything through the proxy.
    Global,
    /// Send everything directly.
    Direct,
}

/// Traffic matcher of a [`RuleSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatcher {
    Domain(String),
    DomainSuffix(String),
    DomainKeyword(String),
    IpCidr(String),
    Port(u16),
    MatchAll,
}

/// Action for matching traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    Proxy,
    Direct,
    Reject,
}

/// One routing rule. Rules are evaluated in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub matcher: RuleMatcher,
    pub action: RuleAction,
}

/// Persisted routing configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingConfig {
    pub mode: RouteMode,
    #[serde(default)]
    pub rules: Vec<RuleSpec>,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            mode: RouteMode::Rules,
            rules: Vec::new(),
        }
    }
}

/// Traffic counters from the `Subscription-Userinfo` response header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionUserInfo {
    pub upload: u64,
    pub download: u64,
    /// Total quota in bytes; `0` means unlimited.
    pub total: u64,
    /// Expiry as a Unix timestamp in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expire_unix: Option<u64>,
}

impl SubscriptionUserInfo {
    /// Used traffic (`upload + download`), saturating on overflow.
    pub fn used(&self) -> u64 {
        self.upload.saturating_add(self.download)
    }

    /// Remaining traffic allowance (or `0` when unlimited).
    pub fn remaining(&self) -> u64 {
        if self.total == 0 {
            0
        } else {
            self.total.saturating_sub(self.used())
        }
    }
}

/// Subscription profile metadata persisted by the daemon and shown in the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMetadata {
    /// `Profile-Title` (already `base64:`- and URL-decoded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `Subscription-Userinfo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo: Option<SubscriptionUserInfo>,
    /// `Profile-Update-Interval`, hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_interval_hours: Option<u32>,
    /// `Support-Url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_url: Option<String>,
    /// `Profile-Web-Page-Url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_page_url: Option<String>,
    /// Subscription source the metadata was fetched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Unix timestamp (seconds) of the last successful refresh.
    #[serde(default)]
    pub updated_at_unix: u64,
}

impl ProfileMetadata {
    /// Removes `base64:`/URL decoration from a raw `Profile-Title` value.
    pub fn decode_title(raw: &str) -> String {
        let trimmed = raw.trim();
        let decoded = if let Some(rest) = trimmed.strip_prefix("base64:") {
            crate::subscription::decode_base64_text(rest).unwrap_or_else(|| trimmed.to_owned())
        } else {
            trimmed.to_owned()
        };
        crate::subscription::percent_decode(&decoded)
            .trim()
            .to_owned()
    }

    /// Fills fields that are `None` in `self` from `previous`.
    pub fn fill_missing_from(&mut self, previous: &ProfileMetadata) {
        if self.title.is_none() {
            self.title = previous.title.clone();
        }
        if self.userinfo.is_none() {
            self.userinfo = previous.userinfo;
        }
        if self.update_interval_hours.is_none() {
            self.update_interval_hours = previous.update_interval_hours;
        }
        if self.support_url.is_none() {
            self.support_url = previous.support_url.clone();
        }
        if self.web_page_url.is_none() {
            self.web_page_url = previous.web_page_url.clone();
        }
    }
}

/// Client emulation ("spoofing") used for subscription requests so panels
/// with strict client checks (Happ / v2RayTun / Hiddify) serve the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ClientEmulation {
    /// Send this application's own name/version as `User-Agent`.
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

impl ClientEmulation {
    /// `User-Agent` value for this mode.
    pub fn user_agent(&self) -> String {
        match self {
            ClientEmulation::Native => format!(
                "{}/{}",
                crate::branding::APP_NAME,
                crate::branding::APP_VERSION
            ),
            ClientEmulation::Happ => "Happ/2.5.0".to_owned(),
            ClientEmulation::V2RayTun => "v2rayTun/1.9.0".to_owned(),
            ClientEmulation::Hiddify => "HiddifyNext/2.5.0".to_owned(),
            ClientEmulation::Custom { user_agent } => {
                let trimmed = user_agent.trim();
                if trimmed.is_empty() {
                    format!(
                        "{}/{}",
                        crate::branding::APP_NAME,
                        crate::branding::APP_VERSION
                    )
                } else {
                    trimmed.to_owned()
                }
            }
        }
    }

    /// Extra client-specific headers overriding the defaults.
    pub fn extra_headers(&self) -> Vec<(String, String)> {
        match self {
            ClientEmulation::Native | ClientEmulation::Custom { .. } => Vec::new(),
            ClientEmulation::Happ => vec![
                ("X-App-Version".to_owned(), "2.5.0".to_owned()),
                ("X-Platform".to_owned(), "android".to_owned()),
            ],
            ClientEmulation::V2RayTun => vec![
                ("X-App-Version".to_owned(), "1.9.0".to_owned()),
                ("X-Platform".to_owned(), "android".to_owned()),
            ],
            ClientEmulation::Hiddify => vec![
                ("X-App-Version".to_owned(), "2.5.0".to_owned()),
                ("X-Platform".to_owned(), "linux".to_owned()),
            ],
        }
    }
}

/// Complete state persisted by `core-daemon` in its data directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedState {
    /// Schema version of the state file.
    #[serde(default = "default_state_version")]
    pub version: u32,
    /// Currently selected node.
    #[serde(default)]
    pub selected_node: Option<NodeId>,
    #[serde(default)]
    pub routing: RoutingConfig,
    /// Subscription sources that were successfully imported.
    #[serde(default)]
    pub subscriptions: Vec<String>,
    #[serde(default)]
    pub nodes: Vec<Node>,
    /// Metadata of the active subscription profile (title, quota, expiry...).
    #[serde(default)]
    pub profile: ProfileMetadata,
    /// Client emulation mode for subscription requests.
    #[serde(default)]
    pub emulation: ClientEmulation,
    /// Next node id to hand out; persisted so ids are never reused across
    /// restarts even after a subscription removes old nodes.
    #[serde(default = "default_next_node_id")]
    pub next_node_id: NodeId,
}

fn default_state_version() -> u32 {
    1
}

fn default_next_node_id() -> NodeId {
    1
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            version: 1,
            selected_node: None,
            routing: RoutingConfig::default(),
            subscriptions: Vec::new(),
            nodes: Vec::new(),
            profile: ProfileMetadata::default(),
            emulation: ClientEmulation::Native,
            next_node_id: 1,
        }
    }
}

impl PersistedState {
    /// Fixes invariants after loading a state file from disk.
    pub fn normalize(&mut self) {
        if self.next_node_id == 0 {
            self.next_node_id = 1;
        }
        let highest = self.nodes.iter().map(|node| node.id).max().unwrap_or(0);
        if self.next_node_id <= highest {
            self.next_node_id = highest.saturating_add(1).max(1);
        }
        if let Some(selected) = self.selected_node {
            if self.node(selected).is_none() {
                self.selected_node = self.nodes.first().map(|node| node.id);
            }
        }
    }

    /// Looks up a node by id.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Name of a node, if present.
    pub fn node_name(&self, id: NodeId) -> Option<&str> {
        self.node(id).map(|node| node.name.as_str())
    }

    /// Returns the next node id and advances the internal counter.
    fn allocate_node_id(&mut self) -> NodeId {
        if self.next_node_id == 0 {
            self.next_node_id = 1;
        }
        let id = self.next_node_id;
        self.next_node_id = self.next_node_id.saturating_add(1).max(1);
        id
    }

    /// Replaces all nodes that came from `source` with `parsed` (nodes with
    /// id 0), assigning fresh ids. Returns the total number of nodes.
    pub fn apply_subscription(&mut self, source: &str, mut parsed: Vec<Node>) -> u32 {
        self.nodes.retain(|node| node.source.as_deref() != Some(source));

        for node in &mut parsed {
            node.id = self.allocate_node_id();
            node.source = Some(source.to_owned());
        }
        self.nodes.extend(parsed);

        if !self.subscriptions.iter().any(|known| known == source) {
            self.subscriptions.push(source.to_owned());
        }

        let selected_valid = self
            .selected_node
            .is_some_and(|selected| self.node(selected).is_some());
        if !selected_valid {
            self.selected_node = self.nodes.first().map(|node| node.id);
        }

        u32::try_from(self.nodes.len()).unwrap_or(u32::MAX)
    }

    /// Sets the selected node if it exists. Returns `true` on success.
    pub fn select_node(&mut self, id: NodeId) -> bool {
        if self.node(id).is_some() {
            self.selected_node = Some(id);
            true
        } else {
            false
        }
    }

    /// Stores freshly fetched profile metadata for `source`.
    ///
    /// Fields missing from the new response are inherited from the previous
    /// profile when it came from the same source, so a refresh that omits an
    /// optional header does not erase the UI data.
    pub fn apply_profile(
        &mut self,
        source: &str,
        metadata: ProfileMetadata,
        updated_at_unix: u64,
    ) {
        let previous = if self.profile.source.as_deref() == Some(source) {
            self.profile.clone()
        } else {
            ProfileMetadata::default()
        };
        let mut next = metadata;
        next.source = Some(source.to_owned());
        next.updated_at_unix = updated_at_unix;
        next.fill_missing_from(&previous);
        self.profile = next;
    }

    /// Picks the next node after `failed` in round-robin order, skipping the
    /// failed node itself. Returns `None` when no other node exists.
    pub fn fallback_after(&self, failed: NodeId) -> Option<NodeId> {
        let count = self.nodes.len();
        if count < 2 {
            return None;
        }
        let index = self.nodes.iter().position(|node| node.id == failed)?;
        for offset in 1..count {
            let candidate = &self.nodes[(index + offset) % count];
            if candidate.id != failed {
                return Some(candidate.id);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(server: &str) -> Node {
        Node {
            id: 0,
            name: format!("node {server}"),
            protocol: Protocol::Socks {
                username: None,
                password: None,
            },
            server: server.to_owned(),
            port: 1080,
            security: Security::None,
            transport: TransportOptions::Tcp,
            fingerprint: None,
            source: None,
        }
    }

    #[test]
    fn apply_subscription_replaces_same_source_and_keeps_ids() {
        let mut state = PersistedState::default();
        let count = state.apply_subscription("src-a", vec![node("a1"), node("a2")]);
        assert_eq!(count, 2);
        assert_eq!(state.nodes[0].id, 1);
        assert_eq!(state.nodes[1].id, 2);
        assert_eq!(state.selected_node, Some(1));

        let count = state.apply_subscription("src-b", vec![node("b1")]);
        assert_eq!(count, 3);
        assert_eq!(state.nodes.len(), 3);

        // Re-importing src-a removes its old nodes, keeps src-b, allocates new ids.
        let count = state.apply_subscription("src-a", vec![node("a3")]);
        assert_eq!(count, 2);
        let ids: Vec<NodeId> = state.nodes.iter().map(|node| node.id).collect();
        assert_eq!(ids, vec![3, 4]);
        assert!(state.node(1).is_none());
        // Selected node 1 was removed, so selection moves to the first node.
        assert_eq!(state.selected_node, Some(3));
        assert_eq!(state.subscriptions, vec!["src-a", "src-b"]);
    }

    #[test]
    fn fallback_round_robins_past_failed_node() {
        let mut state = PersistedState::default();
        state.apply_subscription("src", vec![node("a"), node("b"), node("c")]);
        assert_eq!(state.fallback_after(1), Some(2));
        assert_eq!(state.fallback_after(2), Some(3));
        assert_eq!(state.fallback_after(3), Some(1));
        assert_eq!(state.fallback_after(99), None);

        let mut single = PersistedState::default();
        single.apply_subscription("src", vec![node("only")]);
        assert_eq!(single.fallback_after(1), None);
    }

    #[test]
    fn normalize_repairs_next_id_and_selection() {
        let mut state = PersistedState {
            next_node_id: 1,
            selected_node: Some(77),
            nodes: vec![Node {
                id: 9,
                ..node("a")
            }],
            ..PersistedState::default()
        };
        state.normalize();
        assert_eq!(state.next_node_id, 10);
        assert_eq!(state.selected_node, Some(9));
    }

    #[test]
    fn select_node_rejects_unknown() {
        let mut state = PersistedState::default();
        state.apply_subscription("src", vec![node("a")]);
        assert!(state.select_node(1));
        assert!(!state.select_node(2));
    }

    #[test]
    fn apply_profile_merges_missing_fields_for_same_source() {
        let mut state = PersistedState::default();
        state.apply_profile(
            "src-a",
            ProfileMetadata {
                title: Some("Old".into()),
                support_url: Some("https://support".into()),
                ..ProfileMetadata::default()
            },
            100,
        );
        assert_eq!(state.profile.source.as_deref(), Some("src-a"));
        assert_eq!(state.profile.updated_at_unix, 100);

        state.apply_profile(
            "src-a",
            ProfileMetadata {
                title: Some("New".into()),
                userinfo: Some(SubscriptionUserInfo {
                    upload: 1,
                    download: 2,
                    total: 10,
                    expire_unix: Some(500),
                }),
                ..ProfileMetadata::default()
            },
            200,
        );
        assert_eq!(state.profile.title.as_deref(), Some("New"));
        assert_eq!(state.profile.support_url.as_deref(), Some("https://support"));
        assert_eq!(state.profile.updated_at_unix, 200);
        let info = state.profile.userinfo.unwrap();
        assert_eq!(info.used(), 3);
        assert_eq!(info.remaining(), 7);

        // Metadata from a different source starts fresh.
        state.apply_profile(
            "src-b",
            ProfileMetadata {
                title: Some("Other".into()),
                ..ProfileMetadata::default()
            },
            300,
        );
        assert_eq!(state.profile.title.as_deref(), Some("Other"));
        assert!(state.profile.support_url.is_none());
        assert!(state.profile.userinfo.is_none());
        assert_eq!(state.profile.source.as_deref(), Some("src-b"));
    }

    #[test]
    fn decode_title_handles_base64_and_url_encoding() {
        use base64::Engine as _;
        assert_eq!(ProfileMetadata::decode_title("Plain"), "Plain");
        assert_eq!(ProfileMetadata::decode_title("Hello%20World"), "Hello World");
        let encoded = base64::engine::general_purpose::STANDARD.encode("My VPN %D0%9C%D0%B8%D1%80");
        assert_eq!(
            ProfileMetadata::decode_title(&format!("base64:{encoded}")),
            "My VPN Мир"
        );
        assert_eq!(
            ProfileMetadata::decode_title("base64:not valid base64!"),
            "base64:not valid base64!"
        );
    }

    #[test]
    fn legacy_state_without_profile_deserializes() {
        let legacy = r#"{"version":1,"selected_node":null,"routing":{"mode":"rules","rules":[]},"subscriptions":[],"nodes":[]}"#;
        let state: PersistedState = serde_json::from_str(legacy).unwrap();
        assert_eq!(state.profile, ProfileMetadata::default());
        assert_eq!(state.emulation, ClientEmulation::Native);
        assert_eq!(state.next_node_id, 1);
    }

    #[test]
    fn client_emulation_presets_and_roundtrip() {
        let native = ClientEmulation::Native.user_agent();
        assert!(native.starts_with(crate::branding::APP_NAME));
        assert!(ClientEmulation::Happ.user_agent().starts_with("Happ/"));
        assert!(ClientEmulation::V2RayTun.user_agent().contains("v2rayTun"));
        assert!(ClientEmulation::Hiddify.user_agent().contains("Hiddify"));
        assert_eq!(
            ClientEmulation::Custom {
                user_agent: "  MyClient/9.9 ".into()
            }
            .user_agent(),
            "MyClient/9.9"
        );
        // Empty custom UA falls back to the native UA.
        assert_eq!(
            ClientEmulation::Custom {
                user_agent: "  ".into()
            }
            .user_agent(),
            native
        );
        assert!(ClientEmulation::Happ
            .extra_headers()
            .iter()
            .any(|(name, value)| name == "X-App-Version" && value == "2.5.0"));
        assert!(ClientEmulation::Native.extra_headers().is_empty());

        for mode in [
            ClientEmulation::Native,
            ClientEmulation::Happ,
            ClientEmulation::V2RayTun,
            ClientEmulation::Hiddify,
            ClientEmulation::Custom {
                user_agent: "Custom/1.0".into(),
            },
        ] {
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(serde_json::from_str::<ClientEmulation>(&json).unwrap(), mode);
        }
        assert_eq!(
            serde_json::to_value(ClientEmulation::V2RayTun).unwrap()["mode"],
            "v2raytun"
        );
    }
}
