//! Dialoge: Rückfragen, Solltemperatur, Makro-Parameter, WireGuard-Import und QR-Scan.

use core_types::{
    i18n, tr, AppCommand, LinkState, MacroInfo, PrinterCommand, ScanState, WgProfileSummary, MAX_BED_TEMP, MAX_EXTRUDER_TEMP,
};
use egui::{text_edit::TextEditState, vec2, Context, Id, Order, Rect, RichText, Ui};

use crate::app::PrinterApp;
use crate::keyboard::{Field, FieldKind};
use crate::theme::{self, Btn};
use crate::{fmt, webcam};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaterKind {
    Extruder,
    Bed,
}

impl HeaterKind {
    pub fn name(self) -> String {
        match self {
            Self::Extruder => tr!("temp.extruder"),
            Self::Bed => tr!("temp.bed"),
        }
    }
    fn max(self) -> f64 {
        match self {
            Self::Extruder => MAX_EXTRUDER_TEMP,
            Self::Bed => MAX_BED_TEMP,
        }
    }
    fn command(self, t: f64) -> PrinterCommand {
        match self {
            Self::Extruder => PrinterCommand::SetExtruderTemp(t),
            Self::Bed => PrinterCommand::SetBedTemp(t),
        }
    }
}

/// Voraussetzung, die beim Bestätigen noch gelten muss; der Druckerzustand kann sich bei offenem Dialog ändern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guard {
    None,
    Connected,
    Ready,
    /// Druckbereit und kein Auftrag aktiv
    Idle,
    JobActive,
}

pub struct Confirm {
    pub title: String,
    pub text: String,
    pub button: String,
    pub cancel: String,
    pub danger: bool,
    pub guard: Guard,
    pub commands: Vec<AppCommand>,
}

pub struct MacroForm {
    pub info: MacroInfo,
    /// Eingaben in der Reihenfolge von `info.params`
    pub values: Vec<String>,
}

pub struct WgText {
    /// Je Dialog neu, damit egui keinen Verlauf mit altem Schlüssel wiederherstellen kann.
    serial: u64,
    name: String,
    text: String,
    error: Option<String>,
}

pub struct Scan {
    /// Die Engine hat den Scan schon einmal als laufend gemeldet.
    seen_active: bool,
    preview: webcam::FrameTexture,
}

pub enum Dialog {
    Confirm(Confirm),
    Temp { heater: HeaterKind, text: String, error: Option<String>, fresh: bool },
    Macro(MacroForm),
    WgText(WgText),
    Scan(Scan),
}

enum Act {
    Keep,
    Close,
    Send(Vec<AppCommand>),
}

impl PrinterApp {
    pub(crate) fn open(&mut self, ctx: &Context, dialog: Dialog) {
        self.close_dialog(ctx);
        self.dialog = Some(dialog);
        ctx.request_repaint();
    }

    pub(crate) fn confirm(&mut self, ctx: &Context, title: &str, text: String, button: &str, guard: Guard, commands: Vec<AppCommand>) {
        self.open(
            ctx,
            Dialog::Confirm(Confirm {
                title: title.to_owned(),
                text,
                button: button.to_owned(),
                cancel: tr!("dlg.back"),
                danger: false,
                guard,
                commands,
            }),
        );
    }

    pub(crate) fn confirm_danger(
        &mut self,
        ctx: &Context,
        title: &str,
        text: String,
        button: &str,
        guard: Guard,
        commands: Vec<AppCommand>,
    ) {
        self.confirm(ctx, title, text, button, guard, commands);
        if let Some(Dialog::Confirm(c)) = &mut self.dialog {
            c.danger = true;
        }
    }

    pub(crate) fn open_temp(&mut self, ctx: &Context, heater: HeaterKind, target: f64) {
        let text = if target > 0.0 { fmt::num_short(target, 1) } else { String::new() };
        self.open(ctx, Dialog::Temp { heater, text, error: None, fresh: true });
    }

