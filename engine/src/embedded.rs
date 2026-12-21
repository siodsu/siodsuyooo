//! In-process tunnel runtime for the embedded (vendored) `shoes` engine.
//!
//! The daemon keeps a strict memory budget (≤ 15 MB), so instead of spawning
//! the standalone `shoes` binary — which builds its own multi-threaded runtime
//! sized to the CPU count — the embedded stack runs on a dedicated compact
//! tokio runtime with **1–2 worker threads**.
//!
//! [`TunnelRuntime`] owns that runtime. The vendored `shoes` handlers
//! (VLESS/Trojan/TLS/REALITY/WebSocket/XHTTP/Hysteria2) are spawned onto its
//! [`Handle`](tokio::runtime::Handle), keeping the event loop for the network
//! stack separate from the daemon's control-plane runtime.

use std::time::Duration;

/// Default worker-thread count for the embedded network stack.
pub const DEFAULT_WORKER_THREADS: usize = 1;
/// Upper bound: never run more than two worker threads, whatever the machine.
pub const MAX_WORKER_THREADS: usize = 2;

/// A compact tokio runtime dedicated to the embedded engine.
pub struct TunnelRuntime {
    runtime: tokio::runtime::Runtime,
    worker_threads: usize,
}

impl TunnelRuntime {
    /// Builds a multi-threaded runtime with `worker_threads` clamped to
    /// `1..=2`. I/O and time drivers are always enabled.
    pub fn new(worker_threads: usize) -> std::io::Result<Self> {
        let worker_threads = worker_threads.clamp(DEFAULT_WORKER_THREADS, MAX_WORKER_THREADS);
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(worker_threads).enable_all();
        let runtime = builder.build()?;
        Ok(Self {
            runtime,
            worker_threads,
        })
    }

    /// Number of worker threads actually configured.
    pub fn worker_threads(&self) -> usize {
        self.worker_threads
    }

    /// Handle for spawning the vendored handler tasks onto this runtime.
    pub fn handle(&self) -> &tokio::runtime::Handle {
        self.runtime.handle()
    }

    /// Runs `future` to completion on this runtime.
    pub fn block_on<F: std::future::Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Shuts the runtime down, waiting at most `timeout` for tasks to finish.
    pub fn shutdown_timeout(self, timeout: Duration) {
        self.runtime.shutdown_timeout(timeout);
    }
}

impl std::fmt::Debug for TunnelRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TunnelRuntime")
            .field("worker_threads", &self.worker_threads)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_worker_threads_to_budget() {
        assert_eq!(TunnelRuntime::new(0).unwrap().worker_threads(), 1);
        assert_eq!(TunnelRuntime::new(1).unwrap().worker_threads(), 1);
        assert_eq!(TunnelRuntime::new(2).unwrap().worker_threads(), 2);
        assert_eq!(TunnelRuntime::new(64).unwrap().worker_threads(), 2);
        assert_eq!(
            TunnelRuntime::new(usize::MAX).unwrap().worker_threads(),
            MAX_WORKER_THREADS
        );
    }

    #[test]
    fn runtime_executes_and_spawns() {
        let runtime = TunnelRuntime::new(1).unwrap();
        let handle = runtime.handle().clone();
        let join = handle.spawn(async { 21 * 2 });
        let answer = runtime.block_on(async { join.await.unwrap() });
        assert_eq!(answer, 42);
    }
}
