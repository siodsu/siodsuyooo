//! JNI bridge exposing the in-process daemon (`myproxy_core` + `engine`) to
//! the Android application.
//!
//! The Kotlin `NativeBridge` object loads this library
//! (`libmyproxy_android.so`) and calls the `native*` methods declared below
//! (standard JNI naming: `Java_org_example_myproxy_NativeBridge_<name>`).
//! Strings are Java `String`s; the daemon state is returned as JSON. The TUN
//! file descriptor from `VpnService` is passed as an `int`.
//!
//! The daemon and its background tasks run on a dedicated multi-thread tokio
//! runtime (2 worker threads) so the whole native stack stays within the
//! 15 MB background-memory budget.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};

use ipc::{EmulationMode, ResponsePayload, SetAutoSelect, StatusSnapshot};
use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::{jint, jstring};
use myproxy_core::daemon::Daemon;
use myproxy_core::tv_pair::{self, TvTarget};
use myproxy_core::tun::TunHandle;
use tokio::runtime::Handle;

const OK: jint = 0;
const ERR_NOT_INIT: jint = -1;
const ERR_BAD_ARG: jint = -2;
const ERR_OPERATION: jint = -3;

static HANDLE: OnceLock<Handle> = OnceLock::new();
static DAEMON: OnceLock<Daemon> = OnceLock::new();
/// File descriptor of the `VpnService` TUN device (established by Kotlin).
///
/// On Android builds this fd is handed to `myproxy_core::tun::start_tun_with_fd`
/// so the `tun2proxy` userspace TCP/IP stack forwards packets to the embedded
/// local SOCKS5 proxy. The host build only records it so `cargo check` stays
/// green.
static TUN_FD: AtomicI32 = AtomicI32::new(-1);
/// Running TUN interception task (Android/Linux); stopped on disconnect/shutdown.
static TUN: OnceLock<Mutex<Option<TunHandle>>> = OnceLock::new();

/// `nativeInit(filesDir: String): Int` — starts the daemon with `filesDir` as
/// the data directory.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    files_dir: JString,
) -> jint {
    if DAEMON.get().is_some() {
        return OK;
    }
    let Ok(dir) = env.get_string(&files_dir).map(|value| value.to_string_lossy().into_owned())
    else {
        return ERR_BAD_ARG;
    };
    let daemon = match Daemon::new(PathBuf::from(dir), None, "0.0.0.0:0".into()) {
        Ok(daemon) => daemon,
        Err(_) => return ERR_NOT_INIT,
    };
    let Ok(handle) = start_runtime() else {
        return ERR_NOT_INIT;
    };
    let _ = HANDLE.set(handle);
    let _ = DAEMON.set(daemon);

    let (Some(daemon), Some(handle)) = (DAEMON.get(), HANDLE.get()) else {
        return ERR_NOT_INIT;
    };
    let _ = handle.block_on(async { daemon.spawn_background_tasks() });
    OK
}

/// `nativeConnect(nodeId: Int): Int`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeConnect(
    _env: JNIEnv,
    _class: JClass,
    node_id: jint,
) -> jint {
    with_daemon(|daemon, handle| {
        match handle.block_on(daemon.connect(node_id as u32)) {
            Ok(_) => {
                maybe_start_tun(daemon, handle);
                OK
            }
            Err(_) => ERR_OPERATION,
        }
    })
    .unwrap_or(ERR_OPERATION)
}

/// `nativeDisconnect(): Int`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeDisconnect(
    _env: JNIEnv,
    _class: JClass,
) -> jint {
    stop_tun();
    with_daemon(|daemon, handle| handle.block_on(daemon.disconnect()))
        .map(|_| OK)
        .unwrap_or(ERR_OPERATION)
}

/// `nativeSwitchNode(nodeId: Int): Int`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeSwitchNode(
    _env: JNIEnv,
    _class: JClass,
    node_id: jint,
) -> jint {
    with_daemon(|daemon, handle| handle.block_on(daemon.switch_node(node_id as u32)))
        .map(|_| OK)
        .unwrap_or(ERR_OPERATION)
}

