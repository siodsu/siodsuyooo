//! Server filtering scenarios: `Exclude` («Не подключаюсь к…») and
//! `PreferOnly` («Выбирай между…»).
//!
//! Filtering works on metadata already present on a [`Node`]: the protocol,
//! tokens of the human-readable name (location / country / tags such as
//! `premium`), and the last measured ping.

use engine::Node;
use engine::model::Protocol;

/// How a [`FilterScenario`] interprets its criteria.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScenarioMode {
    /// Never connect to a node that matches any configured criterion.
    #[default]
    Exclude,
    /// Only choose between nodes that satisfy the whitelist; an empty
    /// scenario imposes no restriction.
    PreferOnly,
}

/// Filtering scenario applied by the balancer when choosing a node.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FilterScenario {
    pub mode: ScenarioMode,
    /// Country codes or names, e.g. `["DE"]` or `["Germany"]`.
    pub countries: Vec<String>,
    /// Case-insensitive substrings of the node name.
    pub name_substrings: Vec<String>,
    /// Protocol names/aliases, e.g. `["shadowsocks"]` or `["ss"]`.
    pub protocols: Vec<String>,
    /// Maximum allowed measured ping in milliseconds.
    pub max_ping_ms: Option<u32>,
    /// Locations/tags matched against name tokens, e.g. `["Frankfurt"]` or
    /// `["premium"]`.
    pub tags: Vec<String>,
}

impl FilterScenario {
    /// `Exclude` with no criteria (allows every node).
    pub fn exclude() -> Self {
        Self::default()
    }

    /// `PreferOnly` with no criteria (allows every node).
    pub fn prefer_only() -> Self {
        Self {
            mode: ScenarioMode::PreferOnly,
            ..Self::default()
        }
    }

    pub fn with_countries(mut self, countries: &[&str]) -> Self {
        self.countries = countries.iter().map(|value| (*value).to_owned()).collect();
        self
    }

    pub fn with_name_substrings(mut self, substrings: &[&str]) -> Self {
        self.name_substrings = substrings
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        self
    }

    pub fn with_protocols(mut self, protocols: &[&str]) -> Self {
        self.protocols = protocols.iter().map(|value| (*value).to_owned()).collect();
        self
    }

    pub fn with_max_ping_ms(mut self, max_ping_ms: u32) -> Self {
        self.max_ping_ms = Some(max_ping_ms);
        self
    }

    pub fn with_tags(mut self, tags: &[&str]) -> Self {
        self.tags = tags.iter().map(|value| (*value).to_owned()).collect();
        self
    }

    /// Whether `node` (with its optional measured ping) passes this scenario.
    ///
    /// * `Exclude`: allowed only if no identity criterion matches **and** the
    ///   measured ping (when known) does not exceed `max_ping_ms`.
    /// * `PreferOnly`: identity criteria act as a whitelist (any match is
    ///   enough; an empty whitelist allows everything) and `max_ping_ms`
    ///   rejects known-slow nodes. Unknown ping passes until it is measured.
    pub fn allows(&self, node: &Node, ping_ms: Option<u32>) -> bool {
        let identity_match = self.matches_identity(node);
        let ping_exceeds = match (self.max_ping_ms, ping_ms) {
            (Some(limit), Some(ping)) => ping > limit,
            _ => false,
        };
        match self.mode {
            ScenarioMode::Exclude => !identity_match && !ping_exceeds,
            ScenarioMode::PreferOnly => {
                let identity_ok = !self.has_identity_criteria() || identity_match;
                identity_ok && !ping_exceeds
            }
        }
    }

    /// True when at least one non-ping criterion is configured.
    pub fn has_identity_criteria(&self) -> bool {
        !self.countries.is_empty()
            || !self.name_substrings.is_empty()
            || !self.protocols.is_empty()
            || !self.tags.is_empty()
    }

    /// True when any country, name substring, protocol or tag criterion
    /// matches the node.
    pub fn matches_identity(&self, node: &Node) -> bool {
        let lower_name = node.name.to_lowercase();
        let tokens = name_tokens(&lower_name);

        if self.countries.iter().any(|entry| {
            country_aliases(entry)
                .iter()
                .any(|alias| matches_alias(&lower_name, &tokens, alias))
        }) {
            return true;
        }
        if self.name_substrings.iter().any(|substring| {
            let needle = substring.trim().to_lowercase();
            !needle.is_empty() && lower_name.contains(&needle)
        }) {
            return true;
        }
        if self
            .protocols
            .iter()
            .any(|protocol| protocol_matches(&node.protocol, protocol))
        {
            return true;
        }
        if self.tags.iter().any(|tag| {
            matches_alias(&lower_name, &tokens, tag) || protocol_matches(&node.protocol, tag)
        }) {
            return true;
        }
        false
    }
}

