//! System-tray icon for the Windows UI.
//!
//! Enabled with `--features tray`. This module builds the [`tray_icon`] tray
//! and its menu; the calling eframe/egui application runs the winit event loop
//! with a `tray_icon::TrayIconEvent` user event so menu clicks reach the UI.
//! (The exact winit event-loop wiring lives in the app entrypoint.)

use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};

/// A ready-to-show tray icon with a Quit/Show menu.
pub struct Tray {
    pub icon: TrayIcon,
    /// Menu-event receiver; the UI should poll this from its event loop.
    pub menu_events: Arc<MenuEvent>,
}

impl Tray {
    /// Creates the tray icon and menu.
    pub fn new() -> Result<Self, String> {
        let menu = Menu::new();
        let show = MenuItem::new("Показать окно", true, None);
        let quit = MenuItem::new("Выход", true, None);
        let separator = PredefinedMenuItem::separator();
        menu.append_items(&[&show, &separator, &quit])
            .map_err(|error| error.to_string())?;

        // 16x16 RGBA placeholder icon; replace with an app icon in release.
        let rgba = vec![0u8; 16 * 16 * 4];
        let icon = tray_icon::Icon::from_rgba(rgba, 16, 16)
            .map_err(|error| error.to_string())?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("MyProxy")
            .with_icon(icon)
            .build()
            .map_err(|error| error.to_string())?;

        let menu_events = Arc::new(MenuEvent::receiver().clone());

        Ok(Self {
            icon,
            menu_events,
        })
    }
}
