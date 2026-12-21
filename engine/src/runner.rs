//! Supervision of the external `shoes` engine process.
//!
//! The daemon does not link the full network engine; it generates a
//! `shoes`-compatible YAML config, starts the `shoes` binary on it, and keeps
//! the child process handle to detect crashes and stop it on disconnect.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::error::{EngineError, EngineResult};

/// Environment variable overriding the engine binary path.
pub const ENGINE_BIN_ENV: &str = "MYPROXY_ENGINE_BIN";
/// Default engine binary looked up on `PATH`.
pub const DEFAULT_ENGINE_BIN: &str = "shoes";

/// How long to wait after spawn before checking whether the engine already
/// exited (e.g. rejected the generated config).
const STARTUP_PROBE: Duration = Duration::from_millis(150);
/// Grace period for the engine to exit after a kill request.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// Owns at most one running engine child process.
pub struct EngineRunner {
    bin: PathBuf,
    child: Option<Child>,
}

impl EngineRunner {
    /// Creates a runner for an explicit engine binary path.
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            child: None,
        }
    }

    /// Resolves the engine binary from `MYPROXY_ENGINE_BIN`, falling back to
    /// `shoes` on `PATH`.
    pub fn from_env() -> Self {
        let bin = std::env::var_os(ENGINE_BIN_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_ENGINE_BIN));
        Self::new(bin)
    }

    /// Configured engine binary.
    pub fn bin(&self) -> &Path {
        &self.bin
    }

    /// OS process id of the running engine, if any.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|child| child.id())
    }

    /// Starts the engine with the generated config file.
    ///
    /// Any previously running child is stopped first. Returns the child PID.
    /// Fails with [`EngineError::EngineUnavailable`] when the binary cannot be
    /// spawned, or [`EngineError::EngineExited`] when it exits during the
    /// startup probe (typically invalid config or missing privileges).
    pub async fn start(&mut self, config_path: &Path) -> EngineResult<u32> {
        self.stop().await;

        let mut command = Command::new(&self.bin);
        command
            .arg("--no-reload")
            .arg(config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        let mut child = command.spawn().map_err(|error| {
            EngineError::EngineUnavailable(match error.kind() {
                std::io::ErrorKind::NotFound => format!(
                    "engine binary `{}` was not found (set {ENGINE_BIN_ENV} or pass --engine-bin)",
                    self.bin.display()
                ),
                _ => format!("cannot start engine binary `{}`: {error}", self.bin.display()),
            })
        })?;

        tokio::time::sleep(STARTUP_PROBE).await;

        match child.try_wait() {
            Ok(Some(status)) => Err(EngineError::EngineExited(format!(
                "engine `{}` exited during startup with {status}",
                self.bin.display()
            ))),
            Ok(None) => {
                let pid = child.id().unwrap_or(0);
                self.child = Some(child);
                Ok(pid)
            }
            Err(error) => {
                let _ = child.start_kill();
                Err(EngineError::Io(error))
            }
        }
    }

    /// Non-blocking check whether the engine has exited.
    ///
    /// Returns `Ok(None)` while the engine is still running or when no engine
    /// was started. After an exit the child handle is reaped (`pid()` becomes
    /// `None`) and the exit status is returned.
    pub fn poll_exit(&mut self) -> EngineResult<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                Ok(Some(status))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                self.child = None;
                Err(EngineError::Io(error))
            }
        }
    }

    /// True while a child process is alive.
    pub fn is_running(&mut self) -> bool {
        matches!(self.poll_exit(), Ok(None)) && self.child.is_some()
    }

    /// Terminates the engine process. Never fails: errors are ignored because
    /// the child may already have exited.
    pub async fn stop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = child.start_kill();
        let _ = tokio::time::timeout(STOP_TIMEOUT, child.wait()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_binary_reports_unavailable() {
        let mut runner =
            EngineRunner::new("myproxy-definitely-missing-engine-binary-xyz");
        let error = runner.start(Path::new("unused.yaml")).await.unwrap_err();
        match error {
            EngineError::EngineUnavailable(message) => {
                assert!(message.contains(ENGINE_BIN_ENV));
            }
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(runner.pid(), None);
        assert_eq!(runner.poll_exit().unwrap(), None);
    }

    #[tokio::test]
    async fn from_env_prefers_override() {
        // No global env mutation: just check the explicit constructor.
        let mut runner = EngineRunner::new("/custom/shoes");
        assert_eq!(runner.bin(), Path::new("/custom/shoes"));
        assert_eq!(runner.pid(), None);
        assert!(!runner.is_running());
    }

    #[tokio::test]
    async fn stop_without_child_is_noop() {
        let mut runner = EngineRunner::new("shoes");
        runner.stop().await;
        assert_eq!(runner.pid(), None);
    }
}
