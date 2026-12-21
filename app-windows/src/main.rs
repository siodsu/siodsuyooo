//! `myproxy-windows` — native Windows launcher and helpers.
//!
//! * `--daemon [core-daemon args...]` — spawns the background daemon with
//!   `CREATE_NO_WINDOW` (no console window).
//! * `--ui [--endpoint PATH]` — spawns the egui UI (`ui-client`).
//! * `--system-proxy on [host:port]` / `--system-proxy off` — toggles the
//!   system proxy via the registry + `InternetSetOptionW`.
//!
//! Native toast notifications for `NodeDown` / `AutoSwitched` live in
//! [`notify`]; TUN-over-wintun and the system-tray icon are behind the
//! `tun` / `tray` cargo features.

#[allow(dead_code)]
mod notify;
mod system_proxy;
#[cfg(feature = "tray")]
mod tray;
#[cfg(feature = "tun")]
mod tun;

use std::path::PathBuf;

const USAGE: &str = "\
Usage: myproxy-windows [--daemon | --ui | --system-proxy] [OPTIONS]

MODES:
    --daemon [ARGS...]         Launch core-daemon without a console window
                               (all following args are forwarded to it)
    --ui [--endpoint PATH]     Launch the egui desktop UI
    --system-proxy on|off [HOST:PORT]   Enable/disable the Windows system proxy

OPTIONS:
    -V, --version              Print version and exit
    -h, --help                 Print this help and exit";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return;
    }
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("MyProxy {} (app-windows)", env!("CARGO_PKG_VERSION"));
        return;
    }

    if let Some(index) = args.iter().position(|arg| arg == "--system-proxy") {
        let on = args.get(index + 1).map(String::as_str) == Some("on");
        let address = args.get(index + 2).map(String::as_str);
        match system_proxy::set_system_proxy(if on { address } else { None }) {
            Ok(()) => {
                println!(
                    "system proxy {}",
                    if on { "enabled" } else { "disabled" }
                );
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("myproxy-windows: {error}");
                std::process::exit(1);
            }
        }
    }

    if let Some(index) = args.iter().position(|arg| arg == "--daemon") {
        let forward: Vec<String> = args[index + 1..].to_vec();
        run_daemon(&forward);
    }

    if let Some(index) = args.iter().position(|arg| arg == "--ui") {
        let forward: Vec<String> = args[index + 1..].to_vec();
        run_ui(&forward);
    }

    // Default: UI.
    run_ui(&[]);
}

fn run_daemon(forward: &[String]) -> ! {
    let Some(binary) = find_sibling("core-daemon.exe", "MYPROXY_CORE_DAEMON") else {
        eprintln!("myproxy-windows: core-daemon.exe not found (build the workspace or set MYPROXY_CORE_DAEMON)");
        std::process::exit(1);
    };
    let mut command = std::process::Command::new(&binary);
    command.args(forward);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window for the background daemon.
        command.creation_flags(0x0800_0000);
    }
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(0)),
        Err(error) => {
            eprintln!("myproxy-windows: failed to start {}: {error}", binary.display());
            std::process::exit(1);
        }
    }
}

fn run_ui(forward: &[String]) -> ! {
    let Some(binary) = find_sibling("ui-client.exe", "MYPROXY_UI_CLIENT") else {
        eprintln!("myproxy-windows: ui-client.exe not found (build the workspace or set MYPROXY_UI_CLIENT)");
        std::process::exit(1);
    };
    let mut command = std::process::Command::new(&binary);
    command.args(forward);
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(0)),
        Err(error) => {
            eprintln!("myproxy-windows: failed to start {}: {error}", binary.display());
            std::process::exit(1);
        }
    }
}

fn find_sibling(name: &str, env_var: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(path) = std::env::var(env_var) {
        if !path.is_empty() {
            candidates.push(PathBuf::from(path));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(name));
        }
    }
    candidates.push(PathBuf::from(name));
    candidates.into_iter().find(|path| path.exists())
}
