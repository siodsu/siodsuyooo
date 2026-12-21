//! Platform-specific IPC endpoint addressing.
//!
//! * Unix (Linux, Android, iOS): a Unix domain socket path. The default lives
//!   in `$XDG_RUNTIME_DIR` when available, otherwise in the system temp dir.
//! * Windows: a named pipe path of the form `\\.\pipe\<name>`.

use std::fmt;
#[cfg(unix)]
use std::path::PathBuf;

/// Address of the daemon IPC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    inner: EndpointKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EndpointKind {
    #[cfg(unix)]
    Unix(PathBuf),
    #[cfg(windows)]
    NamedPipe(String),
    #[cfg(not(any(unix, windows)))]
    Unsupported,
}

impl Endpoint {
    /// Creates an endpoint backed by a Unix domain socket at `path`.
    #[cfg(unix)]
    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self {
            inner: EndpointKind::Unix(path.into()),
        }
    }

    /// Creates an endpoint backed by a Windows named pipe. A bare pipe name
    /// (`"myproxy"`) is expanded to `\\.\pipe\myproxy`; a full pipe path is
    /// used as-is.
    #[cfg(windows)]
    pub fn named_pipe(name: impl Into<String>) -> Self {
        let name = name.into();
        let full = if name.starts_with(r"\\.\pipe\") {
            name
        } else {
            format!(r"\\.\pipe\{name}")
        };
        Self {
            inner: EndpointKind::NamedPipe(full),
        }
    }

    /// Default endpoint for an application id (normally `branding::PACKAGE_ID`).
    pub fn default_for(app_id: &str) -> Self {
        let mut sanitized: String = app_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        if sanitized.is_empty() {
            sanitized.push_str("app");
        }

        #[cfg(unix)]
        {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                // Android and iOS provide an app-private TMPDIR; on Linux this
                // is only a fallback when XDG_RUNTIME_DIR is unset.
                .unwrap_or_else(std::env::temp_dir);
            Self::unix(base.join(format!("{sanitized}.sock")))
        }

        #[cfg(windows)]
        {
            Self::named_pipe(format!("{sanitized}.ipc"))
        }

        #[cfg(not(any(unix, windows)))]
        {
            Self {
                inner: EndpointKind::Unsupported,
            }
        }
    }

    /// Human-readable representation used in logs and error messages.
    pub fn display(&self) -> String {
        match &self.inner {
            #[cfg(unix)]
            EndpointKind::Unix(path) => path.display().to_string(),
            #[cfg(windows)]
            EndpointKind::NamedPipe(path) => path.clone(),
            #[cfg(not(any(unix, windows)))]
            EndpointKind::Unsupported => "<unsupported endpoint>".to_owned(),
        }
    }

    #[cfg(unix)]
    pub(crate) fn unix_path(&self) -> Option<&std::path::Path> {
        match &self.inner {
            EndpointKind::Unix(path) => Some(path.as_path()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(crate) fn pipe_name(&self) -> Option<&str> {
        match &self.inner {
            EndpointKind::NamedPipe(path) => Some(path.as_str()),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_for_sanitises_app_id() {
        let endpoint = Endpoint::default_for("org.example.my proxy");
        let text = endpoint.display();
        assert!(text.contains("org.example.my_proxy"), "endpoint was {text}");
        assert!(!text.contains(' '));
    }

    #[test]
    fn default_for_never_produces_empty_name() {
        let endpoint = Endpoint::default_for("");
        assert!(endpoint.display().contains("app"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_endpoint_keeps_path() {
        let endpoint = Endpoint::unix("/tmp/example.sock");
        assert_eq!(endpoint.display(), "/tmp/example.sock");
    }

    #[cfg(windows)]
    #[test]
    fn named_pipe_expands_bare_name() {
        let endpoint = Endpoint::named_pipe("myproxy");
        assert_eq!(endpoint.display(), r"\\.\pipe\myproxy");
        let full = Endpoint::named_pipe(r"\\.\pipe\already");
        assert_eq!(full.display(), r"\\.\pipe\already");
    }
}