/// `nativeUpdateSubscription(url: String): Int`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeUpdateSubscription(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
) -> jint {
    let Ok(url) = env.get_string(&url).map(|value| value.to_string_lossy().into_owned())
    else {
        return ERR_BAD_ARG;
    };
    with_daemon(|daemon, handle| handle.block_on(daemon.update_subscription(url)))
        .map(|_| OK)
        .unwrap_or(ERR_OPERATION)
}

/// `nativeSetScenario(json: String): Int`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeSetScenario(
    mut env: JNIEnv,
    _class: JClass,
    json: JString,
) -> jint {
    let Ok(json) = env.get_string(&json).map(|value| value.to_string_lossy().into_owned())
    else {
        return ERR_BAD_ARG;
    };
    let Ok(input) = serde_json::from_str::<SetAutoSelect>(&json) else {
        return ERR_BAD_ARG;
    };
    with_daemon(|daemon, handle| handle.block_on(daemon.set_auto_select(input)))
        .map(|_| OK)
        .unwrap_or(ERR_OPERATION)
}

/// `nativeSetEmulation(mode: Int, customUa: String): Int`.
///
/// `mode`: 0 = Native, 1 = Happ, 2 = v2RayTun, 3 = Hiddify, 4 = custom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeSetEmulation(
    mut env: JNIEnv,
    _class: JClass,
    mode: jint,
    custom_ua: JString,
) -> jint {
    let emulation = match mode {
        0 => EmulationMode::Native,
        1 => EmulationMode::Happ,
        2 => EmulationMode::V2RayTun,
        3 => EmulationMode::Hiddify,
        4 => {
            let Ok(ua) =
                env.get_string(&custom_ua).map(|value| value.to_string_lossy().into_owned())
            else {
                return ERR_BAD_ARG;
            };
            EmulationMode::Custom { user_agent: ua }
        }
        _ => return ERR_BAD_ARG,
    };
    with_daemon(|daemon, handle| handle.block_on(daemon.set_emulation(emulation)))
        .map(|_| OK)
        .unwrap_or(ERR_OPERATION)
}

/// `nativeStatus(): String?` — current daemon status as JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeStatus(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let Some(daemon) = DAEMON.get() else {
        return std::ptr::null_mut();
    };
    let snapshot: StatusSnapshot = daemon.status();
    match serde_json::to_string(&snapshot) {
        Ok(json) => env
            .new_string(&json)
            .map(|value| value.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        Err(_) => std::ptr::null_mut(),
    }
}

/// `nativeStartTvPair(): String?` — starts TV pairing, returns JSON with the
/// token, port and QR payload.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeStartTvPair(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let (Some(daemon), Some(handle)) = (DAEMON.get(), HANDLE.get()) else {
        return std::ptr::null_mut();
    };
    let result: Result<ResponsePayload, ipc::ErrorPayload> = handle.block_on(daemon.start_tv_pair());
    let json = match result {
        Ok(payload) => serde_json::to_string(&payload),
        Err(error) => Ok(format!("{{\"error\":\"{}\"}}", error.message)),
    };
    match json {
        Ok(json) => env
            .new_string(&json)
            .map(|value| value.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        Err(_) => std::ptr::null_mut(),
    }
}

