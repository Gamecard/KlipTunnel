//! Reiter „Verbindung“: Druckeradresse, Zugangsweg, WireGuard-Profile.

use core_types::{
    i18n, tr, AppCommand, ConnectionMode, Discovery, FoundPrinter, LinkState, Settings, TunnelState, WgCheckState, WgProfileSummary,
    APP_VERSION, LANG_CUSTOM, LANG_DE, LANG_EN,
};
use egui::{vec2, Align, Id, RichText, Sense, Ui, WidgetInfo, Role};

use crate::app::PrinterApp;
use crate::dialogs::Guard;
use crate::fmt;
use crate::icons::{self, Icon};
use crate::keyboard::{Field, FieldKind};
use crate::theme::{self, Btn, GAP, TOUCH};

#[derive(Clone, Debug, PartialEq)]
struct Form {
    mode: ConnectionMode,
    host: String,
    port: String,
    webcam_url: String,
    api_key: String,
}

impl From<&Settings> for Form {
    fn from(s: &Settings) -> Self {
        Self {
            mode: s.mode,
            host: s.host.clone(),
            port: s.port.to_string(),
            webcam_url: s.webcam_url.clone(),
            api_key: s.api_key.clone(),
        }
    }
}

pub struct State {
    form: Form,
    /// Stand, aus dem das Formular gefüllt wurde
    base: Form,
    error: Option<String>,
    copied_wg_error: Option<String>,
    pub(crate) wg_serial: u64,
}

impl State {
    pub fn new(settings: &Settings) -> Self {
        let form = Form::from(settings);
        Self { base: form.clone(), form, error: None, copied_wg_error: None, wg_serial: 0 }
    }

    pub(crate) fn mode(&self) -> ConnectionMode {
        self.form.mode
    }

    fn dirty(&self) -> bool {
        self.form != self.base
    }

    /// Übernimmt Änderungen von außen, ohne laufende Eingaben zu überschreiben.
    fn follow(&mut self, settings: &Settings) {
        let new = Form::from(settings);
        if new == self.base {
            return;
        }
        fn merge<T: PartialEq + Clone>(form: &mut T, base: &T, new: &T) {
            if form == base {
                *form = new.clone();
            }
        }
        merge(&mut self.form.mode, &self.base.mode, &new.mode);
        merge(&mut self.form.host, &self.base.host, &new.host);
        merge(&mut self.form.port, &self.base.port, &new.port);
        merge(&mut self.form.webcam_url, &self.base.webcam_url, &new.webcam_url);
        merge(&mut self.form.api_key, &self.base.api_key, &new.api_key);
        self.base = new;
    }

    /// Verteilt „adresse:port“ auf beide Felder, sobald die Eingabe vollständig ist.
    fn split_host(&mut self) {
        if let Ok((host, port)) = fmt::parse_host_port(&self.form.host) {
            self.form.host = host;
            if let Some(p) = port {
                self.form.port = p.to_string();
            }
        }
    }

    fn settings(&self, current: &Settings, profiles: &[WgProfileSummary]) -> Result<Settings, String> {
        let (host, port) = if self.form.host.trim().is_empty() {
            (String::new(), None)
        } else {
            fmt::parse_host_port(&self.form.host)?
        };
        let port = match port {
            Some(p) => p,
            None => fmt::parse_port(&self.form.port).ok_or_else(|| tr!("conn.err_port"))?,
        };
        let webcam_url = fmt::validate_webcam_url(&self.form.webcam_url)?;
        let api_key = self.form.api_key.trim().to_owned();
        if api_key.contains(|c: char| c.is_whitespace() || c.is_control() || !c.is_ascii()) {
            return Err(tr!("conn.err_api_key"));
        }
        let mut wg_profile = current.wg_profile.clone();
        if self.form.mode == ConnectionMode::WireGuard && wg_profile.is_empty() {
            if profiles.len() == 1 {
                wg_profile = profiles[0].name.clone();
            } else {
                return Err(tr!("conn.err_no_wg_profile"));
            }
        }
        Ok(Settings { mode: self.form.mode, host, port, webcam_url, api_key, wg_profile, ..current.clone() })
    }
}

