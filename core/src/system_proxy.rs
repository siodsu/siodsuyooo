//! Automatic Windows system proxy toggle for `core-daemon`.
//!
//! When a tunnel is established on Windows, the daemon points the WinINet
//! system proxy (`HKCU\...\Internet Settings` + `InternetSetOptionW`) at its
//! local HTTP bridge so browsers and applications immediately route through the
//! tunnel. On disconnect the previous proxy settings are restored.

#[cfg(windows)]
mod imp {
    use std::sync::Mutex;

    use windows_sys::Win32::Networking::WinInet::{
        INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED, InternetSetOptionW,
    };
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};

    const SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

    #[derive(Clone)]
    struct SavedProxy {
        proxy_enable: u32,
        proxy_server: Option<String>,
        proxy_override: Option<String>,
    }

    static SAVED: Mutex<Option<SavedProxy>> = Mutex::new(None);

    fn notify_wininet() {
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
    }

    /// Enables the system proxy pointing at `addr` ("127.0.0.1:port"),
    /// remembering the previous settings so [`disable`] can restore them.
    pub fn enable(addr: &str) {
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(SUBKEY, KEY_READ | KEY_WRITE)
        else {
            eprintln!("core-daemon: system proxy: cannot open Internet Settings key");
            return;
        };
        {
            let mut guard = SAVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.is_none() {
                *guard = Some(SavedProxy {
                    proxy_enable: key.get_value("ProxyEnable").unwrap_or(0u32),
                    proxy_server: key.get_value("ProxyServer").ok(),
                    proxy_override: key.get_value("ProxyOverride").ok(),
                });
            }
        }
        if let Err(error) = key.set_value("ProxyEnable", &1u32) {
            eprintln!("core-daemon: system proxy: ProxyEnable: {error}");
            return;
        }
        if let Err(error) = key.set_value("ProxyServer", &addr.to_owned()) {
            eprintln!("core-daemon: system proxy: ProxyServer: {error}");
            return;
        }
        if key.get_value::<String, _>("ProxyOverride").is_err() {
            let _ = key.set_value("ProxyOverride", &"<local>".to_owned());
        }
        notify_wininet();
        eprintln!("core-daemon: Windows system proxy enabled at {addr}");
    }

    /// Restores the Windows proxy settings that were active before [`enable`].
    pub fn disable() {
        let saved = {
            let mut guard = SAVED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        let Some(saved) = saved else { return };
        let Ok(key) = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey_with_flags(SUBKEY, KEY_READ | KEY_WRITE)
        else {
            return;
        };
        let _ = key.set_value("ProxyEnable", &saved.proxy_enable);
        match saved.proxy_server {
            Some(server) => {
                let _ = key.set_value("ProxyServer", &server);
            }
            None => {
                let _ = key.delete_value("ProxyServer");
            }
        }
        match saved.proxy_override {
            Some(value) => {
                let _ = key.set_value("ProxyOverride", &value);
            }
            None => {
                let _ = key.delete_value("ProxyOverride");
            }
        }
        notify_wininet();
        eprintln!("core-daemon: Windows system proxy restored");
    }
}

#[cfg(windows)]
pub use imp::{disable, enable};

/// No-op on non-Windows platforms (TUN/proxy routing is handled elsewhere).
#[cfg(not(windows))]
pub fn enable(_addr: &str) {}

/// No-op on non-Windows platforms.
#[cfg(not(windows))]
pub fn disable() {}