    pub(crate) fn open_macro(&mut self, ctx: &Context, info: MacroInfo) {
        let values = info.params.iter().map(|(_, d)| d.clone().unwrap_or_default()).collect();
        self.open(ctx, Dialog::Macro(MacroForm { info, values }));
    }

    pub(crate) fn open_wg_text(&mut self, ctx: &Context) {
        self.conn.wg_serial += 1;
        let name = free_name(&self.snap.profiles);
        self.open(ctx, Dialog::WgText(WgText { serial: self.conn.wg_serial, name, text: String::new(), error: None }));
    }

    pub(crate) fn open_scan(&mut self, ctx: &Context) {
        self.open(ctx, Dialog::Scan(Scan { seen_active: false, preview: webcam::FrameTexture::new("qr-vorschau") }));
        self.bridge.send(AppCommand::StartCameraScan);
    }

    /// Schließt den Dialog und räumt auf, was nicht liegen bleiben darf (Kamera, Schlüsseltext).
    pub(crate) fn close_dialog(&mut self, ctx: &Context) {
        let Some(dialog) = self.dialog.take() else { return };
        self.kb.close(ctx);
        theme::forget_dialog(ctx, "dialog");
        match dialog {
            Dialog::Scan(_) if *self.scan_state() != ScanState::Idle => self.bridge.send(AppCommand::StopCameraScan),
            Dialog::Scan(scan) if !scan.seen_active => self.bridge.send(AppCommand::StopCameraScan),
            Dialog::WgText(w) => ctx.data_mut(|d| d.remove::<TextEditState>(wg_text_id(w.serial))),
            _ => {}
        }
        ctx.request_repaint();
    }

    fn guard_ok(&self, guard: Guard) -> bool {
        match guard {
            Guard::None => true,
            Guard::Connected => self.connected(),
            Guard::Ready => self.ready(),
            Guard::Idle => self.ready() && !self.job_active(),
            Guard::JobActive => self.ready() && self.job_active(),
        }
    }

    pub(crate) fn show_dialog(&mut self, ctx: &Context, area: (Rect, Rect)) {
        // Ausgeliehen, damit der Dialog auf die übrigen Felder der App zugreifen kann.
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut act = Act::Keep;
        // Querformat mit Tastatur: wenig Höhe, dafür Breite
        let flat = area.1.height() < 240.0;
        let low = area.1.height() < 420.0 && matches!(dialog, Dialog::Macro(_));
        let width = if flat || low || matches!(dialog, Dialog::Scan(_) | Dialog::WgText(_)) { 620.0 } else { 440.0 };
        let outside = theme::dialog(ctx, "dialog", area, Order::Middle, width, |ui| {
            act = match &mut dialog {
                Dialog::Confirm(c) => self.confirm_ui(ui, c),
                Dialog::Temp { heater, text, error, fresh } => self.temp_ui(ui, flat, *heater, text, error, fresh),
                Dialog::Macro(m) => self.macro_ui(ui, m),
                Dialog::WgText(w) => self.wg_text_ui(ui, w),
                Dialog::Scan(s) => self.scan_ui(ui, s, area.1),
            };
        });
        // Eingaben nicht durch einen Tipp daneben verlieren.
        if outside && matches!(dialog, Dialog::Confirm(_)) {
            act = Act::Close;
        }
        self.dialog = Some(dialog);
        match act {
            Act::Keep => {}
            Act::Close => self.close_dialog(ctx),
            Act::Send(commands) => {
                self.close_dialog(ctx);
                for c in commands {
                    self.bridge.send(c);
                }
            }
        }
    }

