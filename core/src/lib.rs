//! `myproxy_core` — library form of the `core-daemon`.
//!
//! Splitting the daemon into a library lets embedded hosts (e.g. the Android
//! `android-jni` bridge) reuse [`Daemon`] directly, while the `core-daemon`
//! binary only adds the CLI + IPC listener loop.

pub mod balancer;
pub mod branding;
pub mod daemon;
pub mod notify;
pub mod rules;
pub mod system_proxy;
pub mod tun;
pub mod tv_pair;
pub mod updater;
pub mod watchdog;

pub use daemon::Daemon;
