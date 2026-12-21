//! Polished egui front-end for `core-daemon` (shared by `app-linux` and the
//! `ui-client` that `app-windows` launches).
//!
//! Glassmorphism window with a frameless custom title bar, obsidian→emerald
//! graphite background, central power button with an animated halo, a real
//! Google-services ping test with live latency badges, glass cards, iOS toggles,
//! a pinned 3-item bottom navigation and closable floating toast banners.
//!
//! Closing the window exits this process (`exit(0)`) and leaves `core-daemon`
//! running.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2, vec2};

use ipc::{
    AutoSelectMode, Command, ConnectionPhase, EmulationMode, Endpoint, Event, NodeId, NodeSummary,
    PingStatus, ResponsePayload, StatusSnapshot,
};

use crate::branding;
use crate::prefs::{
    DnsMode, UiPrefs, WorkMode, format_date, human_bytes, quota_line, quota_used_fraction,
    unix_now,
};
use crate::theme::{
    self, ACCENT, ACCENT_SOFT, DANGER, GLASS_FILL, GLASS_FILL_HOVER, TEXT_MUTED, TEXT_PRIMARY,
};
use crate::worker::{self, RequestTag, Update, Worker};

const TOAST_TTL_SECS: f32 = 3.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Main,
    Servers,
    Settings,
    TvPair,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Network,
    AutoSelect,
    Subscriptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
struct Toast {
    kind: ToastKind,
    text: String,
    remaining: f32,
}

/// Live latency state of one node (used by the ping badges).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PingState {
    Pending,
    Ok(u32),
    Timeout,
    Error,
}

enum ConnectionState {
    Connecting,
    Connected,
    Disconnected(String),
}

struct QrGrid {
    width: usize,
    dark: Vec<bool>,
}

struct TvPairState {
    code: String,
    port: u16,
    qr_payload: String,
    local_ip: Option<String>,
    expires_at_unix: u64,
    qr: Option<QrGrid>,
}

pub struct App {
    endpoint: Endpoint,
    worker: Option<Worker>,
    connection: ConnectionState,
    screen: Screen,
    screen_since: Instant,
    settings_tab: SettingsTab,
    status: Option<StatusSnapshot>,
    prefs: UiPrefs,
    selected_node: Option<NodeId>,
    emulation_synced: bool,
    tv_pair: Option<TvPairState>,
    toast: Option<Toast>,
    pings: HashMap<NodeId, PingState>,
    sort_by_ping: bool,
}

impl App {
    pub fn new(endpoint: Endpoint) -> Self {
        let worker = worker::spawn(endpoint.clone());
        Self {
            endpoint,
            worker: Some(worker),
            connection: ConnectionState::Connecting,
            screen: Screen::Main,
            screen_since: Instant::now(),
            settings_tab: SettingsTab::Network,
            status: None,
            prefs: UiPrefs::default(),
            selected_node: None,
            emulation_synced: false,
            tv_pair: None,
            toast: None,
            pings: HashMap::new(),
            sort_by_ping: false,
        }
    }

    fn reconnect_daemon(&mut self) {
        self.worker = Some(worker::spawn(self.endpoint.clone()));
        self.connection = ConnectionState::Connecting;
        self.status = None;
    }

    fn set_screen(&mut self, screen: Screen) {
        if self.screen == screen {
            return;
        }
        self.screen = screen;
        self.screen_since = Instant::now();
        if screen != Screen::TvPair {
            self.tv_pair = None;
        }
    }

    fn send(&self, tag: RequestTag, command: Command) {
        if let Some(worker) = &self.worker {
            worker.send(tag, command);
        }
    }

    fn toast(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.toast = Some(Toast {
            kind,
            text: text.into(),
            remaining: TOAST_TTL_SECS,
        });
    }

    fn start_tv_pair(&mut self) {
        self.tv_pair = None;
        self.set_screen(Screen::TvPair);
        self.toast(ToastKind::Info, "Запуск сопряжения с ТВ…");
        self.send(RequestTag::TvPair, Command::start_tv_pair());
    }

    fn ping_all_nodes(&mut self) {
        let Some(status) = &self.status else {
            self.toast(ToastKind::Warning, "Нет данных о серверах");
            return;
        };
        if status.nodes.is_empty() {
            self.toast(ToastKind::Warning, "Нет серверов для проверки пинга");
            return;
        }
        for node in &status.nodes {
            self.pings.insert(node.id, PingState::Pending);
        }
        self.send(RequestTag::PingAll, Command::ping_all_nodes());
        self.toast(ToastKind::Info, "Тест пинга Google запущен…");
    }

    fn ping_node(&mut self, node_id: NodeId) {
        self.pings.insert(node_id, PingState::Pending);
        self.send(RequestTag::PingSingle, Command::ping_single_node(node_id));
    }

    fn poll_updates(&mut self) {
        loop {
            let update = match self.worker.as_ref() {
                Some(worker) => worker.updates.try_recv(),
                None => break,
            };
            let Ok(update) = update else { break };
            match update {
                Update::Connected => {
                    self.connection = ConnectionState::Connected;
                    self.send(
                        RequestTag::WorkMode,
                        Command::set_work_mode(self.prefs.work_mode == WorkMode::Tun),
                    );
                }
                Update::Disconnected(message) => {
                    self.connection = ConnectionState::Disconnected(message);
                    self.worker = None;
                }
                Update::Status(snapshot) => {
                    if self.selected_node.is_none()
                        || !snapshot
                            .nodes
                            .iter()
                            .any(|node| Some(node.id) == self.selected_node)
                    {
                        self.selected_node = snapshot
                            .node_id
                            .or_else(|| snapshot.nodes.first().map(|node| node.id));
                    }
                    if !self.emulation_synced {
                        self.emulation_synced = true;
                        self.prefs.emulation = snapshot.emulation.clone();
                        if let EmulationMode::Custom { user_agent } = &snapshot.emulation {
                            if !user_agent.is_empty() {
                                self.prefs.custom_user_agent = user_agent.clone();
                            }
                        }
                    }
                    // Drop ping results for nodes that no longer exist.
                    self.pings.retain(|id, _| snapshot.nodes.iter().any(|node| node.id == *id));
                    self.status = Some(snapshot);
                }
                Update::Event(event) => self.handle_event(event),
                Update::Result { tag, result } => self.handle_result(tag, result),
            }
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::TrafficTick(tick) => {
                if let Some(status) = self.status.as_mut() {
                    status.rx_bytes = tick.rx_bytes;
                    status.tx_bytes = tick.tx_bytes;
                    status.uptime_secs = tick.uptime_secs;
                }
            }
            Event::StatusChanged(changed) => {
                if let Some(status) = self.status.as_mut() {
                    status.phase = changed.phase;
                    status.node_id = changed.node_id;
                    status.node_name = changed.node_name;
                    status.route_mode = changed.route_mode;
                    status.since_unix = changed.since_unix;
                }
            }
            Event::NodeDown(down) => {
                let name = display_node_name(&down.node_name);
                self.toast(
                    ToastKind::Error,
                    format!("Сервер {name} недоступен: {}", down.reason),
                );
            }
            Event::AutoSwitched(switched) => {
                let from = switched
                    .from_node_name
                    .as_deref()
                    .map(display_node_name)
                    .unwrap_or_else(|| "—".to_owned());
                let to = display_node_name(&switched.to_node_name);
                self.toast(
                    ToastKind::Success,
                    format!("Автопереключение: {from} → {to}"),
                );
            }
            Event::TvPairSuccess(success) => {
                self.toast(
                    ToastKind::Success,
                    format!("ТВ подключён: {}", success.device_name),
                );
                self.tv_pair = None;
                if self.screen == Screen::TvPair {
                    self.set_screen(Screen::Main);
                }
            }
            Event::NodePingUpdated(update) => {
                let state = match update.status {
                    PingStatus::Ok => update
                        .latency_ms
                        .map(PingState::Ok)
                        .unwrap_or(PingState::Error),
                    PingStatus::Timeout => PingState::Timeout,
                    PingStatus::Error(_) => PingState::Error,
                };
                self.pings.insert(update.node_id, state);
            }
        }
    }