    fn confirm_ui(&mut self, ui: &mut Ui, c: &Confirm) -> Act {
        let l = i18n::current();
        title(ui, &c.title);
        ui.label(RichText::new(&c.text).color(theme::WEAK));
        let allowed = self.guard_ok(c.guard);
        if !allowed {
            let why = match c.guard {
                Guard::Idle if self.ready() => l.get("dlg.guard_job_running"),
                Guard::JobActive if self.ready() => l.get("dlg.guard_job_ended"),
                _ if !self.connected() => l.get("dlg.guard_disconnected"),
                _ => l.get("dlg.guard_not_ready"),
            };
            theme::hint(ui, why, theme::WARN);
        }
        ui.add_space(4.0);
        let mut act = Act::Keep;
        theme::row(ui, 2, |ui, i, w| {
            if i == 0 {
                if ui.add(Btn::new(&c.cancel).width(w).height(54.0)).clicked() {
                    act = Act::Close;
                }
            } else {
                let b = Btn::new(&c.button).width(w).height(54.0).rows(2);
                let b = if c.danger { b.danger() } else { b.primary() };
                if ui.add_enabled(allowed, b).clicked() {
                    act = Act::Send(c.commands.clone());
                }
            }
        });
        act
    }

    fn temp_ui(
        &mut self,
        ui: &mut Ui,
        flat: bool,
        heater: HeaterKind,
        text: &mut String,
        error: &mut Option<String>,
        fresh: &mut bool,
    ) -> Act {
        let l = i18n::current();
        let heater_name = heater.name();
        if !flat {
            title(ui, &tr!("dlg.temp_title", heater_name));
        }
        let id = Id::unique("soll-temperatur");
        let name = if flat { format!("{heater_name}: ") } else { String::new() };
        let label = tr!("dlg.temp_range", name, fmt::num(heater.max(), 0));
        let ready = self.ready();
        let mut pressed = None;
        let field = Field::new("soll-temperatur", &label, text, FieldKind::Decimal).hint(l.get("dlg.temp_hint"));
        let resp = if flat {
            // Feld und Tasten nebeneinander, darunter ist kein Platz
            ui.horizontal(|ui| {
                let left = ui.available_width() * 0.4;
                let resp = theme::column(ui, vec2(left, 0.0), |ui| self.kb.field(ui, field));
                let right = ui.available_width();
                theme::column(ui, vec2(right, 0.0), |ui| {
                    ui.add_space(resp.rect.center().y - ui.cursor().top() - 25.0);
                    pressed = temp_buttons(ui, ready);
                });
                resp
            })
            .inner
        } else {
            self.kb.field(ui, field)
        };
        if *fresh {
            *fresh = false;
            // Alten Wert markieren: die erste Ziffer ersetzt ihn.
            let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(text.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
            state.store(ui.ctx(), id);
            self.kb.focus(ui.ctx(), id);
        }
        if resp.changed() {
            *error = None;
        }
        if let Some(e) = error {
            theme::hint(ui, e, theme::DANGER_TEXT);
        }
        let mut act = Act::Keep;
        let mut submit = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if !ready {
            theme::hint(ui, l.get("dlg.printer_not_ready"), theme::WARN);
        }
        if !flat {
            pressed = temp_buttons(ui, ready);
        }
        match pressed {
            Some(0) => act = Act::Close,
            Some(1) => act = Act::Send(vec![AppCommand::Printer(heater.command(0.0))]),
            Some(_) => submit = true,
            None => {}
        }
        if submit && ready {
            match fmt::parse_num(text).filter(|t| (0.0..=heater.max()).contains(t)) {
                Some(t) => act = Act::Send(vec![AppCommand::Printer(heater.command(t))]),
                None => {
                    *error = Some(tr!("dlg.temp_err_range", fmt::num(heater.max(), 0)));
                    // Gleich weitertippen lassen
                    self.kb.focus(ui.ctx(), id);
                }
            }
        }
        act
    }

    fn macro_ui(&mut self, ui: &mut Ui, m: &mut MacroForm) -> Act {
        let l = i18n::current();
        title(ui, &m.info.name);
        if !m.info.description.is_empty() {
            ui.label(RichText::new(&m.info.description).color(theme::WEAK));
        }
        if self.job_active() {
            theme::hint(ui, l.get("con.run_macro_body"), theme::WARN);
        }
        let per_row = if ui.available_width() > 480.0 { 2 } else { 1 };
        for (line, values) in m.values.chunks_mut(per_row).enumerate() {
            let w = ((ui.available_width() - theme::GAP * (per_row as f32 - 1.0)) / per_row as f32).max(40.0);
            ui.horizontal_top(|ui| {
                for (i, value) in values.iter_mut().enumerate() {
                    let index = line * per_row + i;
                    let Some((name, default)) = m.info.params.get(index) else { continue };
                    let hint = if default.is_some() { "" } else { l.get("dlg.macro_no_default") };
                    let field = Field::new(("makro", index), name, value, FieldKind::Gcode).hint(hint);
                    theme::column(ui, vec2(w, 0.0), |ui| self.kb.field(ui, field));
                }
            });
        }
        let params = macro_params(&m.info, &m.values);
        let mut line = m.info.name.clone();
        if let Ok(p) = &params {
            if !p.is_empty() {
                line.push(' ');
                line.push_str(p);
            }
        }
        match &params {
            Ok(_) => {
                egui::Frame::new()
                    .fill(theme::FIELD)
                    .stroke(egui::Stroke::new(1.0_f32, theme::LINE))
                    .corner_radius(9)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(line).monospace().color(theme::ACCENT_TEXT));
                    });
            }
            Err(e) => theme::hint(ui, e, theme::DANGER_TEXT),
        }
        let mut act = Act::Keep;
        let ok = self.ready() && params.is_ok();
        if !self.ready() {
            theme::hint(ui, l.get("dlg.printer_not_ready"), theme::WARN);
        }
        theme::row(ui, 2, |ui, i, w| {
            if i == 0 {
                if ui.add(Btn::new(l.get("dlg.back")).width(w).height(54.0)).clicked() {
                    act = Act::Close;
                }
            } else if ui.add_enabled(ok, Btn::new(l.get("con.run_btn")).primary().width(w).height(54.0)).clicked() {
                let params = params.clone().unwrap_or_default();
                act = Act::Send(vec![AppCommand::Printer(PrinterCommand::RunMacro { name: m.info.name.clone(), params })]);
            }
        });
        act
    }

    fn wg_text_ui(&mut self, ui: &mut Ui, w: &mut WgText) -> Act {
        let l = i18n::current();
        title(ui, l.get("dlg.wg_title"));
        self.kb.field(ui, Field::new("wg-name", l.get("dlg.wg_profile_name"), &mut w.name, FieldKind::Text));
        if self.snap.profiles.iter().any(|p| p.name == w.name.trim()) {
            theme::hint(ui, l.get("dlg.wg_name_exists"), theme::WARN);
        }
        let mut act = Act::Keep;
        let id = wg_text_id(w.serial);
        let mut field = Field::new("wg-text", l.get("dlg.wg_conf_content"), &mut w.text, FieldKind::Multiline)
            .hint("[Interface]\nPrivateKey = …\n[Peer]\nPublicKey = …");
        field.id = id;
        if self.kb.field(ui, field).changed() {
            w.error = None;
        }
        let mut error = w.error.take();
        let wide = ui.available_width() > 480.0;
        if let (true, Some(e)) = (wide, &error) {
            theme::hint(ui, e, theme::DANGER_TEXT);
        }
        let mut button = |app: &mut Self, ui: &mut Ui, i: usize, width: f32| match i {
            0 => {
                if ui.add(Btn::new(l.get("dlg.wg_from_clipboard")).width(width).rows(2).height(50.0)).clicked() {
                    match app.bridge.host.clipboard_text().filter(|t| !t.trim().is_empty()) {
                        Some(t) => {
                            w.text = t.replace("\r\n", "\n");
                            error = None;
                        }
                        None => error = Some(l.get("dlg.wg_clipboard_empty").to_owned()),
                    }
                }
            }
            1 => {
                if ui.add_enabled(!w.text.is_empty(), Btn::new(l.get("dlg.wg_clear")).width(width).height(50.0)).clicked() {
                    w.text.clear();
                    error = None;
                }
            }
            2 => {
                if ui.add(Btn::new(l.get("dlg.cancel")).width(width).height(50.0)).clicked() {
                    act = Act::Close;
                }
            }
            _ => {
                if ui.add(Btn::new(l.get("dlg.wg_import")).primary().width(width).height(50.0)).clicked() {
                    match check_conf(&w.name, &w.text) {
                        Ok(()) => {
                            let text = std::mem::take(&mut w.text);
                            act = Act::Send(vec![AppCommand::ImportWgText { name: w.name.trim().to_owned(), text }]);
                        }
                        Err(e) => error = Some(e),
                    }
                }
            }
        };
        if wide {
            theme::row(ui, 4, |ui, i, width| button(self, ui, i, width));
        } else {
            theme::row(ui, 2, |ui, i, width| button(self, ui, i, width));
            theme::row(ui, 2, |ui, i, width| button(self, ui, i + 2, width));
        }
        if let (false, Some(e)) = (wide, &error) {
            theme::hint(ui, e, theme::DANGER_TEXT);
        }
        w.error = error;
        act
    }

    fn scan_ui(&mut self, ui: &mut Ui, s: &mut Scan, area: Rect) -> Act {
        let l = i18n::current();
        title(ui, l.get("dlg.scan_title"));
        let state = self.scan_state().clone();
        if state != ScanState::Idle {
            s.seen_active = true;
        } else if s.seen_active {
            // Fertig: das Ergebnis meldet die Engine als Hinweis.
            return Act::Close;
        }
        if self.bridge.scan_preview.has_changed().unwrap_or(false) || s.preview.is_empty() {
            let frame = self.bridge.scan_preview.borrow_and_update().clone();
            if state == ScanState::Scanning {
                s.preview.update(ui.ctx(), frame.as_deref());
            }
        }
        let text = match &state {
            ScanState::Idle => l.get("dlg.scan_starting"),
            ScanState::WaitingForPermission => l.get("dlg.scan_permission"),
            ScanState::Scanning => l.get("dlg.scan_aim"),
            ScanState::Failed(_) => l.get("dlg.scan_failed"),
        };
        ui.label(RichText::new(text).color(theme::WEAK));
        if let ScanState::Failed(e) = &state {
            theme::hint(ui, e, theme::DANGER_TEXT);
        } else {
            let aspect = if s.preview.is_empty() { 0.75 } else { s.preview.aspect() };
            let around = if ui.available_width() > 420.0 { 175.0 } else { 210.0 };
            let h = (area.height() - around).clamp(90.0, 480.0).min(ui.available_width() * aspect);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::hover());
            ui.painter().rect_filled(rect, 12.0, egui::Color32::BLACK);
            if state == ScanState::Scanning && s.preview.paint(ui, rect.shrink(1.0), false, false) {
                let side = rect.width().min(rect.height()) * 0.66;
                let aim = Rect::from_center_size(rect.center(), vec2(side, side));
                let arm = (side * 0.2).clamp(14.0, 32.0);
                let stroke = egui::Stroke::new(3.0_f32, theme::ACCENT_TEXT);
                let p = ui.painter();
                for (corner, dx, dy) in [
                    (aim.left_top(), 1.0, 1.0),
                    (aim.right_top(), -1.0, 1.0),
                    (aim.left_bottom(), 1.0, -1.0),
                    (aim.right_bottom(), -1.0, -1.0),
                ] {
                    p.line_segment([corner, corner + vec2(dx * arm, 0.0)], stroke);
                    p.line_segment([corner, corner + vec2(0.0, dy * arm)], stroke);
                }
            } else {
                theme::place(ui, Rect::from_center_size(rect.center(), vec2(34.0, 34.0)), |ui| ui.add(egui::Spinner::new().size(34.0)));
            }
            ui.painter().rect_stroke(rect, 12.0, egui::Stroke::new(1.0_f32, theme::LINE), egui::StrokeKind::Inside);
        }
        let mut act = Act::Keep;
        let failed = matches!(state, ScanState::Failed(_));
        theme::row(ui, if failed { 2 } else { 1 }, |ui, i, w| {
            if i == 0 {
                if ui.add(Btn::new(l.get("dlg.cancel")).width(w).height(50.0)).clicked() {
                    act = Act::Close;
                }
            } else if ui.add(Btn::new(l.get("dlg.scan_retry")).primary().width(w).height(50.0)).clicked() {
                self.bridge.send(AppCommand::StartCameraScan);
                s.seen_active = false;
            }
        });
        act
    }

    pub(crate) fn link_error(&self) -> Option<&str> {
        match &self.snap.link {
            LinkState::Retrying { error, .. } => Some(error),
            _ => None,
        }
    }
}

