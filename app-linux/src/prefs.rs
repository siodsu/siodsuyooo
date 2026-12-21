//! UI-side preferences and pure helpers (kept free of `egui` so they can be
//! unit-tested without a display).

use ipc::{AutoSelectMode, EmulationMode, SetAutoSelect, TrafficQuota};

/// Connection mode shown on the settings screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkMode {
    /// Local SOCKS5/HTTP proxy (no privileges needed).
    #[default]
    SystemProxy,
    /// Transparent TUN interception (daemon `--tun`, Linux).
    Tun,
}

impl WorkMode {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            WorkMode::SystemProxy => "Системный прокси (SOCKS5)",
            WorkMode::Tun => "TUN (перехват всего трафика)",
        }
    }
}

/// DNS strategy shown on the settings screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DnsMode {
    #[default]
    Doh,
    System,
    Custom,
}

impl DnsMode {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            DnsMode::Doh => "DoH",
            DnsMode::System => "Системный",
            DnsMode::Custom => "Кастомный",
        }
    }
}

/// Settings held by the UI process (edits on the settings screen).
#[derive(Debug, Clone, PartialEq)]
pub struct UiPrefs {
    // --- Connection & network ---
    pub work_mode: WorkMode,
    pub socks_port: u16,
    pub http_port: u16,
    pub bypass_lan: bool,
    pub bypass_rf: bool,
    pub custom_bypass: String,
    pub dns_mode: DnsMode,
    pub dns_custom: String,
    pub ipv6: bool,
    pub allow_insecure: bool,
    pub mux: bool,
    // --- Scenarios & auto-select ---
    pub auto_mode: AutoSelectMode,
    pub whitelist: String,
    pub excluded_locations: String,
    pub excluded_substrings: String,
    pub excluded_protocols: String,
    pub max_ping_text: String,
    pub watchdog_interval_secs: u32,
    pub auto_switch: bool,
    // --- Subscriptions & emulation ---
    pub subscription_url: String,
    pub auto_update_on_start: bool,
    pub auto_update_hours: u32,
    pub emulation: EmulationMode,
    pub custom_user_agent: String,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            work_mode: WorkMode::SystemProxy,
            socks_port: 1080,
            http_port: 8080,
            bypass_lan: true,
            bypass_rf: false,
            custom_bypass: String::new(),
            dns_mode: DnsMode::Doh,
            dns_custom: "1.1.1.1".to_owned(),
            ipv6: false,
            allow_insecure: false,
            mux: false,
            auto_mode: AutoSelectMode::Off,
            whitelist: String::new(),
            excluded_locations: String::new(),
            excluded_substrings: String::new(),
            excluded_protocols: String::new(),
            max_ping_text: String::new(),
            watchdog_interval_secs: 30,
            auto_switch: true,
            subscription_url: String::new(),
            auto_update_on_start: true,
            auto_update_hours: 12,
            emulation: EmulationMode::Native,
            custom_user_agent: String::new(),
        }
    }
}

impl UiPrefs {
    /// Splits a comma/semicolon/newline separated list.
    pub fn split_list(text: &str) -> Vec<String> {
        text.split(|ch| ch == ',' || ch == ';' || ch == '\n')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Parsed max ping in milliseconds (`None` when empty/invalid/0).
    pub fn max_ping_ms(&self) -> Option<u32> {
        self.max_ping_text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0)
    }

    /// Emulation with the custom `User-Agent` applied when it is selected.
    pub fn effective_emulation(&self) -> EmulationMode {
        match &self.emulation {
            EmulationMode::Custom { .. } => EmulationMode::Custom {
                user_agent: self.custom_user_agent.trim().to_owned(),
            },
            other => other.clone(),
        }
    }

