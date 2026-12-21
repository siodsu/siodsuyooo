//! Native full-protocol backend: runs the vendored `shoes` engine in-process
//! on a dedicated thread.
//!
//! This backs the protocols the ring-based [`crate::shoes_core`] subset does
//! not implement — REALITY, XHTTP, Hysteria2, VMess, Shadowsocks,
//! VLESS-vision and WebSocket — without spawning an external `shoes` binary.
//!
//! Compiled only with the `full-crypto` feature (which links `shoes` and
//! `aws-lc-rs`).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::config::generate_embedded_config;
use crate::error::{EngineError, EngineResult};
use crate::model::{NodeId, PersistedState};

/// Handle to an embedded `shoes` engine serving a local SOCKS5 listener.
pub struct EmbeddedEngine {
    local_addr: SocketAddr,
    shutdown: Mutex<Option<oneshot::Sender<()>>>,
    config_path: Mutex<Option<PathBuf>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl EmbeddedEngine {
    /// Builds a config with a local SOCKS5 listener, starts the embedded
    /// `shoes` engine and waits until the listener accepts connections.
    pub async fn start_for(state: &PersistedState, node_id: NodeId) -> EngineResult<Self> {
        // Reserve an ephemeral local port for the embedded SOCKS5 listener.
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let listen_addr = probe.local_addr()?;
        drop(probe);

        let yaml = generate_embedded_config(state, node_id, listen_addr.port())?;
        let config_path = std::env::temp_dir().join(format!(
            "myproxy-shoes-{}-{}.yaml",
            std::process::id(),
            listen_addr.port()
        ));
        std::fs::write(&config_path, yaml)?;

        match Self::start(config_path.clone(), listen_addr).await {
            Ok(engine) => Ok(engine),
            Err(error) => {
                let _ = std::fs::remove_file(&config_path);
                Err(error)
            }
        }
    }

    /// Starts the embedded engine from an existing config file.
    pub async fn start(config_path: PathBuf, listen_addr: SocketAddr) -> EngineResult<Self> {
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let (exit_tx, mut exit_rx) = oneshot::channel::<std::io::Result<()>>();
        let path_string = config_path.to_string_lossy().into_owned();

        let thread = std::thread::Builder::new()
            .name("shoes-embedded".to_owned())
            .spawn(move || {
                let result = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(shoes::embedded::run_configs_with_shutdown(
                        vec![path_string],
                        true,
                        shutdown_rx,
                    )),
                    Err(error) => Err(error),
                };
                let _ = exit_tx.send(result);
            })
            .map_err(|error| {
                EngineError::EngineUnavailable(format!(
                    "cannot spawn embedded shoes engine thread: {error}"
                ))
            })?;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            match exit_rx.try_recv() {
                Ok(Ok(())) => {
                    return Err(EngineError::EngineExited(
                        "embedded shoes engine stopped during startup".to_owned(),
                    ));
                }
                Ok(Err(error)) => {
                    return Err(EngineError::EngineUnavailable(format!(
                        "embedded shoes engine failed: {error}"
                    )));
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    return Err(EngineError::EngineExited(
                        "embedded shoes engine thread exited unexpectedly".to_owned(),
                    ));
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
            if tokio::net::TcpStream::connect(listen_addr).await.is_ok() {
                return Ok(Self {
                    local_addr: listen_addr,
                    shutdown: Mutex::new(Some(shutdown_tx)),
                    config_path: Mutex::new(Some(config_path)),
                    thread: Mutex::new(Some(thread)),
                });
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = shutdown_tx.send(());
                return Err(EngineError::EngineUnavailable(format!(
                    "embedded shoes engine did not open local listener on {listen_addr} in time"
                )));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Signals the embedded engine to shut down.
    pub fn shutdown(&self) {
        if let Ok(mut slot) = self.shutdown.lock() {
            if let Some(sender) = slot.take() {
                let _ = sender.send(());
            }
        }
    }

    /// Whether the embedded engine thread has finished.
    pub fn is_finished(&self) -> bool {
        self.thread
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(std::thread::JoinHandle::is_finished))
            .unwrap_or(true)
    }
}

impl Drop for EmbeddedEngine {
    fn drop(&mut self) {
        self.shutdown();
        if let Ok(mut slot) = self.config_path.lock() {
            if let Some(path) = slot.take() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}
