//! Device identity sent to subscription servers.
//!
//! Business (B2B) panels such as Marzban, Remnawave and Happ-compatible
//! backends use these headers to bind a subscription to a device and to
//! deliver per-platform app updates:
//!
//! * `X-HWID` — stable per-install hardware id (persisted in `hwid`),
//! * `X-Device-OS` — `Windows`, `macOS`, `Linux`, `Android` or `iOS`,
//! * `X-App-Version` — application version from `branding.toml`.

use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{EngineError, EngineResult};

/// Name of the file inside the daemon data directory that stores the HWID.
pub const HWID_FILE_NAME: &str = "hwid";
pub const HEADER_HWID: &str = "X-HWID";
pub const HEADER_DEVICE_OS: &str = "X-Device-OS";
pub const HEADER_APP_VERSION: &str = "X-App-Version";

/// Identity of the current device as sent in subscription requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub hwid: String,
    pub os: String,
    pub app_version: String,
}

impl DeviceInfo {
    /// Builds an identity from explicit components (useful in tests).
    pub fn new(
        hwid: impl Into<String>,
        os: impl Into<String>,
        app_version: impl Into<String>,
    ) -> Self {
        Self {
            hwid: hwid.into(),
            os: os.into(),
            app_version: app_version.into(),
        }
    }

    /// Loads the persistent HWID from `data_dir/hwid`, creating it on first
    /// run. `os` and `app_version` are detected from the build target and
    /// `branding.toml`.
    pub fn load_or_create(data_dir: &Path) -> EngineResult<Self> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join(HWID_FILE_NAME);
        let existing = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text.trim().to_owned()).filter(|hwid| is_valid_hwid(hwid)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(EngineError::store(format!(
                    "cannot read {}: {error}",
                    path.display()
                )));
            }
        };
        let hwid = match existing {
            Some(hwid) => hwid,
            None => {
                let hwid = generate_hwid();
                write_hwid_file(&path, &hwid).map_err(|error| {
                    EngineError::store(format!("cannot write {}: {error}", path.display()))
                })?;
                hwid
            }
        };
        Ok(Self {
            hwid,
            os: device_os().to_owned(),
            app_version: crate::branding::APP_VERSION.to_owned(),
        })
    }

    /// Ephemeral identity for one-off helpers that have no data directory.
    pub fn ephemeral() -> Self {
        Self {
            hwid: generate_hwid(),
            os: device_os().to_owned(),
            app_version: crate::branding::APP_VERSION.to_owned(),
        }
    }
}

/// Human-readable OS name used in `X-Device-OS` (same spelling as Happ).
pub fn device_os() -> &'static str {
    if cfg!(target_os = "android") {
        "Android"
    } else if cfg!(target_os = "ios") {
        "iOS"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        std::env::consts::OS
    }
}

/// Generates a 32-character hexadecimal hardware id.
///
/// Entropy comes from the wall clock, process id and stack address (ASLR),
/// mixed with SplitMix64. The result is persisted in the data directory, so a
/// stable value is sent on every request after the first run.
pub fn generate_hwid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    let marker = 0u8;
    let address = std::ptr::addr_of!(marker) as usize as u64;
    let seed = mix(nanos ^ pid.rotate_left(23) ^ address.rotate_left(47));
    let second = mix(seed ^ 0x9E37_79B9_7F4A_7C15);
    format!("{:016x}{:016x}", second, mix(second ^ seed))
}

fn mix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

fn is_valid_hwid(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn write_hwid_file(path: &Path, hwid: &str) -> std::io::Result<()> {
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

    file.write_all(hwid.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "myproxy-engine-device-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn generated_hwid_is_32_hex_chars() {
        let hwid = generate_hwid();
        assert_eq!(hwid.len(), 32);
        assert!(hwid.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(is_valid_hwid(&hwid));
    }

    #[test]
    fn load_or_create_is_stable_and_persists_file() {
        let dir = temp_dir("stable");
        let first = DeviceInfo::load_or_create(&dir).expect("first load");
        let second = DeviceInfo::load_or_create(&dir).expect("second load");
        assert_eq!(first, second);
        assert!(is_valid_hwid(&first.hwid));
        assert_eq!(first.os, device_os());
        assert_eq!(first.app_version, crate::branding::APP_VERSION);
        assert!(dir.join(HWID_FILE_NAME).exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(HWID_FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_hwid_file_is_regenerated() {
        let dir = temp_dir("invalid");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(HWID_FILE_NAME), b"bad hwid!\r\n").unwrap();
        let info = DeviceInfo::load_or_create(&dir).expect("load");
        assert!(is_valid_hwid(&info.hwid));
        assert_ne!(info.hwid, "bad hwid!");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ephemeral_and_os_are_usable() {
        let info = DeviceInfo::ephemeral();
        assert!(is_valid_hwid(&info.hwid));
        assert!(!info.os.is_empty());
        assert!(!device_os().is_empty());
        assert!(device_os().chars().next().is_some_and(|ch| ch.is_ascii_uppercase()));
    }
}