/// Tasten „Zurück“, „Aus“ und „Setzen“; liefert die Nummer der gedrückten.
fn temp_buttons(ui: &mut Ui, ready: bool) -> Option<usize> {
    let l = i18n::current();
    let mut pressed = None;
    theme::row(ui, 3, |ui, i, w| {
        let button = match i {
            0 => Btn::new(l.get("dlg.back")),
            1 => Btn::new(l.get("dlg.temp_off")),
            _ => Btn::new(l.get("dlg.temp_set")).primary(),
        };
        if ui.add_enabled(ready || i == 0, button.width(w).height(50.0)).clicked() {
            pressed = Some(i);
        }
    });
    pressed
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(theme::bold(text, 18.5));
}

fn wg_text_id(serial: u64) -> Id {
    Id::unique(("wg-text", serial))
}

fn free_name(profiles: &[WgProfileSummary]) -> String {
    (1..).map(|i| format!("Tunnel {i}")).find(|n| profiles.iter().all(|p| p.name != *n)).unwrap_or_default()
}

/// Grobe Prüfung vor dem Absenden, damit ein offensichtlich falscher Text nicht verloren geht.
fn check_conf(name: &str, text: &str) -> Result<(), String> {
    let lower = text.to_ascii_lowercase();
    if name.trim().is_empty() {
        Err(tr!("dlg.wg_err_no_name"))
    } else if text.trim().is_empty() {
        Err(tr!("dlg.wg_err_no_text"))
    } else if !lower.contains("[interface]") || !lower.contains("privatekey") {
        Err(tr!("dlg.wg_err_no_interface"))
    } else if !lower.contains("[peer]") || !lower.contains("publickey") {
        Err(tr!("dlg.wg_err_no_peer"))
    } else {
        Ok(())
    }
}