    fn handle_result(&mut self, tag: RequestTag, result: Result<ResponsePayload, String>) {
        match (tag, result) {
            (RequestTag::TvPair, Ok(ResponsePayload::TvPairingStarted(started))) => {
                let payload = started.qr_payload.clone().unwrap_or_else(|| {
                    format!(
                        "http://{}:{}/tv?token={}",
                        started.local_ip.as_deref().unwrap_or("127.0.0.1"),
                        started.port,
                        started.code
                    )
                });
                let qr = qr_grid(&payload);
                self.tv_pair = Some(TvPairState {
                    code: started.code,
                    port: started.port,
                    qr_payload: payload,
                    local_ip: started.local_ip,
                    expires_at_unix: started.expires_at_unix,
                    qr,
                });
                self.screen = Screen::TvPair;
                self.screen_since = Instant::now();
            }
            (RequestTag::UpdateSub, Ok(ResponsePayload::SubscriptionUpdated(summary))) => {
                self.toast(
                    ToastKind::Success,
                    format!("Подписка обновлена: {} сервер(ов)", summary.node_count),
                );
            }
            (RequestTag::Emulation, Ok(_)) => {
                self.toast(ToastKind::Success, "Эмуляция клиента применена");
            }
            (RequestTag::AutoSelect, Ok(_)) => {
                self.toast(ToastKind::Success, "Сценарий автовыбора применён");
            }
            (RequestTag::TvPair, Err(message)) => {
                self.toast(ToastKind::Error, format!("Сопряжение с ТВ: {message}"));
            }
            (RequestTag::PingAll, Err(message)) => {
                self.pings.retain(|_, state| !matches!(state, PingState::Pending));
                self.toast(ToastKind::Error, format!("Тест пинга: {message}"));
            }
            (RequestTag::PingSingle, Err(message)) => {
                self.pings.retain(|_, state| !matches!(state, PingState::Pending));
                self.toast(ToastKind::Error, format!("Пинг: {message}"));
            }
            (RequestTag::Connect, Err(message)) => {
                self.toast(ToastKind::Error, format!("Не удалось подключиться: {message}"));
            }
            (_, Err(message)) => {
                self.toast(ToastKind::Error, message);
            }
            (_, Ok(_)) => {}
        }
    }

    fn connected(&self) -> bool {
        matches!(
            self.status.as_ref().map(|s| s.phase),
            Some(ConnectionPhase::Connected) | Some(ConnectionPhase::Connecting)
        )
    }

    // ------------------------------------------------------------------
    // Floating toast banner
    // ------------------------------------------------------------------

