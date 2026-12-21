//! `core-daemon` — background process owning the proxy engine.
//!
//! Thin CLI wrapper around the [`myproxy_core`] library: it adds argument
//! parsing and the IPC listener loop that serves `ui-client`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ipc::{DaemonListener, Endpoint};
use myproxy_core::branding;
use myproxy_core::daemon::Daemon;

const USAGE: &str = "\
Usage: core-daemon [OPTIONS]

Owns the proxy engine process and serves the local IPC endpoint for ui-client.

OPTIONS:
    --endpoint <PATH>     IPC endpoint (Unix socket path on unix, pipe name on Windows)
    --data-dir <DIR>      Directory for state.json and engine.yaml
    --engine-bin <PATH>   Path to the shoes engine binary (env: MYPROXY_ENGINE_BIN)
    --pair-bind <ADDR>    Address for the TV pairing listener (default: 0.0.0.0:0)
    --tun                 Intercept all traffic via TUN (/dev/net/tun, Linux) in
                          addition to the local SOCKS5 proxy; requires privileges
    -V, --version         Print version and exit
    -h, --help            Print this help and exit";

#[derive(Default)]
struct Args {
    endpoint: Option<String>,
    data_dir: Option<PathBuf>,
    engine_bin: Option<PathBuf>,
    pair_bind: Option<String>,
    tun: bool,
}

fn main() {
    if let Err(error) = run_main() {
        eprintln!("core-daemon: {error}");
        std::process::exit(1);
    }
}

/// Runs the daemon on a compact multi-thread runtime (1–2 worker threads) so
/// the whole process — control plane *and* the embedded tunnel — stays within
/// the 15 MB memory budget.
fn run_main() -> Result<(), Box<dyn std::error::Error>> {
    let worker_threads = std::env::var("MYPROXY_WORKER_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(2)
        .clamp(1, 2);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()?;
    runtime.block_on(run())
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("core-daemon: {error}");
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };

    let endpoint = match args.endpoint {
        Some(value) => endpoint_from_arg(&value),
        None => Endpoint::default_for(branding::PACKAGE_ID),
    };
    let data_dir = args.data_dir.unwrap_or_else(default_data_dir);
    let pair_bind = args
        .pair_bind
        .unwrap_or_else(|| "0.0.0.0:0".to_owned());

    let daemon = Arc::new(Daemon::new(data_dir, args.engine_bin, pair_bind)?);
    daemon.set_tun_mode(args.tun);
    let mut listener = DaemonListener::bind(&endpoint).await?;
    daemon.spawn_background_tasks();

    eprintln!(
        "{} {} core-daemon listening on {}",
        branding::APP_NAME,
        branding::APP_VERSION,
        endpoint.display()
    );

    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(connection) => {
                    let daemon = Arc::clone(&daemon);
                    tokio::spawn(async move {
                        daemon.serve_connection(connection).await;
                    });
                }
                Err(error) => {
                    eprintln!("core-daemon: accept error: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = shutdown_signal() => break,
        }
    }

    daemon.shutdown().await;
    // Dropping the listener removes the Unix socket file.
    drop(listener);
    eprintln!("core-daemon: stopped");
    Ok(())
}

fn parse_args() -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--endpoint" => parsed.endpoint = Some(next_value(&mut args, "--endpoint")?),
            "--data-dir" => {
                parsed.data_dir = Some(PathBuf::from(next_value(&mut args, "--data-dir")?))
            }
            "--engine-bin" => {
                parsed.engine_bin = Some(PathBuf::from(next_value(&mut args, "--engine-bin")?))
            }
            "--pair-bind" => parsed.pair_bind = Some(next_value(&mut args, "--pair-bind")?),
            "--tun" => parsed.tun = true,
            "--version" | "-V" => {
                println!("{} {} (core-daemon)", branding::APP_NAME, branding::APP_VERSION);
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn default_data_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(xdg).join(branding::PACKAGE_ID);
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(local).join(branding::PACKAGE_ID);
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(branding::PACKAGE_ID);
    }
    std::env::temp_dir().join(branding::PACKAGE_ID)
}

#[cfg(unix)]
fn endpoint_from_arg(value: &str) -> Endpoint {
    Endpoint::unix(value)
}

#[cfg(windows)]
fn endpoint_from_arg(value: &str) -> Endpoint {
    Endpoint::named_pipe(value)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(stream) => stream,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