fn name_tokens(lower_name: &str) -> Vec<String> {
    lower_name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

fn matches_alias(lower_name: &str, tokens: &[String], alias: &str) -> bool {
    let alias = alias.trim().to_lowercase();
    if alias.is_empty() {
        return false;
    }
    if alias.contains(' ') {
        lower_name.contains(&alias)
    } else {
        tokens.iter().any(|token| token == &alias)
    }
}

/// Code -> {code, country names, common cities/locations}.
const COUNTRY_ALIASES: &[(&str, &[&str])] = &[
    ("us", &["us", "usa", "united states", "america", "new york", "los angeles", "dallas", "miami", "seattle", "chicago"]),
    ("de", &["de", "germany", "deutschland", "frankfurt", "berlin", "munich"]),
    ("nl", &["nl", "netherlands", "holland", "amsterdam", "rotterdam"]),
    ("gb", &["gb", "uk", "united kingdom", "britain", "england", "london", "manchester"]),
    ("fr", &["fr", "france", "paris", "marseille"]),
    ("fi", &["fi", "finland", "helsinki"]),
    ("se", &["se", "sweden", "stockholm"]),
    ("ch", &["ch", "switzerland", "zurich", "geneva"]),
    ("at", &["at", "austria", "vienna"]),
    ("pl", &["pl", "poland", "warsaw"]),
    ("cz", &["cz", "czech", "czechia", "prague"]),
    ("tr", &["tr", "turkey", "turkiye", "istanbul"]),
    ("ru", &["ru", "russia", "moscow", "spb", "saint petersburg"]),
    ("kz", &["kz", "kazakhstan", "almaty"]),
    ("ua", &["ua", "ukraine", "kyiv", "kiev"]),
    ("jp", &["jp", "japan", "tokyo", "osaka"]),
    ("sg", &["sg", "singapore"]),
    ("hk", &["hk", "hong kong", "hongkong"]),
    ("kr", &["kr", "korea", "south korea", "seoul"]),
    ("in", &["in", "india", "mumbai"]),
    ("ca", &["ca", "canada", "toronto", "montreal"]),
    ("br", &["br", "brazil", "sao paulo"]),
    ("au", &["au", "australia", "sydney"]),
    ("ae", &["ae", "uae", "dubai", "emirates"]),
];

fn country_aliases(entry: &str) -> Vec<String> {
    let needle = entry.trim().to_lowercase();
    let mut aliases = vec![needle.clone()];
    if let Some((code, list)) = COUNTRY_ALIASES
        .iter()
        .find(|(code, list)| **code == needle || list.contains(&needle.as_str()))
    {
        aliases.push((*code).to_owned());
        aliases.extend(list.iter().map(|alias| (*alias).to_owned()));
    }
    aliases
}

fn protocol_key(protocol: &Protocol) -> &'static str {
    match protocol {
        Protocol::Vless { .. } => "vless",
        Protocol::Vmess { .. } => "vmess",
        Protocol::Trojan { .. } => "trojan",
        Protocol::Shadowsocks { .. } => "shadowsocks",
        Protocol::Socks { .. } => "socks",
        Protocol::Http { .. } => "http",
        Protocol::Hysteria2 { .. } => "hysteria2",
    }
}

fn protocol_aliases(key: &str) -> &'static [&'static str] {
    match key {
        "shadowsocks" => &["ss"],
        "socks" => &["socks5"],
        "hysteria2" => &["hy2", "hysteria"],
        _ => &[],
    }
}

