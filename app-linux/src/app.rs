//! Ultra-minimal egui front-end for `core-daemon`.
//!
//! Main screen: big Connect/Disconnect button, compact subscription card,
//! one-click server picker, settings button and a QR button for TV pairing.
//! Settings screen: three tabs (Connection & network, Scenarios & auto-select,
//! Subscriptions & emulation). Closing the window exits this process (`exit(0)`)
//! and leaves only `core-daemon` running.

use std::time::{Duration, Instant};

use eframe::egui;
use ipc::{
    AutoSelectMode, Command, ConnectionPhase, EmulationMode, Endpoint, Event, NodeId,
    ResponsePayload, StatusSnapshot,
};

use crate::branding;
use crate::prefs::{
    DnsMode, UiPrefs, WorkMode, format_date, human_bytes, quota_line, quota_used_fraction,
    unix_now,
};
use crate::worker::{self, RequestTag, Update, Worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Main,
    Settings,
    TvPair,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Connection,
    Scenarios,
    Subscriptions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Success,
    Error,
}

struct Toast {
    kind: ToastKind,
    text: String,
    at: Instant,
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
    settings_tab: SettingsTab,
    status: Option<StatusSnapshot>,
    prefs: UiPrefs,
    selected_node: Option<NodeId>,
    emulation_synced: bool,
    tv_pair: Option<TvPairState>,
    toast: Option<Toast>,
}

impl App {
    pub fn new(endpoint: Endpoint) -> Self {
        let worker = worker::spawn(endpoint.clone());
        Self {
            endpoint,
            worker: Some(worker),
            connection: ConnectionState::Connecting,
            screen: Screen::Main,
            settings_tab: SettingsTab::Connection,
            status: None,
            prefs: UiPrefs::default(),
            selected_node: None,
            emulation_synced: false,
            tv_pair: None,
            toast: None,
        }
    }