    fn render_toast(&mut self, ctx: &egui::Context, id: egui::Id) {
        let Some(toast) = self.toast.clone() else { return };
        let dt = ctx.input(|input| input.stable_dt).min(0.1);
        let mut remaining = toast.remaining;
        let width = (ctx.content_rect().width() - 28.0).clamp(280.0, 400.0);
        let fade = (remaining / 0.3).clamp(0.0, 1.0);
        let color = toast_color(toast.kind);
        let mut hovered = false;
        let mut close_clicked = false;

        egui::Area::new(id)
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 50.0))
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_width(width);
                let bg = Color32::from_rgba_unmultiplied(24, 34, 42, 235).gamma_multiply(fade);
                let text_color = TEXT_PRIMARY.gamma_multiply(fade);
                let frame = egui::Frame::new()
                    .fill(bg)
                    .corner_radius(theme::radius(12))
                    .inner_margin(egui::Margin::symmetric(14, 10));
                let inner = frame.show(ui, |ui| {
                    ui.set_width(width - 28.0);
                    ui.horizontal(|ui| {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(&toast.text).size(13.0).color(text_color));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::close_button(ui, fade).clicked() {
                                close_clicked = true;
                            }
                        });
                    });
                });
                let rect = inner.response.rect;
                let painter = ui.painter();
                painter.rect_stroke(
                    rect,
                    theme::radius(12),
                    Stroke::new(1.0, theme::GLASS_BORDER.gamma_multiply(fade)),
                    egui::StrokeKind::Inside,
                );
                // Thin colored indicator stripe on the left.
                let stripe = Rect::from_min_max(
                    Pos2::new(rect.left() + 1.0, rect.top() + 8.0),
                    Pos2::new(rect.left() + 5.0, rect.bottom() - 8.0),
                );
                painter.rect_filled(stripe, theme::radius(2), color.gamma_multiply(fade));
                let hover_resp = ui.interact(rect, id.with("hover"), Sense::hover());
                if hover_resp.hovered() {
                    hovered = true;
                }
            });

        if close_clicked {
            self.toast = None;
            return;
        }
        if !hovered {
            remaining -= dt;
        }
        if remaining <= 0.0 {
            self.toast = None;
        } else if let Some(current) = self.toast.as_mut() {
            current.remaining = remaining;
        }
    }

    // ------------------------------------------------------------------
    // Header + navigation
    // ------------------------------------------------------------------

    fn header(&mut self, ui: &mut egui::Ui) {
        let height = 42.0;
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());

        // Window controls (right): 36x36 square hitboxes.
        let btn = 36.0;
        let y = rect.center().y - btn * 0.5;
        let close = Rect::from_min_size(Pos2::new(rect.right() - btn - 4.0, y), vec2(btn, btn));
        let minimize = Rect::from_min_size(Pos2::new(close.left() - btn - 2.0, y), vec2(btn, btn));
        let drag = Rect::from_min_max(rect.left_top(), Pos2::new(minimize.left() - 2.0, rect.bottom()));

        let drag_resp = ui.interact(drag, ui.scope_id().with("titlebar-drag"), Sense::click_and_drag());
        if drag_resp.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        let close_resp = ui.interact(close, ui.scope_id().with("titlebar-close"), Sense::click());
        let min_resp = ui.interact(minimize, ui.scope_id().with("titlebar-min"), Sense::click());
        theme::hand_on_hover(ui, &close_resp);
        theme::hand_on_hover(ui, &min_resp);

        if close_resp.clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if min_resp.clicked() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        let min_hover = ui.ctx().animate_bool(min_resp.id.with("hover"), min_resp.hovered());
        let close_hover = ui.ctx().animate_bool(close_resp.id.with("hover"), close_resp.hovered());

        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, GLASS_FILL);
        painter.line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0, theme::GLASS_BORDER),
        );
        painter.text(
            Pos2::new(rect.left() + 14.0, rect.center().y),
            Align2::LEFT_CENTER,
            branding::APP_NAME,
            FontId::proportional(15.0),
            TEXT_PRIMARY,
        );
        painter.text(
            Pos2::new(rect.left() + 14.0 + 90.0, rect.center().y + 1.0),
            Align2::LEFT_CENTER,
            format!("v{}", branding::APP_VERSION),
            FontId::proportional(11.0),
            TEXT_MUTED,
        );

        // Button hover backgrounds.
        if min_hover > 0.001 || min_resp.is_pointer_button_down_on() {
            painter.rect_filled(minimize, theme::radius(8), GLASS_FILL_HOVER.gamma_multiply(min_hover.max(0.5)));
        }
        if close_hover > 0.001 || close_resp.is_pointer_button_down_on() {
            painter.rect_filled(close, theme::radius(8), DANGER.gamma_multiply(close_hover.max(0.5)));
        }

        // Minimize / close glyphs (vector lines, no font glyphs).
        let c = minimize.center();
        painter.line_segment(
            [Pos2::new(c.x - 6.0, c.y), Pos2::new(c.x + 6.0, c.y)],
            Stroke::new(1.5, TEXT_PRIMARY),
        );
        let close_color = if close_hover > 0.5 { Color32::WHITE } else { TEXT_PRIMARY };
        let cc = close.center();
        painter.line_segment(
            [Pos2::new(cc.x - 5.0, cc.y - 5.0), Pos2::new(cc.x + 5.0, cc.y + 5.0)],
            Stroke::new(1.5, close_color),
        );
        painter.line_segment(
            [Pos2::new(cc.x - 5.0, cc.y + 5.0), Pos2::new(cc.x + 5.0, cc.y - 5.0)],
            Stroke::new(1.5, close_color),
        );
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let height = 64.0;
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let items: [(Screen, &str); 3] = [
            (Screen::Main, "Главная"),
            (Screen::Servers, "Серверы и подписки"),
            (Screen::Settings, "Настройки"),
        ];
        let seg_w = width / 3.0;
        let mut responses = Vec::with_capacity(3);
        for i in 0..3 {
            let seg = Rect::from_min_size(
                Pos2::new(rect.left() + i as f32 * seg_w, rect.top()),
                vec2(seg_w, height),
            );
            responses.push(ui.interact(seg, ui.scope_id().with(("nav", i)), Sense::click()));
        }
        for (i, response) in responses.iter().enumerate() {
            theme::hand_on_hover(ui, response);
            if response.clicked() {
                self.set_screen(items[i].0);
            }
        }
        let hovers: Vec<f32> = responses
            .iter()
            .map(|response| ui.ctx().animate_bool(response.id.with("hover"), response.hovered()))
            .collect();
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, GLASS_FILL);
        painter.line_segment(
            [rect.left_top(), rect.right_top()],
            Stroke::new(1.0, theme::GLASS_BORDER),
        );
        for (i, (screen, label)) in items.iter().enumerate() {
            let seg = Rect::from_min_size(
                Pos2::new(rect.left() + i as f32 * seg_w, rect.top()),
                vec2(seg_w, height),
            );
            let active = self.screen == *screen;
            let hover = hovers[i];
            let pressed = responses[i].is_pointer_button_down_on();
            if hover > 0.001 || pressed {
                painter.rect_filled(
                    seg.shrink(7.0),
                    theme::radius(10),
                    GLASS_FILL_HOVER.gamma_multiply(if pressed { 0.9 } else { hover * 0.7 }),
                );
            }
            let color = if active { ACCENT } else { theme::mix(TEXT_MUTED, TEXT_PRIMARY, hover) };
            if active {
                painter.circle_filled(Pos2::new(seg.center().x, seg.bottom() - 6.0), 2.5, ACCENT);
            }
            let icon_center = Pos2::new(seg.center().x, seg.center().y - 10.0);
            match screen {
                Screen::Main => theme::paint_icon_home(painter, icon_center, 9.0, color),
                Screen::Servers => theme::paint_icon_servers(painter, icon_center, 8.0, color),
                Screen::Settings => theme::paint_icon_gear(painter, icon_center, 9.0, color),
                Screen::TvPair => {}
            }
            painter.text(
                Pos2::new(seg.center().x, seg.center().y + 15.0),
                Align2::CENTER_CENTER,
                *label,
                FontId::proportional(10.0),
                color,
            );
        }
    }

    // ------------------------------------------------------------------
    // Screens
    // ------------------------------------------------------------------

    fn main_screen(&mut self, ui: &mut egui::Ui) {
        let status = self.status.clone();
        let connected = self.connected();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(6.0);
            self.subscription_card(ui, &status);

            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                self.power_button(ui, connected);
                ui.add_space(8.0);
                self.status_line(ui, &status, connected);
            });

            ui.add_space(18.0);
            self.server_card(ui, &status);
            ui.add_space(10.0);

            if let ConnectionState::Disconnected(message) = &self.connection {
                let message = message.clone();
                theme::glass_card(ui, |ui| {
                    ui.colored_label(DANGER, format!("core-daemon недоступен: {message}"));
                    if theme::glass_button(ui, "Подключиться к демону", vec2(200.0, 36.0)).clicked() {
                        self.reconnect_daemon();
                    }
                    ui.label(egui::RichText::new("Запустите: ui-client --daemon").color(TEXT_MUTED));
                });
            }
        });
    }

    fn subscription_card(&mut self, ui: &mut egui::Ui, status: &Option<StatusSnapshot>) {
        let title = status
            .as_ref()
            .and_then(|snapshot| snapshot.profile.title.clone())
            .unwrap_or_else(|| "Подписка не загружена".to_owned());

        theme::glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(title).size(17.0).strong().color(TEXT_PRIMARY));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, 32.0, theme::paint_icon_qr, TEXT_PRIMARY)
                        .on_hover_text("Отправить подписку на ТВ (QR)")
                        .clicked()
                    {
                        self.start_tv_pair();
                    }
                    if theme::icon_button(ui, 32.0, theme::paint_icon_refresh, TEXT_PRIMARY)
                        .on_hover_text("Обновить подписку")
                        .clicked()
                    {
                        let url = self.prefs.subscription_url.trim().to_owned();
                        if url.is_empty() {
                            self.toast(ToastKind::Error, "Сначала укажите URL подписки в настройках");
                        } else {
                            self.send(RequestTag::UpdateSub, Command::update_sub(url));
                        }
                    }
                });
            });

            match status.as_ref().and_then(|snapshot| snapshot.profile.userinfo) {
                Some(quota) => {
                    if let Some(fraction) = quota_used_fraction(&quota) {
                        self.emerald_progress(ui, fraction, quota.remaining());
                    } else {
                        ui.label(
                            egui::RichText::new(format!("Без лимита · {}", human_bytes(quota.used())))
                                .color(TEXT_MUTED),
                        );
                    }
                    ui.label(egui::RichText::new(quota_line(&quota, unix_now())).color(TEXT_MUTED));
                }
                None => {
                    ui.label(
                        egui::RichText::new("Нет данных о трафике — обновите подписку.")
                            .color(TEXT_MUTED),
                    );
                }
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if theme::accent_button(ui, "+ Вставить из буфера", vec2(168.0, 34.0)).clicked() {
                    self.import_from_clipboard();
                }
                if theme::glass_button(ui, "Импорт из QR (файл)", vec2(168.0, 34.0)).clicked() {
                    self.import_from_qr_file();
                }
            });
            if let Some(snapshot) = status {
                if snapshot.phase == ConnectionPhase::Connected {
                    ui.label(
                        egui::RichText::new(format!(
                            "RX {} · TX {}",
                            human_bytes(snapshot.rx_bytes),
                            human_bytes(snapshot.tx_bytes)
                        ))
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                }
            }
        });
    }

    fn emerald_progress(&self, ui: &mut egui::Ui, fraction: f32, remaining: u64) {
        let width = ui.available_width();
        let height = 10.0;
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, theme::radius(5), Color32::from_rgb(0x1A, 0x24, 0x2D));
        let fill_w = (rect.width() * fraction.clamp(0.0, 1.0)).max(2.0);
        let fill = Rect::from_min_size(rect.min, vec2(fill_w, height));
        painter.rect_filled(fill, theme::radius(5), ACCENT);
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new(format!("Осталось {}", human_bytes(remaining)))
                .size(11.0)
                .color(TEXT_MUTED),
        );
    }

    fn status_line(&mut self, ui: &mut egui::Ui, status: &Option<StatusSnapshot>, connected: bool) {
        let dot_color = if connected { ACCENT } else { Color32::from_rgb(0x5A, 0x66, 0x72) };
        let status_text = match status.as_ref().map(|s| s.phase) {
            Some(ConnectionPhase::Connected) => "Защищено",
            Some(ConnectionPhase::Connecting) => "Подключение…",
            Some(ConnectionPhase::Disconnecting) => "Отключение…",
            Some(ConnectionPhase::Failed) => "Ошибка подключения",
            Some(ConnectionPhase::Disconnected) => "Отключено",
            None => "Нет данных",
        };
        let node_id = self
            .selected_node
            .or_else(|| status.as_ref().and_then(|snapshot| snapshot.node_id));
        let ping_state = node_id.and_then(|id| self.pings.get(&id).copied());
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
            let painter = ui.painter();
            let pulse = ui.ctx().animate_bool(ui.scope_id().with("status-dot"), connected);
            painter.circle_filled(rect.center(), 3.0 + pulse * 1.5, dot_color);
            if connected {
                let halo = ACCENT.gamma_multiply(0.45 * pulse);
                painter.circle_stroke(rect.center(), 5.0 + pulse * 3.0, Stroke::new(1.5, halo));
            }
            ui.label(
                egui::RichText::new(status_text)
                    .size(16.0)
                    .strong()
                    .color(if connected { ACCENT_SOFT } else { TEXT_MUTED }),
            );
            if connected {
                if let Some(node_id) = node_id {
                    self.ping_capsule(ui, node_id, ping_state);
                }
            }
        });
        if let Some(snapshot) = status {
            if snapshot.phase == ConnectionPhase::Connected {
                let mut line = format!("uptime {} с", snapshot.uptime_secs);
                if let Some(name) = &snapshot.node_name {
                    line.push_str(&format!(" · {}", display_node_name(name)));
                }
                ui.label(egui::RichText::new(line).size(11.0).color(TEXT_MUTED));
            }
        }
    }

    /// Clickable glass capsule showing the active node latency; clicking
    /// triggers an immediate Google-services re-measure.
    fn ping_capsule(&mut self, ui: &mut egui::Ui, node_id: NodeId, state: Option<PingState>) {
        let text = match state {
            None => "пинг".to_owned(),
            Some(PingState::Pending) => "…".to_owned(),
            Some(PingState::Ok(ms)) => format!("{ms} мс"),
            Some(PingState::Timeout) => "таймаут".to_owned(),
            Some(PingState::Error) => "ошибка".to_owned(),
        };
        let color = state.map(ping_color).unwrap_or(TEXT_MUTED);
        let (rect, response) = ui.allocate_exact_size(vec2(96.0, 26.0), Sense::click());
        theme::hand_on_hover(ui, &response);
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let draw = if pressed { rect.shrink(1.0) } else { rect };
        let fill = if pressed {
            GLASS_FILL_HOVER.gamma_multiply(0.85)
        } else {
            theme::mix(GLASS_FILL, GLASS_FILL_HOVER, hover)
        };
        let border = theme::mix(
            theme::GLASS_BORDER,
            ACCENT,
            0.35 + 0.4 * hover + if state.is_some() { 0.15 } else { 0.0 },
        );
        let painter = ui.painter();
        painter.rect_filled(draw, theme::radius(13), fill);
        painter.rect_stroke(draw, theme::radius(13), Stroke::new(1.0, border), egui::StrokeKind::Inside);
        let dot_x = draw.left() + 14.0;
        let dot_color = if matches!(state, Some(PingState::Pending)) {
            let pulse = ui.input(|input| input.time) as f32;
            color.gamma_multiply(0.5 + 0.5 * ((pulse * 5.0).sin() * 0.5 + 0.5))
        } else {
            color
        };
        painter.circle_filled(Pos2::new(dot_x, draw.center().y), 3.0, dot_color);
        let text_color = if state.is_some() { color } else { TEXT_MUTED };
        painter.text(
            Pos2::new(dot_x + 9.0, draw.center().y),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(12.0),
            text_color,
        );
        if response.clicked() {
            self.ping_node(node_id);
        }
    }

    fn power_button(&mut self, ui: &mut egui::Ui, connected: bool) {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(156.0), Sense::click());
        let center = rect.center();
        let radius = 78.0;
        theme::hand_on_hover(ui, &response);
        let halo = ui.ctx().animate_bool(ui.scope_id().with("halo"), connected);
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = ui.ctx().animate_value_with_time(
            ui.scope_id().with("power-press"),
            if response.is_pointer_button_down_on() { 1.0 } else { 0.0 },
            0.09,
        );
        let scale = 1.0 - 0.06 * pressed;
        let painter = ui.painter();

        // Multi-layer neon halo (fades in when connected).
        if halo > 0.001 {
            for i in 0..4 {
                let rr = radius - 4.0 + 8.0 + i as f32 * 8.0 + halo * 6.0;
                let alpha = (1.0 - i as f32 / 4.0) * halo;
                painter.circle_stroke(center, rr, Stroke::new(1.5, ACCENT.gamma_multiply(alpha * 0.45)));
            }
        }

        // Glass body.
        let body_r = (radius - 12.0) * scale;
        let body_fill = theme::mix(GLASS_FILL, GLASS_FILL_HOVER, hover);
        let body_fill = if pressed > 0.5 {
            body_fill.gamma_multiply(0.88)
        } else {
            body_fill
        };
        painter.circle_filled(center, body_r, body_fill);

        // Emerald ring (brighter when connected / hovered).
        let ring = if connected {
            theme::mix(ACCENT, ACCENT_SOFT, hover)
        } else {
            theme::mix(theme::GLASS_BORDER, ACCENT, 0.35 + 0.3 * hover)
        };
        painter.circle_stroke(center, body_r, Stroke::new(2.2, ring));

        // Top sheen.
        let sheen = center - vec2(0.0, body_r * 0.72);
        painter.circle_stroke(sheen, body_r * 0.55, Stroke::new(1.0, theme::GLASS_HILIGHT));

        // Power glyph.
        let glyph = if connected { ACCENT_SOFT } else { TEXT_PRIMARY };
        theme::paint_icon_power(painter, center, 32.0 * scale, glyph, 4.0);

        if response.clicked() {
            self.toggle_connection();
        }
    }

    fn toggle_connection(&mut self) {
        if self.connected() {
            self.send(RequestTag::Disconnect, Command::disconnect());
            return;
        }
        let node_id = self
            .selected_node
            .or_else(|| self.status.as_ref().and_then(|snapshot| snapshot.node_id))
            .or_else(|| {
                self.status
                    .as_ref()
                    .and_then(|snapshot| snapshot.nodes.first().map(|node| node.id))
            });
        match node_id {
            Some(id) => self.send(RequestTag::Connect, Command::connect(id)),
            None => self.toast(ToastKind::Error, "Нет серверов — добавьте подписку в настройках"),
        }
    }

    /// Whole-surface clickable server selection card.
    fn server_card(&mut self, ui: &mut egui::Ui, status: &Option<StatusSnapshot>) {
        let width = ui.available_width();
        let height = 92.0;
        // Reserve the card rect and make the entire surface clickable.
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
        theme::hand_on_hover(ui, &response);
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let draw = if pressed { rect.shrink(1.0) } else { rect };

        let selected_text = self
            .selected_node
            .and_then(|id| {
                status.as_ref().and_then(|snapshot| {
                    snapshot
                        .nodes
                        .iter()
                        .find(|node| node.id == id)
                        .map(|node| {
                            format!(
                                "{} · {}",
                                display_node_name(&node.name),
                                node.protocol
                            )
                        })
                })
            })
            .unwrap_or_else(|| "Автовыбор".to_owned());
        let nodes_count = status.as_ref().map(|snapshot| snapshot.nodes.len()).unwrap_or(0);

        let fill = if pressed {
            GLASS_FILL_HOVER.gamma_multiply(0.85)
        } else {
            theme::mix(GLASS_FILL, GLASS_FILL_HOVER, hover)
        };
        let border = theme::mix(theme::GLASS_BORDER, ACCENT, 0.45 * hover);
        let painter = ui.painter();
        painter.rect_filled(draw, theme::radius(16), fill);
        painter.rect_stroke(draw, theme::radius(16), Stroke::new(1.0, border), egui::StrokeKind::Inside);
        let hl = draw.shrink(1.5);
        painter.line_segment([hl.left_top(), hl.right_top()], Stroke::new(1.0, theme::GLASS_HILIGHT));

        painter.text(
            Pos2::new(draw.left() + 16.0, draw.top() + 22.0),
            Align2::LEFT_CENTER,
            "Локация сервера",
            FontId::proportional(12.0),
            TEXT_MUTED,
        );

        // Glass capsule with the selected location + chevron.
        let capsule = Rect::from_min_max(
            Pos2::new(draw.left() + 14.0, draw.top() + 38.0),
            Pos2::new(draw.right() - 14.0, draw.bottom() - 14.0),
        );
        painter.rect_filled(capsule, theme::radius(12), theme::GLASS_FILL);
        painter.rect_stroke(
            capsule,
            theme::radius(12),
            Stroke::new(1.0, theme::GLASS_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.text(
            Pos2::new(capsule.left() + 12.0, capsule.center().y),
            Align2::LEFT_CENTER,
            selected_text,
            FontId::proportional(14.0),
            TEXT_PRIMARY,
        );
        theme::paint_icon_chevron(
            painter,
            Pos2::new(capsule.right() - 14.0, capsule.center().y),
            6.0,
            TEXT_MUTED,
        );
        painter.text(
            Pos2::new(draw.right() - 16.0, draw.top() + 22.0),
            Align2::RIGHT_CENTER,
            format!("{nodes_count} сервер(ов)"),
            FontId::proportional(11.0),
            TEXT_MUTED,
        );

        if response.clicked() {
            self.set_screen(Screen::Servers);
        }
    }

    fn import_from_clipboard(&mut self) {
        let Some(text) = paste_from_clipboard() else {
            self.toast(ToastKind::Error, "Буфер обмена пуст или недоступен");
            return;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            self.toast(ToastKind::Error, "Буфер обмена пуст");
            return;
        }
        self.prefs.subscription_url = text.clone();
        self.send(RequestTag::UpdateSub, Command::update_sub(text));
        self.toast(ToastKind::Info, "Импорт подписки из буфера…");
    }

    fn import_from_qr_file(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Выберите изображение с QR-кодом")
            .add_filter("Изображения", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
            .pick_file()
        else {
            return;
        };
        let Some(text) = decode_qr_image(&path) else {
            self.toast(ToastKind::Error, "QR-код не найден на изображении");
            return;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            self.toast(ToastKind::Error, "QR-код пуст");
            return;
        }
        self.prefs.subscription_url = text.clone();
        self.send(RequestTag::UpdateSub, Command::update_sub(text));
        self.toast(ToastKind::Info, "Импорт ссылки из QR…");
    }

    // ------------------------------------------------------------------
    // Servers screen
    // ------------------------------------------------------------------

    fn servers_screen(&mut self, ui: &mut egui::Ui) {
        let status = self.status.clone();
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Серверы и подписки")
                .size(18.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(8.0);

        ui.horizontal_wrapped(|ui| {
            if theme::accent_button(ui, "Тест пинга (Google)", vec2(176.0, 36.0)).clicked() {
                self.ping_all_nodes();
            }
            let sort_clicked = if self.sort_by_ping {
                theme::accent_button(ui, "Сортировка: по пингу", vec2(176.0, 36.0)).clicked()
            } else {
                theme::glass_button(ui, "Сортировать по пингу", vec2(176.0, 36.0)).clicked()
            };
            if sort_clicked {
                self.sort_by_ping = !self.sort_by_ping;
            }
        });
        ui.add_space(8.0);

        let mut nodes: Vec<NodeSummary> = status
            .as_ref()
            .map(|snapshot| snapshot.nodes.clone())
            .unwrap_or_default();
        if self.sort_by_ping {
            nodes.sort_by_key(|node| {
                let key = ping_sort_key(self.pings.get(&node.id).copied());
                (key, node.id)
            });
        }

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if nodes.is_empty() {
                theme::glass_card(ui, |ui| {
                    ui.label(
                        egui::RichText::new("Серверов пока нет — добавьте подписку ниже.")
                            .color(TEXT_MUTED),
                    );
                });
            } else {
                for node in &nodes {
                    self.draw_node_row(ui, node);
                    ui.add_space(6.0);
                }
            }
            ui.add_space(8.0);
            self.subscription_editor(ui);
            ui.add_space(8.0);
        });
    }

    fn draw_node_row(&mut self, ui: &mut egui::Ui, node: &NodeSummary) {
        let width = ui.available_width();
        let (rect, response) = ui.allocate_exact_size(vec2(width, 54.0), Sense::click());
        theme::hand_on_hover(ui, &response);
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let draw = if pressed { rect.shrink(1.5) } else { rect };
        let active = self.selected_node == Some(node.id);
        let fill = if pressed {
            GLASS_FILL_HOVER.gamma_multiply(0.85)
        } else {
            theme::mix(GLASS_FILL, GLASS_FILL_HOVER, hover)
        };
        let border = if active {
            ACCENT
        } else {
            theme::mix(theme::GLASS_BORDER, ACCENT, 0.45 * hover)
        };
        let ping = self.pings.get(&node.id).copied();
        let time = ui.input(|input| input.time) as f32;

        let painter = ui.painter();
        painter.rect_filled(draw, theme::radius(14), fill);
        painter.rect_stroke(
            draw,
            theme::radius(14),
            Stroke::new(if active { 1.5 } else { 1.0 }, border),
            egui::StrokeKind::Inside,
        );
        let hl = draw.shrink(1.5);
        painter.line_segment([hl.left_top(), hl.right_top()], Stroke::new(1.0, theme::GLASS_HILIGHT));

        // Country badge `[XX]` (replaces unreadable flag emoji).
        let (code, clean) = split_country(&node.name);
        let badge_text = format!("[{}]", code.as_deref().unwrap_or("GL"));
        let badge = Rect::from_min_size(
            Pos2::new(draw.left() + 12.0, draw.center().y - 11.0),
            vec2(38.0, 22.0),
        );
        painter.rect_filled(badge, theme::radius(6), Color32::from_rgba_unmultiplied(16, 185, 129, 40));
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            badge_text,
            FontId::proportional(11.0),
            ACCENT_SOFT,
        );

        let text_x = draw.left() + 12.0 + 38.0 + 8.0;
        let clean = clean.trim();
        let clean = if clean.is_empty() { node.name.as_str() } else { clean };
        painter.text(
            Pos2::new(text_x, draw.center().y - 7.0),
            Align2::LEFT_CENTER,
            clean,
            FontId::proportional(14.0),
            if active { ACCENT_SOFT } else { TEXT_PRIMARY },
        );
        painter.text(
            Pos2::new(text_x, draw.center().y + 10.0),
            Align2::LEFT_CENTER,
            format!("#{} · {}", node.id, node.protocol),
            FontId::proportional(10.5),
            TEXT_MUTED,
        );

        // Live latency badge on the right.
        let ping_rect = Rect::from_min_size(
            Pos2::new(draw.right() - 82.0 - 10.0, draw.center().y - 12.0),
            vec2(82.0, 24.0),
        );
        draw_ping_badge(painter, ping_rect, ping, time);

        if response.clicked() {
            self.selected_node = Some(node.id);
            self.send(RequestTag::SwitchNode, Command::switch_node(node.id));
        }
    }

    fn subscription_editor(&mut self, ui: &mut egui::Ui) {
        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Подписка").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            let text_edit = egui::TextEdit::singleline(&mut self.prefs.subscription_url)
                .desired_width(f32::INFINITY)
                .hint_text("https://panel.example.com/sub?token=… или vless://…");
            ui.add(text_edit);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if theme::accent_button(ui, "Вставить", vec2(96.0, 32.0)).clicked() {
                    if let Some(text) = paste_from_clipboard() {
                        self.prefs.subscription_url = text.trim().to_owned();
                    }
                }
                if theme::glass_button(ui, "Импорт из QR (файл)", vec2(168.0, 32.0)).clicked() {
                    self.import_from_qr_file();
                }
                if theme::glass_button(ui, "Обновить", vec2(110.0, 32.0)).clicked() {
                    let url = self.prefs.subscription_url.trim().to_owned();
                    if url.is_empty() {
                        self.toast(ToastKind::Error, "Укажите URL или вставьте ссылку");
                    } else {
                        self.send(RequestTag::UpdateSub, Command::update_sub(url));
                    }
                }
            });
        });
    }

    // ------------------------------------------------------------------
    // Settings screen
    // ------------------------------------------------------------------

    fn settings_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Настройки")
                .size(18.0)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.add_space(6.0);

        let mut idx = match self.settings_tab {
            SettingsTab::Network => 0usize,
            SettingsTab::AutoSelect => 1,
            SettingsTab::Subscriptions => 2,
        };
        theme::segmented_tabs(ui, "settings", &mut idx, &["Сеть", "Автовыбор", "Подписки"]);
        self.settings_tab = match idx {
            0 => SettingsTab::Network,
            1 => SettingsTab::AutoSelect,
            _ => SettingsTab::Subscriptions,
        };
        ui.add_space(10.0);

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            match self.settings_tab {
                SettingsTab::Network => self.settings_network(ui),
                SettingsTab::AutoSelect => self.settings_autoselect(ui),
                SettingsTab::Subscriptions => self.settings_subscriptions(ui),
            }
        });
    }

    fn settings_network(&mut self, ui: &mut egui::Ui) {
        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Режим работы").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            let previous = self.prefs.work_mode;
            let mut mode = if self.prefs.work_mode == WorkMode::Tun { 1usize } else { 0usize };
            theme::segmented_tabs(ui, "work-mode", &mut mode, &["Прокси", "TUN"]);
            self.prefs.work_mode = if mode == 1 { WorkMode::Tun } else { WorkMode::SystemProxy };
            if self.prefs.work_mode != previous {
                self.send(
                    RequestTag::WorkMode,
                    Command::set_work_mode(self.prefs.work_mode == WorkMode::Tun),
                );
            }
            if self.prefs.work_mode == WorkMode::Tun {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new("TUN перехватывает весь трафик (нужен запуск core-daemon с --tun и права root).")
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            }
        });
        ui.add_space(8.0);

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Раздельное туннелирование").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            theme::toggle_row(ui, "Bypass LAN (локальные сети)", &mut self.prefs.bypass_lan);
            theme::toggle_row(ui, "Bypass РФ-подсетей (Yandex, VK)", &mut self.prefs.bypass_rf);
            ui.add_space(4.0);
            ui.label(egui::RichText::new("Свои домены и IP (через запятую):").size(12.0).color(TEXT_MUTED));
            ui.add(
                egui::TextEdit::singleline(&mut self.prefs.custom_bypass)
                    .desired_width(f32::INFINITY)
                    .hint_text("example.com, 203.0.113.0/24"),
            );
            ui.label(
                egui::RichText::new(format!("Bypass-записей: {}", self.prefs.bypass_entries().len()))
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
        });
        ui.add_space(8.0);

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("DNS").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            let mut dns = match self.prefs.dns_mode {
                DnsMode::Doh => 0usize,
                DnsMode::System => 1,
                DnsMode::Custom => 2,
            };
            theme::segmented_tabs(ui, "dns-mode", &mut dns, &["DoH", "Системный", "Кастомный"]);
            self.prefs.dns_mode = match dns {
                0 => DnsMode::Doh,
                1 => DnsMode::System,
                _ => DnsMode::Custom,
            };
            if self.prefs.dns_mode == DnsMode::Custom {
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.dns_custom)
                        .desired_width(f32::INFINITY)
                        .hint_text("1.1.1.1"),
                );
            }
        });
        ui.add_space(8.0);

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Дополнительно").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            theme::toggle_row(ui, "IPv6", &mut self.prefs.ipv6);
            theme::toggle_row(ui, "AllowInsecure (пропуск TLS)", &mut self.prefs.allow_insecure);
            theme::toggle_row(ui, "Мультиплексирование (Mux)", &mut self.prefs.mux);
        });
        ui.add_space(8.0);
    }

    fn settings_autoselect(&mut self, ui: &mut egui::Ui) {
        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Режим автовыбора").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            let mut mode = match self.prefs.auto_mode {
                AutoSelectMode::Off => 0usize,
                AutoSelectMode::PreferOnly => 1,
                AutoSelectMode::Exclude => 2,
            };
            theme::segmented_tabs(ui, "auto-mode", &mut mode, &["Выкл", "Выбирай между…", "Не подключаюсь к…"]);
            self.prefs.auto_mode = match mode {
                0 => AutoSelectMode::Off,
                1 => AutoSelectMode::PreferOnly,
                _ => AutoSelectMode::Exclude,
            };

            match self.prefs.auto_mode {
                AutoSelectMode::PreferOnly => {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Локации/теги/страны (через запятую):").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs.whitelist)
                            .desired_width(f32::INFINITY)
                            .hint_text("Frankfurt, premium, NL"),
                    );
                }
                AutoSelectMode::Exclude => {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new("Не подключаюсь к (страны/локации/теги):").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs.excluded_locations)
                            .desired_width(f32::INFINITY)
                            .hint_text("DE, США, test"),
                    );
                    ui.label(egui::RichText::new("Исключить подстроки в имени:").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs.excluded_substrings)
                            .desired_width(f32::INFINITY)
                            .hint_text("adult, test"),
                    );
                    ui.label(egui::RichText::new("Исключить протоколы:").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.prefs.excluded_protocols)
                            .desired_width(f32::INFINITY)
                            .hint_text("ss, shadowsocks"),
                    );
                }
                AutoSelectMode::Off => {}
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Макс. пинг, мс:").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.max_ping_text)
                        .desired_width(70.0)
                        .hint_text("150"),
                );
            });
        });
        ui.add_space(8.0);

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Watchdog и автопереключение").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            theme::toggle_row(ui, "Автопереключение при падении ноды", &mut self.prefs.auto_switch);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Интервал, с:").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::DragValue::new(&mut self.prefs.watchdog_interval_secs)
                        .range(5..=600)
                        .suffix(" с"),
                );
            });
        });
        ui.add_space(8.0);

        if theme::accent_button(ui, "Применить сценарий", vec2(220.0, 40.0)).clicked() {
            self.send(RequestTag::AutoSelect, Command::set_auto_select(self.prefs.auto_select()));
        }
        ui.add_space(8.0);
    }

    fn settings_subscriptions(&mut self, ui: &mut egui::Ui) {
        let status = self.status.clone();

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Автообновление").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            theme::toggle_row(ui, "Обновлять при запуске", &mut self.prefs.auto_update_on_start);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("По таймеру каждые").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::DragValue::new(&mut self.prefs.auto_update_hours)
                        .range(1..=168)
                        .suffix(" ч"),
                );
            });
        });
        ui.add_space(8.0);

        self.subscription_editor(ui);
        ui.add_space(8.0);

        theme::glass_card(ui, |ui| {
            ui.label(egui::RichText::new("Эмуляция клиента (Client Spoofing)").strong().color(TEXT_PRIMARY));
            ui.add_space(4.0);
            let mut emu = match self.prefs.emulation {
                EmulationMode::Native => 0usize,
                EmulationMode::Happ => 1,
                EmulationMode::V2RayTun => 2,
                EmulationMode::Hiddify => 3,
                EmulationMode::Custom { .. } => 4,
            };
            theme::segmented_tabs(ui, "emulation", &mut emu, &["Native", "Happ", "v2RayTun", "Hiddify", "Свой"]);
            self.prefs.emulation = match emu {
                0 => EmulationMode::Native,
                1 => EmulationMode::Happ,
                2 => EmulationMode::V2RayTun,
                3 => EmulationMode::Hiddify,
                _ => EmulationMode::Custom { user_agent: self.prefs.custom_user_agent.clone() },
            };
            if matches!(self.prefs.emulation, EmulationMode::Custom { .. }) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("Свой User-Agent:").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.custom_user_agent)
                        .desired_width(f32::INFINITY)
                        .hint_text("MyClient/1.0"),
                );
            }
            ui.add_space(6.0);
            if theme::accent_button(ui, "Применить эмуляцию", vec2(220.0, 36.0)).clicked() {
                self.prefs.emulation = self.prefs.effective_emulation();
                self.send(RequestTag::Emulation, Command::set_emulation(self.prefs.emulation.clone()));
            }
            if let Some(snapshot) = &status {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("На демоне: {}", snapshot.emulation.label()))
                        .size(11.0)
                        .color(TEXT_MUTED),
                );
            }
        });

        if let Some(snapshot) = &status {
            if snapshot.profile.support_url.is_some() || snapshot.profile.web_page_url.is_some() {
                ui.add_space(8.0);
                theme::glass_card(ui, |ui| {
                    if let Some(support_url) = &snapshot.profile.support_url {
                        if theme::glass_button(ui, "Поддержка", vec2(160.0, 34.0)).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(support_url.clone()));
                        }
                    }
                    if let Some(page_url) = &snapshot.profile.web_page_url {
                        if theme::glass_button(ui, "Страница профиля", vec2(180.0, 34.0)).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(page_url.clone()));
                        }
                    }
                });
            }
        }
        ui.add_space(8.0);
    }

    fn tv_pair_screen(&mut self, ui: &mut egui::Ui) {
        let Some((code, port, local_ip, expires_at_unix, qr_payload, qr)) =
            self.tv_pair.as_ref().map(|pair| {
                (
                    pair.code.clone(),
                    pair.port,
                    pair.local_ip.clone(),
                    pair.expires_at_unix,
                    pair.qr_payload.clone(),
                    pair.qr.as_ref().map(|qr| QrGrid { width: qr.width, dark: qr.dark.clone() }),
                )
            })
        else {
            ui.add_space(6.0);
            theme::glass_card(ui, |ui| {
                ui.label(egui::RichText::new("Запуск сопряжения с ТВ…").color(TEXT_MUTED));
                if theme::glass_button(ui, "Запустить заново", vec2(180.0, 36.0)).clicked() {
                    self.start_tv_pair();
                }
            });
            return;
        };

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("Отправьте подписку на ТВ")
                        .size(18.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    egui::RichText::new("Отсканируйте QR-код на телефоне или откройте ссылку с тем же токеном.")
                        .color(TEXT_MUTED),
                );
                ui.add_space(10.0);

                // White backing behind the QR for contrast.
                if let Some(qr) = &qr {
                    theme::glass_card(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            draw_qr(ui, qr);
                        });
                    });
                }
                ui.add_space(8.0);
                ui.label(egui::RichText::new(format!("Код: {code}")).size(15.0).color(ACCENT_SOFT));
                ui.label(format!("Порт: {port}"));
                if let Some(ip) = &local_ip {
                    ui.label(format!("Локальный IP: {ip}"));
                }
                ui.label(format!("Действует до: {}", format_date(expires_at_unix)));
                ui.monospace(&qr_payload);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if theme::accent_button(ui, "Запустить заново", vec2(160.0, 36.0)).clicked() {
                        self.start_tv_pair();
                    }
                    if theme::glass_button(ui, "Отмена", vec2(120.0, 36.0)).clicked() {
                        self.tv_pair = None;
                        self.set_screen(Screen::Main);
                    }
                });
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if ui.ctx().input(|input| input.viewport().close_requested()) {
            std::process::exit(0);
        }

        self.poll_updates();

        // Full-window obsidian→emerald-graphite gradient.
        let bg = ui.max_rect();
        theme::paint_vertical_gradient(ui.painter(), bg, theme::BG_TOP, theme::BG_BOTTOM);

        // egui 0.38 panel API: Panel::top/bottom with exact_size.
        egui::Panel::top("title_bar")
            .exact_size(42.0)
            .resizable(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.header(ui));

        // Bottom nav must be mounted BEFORE CentralPanel so it stays pinned.
        egui::Panel::bottom("bottom_nav")
            .exact_size(64.0)
            .resizable(false)
            .frame(egui::Frame::NONE)
            .show(ui, |ui| self.nav(ui));

        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
            let fade = ((self.screen_since.elapsed().as_secs_f32()) / 0.22).clamp(0.0, 1.0);
            ui.set_opacity(fade);
            let mut frame = egui::Frame::NONE;
            frame.inner_margin = egui::Margin::symmetric(16, 0);
            frame.show(ui, |ui| match self.screen {
                Screen::Main => self.main_screen(ui),
                Screen::Servers => self.servers_screen(ui),
                Screen::Settings => self.settings_screen(ui),
                Screen::TvPair => self.tv_pair_screen(ui),
            });
        });

        let ctx = ui.ctx().clone();
        let toast_id = ui.scope_id().with("toast");
        self.render_toast(&ctx, toast_id);

        // 60 FPS animations and toast timer.
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn toast_color(kind: ToastKind) -> Color32 {
    match kind {
        ToastKind::Info => Color32::from_rgb(0x38, 0xBD, 0xF8),
        ToastKind::Success => ACCENT,
        ToastKind::Warning => Color32::from_rgb(0xF5, 0xB5, 0x0B),
        ToastKind::Error => DANGER,
    }
}