/// `nativeTvSend(ip, port, token, payload, deviceName): Int` — phone/PC side of
/// TV pairing: POSTs `payload` to the receiver.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeTvSend(
    mut env: JNIEnv,
    _class: JClass,
    ip: JString,
    port: jint,
    token: JString,
    payload: JString,
    device_name: JString,
) -> jint {
    let mut to_string = |value: &JString| -> Option<String> {
        env.get_string(value)
            .ok()
            .map(|value| value.to_string_lossy().into_owned())
    };
    let (Some(ip), Some(token), Some(payload), Some(device_name)) = (
        to_string(&ip),
        to_string(&token),
        to_string(&payload),
        to_string(&device_name),
    ) else {
        return ERR_BAD_ARG;
    };
    let Ok(ip) = ip.parse::<std::net::IpAddr>() else {
        return ERR_BAD_ARG;
    };
    let target = TvTarget {
        ip,
        port: port as u16,
        token,
    };
    let Some(handle) = HANDLE.get() else {
        return ERR_NOT_INIT;
    };
    match handle.block_on(tv_pair::send_subscription(&target, &payload, &device_name)) {
        Ok(()) => OK,
        Err(_) => ERR_OPERATION,
    }
}

/// `nativeShutdown(): Int` — stops the tunnel (best effort).
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeShutdown(
    _env: JNIEnv,
    _class: JClass,
) -> jint {
    stop_tun();
    let Some(daemon) = DAEMON.get() else {
        return OK;
    };
    let Some(handle) = HANDLE.get() else {
        return OK;
    };
    let _ = handle.block_on(daemon.shutdown());
    OK
}

/// `nativeSetTunFd(fd: Int): Int` — passes the `VpnService` TUN file descriptor
/// to the native side.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_example_myproxy_NativeBridge_nativeSetTunFd(
    _env: JNIEnv,
    _class: JClass,
    fd: jint,
) -> jint {
    TUN_FD.store(fd, Ordering::Relaxed);
    OK
}

fn with_daemon<T>(f: impl FnOnce(&Daemon, &Handle) -> T) -> Result<T, jint> {
    match (DAEMON.get(), HANDLE.get()) {
        (Some(daemon), Some(handle)) => Ok(f(daemon, handle)),
        _ => Err(ERR_NOT_INIT),
    }
}

/// Starts `tun2proxy` over the `VpnService` TUN fd, forwarding to the embedded
/// local SOCKS5 proxy of the active node.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn maybe_start_tun(daemon: &Daemon, handle: &Handle) {
    let fd = TUN_FD.load(Ordering::Relaxed);
    if fd < 0 {
        return;
    }
    let Some(proxy) = daemon.local_proxy_addr() else {
        return;
    };
    let config = myproxy_core::tun::TunConfig {
        local_proxy: proxy,
        ipv6_enabled: false,
        bypass: vec![
            "10.0.0.0/8".to_owned(),
            "172.16.0.0/12".to_owned(),
            "192.168.0.0/16".to_owned(),
        ],
        dns: myproxy_core::tun::TunDns::Virtual,
        setup_routes: false,
    };
    match handle.block_on(myproxy_core::tun::start_tun_with_fd(config, fd)) {
        Ok(tun) => {
            let slot = TUN.get_or_init(|| Mutex::new(None));
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(tun);
            }
        }
        Err(error) => eprintln!("android-jni: TUN start failed: {error}"),
    }
}

/// No TUN forwarding on non-Linux/Android builds.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn maybe_start_tun(_daemon: &Daemon, _handle: &Handle) {}

/// Stops any running TUN interception task.
fn stop_tun() {
    let slot = TUN.get_or_init(|| Mutex::new(None));
    if let Ok(mut slot) = slot.lock() {
        if let Some(tun) = slot.take() {
            tun.stop();
        }
    }
}

/// Starts a dedicated multi-thread tokio runtime and parks it on its own
/// thread; returns its [`Handle`] (which is `Send + Sync`).
fn start_runtime() -> Result<Handle, ()> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<Handle, ()>>();
    std::thread::Builder::new()
        .name("myproxy-runtime".to_owned())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            else {
                let _ = tx.send(Err(()));
                return;
            };
            let handle = runtime.handle().clone();
            if tx.send(Ok(handle)).is_err() {
                return;
            }
            // Park this thread until the process is torn down; worker threads
            // keep running background tasks (watchdog, traffic, latency).
            let _ = runtime.block_on(std::future::pending::<()>());
        })
        .map_err(|_| ())?;
    rx.recv().map_err(|_| ())?
}