impl PrinterApp {
    pub(crate) fn connection(&mut self, ui: &mut Ui) {
        let settings = self.settings().clone();
        self.conn.follow(&settings);
        if self.kb.blurred(Id::unique("drucker-host")) {
            self.conn.split_host();
        }
        theme::scroll().id_salt("verbindung").auto_shrink(false).show(ui, |ui| {
            ui.add_space(8.0);
            if ui.available_width() >= 700.0 {
                ui.columns(2, |c| {
                    self.link_card(&mut c[0]);
                    self.target_card(&mut c[0]);
                    self.app_card(&mut c[0]);
                    self.tunnel_card(&mut c[1]);
                    self.profiles_card(&mut c[1]);
                    self.printer_card(&mut c[1]);
                });
            } else {
                self.link_card(ui);
                self.target_card(ui);
                self.tunnel_card(ui);
                self.profiles_card(ui);
                self.printer_card(ui);
                self.app_card(ui);
            }
            ui.add_space(8.0);
        });
    }

    fn link_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        theme::card(ui, l.get("conn.card_title"), |ui| {
            let (text, color, bg) = match &self.snap.link {
                LinkState::Disconnected => (l.get("conn.state_disconnected").to_owned(), theme::WEAK, theme::SURFACE),
                LinkState::Connecting => (l.get("conn.state_connecting").to_owned(), theme::WARN, theme::WARN_BG),
                LinkState::Connected => (l.get("conn.state_connected").to_owned(), theme::OK, theme::OK_BG),
                LinkState::Retrying { attempt, .. } => (tr!("conn.state_retrying", attempt), theme::WARN, theme::WARN_BG),
            };
            let show_wg = self.conn.form.mode == ConnectionMode::WireGuard
                || self.snap.settings.mode == ConnectionMode::WireGuard
                || self.snap.tunnel.state != TunnelState::Down;
            ui.horizontal_wrapped(|ui| {
                theme::pill(ui, &text, color, bg);
                if show_wg {
                    let (wt, wc, wbg) = match &self.snap.tunnel.state {
                        TunnelState::Down if self.snap.settings.mode == ConnectionMode::WireGuard && self.connected() => {
                            (l.get("conn.wg_direct_home"), theme::OK, theme::OK_BG)
                        }
                        TunnelState::Down => (l.get("conn.wg_off"), theme::WEAK, theme::SURFACE),
                        TunnelState::Handshaking => (l.get("conn.wg_handshaking"), theme::WARN, theme::WARN_BG),
                        TunnelState::Up => (l.get("conn.wg_active"), theme::OK, theme::OK_BG),
                        TunnelState::Failed(_) => (l.get("conn.wg_error"), theme::DANGER_TEXT, theme::DANGER_BG),
                    };
                    theme::pill(ui, wt, wc, wbg);
                }
            });
            if let TunnelState::Failed(err) = &self.snap.tunnel.state {
                theme::hint(ui, err, theme::DANGER_TEXT);
            } else if self.snap.tunnel.state == TunnelState::Up {
                let t = &self.snap.tunnel;
                let info = if t.profile.is_empty() {
                    tr!("conn.tunnel_stats", fmt::bytes(t.rx_bytes), fmt::bytes(t.tx_bytes))
                } else {
                    tr!("conn.tunnel_named_stats", t.profile, fmt::bytes(t.rx_bytes), fmt::bytes(t.tx_bytes))
                };
                ui.label(theme::small(info).color(theme::OK));
            }
            let s = &self.snap.settings;
            let has_host = !self.conn.form.host.trim().is_empty();
            let via_wg = self.conn.form.mode == ConnectionMode::WireGuard;
            let searching = self.snap.discovery == Discovery::Searching;
            if searching {
                let progress = match (&self.snap.tunnel.state, via_wg) {
                    (TunnelState::Handshaking, true) => l.get("conn.search_wg_building"),
                    (TunnelState::Up, true) => l.get("conn.search_wg_scanning"),
                    _ => l.get("conn.search_scanning"),
                };
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(18.0));
                    ui.label(RichText::new(progress).color(theme::ACCENT_TEXT));
                });
            } else if !has_host {
                let sub = if self.snap.tunnel.state == TunnelState::Up {
                    l.get("conn.no_host_wg_up")
                } else if via_wg {
                    l.get("conn.no_host_wg")
                } else {
                    l.get("conn.no_host_lan")
                };
                ui.label(RichText::new(sub).color(theme::WEAK));
            } else {
                let effective_host = if !s.host.trim().is_empty() { &s.host } else { self.conn.form.host.trim() };
                let via = match self.conn.form.mode {
                    ConnectionMode::Lan => l.get("conn.via_lan").to_owned(),
                    ConnectionMode::WireGuard if s.wg_profile.is_empty() => l.get("conn.via_wg").to_owned(),
                    ConnectionMode::WireGuard => tr!("conn.via_wg_profile", s.wg_profile),
                };
                ui.label(RichText::new(format!("{}, {via}", fmt::host_label(effective_host, s.port))).color(theme::WEAK));
            }
            if let Some(e) = self.link_error() {
                theme::hint(ui, e, theme::DANGER_TEXT);
            }
            if !has_host {
                if let Some(e) = &self.conn.error {
                    theme::hint(ui, e, theme::DANGER_TEXT);
                }
                self.discovery_results(ui, via_wg);
            }
            let w = ui.available_width();
            if self.snap.link == LinkState::Disconnected {
                let label = if searching { l.get("conn.btn_searching") } else { l.get("conn.btn_connect") };
                let standby_active = !has_host && self.snap.tunnel.state != TunnelState::Down;
                let mut connect_clicked = false;
                let mut disconnect_clicked = false;
                if standby_active {
                    theme::row(ui, 2, |ui, i, bw| {
                        if i == 0 {
                            disconnect_clicked = ui.add(Btn::new(l.get("conn.btn_disconnect_tunnel")).width(bw).height(50.0)).clicked();
                        } else {
                            connect_clicked =
                                ui.add_enabled(!searching, Btn::new(label).primary().width(bw).height(50.0)).clicked();
                        }
                    });
                } else {
                    connect_clicked = ui.add_enabled(!searching, Btn::new(label).primary().width(w).height(50.0)).clicked();
                }
                if disconnect_clicked {
                    self.bridge.send(AppCommand::Disconnect);
                } else if connect_clicked {
                    self.kb.close(ui.ctx());
                    let mode = self.conn.form.mode;
                    // Offene Eingaben (inkl. Moduswechsel oder geleerter IP) gehören zum Verbinden dazu.
                    let ok = !self.conn.dirty() || self.save_form(ui);
                    if ok {
                        if has_host {
                            self.bridge.send(AppCommand::Connect);
                        } else {
                            self.bridge.send(AppCommand::AutoConnect(mode));
                        }
                    }
                }
            } else if self.conn.dirty() {
                let mut disconnect = false;
                let mut reconnect = false;
                theme::row(ui, 2, |ui, i, bw| {
                    if i == 0 {
                        disconnect = ui.add(Btn::new(l.get("conn.btn_disconnect")).width(bw).height(50.0)).clicked();
                    } else {
                        reconnect = ui.add(Btn::new(l.get("conn.btn_reconnect")).primary().width(bw).height(50.0)).clicked();
                    }
                });
                if disconnect {
                    self.bridge.send(AppCommand::Disconnect);
                } else if reconnect {
                    self.kb.close(ui.ctx());
                    let mode = self.conn.form.mode;
                    if self.save_form(ui) {
                        if has_host {
                            self.bridge.send(AppCommand::Connect);
                        } else {
                            self.bridge.send(AppCommand::Disconnect);
                            self.bridge.send(AppCommand::AutoConnect(mode));
                        }
                    }
                }
            } else if ui.add(Btn::new(l.get("conn.btn_disconnect")).width(w).height(50.0)).clicked() {
                self.bridge.send(AppCommand::Disconnect);
            }
        });
    }

    fn save_form(&mut self, ui: &Ui) -> bool {
        let current = self.settings().clone();
        match self.conn.settings(&current, &self.snap.profiles) {
            Ok(s) => {
                self.conn.form = Form::from(&s);
                self.conn.base = self.conn.form.clone();
                self.conn.error = None;
                if s != current {
                    self.save_settings(ui.ctx(), s);
                }
                true
            }
            Err(e) => {
                self.conn.error = Some(e);
                false
            }
        }
    }

    fn target_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        theme::card(ui, l.get("conn.printer_card"), |ui| {
            let before = self.conn.form.clone();
            ui.label(theme::small(l.get("conn.access_mode")));
            let modes = [(ConnectionMode::Lan, l.get("conn.mode_lan")), (ConnectionMode::WireGuard, l.get("conn.mode_wg"))];
            theme::row(ui, 2, |ui, i, w| {
                let (mode, text) = modes[i];
                if ui.add(Btn::new(text).width(w).height(52.0).rows(2).selected(self.conn.form.mode == mode)).clicked() {
                    self.conn.form.mode = mode;
                }
            });
            self.find_printers(ui);
            let f = &mut self.conn.form;
            ui.horizontal_top(|ui| {
                let port_w = 92.0;
                let w = (ui.available_width() - port_w - GAP).max(40.0);
                theme::column(ui, vec2(w, 0.0), |ui| {
                    self.kb.field(
                        ui,
                        Field::new("drucker-host", l.get("conn.host_label"), &mut f.host, FieldKind::Host)
                            .hint(l.get("conn.host_hint")),
                    );
                });
                theme::column(ui, vec2(port_w, 0.0), |ui| {
                    self.kb.field(ui, Field::new("drucker-port", l.get("conn.port_label"), &mut f.port, FieldKind::Integer).hint("7125"));
                });
            });
            let f = &mut self.conn.form;
            self.kb.field(
                ui,
                Field::new("webcam-url", l.get("conn.webcam_label"), &mut f.webcam_url, FieldKind::Url).hint("/webcam/?action=stream"),
            );
            self.kb.field(
                ui,
                Field::new("api-schluessel", l.get("conn.api_key_label"), &mut f.api_key, FieldKind::Text)
                    .password()
                    .hint(l.get("conn.api_key_hint")),
            );
            if self.conn.form != before {
                self.conn.error = None;
            }
            let dirty = self.conn.dirty();
            let has_host = !self.conn.form.host.trim().is_empty();
            if has_host {
                if let Some(e) = &self.conn.error {
                    theme::hint(ui, e, theme::DANGER_TEXT);
                }
            }
            if self.conn.error.is_none() && dirty {
                ui.label(theme::small(l.get("conn.unsaved_changes")));
            }
            theme::row(ui, 2, |ui, i, w| {
                if i == 0 {
                    if ui.add_enabled(dirty, Btn::new(l.get("conn.btn_discard")).width(w).height(50.0)).clicked() {
                        self.conn.form = self.conn.base.clone();
                        self.conn.error = None;
                        self.kb.close(ui.ctx());
                    }
                } else if ui.add_enabled(dirty, Btn::new(l.get("conn.btn_save")).primary().width(w).height(50.0)).clicked()
                    && self.save_form(ui)
                {
                    self.kb.close(ui.ctx());
                }
            });
        });
    }

    /// Suche im WLAN oder durch den WireGuard-Tunnel: Knopf, Verlauf und Treffer zum Antippen.
    fn find_printers(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let searching = self.snap.discovery == Discovery::Searching;
        let via_wg = self.conn.form.mode == ConnectionMode::WireGuard;
        let has_host = !self.conn.form.host.trim().is_empty();
        let w = ui.available_width();
        let text = if searching {
            l.get("conn.find_running")
        } else if via_wg {
            l.get("conn.find_wg")
        } else {
            l.get("conn.find_lan")
        };
        let mut btn = Btn::new(text).width(w).height(50.0);
        if !has_host && !searching {
            btn = btn.primary();
        }
        if ui.add_enabled(!searching, btn).clicked() {
            self.kb.close(ui.ctx());
            self.bridge.send(if via_wg { AppCommand::FindPrintersViaTunnel } else { AppCommand::FindPrinters });
        }
        if has_host {
            self.discovery_results(ui, via_wg);
        }
    }

    fn discovery_results(&mut self, ui: &mut Ui, via_wg: bool) {
        let l = i18n::current();
        let discovery = self.snap.discovery.clone();
        let w = ui.available_width();
        match discovery {
            Discovery::Idle | Discovery::Searching => {}
            Discovery::Failed(e) => theme::hint(ui, &e, theme::WARN),
            Discovery::Finished(found) if found.is_empty() => {
                let msg = if via_wg && self.snap.tunnel.state == TunnelState::Up {
                    l.get("conn.find_none_wg_up")
                } else if via_wg {
                    l.get("conn.find_none_wg")
                } else {
                    l.get("conn.find_none_lan")
                };
                theme::hint(ui, msg, theme::WARN);
            }
            Discovery::Finished(found) => {
                ui.label(theme::small(l.get("conn.found_tap_hint")));
                for printer in found.iter() {
                    if found_row(ui, printer, w) {
                        self.kb.close(ui.ctx());
                        if !via_wg {
                            self.conn.form.mode = ConnectionMode::Lan;
                        }
                        self.conn.form.host = printer.host.clone();
                        self.conn.form.port = printer.port.to_string();
                        self.bridge.send(AppCommand::ClearDiscovery);
                        // Wie „Speichern“; mit API-Schlüssel muss der erst noch eingetragen werden.
                        if self.save_form(ui) && !printer.needs_key {
                            self.bridge.send(AppCommand::Connect);
                        }
                    }
                }
            }
        }
    }

    fn tunnel_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.tunnel.clone();
        theme::card(ui, l.get("conn.tunnel_card"), |ui| {
            let (text, color, bg) = match &t.state {
                TunnelState::Down => (l.get("conn.tunnel_off"), theme::WEAK, theme::SURFACE),
                TunnelState::Handshaking => (l.get("conn.tunnel_handshaking"), theme::WARN, theme::WARN_BG),
                TunnelState::Up => (l.get("conn.tunnel_active"), theme::OK, theme::OK_BG),
                TunnelState::Failed(_) => (l.get("conn.tunnel_failed"), theme::DANGER_TEXT, theme::DANGER_BG),
            };
            ui.horizontal(|ui| {
                theme::pill(ui, text, color, bg);
                if !t.profile.is_empty() {
                    ui.add(egui::Label::new(theme::semibold(format!("„{}“", t.profile), 14.5).color(theme::TEXT)).truncate());
                }
            });
            if let TunnelState::Failed(e) = &t.state {
                theme::hint(ui, e, theme::DANGER_TEXT);
            }
            if t.state == TunnelState::Down {
                return;
            }
            let w = ((ui.available_width() - GAP) / 2.0).floor().max(40.0);
            let dash = |s: &str| if s.is_empty() { "–".to_owned() } else { s.to_owned() };
            theme::stat(ui, ui.available_width(), l.get("conn.endpoint"), &dash(&t.endpoint));
            theme::stat(
                ui,
                ui.available_width(),
                l.get("conn.last_handshake"),
                &t.handshake_age.map_or_else(|| l.get("conn.no_handshake").to_owned(), |d| fmt::ago(d.as_secs_f64())),
            );
            ui.horizontal(|ui| {
                theme::stat(ui, w, l.get("conn.rx"), &fmt::bytes(t.rx_bytes));
                theme::stat(ui, w, l.get("conn.tx"), &fmt::bytes(t.tx_bytes));
            });
        });
    }

    fn profiles_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let profiles = self.snap.profiles.clone();
        let settings = self.settings().clone();
        theme::card(ui, l.get("conn.profiles_card"), |ui| {
            if profiles.is_empty() {
                theme::empty(ui, l.get("conn.no_profiles"));
            }
            let active_name = profiles
                .iter()
                .find(|p| p.name == settings.wg_profile)
                .or_else(|| profiles.first())
                .map(|p| p.name.clone())
                .unwrap_or_default();
            for p in profiles.iter() {
                let selected = p.name == settings.wg_profile || (settings.wg_profile.is_empty() && p.name == active_name);
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - TOUCH - GAP).max(40.0);
                    if profile_row(ui, p, w, selected) && p.name != settings.wg_profile {
                        self.save_settings(ui.ctx(), Settings { wg_profile: p.name.clone(), ..settings.clone() });
                    }
                    if ui.add(Btn::icon_only(Icon::Trash, tr!("conn.delete_profile_a11y", p.name))).clicked() {
                        let in_use = selected && settings.mode == ConnectionMode::WireGuard;
                        let extra = if in_use { format!(" {}", l.get("conn.delete_profile_in_use")) } else { String::new() };
                        self.confirm_danger(
                            ui.ctx(),
                            l.get("conn.delete_profile_title"),
                            tr!("conn.delete_profile_body", p.name, extra),
                            l.get("conn.delete_btn"),
                            Guard::None,
                            vec![AppCommand::DeleteProfile(p.name.clone())],
                        );
                    }
                });
            }
            if !profiles.is_empty() {
                let w = ui.available_width();
                let check = self.snap.wg_check.clone();
                let testing = matches!(&check, WgCheckState::Testing { .. });
                if testing {
                    if let WgCheckState::Testing { profile } = &check {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new().size(18.0));
                            ui.label(RichText::new(tr!("conn.wg_testing", profile)).color(theme::ACCENT_TEXT));
                        });
                    }
                    if ui.add(Btn::new(l.get("conn.wg_cancel_test")).width(w).height(48.0)).clicked() {
                        self.bridge.send(AppCommand::DisconnectWg);
                    }
                } else {
                    if ui
                        .add(Btn::new(l.get("conn.wg_test_btn")).icon(Icon::Link).primary().width(w).height(50.0))
                        .clicked()
                    {
                        self.kb.close(ui.ctx());
                        self.conn.copied_wg_error = None;
                        self.bridge.send(AppCommand::TestWgProfile(active_name.clone()));
                    }
                    if self.snap.link == LinkState::Disconnected
                        && self.snap.tunnel.state != TunnelState::Down
                        && ui.add(Btn::new(l.get("conn.wg_disconnect_btn")).width(w).height(46.0)).clicked()
                    {
                        self.bridge.send(AppCommand::DisconnectWg);
                    }
                }
                match check {
                    WgCheckState::Idle | WgCheckState::Testing { .. } => {}
                    WgCheckState::Ok { profile, endpoint, rtt_ms } if profile == active_name => {
                        let ep = if endpoint.is_empty() { l.get("conn.wg_server_fallback").to_owned() } else { endpoint };
                        theme::hint(ui, &tr!("conn.wg_test_ok", profile, ep, rtt_ms), theme::OK);
                    }
                    WgCheckState::Failed { profile, error } if profile == active_name => {
                        theme::hint(ui, &error, theme::DANGER_TEXT);
                        let copied = self.conn.copied_wg_error.as_deref() == Some(error.as_str());
                        let label = if copied { l.get("conn.wg_error_copied") } else { l.get("conn.wg_copy_error") };
                        if ui.add(Btn::new(label).width(w).height(46.0)).clicked() {
                            self.bridge.host.set_clipboard_text(&error);
                            self.conn.copied_wg_error = Some(error);
                        }
                    }
                    WgCheckState::Ok { .. } | WgCheckState::Failed { .. } => {}
                }
            }
            ui.label(theme::small(l.get("conn.add_profile")));
            let w = ui.available_width();
            if self.bridge.host.has_camera()
                && ui.add(Btn::new(l.get("conn.scan_qr")).icon(Icon::Camera).primary().width(w)).clicked()
            {
                self.open_scan(ui.ctx());
            }
            let open_img = l.get("conn.open_qr_image");
            let open_file = l.get("conn.open_file");
            let paste_txt = l.get("conn.paste_text");
            let actions = [(0usize, open_img), (1usize, open_file), (2usize, paste_txt)];
            let need = actions
                .iter()
                .map(|(_, txt)| theme::layout(ui, txt, 15.5, theme::TEXT, f32::INFINITY, 1, Align::Center).size().x + 24.0)
                .fold(0.0, f32::max);
            let per_row = if 3.0 * need + 2.0 * GAP <= w { 3 } else { 2 };
            let mut tapped = None;
            for chunk in actions.chunks(per_row) {
                theme::row(ui, chunk.len(), |ui, i, w| {
                    if ui.add(Btn::new(chunk[i].1).width(w)).clicked() {
                        tapped = Some(chunk[i].0);
                    }
                });
            }
            match tapped {
                Some(0) => self.bridge.send(AppCommand::PickWgImage),
                Some(1) => self.bridge.send(AppCommand::PickWgFile),
                Some(_) => self.open_wg_text(ui.ctx()),
                None => {}
            }
        });
    }

    fn printer_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.telemetry.clone();
        theme::card(ui, l.get("conn.klipper_card"), |ui| {
            let version = if t.software_version.is_empty() { "–" } else { &t.software_version };
            theme::stat(ui, ui.available_width(), l.get("conn.version_label"), version);
            self.restart_buttons(ui);
        });
    }

    fn app_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let mut settings = self.settings().clone();
        let before_lang = settings.language.clone();
        let custom = self.snap.custom_lang.clone();
        theme::card(ui, l.get("app.card_title"), |ui| {
            theme::stat(ui, ui.available_width(), l.get("app.version_label"), APP_VERSION);

            ui.label(theme::small(l.get("app.language_label")));
            let builtins = [(LANG_DE, "Deutsch"), (LANG_EN, "English")];
            theme::row(ui, 2, |ui, i, w| {
                let (code, name) = builtins[i];
                let selected = settings.language == code || (settings.language.is_empty() && code == LANG_DE);
                if ui.add(Btn::new(name).width(w).height(48.0).selected(selected)).clicked() {
                    settings.language = code.to_owned();
                }
            });
            if let Some(c) = &custom {
                let selected = settings.language == LANG_CUSTOM;
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - TOUCH - GAP).max(40.0);
                    let mut btn = Btn::new(c.name()).width(w).height(48.0).selected(selected);
                    if selected {
                        btn = btn.icon(Icon::Check);
                    }
                    if ui.add(btn).clicked() {
                        settings.language = LANG_CUSTOM.to_owned();
                    }
                    if ui.add(Btn::icon_only(Icon::Trash, l.get("app.remove_custom_lang_a11y"))).clicked() {
                        self.bridge.send(AppCommand::RemoveCustomLanguage);
                    }
                });
            }

            let mut load_clicked = false;
            let mut copy_clicked = false;
            theme::row(ui, 2, |ui, i, w| {
                if i == 0 {
                    load_clicked = ui.add(Btn::new(l.get("app.load_lang_file")).rows(2).width(w).height(50.0)).clicked();
                } else {
                    copy_clicked = ui.add(Btn::new(l.get("app.copy_lang_template")).rows(2).width(w).height(50.0)).clicked();
                }
            });
            if load_clicked {
                self.bridge.send(AppCommand::PickLanguageFile);
            }
            if copy_clicked {
                let tpl = if settings.language == LANG_EN { i18n::EN_TEMPLATE } else { i18n::DE_TEMPLATE };
                self.bridge.host.set_clipboard_text(tpl);
                self.bridge.send(AppCommand::ShowInfo(l.get("app.template_copied").to_owned()));
            }
            ui.label(theme::small(l.get("app.custom_lang_hint")));
        });
        if settings.language != before_lang {
            self.save_settings(ui.ctx(), settings);
        }
    }
}