fn ping_color(state: PingState) -> Color32 {
    match state {
        PingState::Pending => Color32::from_rgb(0xF5, 0xB5, 0x0B),
        PingState::Ok(ms) if ms < 120 => Color32::from_rgb(0x34, 0xD3, 0x99),
        PingState::Ok(ms) if ms <= 250 => Color32::from_rgb(0xF5, 0xB5, 0x0B),
        PingState::Ok(_) => Color32::from_rgb(0xF9, 0x73, 0x16),
        PingState::Timeout | PingState::Error => Color32::from_rgb(0xEF, 0x44, 0x44),
    }
}

fn ping_sort_key(state: Option<PingState>) -> (u8, u32) {
    match state {
        Some(PingState::Ok(ms)) => (0, ms),
        Some(PingState::Pending) => (1, u32::MAX),
        None => (2, u32::MAX),
        Some(PingState::Timeout) | Some(PingState::Error) => (3, u32::MAX),
    }
}

fn draw_ping_badge(painter: &egui::Painter, rect: Rect, state: Option<PingState>, time: f32) {
    let (text, color) = match state {
        None => ("— мс".to_owned(), TEXT_MUTED),
        Some(PingState::Pending) => {
            let pulse = 0.45 + 0.55 * ((time * 5.0).sin() * 0.5 + 0.5);
            ("пинг…".to_owned(), ACCENT_SOFT.gamma_multiply(pulse))
        }
        Some(PingState::Ok(ms)) => (format!("{ms} мс"), ping_color(PingState::Ok(ms))),
        Some(PingState::Timeout) => ("таймаут".to_owned(), ping_color(PingState::Timeout)),
        Some(PingState::Error) => ("ошибка".to_owned(), ping_color(PingState::Error)),
    };
    let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 34);
    let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90);
    painter.rect_filled(rect, theme::radius(12), bg);
    painter.rect_stroke(
        rect,
        theme::radius(12),
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(11.5),
        color,
    );
}

