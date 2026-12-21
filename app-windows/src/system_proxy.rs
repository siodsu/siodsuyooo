//! Windows system proxy toggling via the registry + `InternetSetOptionW`.
//!
//! Enabling writes `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet
//! Settings` (`ProxyEnable = 1`, `ProxyServer = host:port`) and then notifies
//! WinINet of the change; disabling clears `ProxyEnable` and `ProxyServer`.

use std::fmt;

#[derive(Debug)]
pub enum ProxyError {
    Io(String),
    #[allow(dead_code)]
    Unsupported,
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProxyError::Io(message) => write!(f, "system proxy error: {message}"),
            ProxyError::Unsupported => write!(f, "system proxy is supported on Windows only"),
        }
    }
}

impl std::error::Error for ProxyError {}

/// Parses a `host:port` proxy address.
pub fn parse_proxy_addr(text: &str) -> Result<(String, u16), ProxyError> {
    let (host, port) = text
        .rsplit_once(':')
        .ok_or_else(|| ProxyError::Io("expected HOST:PORT".into()))?;
    let host = host.trim().trim_matches(['[', ']']);
    if host.is_empty() {
        return Err(ProxyError::Io("host must not be empty".into()));
    }
    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| ProxyError::Io(format!("invalid port `{port}`")))?;
    Ok((host.to_owned(), port))
}

/// Enables (`Some("host:port")`) or disables (`None`) the system proxy.
#[cfg(windows)]
pub fn set_system_proxy(addr: Option<&str>) -> Result<(), ProxyError> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
    use winreg::RegKey;
    use windows_sys::Win32::Networking::WinInet::{
        INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED, InternetSetOptionW,
    };

    const SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(SUBKEY, KEY_READ | KEY_WRITE)
        .or_else(|_| {
            RegKey::predef(HKEY_CURRENT_USER)
                .create_subkey(SUBKEY)
                .map(|(key, _disposition)| key)
        })
        .map_err(|error| ProxyError::Io(error.to_string()))?;

    match addr {
        Some(proxy) => {
            let (host, port) = parse_proxy_addr(proxy)?;
            key.set_value("ProxyEnable", &1u32)
                .map_err(|error| ProxyError::Io(error.to_string()))?;
            key.set_value("ProxyServer", &format!("{host}:{port}"))
                .map_err(|error| ProxyError::Io(error.to_string()))?;
        }
        None => {
            key.set_value("ProxyEnable", &0u32)
                .map_err(|error| ProxyError::Io(error.to_string()))?;
            let _ = key.delete_value("ProxyServer");
        }
    }

    // Notify WinINet to reload the settings for already-running applications.
    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut(),
            0,
        );
    }
    Ok(())
}

/// System proxy is a Windows-only feature.
#[cfg(not(windows))]
pub fn set_system_proxy(_addr: Option<&str>) -> Result<(), ProxyError> {
    Err(ProxyError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_addresses() {
        assert_eq!(parse_proxy_addr("127.0.0.1:1080").unwrap(), ("127.0.0.1".into(), 1080));
        assert_eq!(parse_proxy_addr("[::1]:8080").unwrap(), ("::1".into(), 8080));
        assert!(parse_proxy_addr("127.0.0.1").is_err());
        assert!(parse_proxy_addr(":1080").is_err());
        assert!(parse_proxy_addr("host:notaport").is_err());
    }
}