/// Ein gefundener Drucker als Schaltfläche: Name, darunter Adresse und Zustand.
fn found_row(ui: &mut Ui, p: &FoundPrinter, width: f32) -> bool {
    let l = i18n::current();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 60.0), Sense::click());
    let name = if p.name.is_empty() { "Moonraker" } else { &p.name };
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("conn.found_a11y", name, p.host)));
    let fill = if resp.is_pointer_button_down_on() {
        theme::ACCENT_BG
    } else if resp.hovered() {
        theme::BUTTON
    } else {
        theme::SURFACE
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 11.0, fill);
    painter.rect_stroke(rect, 11.0, egui::Stroke::new(1.0_f32, theme::blend(theme::LINE, theme::ACCENT_TEXT, 0.5)), egui::StrokeKind::Inside);
    let state = match p.state.as_str() {
        _ if p.needs_key => l.get("conn.found_needs_key"),
        "ready" => l.get("conn.found_ready"),
        "startup" => l.get("conn.found_startup"),
        "shutdown" => l.get("conn.found_shutdown"),
        "error" => l.get("conn.found_error"),
        "disconnected" => l.get("conn.found_disconnected"),
        other => other,
    };
    let port = if p.port == 7125 { String::new() } else { format!(":{}", p.port) };
    let info = [format!("{}{port}", p.host), state.to_owned()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    let w = width - 28.0;
    let name = theme::layout_semibold(ui, name, 15.0, theme::TEXT, w, 1, Align::Min);
    let info = theme::layout(ui, &info, 12.5, theme::WEAK, w, 1, Align::Min);
    painter.galley(rect.min + vec2(14.0, 10.0), name, theme::TEXT);
    painter.galley(rect.min + vec2(14.0, 33.0), info, theme::WEAK);
    resp.clicked()
}