/// Splits a node name into an optional two-letter country code and a clean name
/// with flag emoji stripped.
fn split_country(name: &str) -> (Option<String>, String) {
    let mut letters: Vec<char> = Vec::new();
    let mut clean = String::with_capacity(name.len());
    for ch in name.chars() {
        let code = ch as u32;
        if (0x1F1E6..=0x1F1FF).contains(&code) {
            let offset = code - 0x1F1E6;
            letters.push((b'A' + offset as u8) as char);
        } else if ch == '\u{FE0F}' || ch == '\u{200D}' {
            // Variation selector / zero-width joiner — drop.
        } else {
            clean.push(ch);
        }
    }
    if letters.len() >= 2 {
        let code: String = letters.into_iter().take(2).collect();
        return (Some(code.to_uppercase()), clean);
    }
    (infer_country(&clean), clean)
}

fn infer_country(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    for token in lower.split(|ch: char| !ch.is_alphanumeric()) {
        if token.len() == 2 && token.chars().all(|ch| ch.is_ascii_alphabetic()) {
            let upper = match token {
                "uk" => "GB",
                other => other,
            };
            if matches!(
                upper,
                "ru" | "nl" | "de" | "us" | "fi" | "fr" | "gb" | "pl" | "tr" | "kz" | "ua"
                    | "se" | "ch" | "at" | "it" | "es" | "ca" | "jp" | "sg" | "hk" | "ae"
                    | "cz" | "ro" | "bg" | "gr" | "no" | "dk" | "be" | "pt" | "ie" | "il"
                    | "in" | "kr" | "br" | "au" | "nz" | "md" | "by" | "ge" | "am" | "rs"
            ) {
                return Some(upper.to_uppercase());
            }
        }
    }
    const LOCATIONS: [(&str, &str); 34] = [
        ("russia", "RU"),
        ("moscow", "RU"),
        ("москва", "RU"),
        ("spb", "RU"),
        ("спб", "RU"),
        ("netherlands", "NL"),
        ("amsterdam", "NL"),
        ("germany", "DE"),
        ("frankfurt", "DE"),
        ("берлин", "DE"),
        ("usa", "US"),
        ("united states", "US"),
        ("america", "US"),
        ("new york", "US"),
        ("finland", "FI"),
        ("helsinki", "FI"),
        ("france", "FR"),
        ("paris", "FR"),
        ("london", "GB"),
        ("poland", "PL"),
        ("warsaw", "PL"),
        ("turkey", "TR"),
        ("istanbul", "TR"),
        ("sweden", "SE"),
        ("stockholm", "SE"),
        ("switzerland", "CH"),
        ("zurich", "CH"),
        ("japan", "JP"),
        ("tokyo", "JP"),
        ("singapore", "SG"),
        ("kazakhstan", "KZ"),
        ("ukraine", "UA"),
        ("kyiv", "UA"),
        ("kiev", "UA"),
    ];
    for (needle, code) in LOCATIONS {
        if lower.contains(needle) {
            return Some(code.to_owned());
        }
    }
    None
}

