//! Reiter „Verbindung“: Druckeradresse, Zugangsweg, WireGuard-Profile.

use core_types::{
    AppCommand, ConnectionMode, Discovery, FoundPrinter, LinkState, Settings, TunnelState, WgCheckState, WgProfileSummary,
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
            None => fmt::parse_port(&self.form.port).ok_or("Der Port muss zwischen 1 und 65535 liegen (üblich ist 7125).")?,
        };
        let webcam_url = fmt::validate_webcam_url(&self.form.webcam_url)?;
        let api_key = self.form.api_key.trim().to_owned();
        if api_key.contains(|c: char| c.is_whitespace() || c.is_control() || !c.is_ascii()) {
            return Err("Der API-Schlüssel enthält unzulässige Zeichen.".to_owned());
        }
        let mut wg_profile = current.wg_profile.clone();
        if self.form.mode == ConnectionMode::WireGuard && wg_profile.is_empty() {
            if profiles.len() == 1 {
                wg_profile = profiles[0].name.clone();
            } else {
                return Err("Für den Tunnel bitte unten zuerst ein WireGuard-Profil anlegen und auswählen.".to_owned());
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
            }
            ui.add_space(8.0);
        });
    }

    fn link_card(&mut self, ui: &mut Ui) {
        theme::card(ui, "Verbindung", |ui| {
            let (text, color, bg) = match &self.snap.link {
                LinkState::Disconnected => ("Getrennt".to_owned(), theme::WEAK, theme::SURFACE),
                LinkState::Connecting => ("Verbindung wird aufgebaut …".to_owned(), theme::WARN, theme::WARN_BG),
                LinkState::Connected => ("Verbunden".to_owned(), theme::OK, theme::OK_BG),
                LinkState::Retrying { attempt, .. } => (format!("Unterbrochen, Versuch {attempt} läuft"), theme::WARN, theme::WARN_BG),
            };
            let show_wg = self.conn.form.mode == ConnectionMode::WireGuard
                || self.snap.settings.mode == ConnectionMode::WireGuard
                || self.snap.tunnel.state != TunnelState::Down;
            ui.horizontal_wrapped(|ui| {
                theme::pill(ui, &text, color, bg);
                if show_wg {
                    let (wt, wc, wbg) = match &self.snap.tunnel.state {
                        TunnelState::Down if self.snap.settings.mode == ConnectionMode::WireGuard && self.connected() => {
                            ("Direkt im Heim-WLAN", theme::OK, theme::OK_BG)
                        }
                        TunnelState::Down => ("WireGuard: Aus", theme::WEAK, theme::SURFACE),
                        TunnelState::Handshaking => ("WireGuard: Handshake …", theme::WARN, theme::WARN_BG),
                        TunnelState::Up => ("WireGuard: Aktiv", theme::OK, theme::OK_BG),
                        TunnelState::Failed(_) => ("WireGuard: Fehler", theme::DANGER_TEXT, theme::DANGER_BG),
                    };
                    theme::pill(ui, wt, wc, wbg);
                }
            });
            if let TunnelState::Failed(err) = &self.snap.tunnel.state {
                theme::hint(ui, err, theme::DANGER_TEXT);
            } else if self.snap.tunnel.state == TunnelState::Up {
                let t = &self.snap.tunnel;
                let info = if t.profile.is_empty() {
                    format!("Tunnel aktiv · {} ↓ / {} ↑", fmt::bytes(t.rx_bytes), fmt::bytes(t.tx_bytes))
                } else {
                    format!("Tunnel „{}“ aktiv · {} ↓ / {} ↑", t.profile, fmt::bytes(t.rx_bytes), fmt::bytes(t.tx_bytes))
                };
                ui.label(theme::small(info).color(theme::OK));
            }
            let s = &self.snap.settings;
            let has_host = !self.conn.form.host.trim().is_empty();
            let via_wg = self.conn.form.mode == ConnectionMode::WireGuard;
            let searching = self.snap.discovery == Discovery::Searching;
            if searching {
                let progress = match (&self.snap.tunnel.state, via_wg) {
                    (TunnelState::Handshaking, true) => "WireGuard-Tunnel wird aufgebaut …",
                    (TunnelState::Up, true) => "Tunnel steht – suche Drucker im Heimnetz …",
                    _ => "Suche nach Drucker …",
                };
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(18.0));
                    ui.label(RichText::new(progress).color(theme::ACCENT_TEXT));
                });
            } else if !has_host {
                let sub = if self.snap.tunnel.state == TunnelState::Up {
                    "WireGuard-Tunnel steht – Drucker suchen oder unten IP eintragen."
                } else if via_wg {
                    "Noch kein Drucker eingetragen – „Verbinden“ baut WireGuard auf und sucht den Drucker."
                } else {
                    "Noch kein Drucker eingetragen – „Verbinden“ sucht automatisch."
                };
                ui.label(RichText::new(sub).color(theme::WEAK));
            } else {
                let effective_host = if !s.host.trim().is_empty() { &s.host } else { self.conn.form.host.trim() };
                let via = match self.conn.form.mode {
                    ConnectionMode::Lan => "direkt im LAN".to_owned(),
                    ConnectionMode::WireGuard if s.wg_profile.is_empty() => "über WireGuard".to_owned(),
                    ConnectionMode::WireGuard => format!("über WireGuard-Profil „{}“", s.wg_profile),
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
                let label = if searching { "Suche Drucker …" } else { "Verbinden" };
                let standby_active = !has_host && self.snap.tunnel.state != TunnelState::Down;
                let mut connect_clicked = false;
                let mut disconnect_clicked = false;
                if standby_active {
                    theme::row(ui, 2, |ui, i, bw| {
                        if i == 0 {
                            disconnect_clicked = ui.add(Btn::new("Tunnel trennen").width(bw).height(50.0)).clicked();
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
                        disconnect = ui.add(Btn::new("Trennen").width(bw).height(50.0)).clicked();
                    } else {
                        reconnect = ui.add(Btn::new("Neu verbinden").primary().width(bw).height(50.0)).clicked();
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
            } else if ui.add(Btn::new("Trennen").width(w).height(50.0)).clicked() {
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
        theme::card(ui, "Drucker", |ui| {
            let before = self.conn.form.clone();
            ui.label(theme::small("Zugangsweg"));
            let modes = [(ConnectionMode::Lan, "Direkt (LAN)"), (ConnectionMode::WireGuard, "WireGuard (App-Tunnel)")];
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
                    self.kb.field(ui, Field::new("drucker-host", "IP-Adresse oder Name", &mut f.host, FieldKind::Host).hint("IP-Adresse eingeben"));
                });
                theme::column(ui, vec2(port_w, 0.0), |ui| {
                    self.kb.field(ui, Field::new("drucker-port", "Port", &mut f.port, FieldKind::Integer).hint("7125"));
                });
            });
            let f = &mut self.conn.form;
            self.kb.field(
                ui,
                Field::new("webcam-url", "Webcam-URL", &mut f.webcam_url, FieldKind::Url).hint("/webcam/?action=stream"),
            );
            self.kb.field(
                ui,
                Field::new("api-schluessel", "API-Schlüssel (meist nicht nötig)", &mut f.api_key, FieldKind::Text).password().hint("leer = keiner"),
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
                ui.label(theme::small("Änderungen sind noch nicht gespeichert."));
            }
            theme::row(ui, 2, |ui, i, w| {
                if i == 0 {
                    if ui.add_enabled(dirty, Btn::new("Verwerfen").width(w).height(50.0)).clicked() {
                        self.conn.form = self.conn.base.clone();
                        self.conn.error = None;
                        self.kb.close(ui.ctx());
                    }
                } else if ui.add_enabled(dirty, Btn::new("Speichern").primary().width(w).height(50.0)).clicked()
                    && self.save_form(ui)
                {
                    self.kb.close(ui.ctx());
                }
            });
        });
    }

    /// Suche im WLAN oder durch den WireGuard-Tunnel: Knopf, Verlauf und Treffer zum Antippen.
    fn find_printers(&mut self, ui: &mut Ui) {
        let searching = self.snap.discovery == Discovery::Searching;
        let via_wg = self.conn.form.mode == ConnectionMode::WireGuard;
        let has_host = !self.conn.form.host.trim().is_empty();
        let w = ui.available_width();
        let text = if searching {
            "Suche läuft …"
        } else if via_wg {
            "Drucker über WireGuard suchen"
        } else {
            "Drucker im WLAN suchen"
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
        let discovery = self.snap.discovery.clone();
        let w = ui.available_width();
        match discovery {
            Discovery::Idle | Discovery::Searching => {}
            Discovery::Failed(e) => theme::hint(ui, &e, theme::WARN),
            Discovery::Finished(found) if found.is_empty() => {
                let msg = if via_wg && self.snap.tunnel.state == TunnelState::Up {
                    "WireGuard-Tunnel steht, aber kein Drucker antwortet im Heimnetz. Ist der Drucker eingeschaltet? Unten kann die IP auch manuell eingetragen werden."
                } else if via_wg {
                    "Kein Drucker über WireGuard gefunden. Läuft der Drucker im Heimnetz und erlaubt das WireGuard-Profil den Zugriff?"
                } else {
                    "Kein Drucker gefunden. Ist er eingeschaltet und im selben WLAN wie dieses Gerät?"
                };
                theme::hint(ui, msg, theme::WARN);
            }
            Discovery::Finished(found) => {
                ui.label(theme::small("Gefunden – zum Übernehmen antippen"));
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
        let t = self.snap.tunnel.clone();
        theme::card(ui, "Tunnel-Status", |ui| {
            let (text, color, bg) = match &t.state {
                TunnelState::Down => ("Aus", theme::WEAK, theme::SURFACE),
                TunnelState::Handshaking => ("Handshake läuft …", theme::WARN, theme::WARN_BG),
                TunnelState::Up => ("Aktiv", theme::OK, theme::OK_BG),
                TunnelState::Failed(_) => ("Fehler", theme::DANGER_TEXT, theme::DANGER_BG),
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
            theme::stat(ui, ui.available_width(), "Endpunkt", &dash(&t.endpoint));
            theme::stat(
                ui,
                ui.available_width(),
                "Letzter Handshake",
                &t.handshake_age.map_or("noch keiner".to_owned(), |d| fmt::ago(d.as_secs_f64())),
            );
            ui.horizontal(|ui| {
                theme::stat(ui, w, "Empfangen", &fmt::bytes(t.rx_bytes));
                theme::stat(ui, w, "Gesendet", &fmt::bytes(t.tx_bytes));
            });
        });
    }

    fn profiles_card(&mut self, ui: &mut Ui) {
        let profiles = self.snap.profiles.clone();
        let settings = self.settings().clone();
        theme::card(ui, "WireGuard-Profile", |ui| {
            if profiles.is_empty() {
                theme::empty(ui, "Noch kein Profil vorhanden");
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
                    if ui.add(Btn::icon_only(Icon::Trash, format!("Profil {} löschen", p.name))).clicked() {
                        let in_use = selected && settings.mode == ConnectionMode::WireGuard;
                        let extra = if in_use { " Die Verbindung läuft darüber und geht dabei verloren." } else { "" };
                        self.confirm_danger(
                            ui.ctx(),
                            "Profil löschen?",
                            format!("„{}“ wird mit seinem Schlüssel dauerhaft vom Gerät entfernt.{extra}", p.name),
                            "Löschen",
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
                            ui.label(
                                RichText::new(format!("Prüfe WireGuard-Verbindung „{profile}“ …"))
                                    .color(theme::ACCENT_TEXT),
                            );
                        });
                    }
                    if ui.add(Btn::new("Prüfung abbrechen").width(w).height(48.0)).clicked() {
                        self.bridge.send(AppCommand::DisconnectWg);
                    }
                } else {
                    if ui
                        .add(Btn::new("WireGuard-Verbindung prüfen").icon(Icon::Link).primary().width(w).height(50.0))
                        .clicked()
                    {
                        self.kb.close(ui.ctx());
                        self.conn.copied_wg_error = None;
                        self.bridge.send(AppCommand::TestWgProfile(active_name.clone()));
                    }
                    if self.snap.link == LinkState::Disconnected
                        && self.snap.tunnel.state != TunnelState::Down
                        && ui.add(Btn::new("WireGuard trennen").width(w).height(46.0)).clicked()
                    {
                        self.bridge.send(AppCommand::DisconnectWg);
                    }
                }
                match check {
                    WgCheckState::Idle | WgCheckState::Testing { .. } => {}
                    WgCheckState::Ok { profile, endpoint, rtt_ms } if profile == active_name => {
                        let ep = if endpoint.is_empty() { "Server".to_owned() } else { endpoint };
                        theme::hint(
                            ui,
                            &format!(
                                "WireGuard-Verbindung „{profile}“ steht! Handshake mit {ep} erfolgreich ({rtt_ms} ms)."
                            ),
                            theme::OK,
                        );
                    }
                    WgCheckState::Failed { profile, error } if profile == active_name => {
                        theme::hint(ui, &error, theme::DANGER_TEXT);
                        let copied = self.conn.copied_wg_error.as_deref() == Some(error.as_str());
                        let label = if copied { "Fehler kopiert" } else { "Fehlertext kopieren" };
                        if ui.add(Btn::new(label).width(w).height(46.0)).clicked() {
                            self.bridge.host.set_clipboard_text(&error);
                            self.conn.copied_wg_error = Some(error);
                        }
                    }
                    WgCheckState::Ok { .. } | WgCheckState::Failed { .. } => {}
                }
            }
            ui.label(theme::small("Profil hinzufügen"));
            let w = ui.available_width();
            if self.bridge.host.has_camera()
                && ui.add(Btn::new("QR-Code scannen").icon(Icon::Camera).primary().width(w)).clicked()
            {
                self.open_scan(ui.ctx());
            }
            // Drei Tasten nebeneinander nur, wenn jede Beschriftung ganz hineinpasst; sonst „Text einfügen“ darunter.
            let labels = ["QR-Bild öffnen", "Datei öffnen", "Text einfügen"];
            let need = labels
                .iter()
                .map(|l| theme::layout(ui, l, 15.5, theme::TEXT, f32::INFINITY, 1, Align::Center).size().x + 24.0)
                .fold(0.0, f32::max);
            let per_row = if 3.0 * need + 2.0 * GAP <= w { 3 } else { 2 };
            let mut tapped = None;
            for chunk in labels.chunks(per_row) {
                theme::row(ui, chunk.len(), |ui, i, w| {
                    if ui.add(Btn::new(chunk[i]).width(w)).clicked() {
                        tapped = Some(chunk[i]);
                    }
                });
            }
            match tapped {
                Some("QR-Bild öffnen") => self.bridge.send(AppCommand::PickWgImage),
                Some("Datei öffnen") => self.bridge.send(AppCommand::PickWgFile),
                Some(_) => self.open_wg_text(ui.ctx()),
                None => {}
            }
        });
    }

    fn printer_card(&mut self, ui: &mut Ui) {
        let t = self.snap.telemetry.clone();
        theme::card(ui, "Klipper", |ui| {
            let version = if t.software_version.is_empty() { "–" } else { &t.software_version };
            theme::stat(ui, ui.available_width(), "Version", version);
            self.restart_buttons(ui);
        });
    }
}

/// Ein gefundener Drucker als Schaltfläche: Name, darunter Adresse und Zustand.
fn found_row(ui: &mut Ui, p: &FoundPrinter, width: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 60.0), Sense::click());
    let name = if p.name.is_empty() { "Moonraker" } else { &p.name };
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Drucker {name} {}", p.host)));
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
        _ if p.needs_key => "API-Schlüssel nötig",
        "ready" => "bereit",
        "startup" => "startet",
        "shutdown" => "abgeschaltet",
        "error" => "Fehler",
        "disconnected" => "Klipper läuft nicht",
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
    resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, selected, format!("Profil {}", p.name)));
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
