# app-windows

Native Windows desktop launcher and helpers.

* `myproxy-windows --daemon [core-daemon args...]` — spawns `core-daemon.exe`
  with `CREATE_NO_WINDOW` (no console window).
* `myproxy-windows --ui [--endpoint PATH]` — spawns the egui UI
  (`ui-client.exe`).
* `myproxy-windows --system-proxy on HOST:PORT` / `--system-proxy off` —
  toggles the Windows system proxy via the registry
  (`HKCU\...\Internet Settings`) and `InternetSetOptionW`
  (`INTERNET_OPTION_SETTINGS_CHANGED` / `INTERNET_OPTION_REFRESH`).
* Native toast notifications for `NodeDown` / `AutoSwitched` via
  `notify-rust` (`src/notify.rs`).

## Feature gates

* `--features tun` — TUN interception over **wintun** through `tun2proxy`
  (`src/tun.rs`). Requires `wintun.dll` next to the executable.
* `--features tray` — system-tray icon via `tray-icon` (`src/tray.rs`). The
  full eframe/egui event-loop wiring (winit `TrayIconEvent`) is done in the UI
  entrypoint.

Both are disabled by default so the workspace stays buildable on any host.