/// `NAME=Wert`-Liste; unveränderte Vorgaben bleiben weg, weil sie im Makro auch Ausdrücke sein können.
fn macro_params(info: &MacroInfo, values: &[String]) -> Result<String, String> {
    let mut out = Vec::new();
    for ((name, default), value) in info.params.iter().zip(values) {
        let v = value.trim();
        if v.is_empty() || default.as_deref().map(str::trim) == Some(v) {
            continue;
        }
        if v.contains(['"', '\n', ';', '#']) {
            return Err(tr!("dlg.macro_bad_chars", name));
        }
        if v.contains(char::is_whitespace) || v.contains('\'') {
            out.push(format!("{name}=\"{v}\""));
        } else {
            out.push(format!("{name}={v}"));
        }
    }
    Ok(out.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params() {
        let info = MacroInfo {
            name: "M".into(),
            description: String::new(),
            params: vec![
                ("BED".into(), Some("60".into())),
                ("MATERIAL".into(), None),
                ("NAME".into(), Some("x".into())),
            ],
        };
        let p = |a: &str, b: &str, c: &str| macro_params(&info, &[a.into(), b.into(), c.into()]);
        assert_eq!(p("60", "", "x").unwrap(), "");
        assert_eq!(p("70", "PLA", "").unwrap(), "BED=70 MATERIAL=PLA");
        assert_eq!(p("60", "PLA Silk", "x").unwrap(), "MATERIAL=\"PLA Silk\"");
        assert!(p("60", "a\"b", "x").is_err());
    }

    #[test]
    fn conf_check() {
        assert!(check_conf("a", "[Interface]\nPrivateKey=x\n[Peer]\nPublicKey=y").is_ok());
        assert!(check_conf(" ", "[Interface]\nPrivateKey=x\n[Peer]\nPublicKey=y").is_err());
        assert!(check_conf("a", "").is_err());
        assert!(check_conf("a", "[Interface]\nPrivateKey=x").is_err());
    }
}