fn profile_row(ui: &mut Ui, p: &WgProfileSummary, width: f32, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 60.0), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, tr!("conn.profile_a11y", p.name)));
    let fill = if selected {
        theme::ACCENT_BG
    } else if resp.is_pointer_button_down_on() {
        theme::BUTTON
    } else if resp.hovered() {
        theme::SURFACE
    } else {
        theme::FIELD
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 11.0, fill);
    let line = if selected { theme::ACCENT_TEXT } else { theme::LINE };
    painter.rect_stroke(rect, 11.0, egui::Stroke::new(if selected { 1.25_f32 } else { 1.0_f32 }, line), egui::StrokeKind::Inside);
    let c = rect.left_center() + vec2(21.0, 0.0);
    if selected {
        painter.circle_filled(c, 10.0, theme::ACCENT);
        icons::paint(painter, Icon::Check, egui::Rect::from_center_size(c, vec2(13.0, 13.0)), egui::Color32::WHITE);
    } else {
        painter.circle_stroke(c, 9.5, egui::Stroke::new(1.5_f32, theme::LINE_STRONG));
    }
    let w = width - 52.0;
    let name = theme::layout_semibold(ui, &p.name, 15.0, theme::TEXT, w, 1, Align::Min);
    let info = [p.address.as_str(), p.endpoint.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    let info = theme::layout(ui, &info, 12.5, theme::WEAK, w, 1, Align::Min);
    painter.galley(rect.min + vec2(42.0, 10.0), name, theme::TEXT);
    painter.galley(rect.min + vec2(42.0, 33.0), info, theme::WEAK);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_logic() {
        let base = Settings::default();
        let mut s = State::new(&base);
        assert!(!s.dirty());
        // Leerer Host darf gespeichert werden (z. B. zum Moduswechsel oder Löschen einer alten IP)
        assert_eq!(s.settings(&base, &[]).unwrap().host, "");
        s.form.host = "10.0.0.5:8080".into();
        assert_eq!(s.settings(&base, &[]).unwrap().port, 8080);
        s.split_host();
        assert_eq!((s.form.host.as_str(), s.form.port.as_str()), ("10.0.0.5", "8080"));

        // Spiegeln im Webcam-Reiter darf beim Speichern nicht verloren gehen, offene Eingaben bleiben.
        let outside = Settings { webcam_flip_h: true, webcam_url: "/cam2".into(), ..base.clone() };
        s.follow(&outside);
        assert_eq!(s.form.host, "10.0.0.5");
        let saved = s.settings(&outside, &[]).unwrap();
        assert!(saved.webcam_flip_h);
        assert_eq!(saved.webcam_url, "/cam2");

        s.form.port = "0".into();
        assert!(s.settings(&base, &[]).is_err());
        s.form.port = "7125".into();
        s.form.mode = ConnectionMode::WireGuard;
        assert!(s.settings(&base, &[]).is_err());
        let one = [WgProfileSummary { name: "auto".into(), address: String::new(), endpoint: String::new() }];
        assert_eq!(s.settings(&base, &one).unwrap().wg_profile, "auto");
        assert!(s.settings(&Settings { wg_profile: "x".into(), ..base }, &[]).is_ok());
    }
}