fn protocol_matches(protocol: &Protocol, needle: &str) -> bool {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let key = protocol_key(protocol);
    key == needle
        || protocol.display_name().eq_ignore_ascii_case(&needle)
        || protocol_aliases(key).contains(&needle.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::model::{Security, TransportOptions};

    fn node(id: u32, name: &str, protocol: Protocol) -> Node {
        Node {
            id,
            name: name.into(),
            protocol,
            server: "example.com".into(),
            port: 443,
            security: Security::None,
            transport: TransportOptions::Tcp,
            fingerprint: None,
            source: None,
        }
    }

    fn vless(name: &str) -> Node {
        node(
            1,
            name,
            Protocol::Vless {
                user_id: "uuid".into(),
                vision: false,
            },
        )
    }

    fn ss(name: &str) -> Node {
        node(
            2,
            name,
            Protocol::Shadowsocks {
                method: "aes-256-gcm".into(),
                password: "pw".into(),
            },
        )
    }

    #[test]
    fn exclude_by_country_matches_code_name_and_city() {
        let scenario = FilterScenario::exclude().with_countries(&["DE"]);
        assert!(!scenario.allows(&vless("Frankfurt #1"), None));
        assert!(!scenario.allows(&vless("Germany Premium"), None));
        assert!(!scenario.allows(&vless("DE-2"), None));
        assert!(scenario.allows(&vless("Amsterdam #3"), None));
        assert!(scenario.allows(&vless("Tokyo Fast"), None));

        // Country given by name expands to its code/cities too.
        let by_name = FilterScenario::exclude().with_countries(&["Germany"]);
        assert!(!by_name.allows(&vless("Frankfurt #1"), None));
        assert!(by_name.allows(&vless("Paris #1"), None));
    }

    #[test]
    fn exclude_by_substring_protocol_and_ping() {
        let by_substring = FilterScenario::exclude().with_name_substrings(&["test", "adult"]);
        assert!(!by_substring.allows(&vless("My TEST server"), None));
        assert!(!by_substring.allows(&vless("Adult content"), None));
        assert!(by_substring.allows(&vless("Frankfurt"), None));

        let by_protocol = FilterScenario::exclude().with_protocols(&["shadowsocks"]);
        assert!(!by_protocol.allows(&ss("Frankfurt"), None));
        assert!(by_protocol.allows(&vless("Frankfurt"), None));
        // Alias works too.
        let by_alias = FilterScenario::exclude().with_protocols(&["ss"]);
        assert!(!by_alias.allows(&ss("Frankfurt"), None));

        let by_ping = FilterScenario::exclude().with_max_ping_ms(120);
        assert!(by_ping.allows(&vless("A"), Some(120)));
        assert!(!by_ping.allows(&vless("A"), Some(121)));
        // Unknown ping is not excluded without a measurement.
        assert!(by_ping.allows(&vless("A"), None));
    }

    #[test]
    fn prefer_only_whitelist_and_ping_limit() {
        let scenario = FilterScenario::prefer_only().with_tags(&["premium", "Frankfurt"]);
        assert!(scenario.allows(&vless("Frankfurt premium"), None));
        assert!(scenario.allows(&vless("PREMIUM-2"), None));
        assert!(!scenario.allows(&vless("Amsterdam free"), None));

        // Empty PreferOnly imposes no restriction.
        let empty = FilterScenario::prefer_only();
        assert!(empty.allows(&vless("anything"), None));

        // Ping limit rejects known-slow nodes but tolerates unknown ping.
        let fast = FilterScenario::prefer_only().with_max_ping_ms(100);
        assert!(fast.allows(&vless("anything"), Some(50)));
        assert!(!fast.allows(&vless("anything"), Some(250)));
        assert!(fast.allows(&vless("anything"), None));

        // Identity whitelist + ping limit combine with AND.
        let both = FilterScenario::prefer_only()
            .with_tags(&["premium"])
            .with_max_ping_ms(100);
        assert!(both.allows(&vless("premium fast"), Some(40)));
        assert!(!both.allows(&vless("premium slow"), Some(200)));
        assert!(!both.allows(&vless("free fast"), Some(40)));
    }

    #[test]
    fn protocols_cover_all_variants() {
        let trojan = node(
            3,
            "x",
            Protocol::Trojan {
                password: "p".into(),
            },
        );
        let hy2 = node(
            4,
            "x",
            Protocol::Hysteria2 {
                password: "p".into(),
                obfs_password: None,
                hopping_ports: None,
            },
        );
        let socks = node(
            5,
            "x",
            Protocol::Socks {
                username: None,
                password: None,
            },
        );
        let scenario = FilterScenario::exclude().with_protocols(&["trojan", "hy2", "socks5"]);
        assert!(!scenario.allows(&trojan, None));
        assert!(!scenario.allows(&hy2, None));
        assert!(!scenario.allows(&socks, None));
        assert!(scenario.allows(&vless("x"), None));
    }
}