    fn reconnect_daemon(&mut self) {
        self.worker = Some(worker::spawn(self.endpoint.clone()));
        self.connection = ConnectionState::Connecting;
        self.status = None;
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
            at: Instant::now(),
        });
    }

    fn start_tv_pair(&mut self) {
        self.tv_pair = None;
        self.screen = Screen::TvPair;
        self.toast(ToastKind::Info, "Запуск сопряжения с ТВ…");
        self.send(RequestTag::TvPair, Command::start_tv_pair());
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
                self.toast(
                    ToastKind::Error,
                    format!("Сервер {} недоступен: {}", down.node_name, down.reason),
                );
            }
            Event::AutoSwitched(switched) => {
                self.toast(
                    ToastKind::Success,
                    format!("Автопереключение: {} → {}", switched.from_node_name.as_deref().unwrap_or("—"), switched.to_node_name),
                );
            }
            Event::TvPairSuccess(success) => {
                self.toast(
                    ToastKind::Success,
                    format!("ТВ подключён: {}", success.device_name),
                );
                self.tv_pair = None;
                if self.screen == Screen::TvPair {
                    self.screen = Screen::Main;
                }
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
            (RequestTag::Connect, Err(message)) => {
                self.toast(ToastKind::Error, format!("Не удалось подключиться: {message}"));
            }
            (_, Err(message)) => {
                self.toast(ToastKind::Error, message);
            }
            (_, Ok(_)) => {}
        }
    }

    fn render_toast(&mut self, ui: &mut egui::Ui) {
        let expired = self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.at.elapsed() > Duration::from_secs(5));
        if expired {
            self.toast = None;
        }
        if let Some(toast) = &self.toast {
            let color = match toast.kind {
                ToastKind::Info => egui::Color32::from_rgb(90, 140, 200),
                ToastKind::Success => egui::Color32::from_rgb(60, 170, 90),
                ToastKind::Error => egui::Color32::from_rgb(210, 70, 70),
            };
            ui.colored_label(color, &toast.text);
        }
    }

    // ------------------------------------------------------------------
    // Screens
    // ------------------------------------------------------------------

    fn main_screen(&mut self, ui: &mut egui::Ui) {
        let status = self.status.clone();
        let now = unix_now();

        // Compact active subscription card.
        ui.add_space(4.0);
        ui.group(|ui| {
            ui.set_width(ui.available_width());
            let title = status
                .as_ref()
                .and_then(|snapshot| snapshot.profile.title.clone())
                .unwrap_or_else(|| "Подписка не загружена".to_owned());
            ui.label(egui::RichText::new(title).size(18.0).strong());
            match status.as_ref().and_then(|snapshot| snapshot.profile.userinfo) {
                Some(quota) => {
                    if let Some(fraction) = quota_used_fraction(&quota) {
                        ui.add(
                            egui::ProgressBar::new(fraction)
                                .desired_width(f32::INFINITY)
                                .text(format!(
                                    "{} / {}",
                                    human_bytes(quota.used()),
                                    human_bytes(quota.total)
                                )),
                        );
                    } else {
                        ui.label(format!(
                            "Трафик: {} (без лимита)",
                            human_bytes(quota.used())
                        ));
                    }
                    ui.label(quota_line(&quota, now));
                    if let Some(days) = crate::prefs::remaining_days(quota.expire_unix, now) {
                        let text = if days >= 0 {
                            format!("Осталось дней: {days}")
                        } else {
                            format!("Срок истёк {} дн. назад", -days)
                        };
                        ui.label(text);
                    }
                }
                None => {
                    ui.label("Нет данных о трафике — обновите подписку в настройках.");
                }
            }
        });

        ui.add_space(8.0);

        // Server picker (one click).
        ui.horizontal(|ui| {
            ui.label("Сервер:");
            let selected_text = self
                .selected_node
                .and_then(|id| {
                    status.as_ref().and_then(|snapshot| {
                        snapshot
                            .nodes
                            .iter()
                            .find(|node| node.id == id)
                            .map(|node| format!("#{} {} · {}", node.id, node.name, node.protocol))
                    })
                })
                .unwrap_or_else(|| "—".to_owned());
            let combo_width = (ui.available_width() - 8.0).max(120.0);
            egui::ComboBox::from_id_salt("server-picker")
                .selected_text(selected_text)
                .width(combo_width)
                .show_ui(ui, |ui| {
                    if let Some(snapshot) = &status {
                        for node in &snapshot.nodes {
                            let label = format!("#{} {} · {}", node.id, node.name, node.protocol);
                            if ui
                                .selectable_label(self.selected_node == Some(node.id), label)
                                .clicked()
                            {
                                self.selected_node = Some(node.id);
                                self.send(RequestTag::SwitchNode, Command::switch_node(node.id));
                            }
                        }
                    }
                });
        });

        // Phase line.
        let phase = status.as_ref().map(|snapshot| snapshot.phase);
        let connected = matches!(
            phase,
            Some(ConnectionPhase::Connected) | Some(ConnectionPhase::Connecting)
        );
        let phase_text = match phase {
            Some(ConnectionPhase::Connected) => "Подключено",
            Some(ConnectionPhase::Connecting) => "Подключение…",
            Some(ConnectionPhase::Disconnecting) => "Отключение…",
            Some(ConnectionPhase::Failed) => "Ошибка подключения",
            Some(ConnectionPhase::Disconnected) => "Отключено",
            None => "Нет данных",
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let color = if connected {
                egui::Color32::from_rgb(60, 170, 90)
            } else {
                egui::Color32::from_rgb(150, 150, 150)
            };
            ui.colored_label(color, phase_text);
            if let Some(snapshot) = &status {
                if let Some(name) = &snapshot.node_name {
                    ui.label(format!("· {name}"));
                }
            }
        });

        // Big central Connect / Disconnect button.
        ui.add_space(18.0);
        ui.vertical_centered(|ui| {
            let (label, fill) = if connected {
                ("Отключить", egui::Color32::from_rgb(180, 50, 50))
            } else {
                ("Подключить", egui::Color32::from_rgb(35, 125, 80))
            };
            let button = egui::Button::new(
                egui::RichText::new(label)
                    .size(22.0)
                    .strong()
                    .color(egui::Color32::WHITE),
            )
            .min_size(egui::vec2(260.0, 64.0))
            .fill(fill);
            if ui.add(button).clicked() {
                if connected {
                    self.send(RequestTag::Disconnect, Command::disconnect());
                } else {
                    let node_id = self
                        .selected_node
                        .or_else(|| status.as_ref().and_then(|snapshot| snapshot.node_id))
                        .or_else(|| {
                            status
                                .as_ref()
                                .and_then(|snapshot| snapshot.nodes.first().map(|node| node.id))
                        });
                    match node_id {
                        Some(id) => self.send(RequestTag::Connect, Command::connect(id)),
                        None => self.toast(
                            ToastKind::Error,
                            "Нет серверов — добавьте подписку в настройках",
                        ),
                    }
                }
            }
        });

        ui.add_space(12.0);
        self.render_toast(ui);

        if let Some(snapshot) = &status {
            if snapshot.phase == ConnectionPhase::Connected {
                ui.add_space(4.0);
                ui.label(format!(
                    "RX {} · TX {} · uptime {} с",
                    human_bytes(snapshot.rx_bytes),
                    human_bytes(snapshot.tx_bytes),
                    snapshot.uptime_secs
                ));
            }
        }

        if let ConnectionState::Disconnected(message) = &self.connection {
            ui.add_space(10.0);
            ui.colored_label(
                egui::Color32::from_rgb(210, 70, 70),
                format!("core-daemon недоступен: {message}"),
            );
            if ui.button("Подключиться к демону").clicked() {
                self.reconnect_daemon();
            }
            ui.label("Запустите: ui-client --daemon");
        }
    }

    fn settings_screen(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(
                &mut self.settings_tab,
                SettingsTab::Connection,
                "Подключение и сеть",
            );
            ui.selectable_value(
                &mut self.settings_tab,
                SettingsTab::Scenarios,
                "Сценарии и автовыбор",
            );
            ui.selectable_value(
                &mut self.settings_tab,
                SettingsTab::Subscriptions,
                "Подписки и эмуляция",
            );
        });
        ui.separator();
        egui::ScrollArea::vertical().show(ui, |ui| match self.settings_tab {
            SettingsTab::Connection => self.connection_tab(ui),
            SettingsTab::Scenarios => self.scenarios_tab(ui),
            SettingsTab::Subscriptions => self.subscriptions_tab(ui),
        });
    }

    fn connection_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Режим работы").strong());
        ui.radio_value(
            &mut self.prefs.work_mode,
            WorkMode::SystemProxy,
            WorkMode::SystemProxy.label(),
        );
        ui.radio_value(&mut self.prefs.work_mode, WorkMode::Tun, WorkMode::Tun.label());
        if self.prefs.work_mode == WorkMode::Tun {
            ui.label(
                "TUN перехватывает весь трафик через /dev/net/tun (Linux, нужен запуск core-daemon с --tun и права root).",
            );
        }
        ui.add_space(8.0);

        ui.label(egui::RichText::new("Локальные порты").strong());
        ui.horizontal(|ui| {
            ui.label("SOCKS5:");
            ui.add(egui::DragValue::new(&mut self.prefs.socks_port).range(1..=65535));
            ui.label("HTTP:");
            ui.add(egui::DragValue::new(&mut self.prefs.http_port).range(1..=65535));
        });
        ui.add_space(8.0);

        ui.label(egui::RichText::new("Раздельное туннелирование").strong());
        ui.checkbox(&mut self.prefs.bypass_lan, "Bypass LAN (локальные сети)");
        ui.checkbox(
            &mut self.prefs.bypass_rf,
            "Bypass РФ-подсетей (Yandex, VK и др.)",
        );
        ui.label("Свои домены и IP (через запятую):");
        ui.add(
            egui::TextEdit::singleline(&mut self.prefs.custom_bypass)
                .desired_width(f32::INFINITY)
                .hint_text("example.com, 203.0.113.0/24"),
        );
        let bypass_count = self.prefs.bypass_entries().len();
        ui.label(format!("Bypass-записей: {bypass_count}"));
        ui.add_space(8.0);

        ui.label(egui::RichText::new("DNS").strong());
        ui.horizontal(|ui| {
            ui.radio_value(&mut self.prefs.dns_mode, DnsMode::Doh, DnsMode::Doh.label());
            ui.radio_value(
                &mut self.prefs.dns_mode,
                DnsMode::System,
                DnsMode::System.label(),
            );
            ui.radio_value(
                &mut self.prefs.dns_mode,
                DnsMode::Custom,
                DnsMode::Custom.label(),
            );
        });
        if self.prefs.dns_mode == DnsMode::Custom {
            ui.add(
                egui::TextEdit::singleline(&mut self.prefs.dns_custom)
                    .desired_width(f32::INFINITY)
                    .hint_text("1.1.1.1"),
            );
        }
        ui.add_space(8.0);

        ui.label(egui::RichText::new("Дополнительно").strong());
        ui.checkbox(&mut self.prefs.ipv6, "IPv6");
        ui.checkbox(
            &mut self.prefs.allow_insecure,
            "AllowInsecure (пропуск проверки TLS-сертификата)",
        );
        ui.checkbox(&mut self.prefs.mux, "Мультиплексирование (Mux)");
        ui.add_space(12.0);
        ui.label("Эти параметры применяются к следующим подключениям (TUN включается флагом --tun у core-daemon).");
    }

    fn scenarios_tab(&mut self, ui: &mut egui::Ui) {
        ui.label(egui::RichText::new("Режим автовыбора").strong());
        ui.radio_value(
            &mut self.prefs.auto_mode,
            AutoSelectMode::Off,
            "Выкл (любой сервер)",
        );
        ui.radio_value(
            &mut self.prefs.auto_mode,
            AutoSelectMode::PreferOnly,
            "Выбирай между… (белый список локаций/тегов)",
        );
        ui.radio_value(
            &mut self.prefs.auto_mode,
            AutoSelectMode::Exclude,
            "Не подключаюсь к… (исключения)",
        );
        ui.add_space(6.0);

        match self.prefs.auto_mode {
            AutoSelectMode::PreferOnly => {
                ui.label("Локации/теги/страны (через запятую):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.whitelist)
                        .desired_width(f32::INFINITY)
                        .hint_text("Frankfurt, premium, NL"),
                );
            }
            AutoSelectMode::Exclude => {
                ui.label("Не подключаюсь к (страны/локации/теги):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.excluded_locations)
                        .desired_width(f32::INFINITY)
                        .hint_text("DE, США, test"),
                );
                ui.label("Исключить подстроки в имени:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.excluded_substrings)
                        .desired_width(f32::INFINITY)
                        .hint_text("adult, test"),
                );
                ui.label("Исключить протоколы (vless, trojan, ss, hy2…):");
                ui.add(
                    egui::TextEdit::singleline(&mut self.prefs.excluded_protocols)
                        .desired_width(f32::INFINITY)
                        .hint_text("ss, shadowsocks"),
                );
            }
            AutoSelectMode::Off => {}
        }

        ui.horizontal(|ui| {
            ui.label("Макс. пинг, мс (пусто = без лимита):");
            ui.add(
                egui::TextEdit::singleline(&mut self.prefs.max_ping_text)
                    .desired_width(70.0)
                    .hint_text("150"),
            );
        });
        ui.add_space(6.0);

        ui.label(egui::RichText::new("Watchdog и автопереключение").strong());
        ui.horizontal(|ui| {
            ui.label("Интервал проверки, с:");
            ui.add(
                egui::DragValue::new(&mut self.prefs.watchdog_interval_secs)
                    .range(5..=600)
                    .suffix(" с"),
            );
        });
        ui.checkbox(
            &mut self.prefs.auto_switch,
            "Автопереключение при падении ноды",
        );
        ui.add_space(8.0);

        if ui.button("Применить сценарий").clicked() {
            self.send(
                RequestTag::AutoSelect,
                Command::set_auto_select(self.prefs.auto_select()),
            );
        }
        self.render_toast(ui);
    }

    fn subscriptions_tab(&mut self, ui: &mut egui::Ui) {
        let status = self.status.clone();

        ui.label(egui::RichText::new("Автообновление подписки").strong());
        ui.checkbox(
            &mut self.prefs.auto_update_on_start,
            "Обновлять при запуске",
        );
        ui.horizontal(|ui| {
            ui.label("По таймеру каждые");
            ui.add(
                egui::DragValue::new(&mut self.prefs.auto_update_hours)
                    .range(1..=168)
                    .suffix(" ч"),
            );
        });
        ui.add_space(8.0);

        ui.label(egui::RichText::new("Подписка").strong());
        ui.add(
            egui::TextEdit::singleline(&mut self.prefs.subscription_url)
                .desired_width(f32::INFINITY)
                .hint_text("https://panel.example.com/sub?token=… или путь к файлу"),
        );
        if ui.button("Обновить подписку").clicked() {
            let url = self.prefs.subscription_url.trim().to_owned();
            if url.is_empty() {
                self.toast(ToastKind::Error, "Укажите URL или путь к подписке");
            } else {
                self.send(RequestTag::UpdateSub, Command::update_sub(url));
            }
        }
        if let Some(snapshot) = &status {
            if let Some(title) = &snapshot.profile.title {
                ui.label(format!("Активный профиль: {title}"));
            }
            if let Some(source) = &snapshot.profile.source {
                ui.label(format!("Источник: {source}"));
            }
        }
        ui.add_space(10.0);

        ui.label(egui::RichText::new("Эмуляция клиента (Client Spoofing)").strong());
        ui.label("Маскировка User-Agent и заголовков при запросе подписки:");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.prefs.emulation, EmulationMode::Native, "Native");
            ui.radio_value(&mut self.prefs.emulation, EmulationMode::Happ, "Happ");
            ui.radio_value(
                &mut self.prefs.emulation,
                EmulationMode::V2RayTun,
                "v2RayTun",
            );
            ui.radio_value(&mut self.prefs.emulation, EmulationMode::Hiddify, "Hiddify");
            let custom_selected = matches!(self.prefs.emulation, EmulationMode::Custom { .. });
            if ui
                .selectable_label(custom_selected, "Свой")
                .clicked()
                && !custom_selected
            {
                self.prefs.emulation = EmulationMode::Custom {
                    user_agent: self.prefs.custom_user_agent.clone(),
                };
            }
        });
        if matches!(self.prefs.emulation, EmulationMode::Custom { .. }) {
            ui.label("Свой User-Agent:");
            ui.add(
                egui::TextEdit::singleline(&mut self.prefs.custom_user_agent)
                    .desired_width(f32::INFINITY)
                    .hint_text("MyClient/1.0"),
            );
        }
        if ui.button("Применить эмуляцию").clicked() {
            self.prefs.emulation = self.prefs.effective_emulation();
            self.send(
                RequestTag::Emulation,
                Command::set_emulation(self.prefs.emulation.clone()),
            );
        }
        if let Some(snapshot) = &status {
            ui.label(format!(
                "Текущая эмуляция на демоне: {}",
                snapshot.emulation.label()
            ));
        }
        ui.add_space(10.0);

        if let Some(snapshot) = &status {
            if let Some(support_url) = &snapshot.profile.support_url {
                if ui.button("Поддержка").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(support_url.clone()));
                }
                ui.label(support_url);
            }
            if let Some(page_url) = &snapshot.profile.web_page_url {
                if ui.button("Страница профиля").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(page_url.clone()));
                }
            }
        }
        self.render_toast(ui);
    }

    fn tv_pair_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        let Some((code, port, local_ip, expires_at_unix, qr_payload, qr)) =
            self.tv_pair.as_ref().map(|pair| {
                (
                    pair.code.clone(),
                    pair.port,
                    pair.local_ip.clone(),
                    pair.expires_at_unix,
                    pair.qr_payload.clone(),
                    pair.qr.as_ref().map(|qr| QrGrid {
                        width: qr.width,
                        dark: qr.dark.clone(),
                    }),
                )
            })
        else {
            ui.label("Запуск сопряжения с ТВ…");
            if ui.button("Запустить заново").clicked() {
                self.start_tv_pair();
            }
            self.render_toast(ui);
            return;
        };

        ui.label(
            egui::RichText::new("Отправьте подписку на ТВ")
                .size(18.0)
                .strong(),
        );
        ui.label("Отсканируйте QR-код на телефоне или откройте ссылку с тем же токеном.");
        ui.add_space(6.0);

        if let Some(qr) = &qr {
            ui.vertical_centered(|ui| {
                draw_qr(ui, qr);
            });
        }
        ui.add_space(6.0);
        ui.label(format!("Код: {code}"));
        ui.label(format!("Порт: {port}"));
        if let Some(ip) = &local_ip {
            ui.label(format!("Локальный IP: {ip}"));
        }
        ui.label(format!("Действует до: {}", format_date(expires_at_unix)));
        ui.monospace(&qr_payload);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Запустить заново").clicked() {
                self.start_tv_pair();
            }
            if ui.button("Отмена").clicked() {
                self.tv_pair = None;
                self.screen = Screen::Main;
            }
        });
        self.render_toast(ui);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Closing the window terminates the UI process completely; the daemon
        // keeps running in the background.
        if ui.ctx().input(|input| input.viewport().close_requested()) {
            std::process::exit(0);
        }

        self.poll_updates();

        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} {}",
                        branding::APP_NAME,
                        branding::APP_VERSION
                    ))
                    .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    match self.screen {
                        Screen::Main => {
                            if ui
                                .button("⚙")
                                .on_hover_text("Настройки")
                                .clicked()
                            {
                                self.screen = Screen::Settings;
                            }
                            if ui
                                .button("▦")
                                .on_hover_text("Отправить подписку на ТВ (QR)")
                                .clicked()
                            {
                                self.start_tv_pair();
                            }
                        }
                        Screen::Settings | Screen::TvPair => {
                            if ui.button("← Назад").clicked() {
                                self.screen = Screen::Main;
                                self.tv_pair = None;
                            }
                        }
                    }
                });
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| match self.screen {
            Screen::Main => self.main_screen(ui),
            Screen::Settings => self.settings_screen(ui),
            Screen::TvPair => self.tv_pair_screen(ui),
        });

        // Keep polling updates/toasts alive even without input events.
        ui.ctx().request_repaint_after(Duration::from_millis(400));
    }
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
    let size = 220.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, egui::Color32::WHITE);
    let width = qr.width.max(1);
    let cell = size / width as f32;
    for y in 0..width {
        for x in 0..width {
            if qr.dark.get(y * width + x).copied().unwrap_or(false) {
                let min = egui::pos2(
                    rect.left() + x as f32 * cell,
                    rect.top() + y as f32 * cell,
                );
                let cell_rect = egui::Rect::from_min_size(min, egui::vec2(cell + 0.5, cell + 0.5));
                painter.rect_filled(cell_rect, 0.0, egui::Color32::BLACK);
            }
        }
    }
}
