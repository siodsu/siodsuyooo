//! `ui-client` — desktop executable for `app-linux`.
//!
//! * `ui-client --ui [--endpoint PATH]` — run the egui desktop UI (default).
//! * `ui-client --daemon [core-daemon options...]` — launch/supervise the
//!   background `core-daemon` process (TUN interception via `--tun`).

mod app;
mod autostart;
mod branding;
mod prefs;
mod theme;
mod worker;

use std::path::PathBuf;

use ipc::Endpoint;

const USAGE: &str = "\
Usage: ui-client [--ui | --daemon] [OPTIONS]

MODES:
    --ui                    Run the desktop UI (default)
    --daemon [ARGS...]      Launch core-daemon; all following arguments are passed
                            to it (e.g. --tun, --endpoint <PATH>, --engine-bin <PATH>)

UI OPTIONS:
    --endpoint <PATH>       IPC endpoint of core-daemon
    -V, --version           Print version and exit
    -h, --help              Print this help and exit";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!(
            "{} {} (ui-client)",
            branding::APP_NAME,
            branding::APP_VERSION
        );
        return;
    }

    // `--daemon` forwards everything after it to core-daemon.
    if let Some(index) = args.iter().position(|arg| arg == "--daemon") {
        let forward: Vec<String> = args[index + 1..].to_vec();
        run_daemon(&forward);
    }

    // `--ui` is the default mode.
    let mut endpoint: Option<Endpoint> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--ui" => {}
            "--endpoint" => {
                let Some(value) = iter.next() else {
                    eprintln!("ui-client: missing value for --endpoint");
                    std::process::exit(2);
                };
                endpoint = Some(endpoint_from_arg(value));
            }
            other => {
                eprintln!("ui-client: unknown argument: {other}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let endpoint = endpoint.unwrap_or_else(|| Endpoint::default_for(branding::PACKAGE_ID));
    run_ui(endpoint);
}

fn run_ui(endpoint: Endpoint) -> ! {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([420.0, 720.0])
            .with_min_inner_size([360.0, 620.0])
            // Frameless window: the app draws its own glass title bar.
            .with_decorations(false),
        ..Default::default()
    };
    let result = eframe::run_native(
        branding::APP_NAME,
        options,
        Box::new(move |_cc| Ok(Box::new(app::App::new(endpoint)))),
    );
    match result {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            eprintln!("ui-client: cannot start the UI: {error}");
            std::process::exit(1);
        }
    }
}

fn run_daemon(forward: &[String]) -> ! {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(path) = std::env::var("MYPROXY_CORE_DAEMON") {
        if !path.is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(
                dir.join(if cfg!(windows) {
                    "core-daemon.exe"
                } else {
                    "core-daemon"
                }),
            );
        }
    }
    candidates.push(PathBuf::from(if cfg!(windows) {
        "core-daemon.exe"
    } else {
        "core-daemon"
    }));
    let Some(binary) = candidates.iter().find(|path| path.exists()) else {
        eprintln!(
            "ui-client: core-daemon binary not found; build the workspace or set MYPROXY_CORE_DAEMON"
        );
        std::process::exit(1);
    };
    match std::process::Command::new(binary).args(forward).status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(0)),
        Err(error) => {
            eprintln!("ui-client: failed to start {}: {error}", binary.display());
            std::process::exit(1);
        }
    }
}

#[cfg(unix)]
fn endpoint_from_arg(value: &str) -> Endpoint {
    Endpoint::unix(value)
}

#[cfg(windows)]
fn endpoint_from_arg(value: &str) -> Endpoint {
    Endpoint::named_pipe(value)
}