/// Formats a node name for display: `[XX] Name` (or `[GL] Name` when the
/// country cannot be determined), never raw flag emoji.
fn display_node_name(name: &str) -> String {
    let (code, clean) = split_country(name);
    let code = code.unwrap_or_else(|| "GL".to_owned());
    let clean = clean.trim();
    if clean.is_empty() {
        format!("[{code}]")
    } else {
        format!("[{code}] {clean}")
    }
}

fn paste_from_clipboard() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

/// Decodes the first QR code found in an image file.
fn decode_qr_image(path: &Path) -> Option<String> {
    let image = image::open(path).ok()?.to_luma8();
    let mut prepared = rqrr::PreparedImage::prepare(image);
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            return Some(content);
        }
    }
    None
}

fn qr_grid(payload: &str) -> Option<QrGrid> {
    let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    let width = code.width();
    let dark = code
        .to_colors()
        .into_iter()
        .map(|color| color == qrcode::Color::Dark)
        .collect();
    Some(QrGrid { width, dark })
}

fn draw_qr(ui: &mut egui::Ui, qr: &QrGrid) {
    let size = 200.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, theme::radius(6), egui::Color32::WHITE);
    let width = qr.width.max(1);
    let cell = size / width as f32;
    for y in 0..width {
        for x in 0..width {
            if qr.dark.get(y * width + x).copied().unwrap_or(false) {
                let min = egui::pos2(rect.left() + x as f32 * cell, rect.top() + y as f32 * cell);
                let cell_rect = egui::Rect::from_min_size(min, egui::vec2(cell + 0.5, cell + 0.5));
                painter.rect_filled(cell_rect, 0.0, egui::Color32::BLACK);
            }
        }
    }
}
