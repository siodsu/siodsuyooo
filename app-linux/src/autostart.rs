//! Auto-start of `core-daemon` when the UI cannot reach the IPC endpoint.
//!
//! On Windows the daemon is spawned with `CREATE_NO_WINDOW` so no console
//! window flashes; on Unix it is detached with `stdio` redirected to `/dev/null`.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use ipc::Endpoint;

/// Finds the `core-daemon` executable:
/// 1. `MYPROXY_CORE_DAEMON` environment override,
/// 2. a sibling of the current executable (`core-daemon.exe` / `core-daemon`).
pub fn find_daemon_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MYPROXY_CORE_DAEMON").filter(|value| !value.is_empty()) {
        let candidate = PathBuf::from(path);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let name = if cfg!(windows) {
        "core-daemon.exe"
    } else {
        "core-daemon"
    };
    let sibling = dir.join(name);
    if sibling.exists() {
        return Some(sibling);
    }
    None
}

/// Spawns `core-daemon` in the background (detached, no console window).
///
/// Falls back to spawning the current executable with `--daemon` when no
/// separate `core-daemon` binary is present next to it.
pub fn spawn_daemon(endpoint: &Endpoint) -> Result<(), String> {
    let endpoint_arg = endpoint.display();
    let (program, args): (PathBuf, Vec<String>) = match find_daemon_binary() {
        Some(binary) => (binary, vec!["--endpoint".to_owned(), endpoint_arg]),
        None => {
            let exe = std::env::current_exe().map_err(|error| format!("current_exe: {error}"))?;
            (
                exe,
                vec!["--daemon".to_owned(), "--endpoint".to_owned(), endpoint_arg],
            )
        }
    };

    let mut command = Command::new(&program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW (0x08000000): never flash a console window.
        command.creation_flags(0x0800_0000);
    }
    command
        .spawn()
        .map(|_child| ())
        .map_err(|error| format!("cannot start {}: {error}", program.display()))
}