    /// CIDR list for split tunneling (LAN / RF subnets / custom entries).
    pub fn bypass_entries(&self) -> Vec<String> {
        let mut entries: Vec<String> = Vec::new();
        if self.bypass_lan {
            entries.extend(
                ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8"]
                    .into_iter()
                    .map(str::to_owned),
            );
        }
        if self.bypass_rf {
            entries.extend(
                [
                    "77.88.0.0/18",
                    "87.250.224.0/19",
                    "93.158.128.0/19",
                    "95.108.128.0/17",
                    "178.248.232.0/21",
                    "185.32.187.0/24",
                    "217.20.144.0/20",
                ]
                .into_iter()
                .map(str::to_owned),
            );
        }
        entries.extend(Self::split_list(&self.custom_bypass));
        entries
    }

    /// Builds the `SetAutoSelect` IPC command from the scenario builder.
    pub fn auto_select(&self) -> SetAutoSelect {
        SetAutoSelect {
            mode: self.auto_mode,
            whitelist: Self::split_list(&self.whitelist),
            excluded_locations: Self::split_list(&self.excluded_locations),
            excluded_substrings: Self::split_list(&self.excluded_substrings),
            excluded_protocols: Self::split_list(&self.excluded_protocols),
            max_ping_ms: self.max_ping_ms(),
        }
    }
}

/// Human-readable byte size.
pub fn human_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let value = bytes as f64;
    if value >= TIB {
        format!("{:.2} TiB", value / TIB)
    } else if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Used fraction of the traffic quota in `0.0..=1.0`, or `None` when unlimited.
pub fn quota_used_fraction(quota: &TrafficQuota) -> Option<f32> {
    if quota.total == 0 {
        return None;
    }
    Some((quota.used() as f64 / quota.total as f64).clamp(0.0, 1.0) as f32)
}

/// Whole days remaining until `expire_unix` (negative when already expired).
#[allow(dead_code)]
pub fn remaining_days(expire_unix: Option<u64>, now_unix: u64) -> Option<i64> {
    expire_unix.map(|expire| (expire as i64 - now_unix as i64) / 86_400)
}

/// Formats a Unix timestamp (seconds) as a UTC `YYYY-MM-DD` date.
pub fn format_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    // Civil-from-days algorithm (Howard Hinnant), UTC only.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year_base = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year_base + 1 } else { year_base };
    format!("{year:04}-{month:02}-{day:02}")
}

/// One-line quota summary: remaining traffic and expiry.
pub fn quota_line(quota: &TrafficQuota, now_unix: u64) -> String {
    let usage = if quota.is_unlimited() {
        format!("Использовано {} · без лимита", human_bytes(quota.used()))
    } else {
        format!(
            "Осталось {} из {}",
            human_bytes(quota.remaining()),
            human_bytes(quota.total)
        )
    };
    let expiry = match quota.expire_unix {
        None => "без срока действия".to_owned(),
        Some(expire) if expire <= now_unix => format!("истекла {}", format_date(expire)),
        Some(expire) => {
            let days = (expire - now_unix) / 86_400;
            format!("осталось {days} дн. (до {})", format_date(expire))
        }
    };
    format!("{usage} · {expiry}")
}

/// Current Unix timestamp in seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_list_handles_multiple_separators() {
        assert_eq!(
            UiPrefs::split_list(" Frankfurt , premium; test\n\n DE "),
            vec!["Frankfurt", "premium", "test", "DE"]
        );
        assert!(UiPrefs::split_list("  , ; ").is_empty());
    }

    #[test]
    fn max_ping_and_emulation() {
        let mut prefs = UiPrefs::default();
        assert_eq!(prefs.max_ping_ms(), None);
        prefs.max_ping_text = "150".into();
        assert_eq!(prefs.max_ping_ms(), Some(150));
        prefs.max_ping_text = "0".into();
        assert_eq!(prefs.max_ping_ms(), None);
        prefs.max_ping_text = "abc".into();
        assert_eq!(prefs.max_ping_ms(), None);

        assert_eq!(prefs.effective_emulation(), EmulationMode::Native);
        prefs.emulation = EmulationMode::Custom {
            user_agent: String::new(),
        };
        prefs.custom_user_agent = "  MyClient/2.0 ".into();
        assert_eq!(
            prefs.effective_emulation(),
            EmulationMode::Custom {
                user_agent: "MyClient/2.0".into()
            }
        );
    }

    #[test]
    fn bypass_entries_respect_toggles_and_custom_list() {
        let mut prefs = UiPrefs::default();
        prefs.bypass_lan = true;
        prefs.bypass_rf = false;
        prefs.custom_bypass = "example.com, 203.0.113.0/24".into();
        let entries = prefs.bypass_entries();
        assert!(entries.contains(&"10.0.0.0/8".to_owned()));
        assert!(entries.contains(&"192.168.0.0/16".to_owned()));
        assert!(entries.contains(&"example.com".to_owned()));
        assert!(entries.contains(&"203.0.113.0/24".to_owned()));
        assert!(!entries.iter().any(|entry| entry.starts_with("77.88.")));

        prefs.bypass_lan = false;
        prefs.bypass_rf = true;
        let entries = prefs.bypass_entries();
        assert!(!entries.contains(&"10.0.0.0/8".to_owned()));
        assert!(entries.iter().any(|entry| entry.starts_with("77.88.")));
    }

    #[test]
    fn auto_select_command_maps_builder_fields() {
        let mut prefs = UiPrefs::default();
        prefs.auto_mode = AutoSelectMode::Exclude;
        prefs.excluded_locations = "DE, Frankfurt".into();
        prefs.excluded_substrings = "test, adult".into();
        prefs.excluded_protocols = "ss, shadowsocks".into();
        prefs.max_ping_text = "120".into();
        let command = prefs.auto_select();
        assert_eq!(command.mode, AutoSelectMode::Exclude);
        assert_eq!(command.excluded_locations, vec!["DE", "Frankfurt"]);
        assert_eq!(command.excluded_substrings, vec!["test", "adult"]);
        assert_eq!(command.excluded_protocols, vec!["ss", "shadowsocks"]);
        assert_eq!(command.max_ping_ms, Some(120));
        assert!(command.whitelist.is_empty());

        prefs.auto_mode = AutoSelectMode::PreferOnly;
        prefs.whitelist = "premium, Frankfurt".into();
        prefs.max_ping_text = String::new();
        let command = prefs.auto_select();
        assert_eq!(command.mode, AutoSelectMode::PreferOnly);
        assert_eq!(command.whitelist, vec!["premium", "Frankfurt"]);
        assert_eq!(command.max_ping_ms, None);
    }

    #[test]
    fn quota_and_date_helpers() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1024), "1.0 KiB");
        assert_eq!(human_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        assert_eq!(format_date(1_800_000_000), "2027-01-15");

        let quota = TrafficQuota {
            upload: 1024,
            download: 2048,
            total: 1024 * 1024,
            expire_unix: Some(1_800_000_000),
        };
        let fraction = quota_used_fraction(&quota).unwrap();
        assert!((fraction - 3072.0 / (1024.0 * 1024.0)).abs() < 0.0001);
        assert_eq!(remaining_days(quota.expire_unix, 1_700_000_000), Some(1157));
        let line = quota_line(&quota, 1_700_000_000);
        assert!(line.contains("Осталось"), "{line}");
        assert!(line.contains("осталось 1157 дн."), "{line}");
        assert!(line.contains("2027-01-15"), "{line}");

        let unlimited = TrafficQuota {
            upload: 10,
            download: 20,
            total: 0,
            expire_unix: None,
        };
        assert!(quota_used_fraction(&unlimited).is_none());
        let line = quota_line(&unlimited, 1_700_000_000);
        assert!(line.contains("без лимита"), "{line}");
        assert!(line.contains("без срока действия"), "{line}");

        let expired = TrafficQuota {
            expire_unix: Some(1_600_000_000),
            ..quota
        };
        assert!(quota_line(&expired, 1_700_000_000).contains("истекла"));
    }
}
