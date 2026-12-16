//! Reiter „Dashboard“: Auftrag, Temperaturen, Toolhead, Regler.

use core_types::{i18n, tr, AppCommand, Axis, KlippyState, LinkState, PrintState, PrinterCommand, TEMP_PRESETS};
use egui::{vec2, Align, Color32, RichText, Ui};

use crate::app::{PrinterApp, Tab};
use crate::dialogs::{Guard, HeaterKind};
use crate::icons::Icon;
use crate::slider::{Slider, Spec};
use crate::theme::{self, Btn, GAP};
use crate::{chart, fmt};

pub struct State {
    step: f64,
    speed: Slider,
    flow: Slider,
    fan: Slider,
}

impl Default for State {
    fn default() -> Self {
        Self { step: 10.0, speed: Slider::default(), flow: Slider::default(), fan: Slider::default() }
    }
}

impl PrinterApp {
    pub(crate) fn dashboard(&mut self, ui: &mut Ui) {
        theme::scroll().id_salt("dashboard").auto_shrink(false).show(ui, |ui| {
            ui.add_space(8.0);
            self.state_cards(ui);
            let w = ui.available_width();
            if w >= 1050.0 {
                ui.columns(3, |c| {
                    self.job_card(&mut c[0]);
                    self.factors_card(&mut c[0]);
                    self.temps_card(&mut c[1]);
                    self.toolhead_card(&mut c[2]);
                });
            } else if w >= 640.0 {
                ui.columns(2, |c| {
                    self.job_card(&mut c[0]);
                    self.temps_card(&mut c[0]);
                    self.toolhead_card(&mut c[1]);
                    self.factors_card(&mut c[1]);
                });
            } else {
                self.job_card(ui);
                self.temps_card(ui);
                self.toolhead_card(ui);
                self.factors_card(ui);
            }
            ui.add_space(8.0);
        });
    }

    /// Verbindungs- und Klipper-Probleme stehen immer ganz oben.
    fn state_cards(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        match &self.snap.link {
            LinkState::Connected => self.klippy_card(ui),
            LinkState::Connecting => {
                theme::card(ui, "", |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(22.0));
                        ui.label(l.get("dash.connecting"));
                    });
                });
            }
            link => {
                let no_host = self.snap.settings.host.trim().is_empty() && matches!(link, LinkState::Disconnected);
                let (title, text) = match link {
                    LinkState::Retrying { attempt, error } => (tr!("dash.retrying_title", attempt), error.clone()),
                    _ if no_host => (l.get("dash.no_printer_title").to_owned(), l.get("dash.no_printer_body").to_owned()),
                    _ => (l.get("dash.disconnected_title").to_owned(), l.get("dash.disconnected_body").to_owned()),
                };
                let retrying = matches!(link, LinkState::Retrying { .. });
                let mut go = false;
                let mut connect = false;
                let stale = self.snap.telemetry.klippy != KlippyState::Unknown;
                theme::card_colored(ui, &title, theme::WARN, theme::WARN, |ui| {
                    ui.label(text);
                    if stale {
                        ui.label(theme::small(l.get("dash.last_known_state")));
                    }
                    if no_host {
                        theme::row(ui, 2, |ui, i, w| {
                            if i == 0 {
                                go = ui.add(Btn::new(l.get("dash.btn_settings")).width(w)).clicked();
                            } else {
                                connect = ui.add(Btn::new(l.get("dash.btn_find_connect")).primary().rows(2).width(w)).clicked();
                            }
                        });
                    } else {
                        theme::row(ui, 2, |ui, i, w| {
                            if i == 0 {
                                go = ui.add(Btn::new(l.get("dash.btn_settings")).width(w)).clicked();
                            } else {
                                let label = if retrying { l.get("dash.btn_retry_now") } else { l.get("dash.btn_connect") };
                                connect = ui.add(Btn::new(label).primary().width(w)).clicked();
                            }
                        });
                    }
                });
                if go {
                    self.go(Tab::Connection);
                }
                if connect {
                    self.bridge.send(AppCommand::Connect);
                }
            }
        }
    }

    fn klippy_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.telemetry.clone();
        let msg = fmt::reflow(&t.klippy_message);
        let (title, line, fallback, restart) = match t.klippy {
            KlippyState::Ready | KlippyState::Unknown => return,
            KlippyState::Startup => (l.get("klippy.startup_title"), theme::WARN, l.get("klippy.startup_body"), false),
            KlippyState::Disconnected => (
                l.get("klippy.unreachable_title"),
                theme::DANGER_TEXT,
                l.get("klippy.unreachable_body"),
                false,
            ),
            KlippyState::Shutdown => (l.get("klippy.shutdown_title"), theme::DANGER_TEXT, l.get("klippy.no_reason"), true),
            KlippyState::Error => (l.get("klippy.error_title"), theme::DANGER_TEXT, l.get("klippy.no_reason"), true),
        };
        theme::card_colored(ui, title, line, line, |ui| {
            let text = if msg.is_empty() { fallback } else { &msg };
            // Konfigurationsfehler können viele Zeilen haben.
            theme::scroll().id_salt("klippy-text").max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.label(text);
            });
            if restart {
                self.restart_buttons(ui);
            }
        });
    }

    /// Neustart-Tasten; bei aktivem Auftrag mit Rückfrage.
    pub(crate) fn restart_buttons(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let enabled = self.connected();
        let mut chosen = None;
        let items = [
            (l.get("klippy.firmware_restart"), PrinterCommand::FirmwareRestart),
            (l.get("klippy.klipper_restart"), PrinterCommand::KlipperRestart),
        ];
        theme::row(ui, 2, |ui, i, w| {
            if ui.add_enabled(enabled, Btn::new(items[i].0).width(w).rows(2).height(50.0)).clicked() {
                chosen = Some((items[i].0.to_owned(), items[i].1.clone()));
            }
        });
        if let Some((label, command)) = chosen {
            let command = AppCommand::Printer(command);
            if self.job_active() {
                self.confirm_danger(
                    ui.ctx(),
                    &format!("{label}?"),
                    l.get("klippy.restart_confirm_body").to_owned(),
                    l.get("klippy.restart_confirm_btn"),
                    Guard::Connected,
                    vec![command],
                );
            } else {
                self.bridge.send(command);
            }
        }
    }

    // ───────────── Druckauftrag ─────────────

    fn job_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.telemetry.clone();
        let job = &t.job;
        let ready = self.ready();
        theme::card(ui, l.get("job.card_title"), |ui| {
            if !t.display_message.is_empty() {
                ui.label(RichText::new(&t.display_message).color(theme::ACCENT_TEXT));
            }
            if job.filename.is_empty() && !job.state.is_active() {
                theme::empty(ui, l.get("job.empty"));
                let w = ui.available_width();
                if ui.add(Btn::new(l.get("job.select_file")).icon(Icon::Files).width(w)).clicked() {
                    self.go(Tab::Files);
                }
                return;
            }
            // Nach einer Klipper-Abschaltung meldet Moonraker den Auftrag noch als laufend.
            let halted = job.state.is_active() && matches!(t.klippy, KlippyState::Shutdown | KlippyState::Error);
            let (state, color, pill_bg) = match job.state {
                _ if halted => (l.get("job.state_halted"), theme::DANGER_TEXT, theme::DANGER_BG),
                PrintState::Standby => (l.get("job.state_standby"), theme::WEAK, theme::SURFACE),
                PrintState::Printing => (l.get("job.state_printing"), theme::OK, theme::OK_BG),
                PrintState::Paused => (l.get("job.state_paused"), theme::WARN, theme::WARN_BG),
                PrintState::Complete => (l.get("job.state_complete"), theme::OK, theme::OK_BG),
                PrintState::Cancelled => (l.get("job.state_cancelled"), theme::WARN, theme::WARN_BG),
                PrintState::Error => (l.get("job.state_error"), theme::DANGER_TEXT, theme::DANGER_BG),
            };
            let name = if job.filename.is_empty() { l.get("job.no_filename") } else { &job.filename };
            let galley = theme::layout_semibold(ui, name, 15.0, theme::TEXT, ui.available_width(), 3, Align::Min);
            ui.label(galley);
            let fraction = if job.state == PrintState::Complete { 1.0 } else { job.progress.clamp(0.0, 1.0) };
            ui.horizontal(|ui| {
                theme::pill(ui, state, color, pill_bg);
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.label(theme::bold(format!("{} %", fmt::num(fraction * 100.0, 1)), 23.0).color(theme::TEXT));
                });
            });
            let bar = match job.state {
                _ if halted || !self.connected() => Color32::from_rgb(100, 114, 132),
                PrintState::Error | PrintState::Cancelled => Color32::from_rgb(100, 114, 132),
                PrintState::Paused => theme::WARN,
                _ => theme::OK,
            };
            theme::progress(ui, fraction as f32, bar);
            if !job.message.trim().is_empty() {
                theme::hint(ui, job.message.trim(), if job.state == PrintState::Error { theme::DANGER_TEXT } else { theme::WARN });
            }

            let layer = match (job.current_layer, job.total_layer) {
                (Some(a), Some(b)) => format!("{a} / {b}"),
                (Some(a), None) => a.to_string(),
                (None, Some(b)) => format!("– / {b}"),
                (None, None) => "–".to_owned(),
            };
            let remaining = job.remaining.filter(|_| job.state.is_active() && !halted);
            let w = ((ui.available_width() - GAP) / 2.0).floor().max(40.0);
            ui.horizontal(|ui| {
                theme::stat(ui, w, l.get("job.layer"), &layer);
                theme::stat(ui, w, l.get("job.elapsed"), &fmt::duration(job.total_duration));
            });
            if job.state.is_active() {
                let eta = match remaining {
                    Some(r) if job.state == PrintState::Printing && ready => fmt::eta(r),
                    _ => "–".to_owned(),
                };
                ui.horizontal(|ui| {
                    theme::stat(ui, w, l.get("job.remaining"), &remaining.map_or("–".to_owned(), fmt::duration));
                    theme::stat(ui, w, l.get("job.eta"), &eta);
                });
            }

            if job.state.is_active() {
                theme::row(ui, 2, |ui, i, w| match (i, job.state) {
                    (0, PrintState::Paused) => {
                        if ui.add_enabled(ready, Btn::new(l.get("job.resume")).icon(Icon::Play).primary().width(w).height(50.0)).clicked() {
                            self.bridge.printer(PrinterCommand::PrintResume);
                        }
                    }
                    (0, _) => {
                        if ui.add_enabled(ready, Btn::new(l.get("job.pause")).icon(Icon::Pause).width(w).height(50.0)).clicked() {
                            self.bridge.printer(PrinterCommand::PrintPause);
                        }
                    }
                    _ => {
                        if ui.add_enabled(ready, Btn::new(l.get("job.cancel")).icon(Icon::Stop).tint(theme::DANGER).width(w).height(50.0)).clicked() {
                            self.confirm_danger(
                                ui.ctx(),
                                l.get("job.cancel_title"),
                                tr!("job.cancel_body", name),
                                l.get("job.cancel_btn"),
                                Guard::JobActive,
                                vec![AppCommand::Printer(PrinterCommand::PrintCancel)],
                            );
                        }
                    }
                });
            } else if !job.filename.is_empty() {
                let w = ui.available_width();
                let label = if job.state == PrintState::Standby { l.get("job.print") } else { l.get("job.reprint") };
                if ui.add_enabled(ready, Btn::new(label).icon(Icon::Play).width(w)).clicked() {
                    self.ask_print(ui.ctx(), &job.filename);
                }
            }
        });
    }

    pub(crate) fn ask_print(&mut self, ctx: &egui::Context, path: &str) {
        let l = i18n::current();
        self.confirm(
            ctx,
            l.get("job.start_title"),
            tr!("job.start_body", path),
            l.get("job.start_btn"),
            Guard::Idle,
            vec![AppCommand::Printer(PrinterCommand::PrintStart(path.to_owned()))],
        );
    }

    // ───────────── Temperaturen ─────────────

    fn temps_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.telemetry.clone();
        let ready = self.ready();
        theme::card(ui, l.get("temp.card_title"), |ui| {
            for (kind, heater, color) in
                [(HeaterKind::Extruder, t.extruder, theme::EXTRUDER), (HeaterKind::Bed, t.heater_bed, theme::BED)]
            {
                let target_w = 112.0;
                egui::Frame::new()
                    .fill(theme::SURFACE)
                    .stroke(egui::Stroke::new(1.0_f32, theme::LINE))
                    .corner_radius(11)
                    .inner_margin(egui::Margin { left: 8, right: 8, top: 8, bottom: 8 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (bar_rect, _) = ui.allocate_exact_size(vec2(3.5, 44.0), egui::Sense::hover());
                            ui.painter().rect_filled(bar_rect, 2.0, color);
                            let rest = (ui.available_width() - target_w - GAP).max(40.0);
                            let (rect, _) = ui.allocate_exact_size(vec2(rest, 48.0), egui::Sense::hover());
                            let p = ui.painter();
                            let kind_name = kind.name();
                            let name = theme::layout(ui, &kind_name, 12.5, theme::WEAK, rest, 1, Align::Min);
                            p.galley(rect.min + vec2(0.0, 1.0), name.clone(), theme::WEAK);
                            if let Some(h) = heater.filter(|h| self.connected() && h.power > 0.01) {
                                let pwr = format!("{} %", fmt::num((h.power * 100.0).clamp(0.0, 100.0), 0));
                                let x_pwr = rect.left() + name.size().x + 8.0;
                                if x_pwr + 36.0 <= rect.right() {
                                    theme::text_semibold_at(ui, egui::pos2(x_pwr, rect.top() + 1.0), egui::Align2::LEFT_TOP, &pwr, 11.5, color);
                                }
                            }
                            let missing = if self.connected() { l.get("temp.missing") } else { "–" };
                            let value = heater.map_or_else(|| missing.to_owned(), |h| format!("{} °C", fmt::num(h.temperature, 1)));
                            let size = if heater.is_some() { 21.5 } else { 14.5 };
                            let val_col = if self.connected() { theme::TEXT } else { theme::WEAK };
                            let value = theme::layout_bold(ui, &value, size, val_col, rest, 1, Align::Min);
                            p.galley(rect.min + vec2(0.0, 16.0), value, val_col);
                            // Feine Heizleistungs-Leiste am unteren Rand der Heizer-Info
                            if let Some(h) = heater.filter(|_| self.connected()) {
                                let pwr = (h.power as f32).clamp(0.0, 1.0);
                                let track = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.bottom() - 3.5), vec2((rest - 6.0).max(16.0), 3.0));
                                p.rect_filled(track, 1.5, theme::FIELD);
                                if pwr > 0.01 {
                                    p.rect_filled(egui::Rect::from_min_size(track.min, vec2(track.width() * pwr, 3.0)), 1.5, color);
                                }
                            }
                            let target = heater.map_or(0.0, |h| h.target);
                            let text = if target > 0.0 { format!("{} °C", fmt::num_short(target, 1)) } else { l.get("temp.off").to_owned() };
                            let mut btn = Btn::new(&text)
                                .sub(l.get("temp.target_sub"))
                                .width(target_w)
                                .height(48.0)
                                .label(tr!("temp.target_a11y", kind_name));
                            if target > 0.0 && self.connected() {
                                btn = btn.tint(color);
                            }
                            if ui.add_enabled(ready && heater.is_some(), btn).clicked() {
                                self.open_temp(ui.ctx(), kind, target);
                            }
                        });
                    });
            }
            let now = ui.input(|i| i.time);
            chart::show(ui, &self.history, now, 144.0);

            let mut chosen = None;
            let per_row = if ui.available_width() >= 400.0 { 4 } else { 2 };
            let count = TEMP_PRESETS.len() + 1;
            for start in (0..count).step_by(per_row) {
                theme::row(ui, per_row, |ui, i, w| {
                    let i = start + i;
                    let Some(p) = TEMP_PRESETS.get(i) else {
                        if i == TEMP_PRESETS.len()
                            && ui
                                .add_enabled(
                                    ready,
                                    Btn::new(l.get("temp.cooldown"))
                                        .sub(l.get("temp.cooldown_sub"))
                                        .tint(theme::BED)
                                        .width(w)
                                        .height(50.0),
                                )
                                .clicked()
                        {
                            chosen = Some((l.get("temp.cooldown").to_owned(), PrinterCommand::Cooldown));
                        }
                        return;
                    };
                    let sub = format!("{} / {} °C", fmt::num(p.extruder, 0), fmt::num(p.bed, 0));
                    if ui.add_enabled(ready, Btn::new(p.name).sub(sub).width(w).height(50.0)).clicked() {
                        chosen = Some((tr!("temp.preset_name", p.name), PrinterCommand::ApplyPreset(*p)));
                    }
                });
            }
            if let Some((name, command)) = chosen {
                if self.job_active() {
                    self.confirm_danger(
                        ui.ctx(),
                        &tr!("temp.override_title", name),
                        l.get("temp.override_body").to_owned(),
                        l.get("temp.override_btn"),
                        Guard::Ready,
                        vec![AppCommand::Printer(command)],
                    );
                } else {
                    self.bridge.printer(command);
                }
            }
        });
    }

    // ───────────── Toolhead ─────────────

    fn toolhead_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let t = self.snap.telemetry.clone();
        let th = &t.toolhead;
        let state = t.job.state;
        let can_home = self.ready() && !state.is_active();
        let can_jog = self.ready() && state != PrintState::Printing;
        theme::card(ui, l.get("tool.card_title"), |ui| {
            let w = ((ui.available_width() - 2.0 * GAP) / 3.0).floor().max(40.0);
            ui.horizontal(|ui| {
                for axis in Axis::ALL {
                    let homed = th.is_homed(axis);
                    let value = if homed { fmt::num(th.position[axis.index()], if axis == Axis::Z { 3 } else { 2 }) } else { "?".to_owned() };
                    let accent = match axis {
                        Axis::X => theme::DANGER_TEXT,
                        Axis::Y => theme::OK,
                        Axis::Z => theme::BED,
                    };
                    theme::stat_colored(ui, w, &tr!("tool.axis_mm", axis.letter()), &value, Some(accent));
                }
            });

            let missing: Vec<String> =
                Axis::ALL.iter().filter(|a| !th.is_homed(**a)).map(|a| a.letter().to_string()).collect();
            if !self.ready() {
                theme::hint(ui, l.get("tool.locked_not_ready"), theme::WARN);
            } else if state == PrintState::Printing {
                theme::hint(ui, l.get("tool.locked_printing"), theme::WARN);
            } else if state == PrintState::Paused {
                theme::hint(ui, l.get("tool.locked_paused"), theme::WARN);
            } else if !missing.is_empty() {
                theme::hint(ui, &tr!("tool.unhomed_hint", missing.join(", ")), theme::WARN);
            }

            ui.label(theme::small(l.get("tool.home_label")));
            theme::row(ui, 4, |ui, i, w| {
                let (btn, command) = match i {
                    0 => (Btn::new(l.get("tool.home_all")).label(l.get("tool.home_all_a11y")), PrinterCommand::HomeAll),
                    _ => {
                        let axis = Axis::ALL[i - 1];
                        (
                            Btn::new(["X", "Y", "Z"][i - 1]).label(tr!("tool.home_axis_a11y", axis.letter())),
                            PrinterCommand::Home(axis),
                        )
                    }
                };
                if ui.add_enabled(can_home, btn.width(w).height(50.0)).clicked() {
                    self.bridge.printer(command);
                }
            });

            ui.label(theme::small(l.get("tool.step_label")));
            let s01 = fmt::num_short(0.1, 1);
            let steps = [(0.1, s01.as_str()), (1.0, "1"), (10.0, "10"), (50.0, "50")];
            theme::segments(ui, &mut self.dash.step, &steps);
            let step = self.dash.step;

            // Kreuz links, Z rechts davon
            let gap = GAP;
            let w = ((ui.available_width() - 3.0 * gap - 10.0) / 4.0).floor().clamp(20.0, 96.0);
            let h = 54.0;
            let size = vec2(4.0 * w + 3.0 * gap + 10.0, 3.0 * h + 2.0 * gap);
            let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), size.y), egui::Sense::hover());
            let origin = outer.center_top() - vec2(size.x / 2.0, 0.0);
            let cell = |col: f32, row: f32, extra: f32| {
                egui::Rect::from_min_size(origin + vec2(col * (w + gap) + extra, row * (h + gap)), vec2(w, h))
            };
            let step_text = fmt::num_short(step, 1);
            let z_extra = 10.0;
            let z_mid = (h + gap) / 2.0;
            let buttons = [
                (Axis::Y, 1.0, "Y+", Icon::Up, cell(1.0, 0.0, 0.0)),
                (Axis::X, -1.0, "X–", Icon::Left, cell(0.0, 1.0, 0.0)),
                (Axis::X, 1.0, "X+", Icon::Right, cell(2.0, 1.0, 0.0)),
                (Axis::Y, -1.0, "Y–", Icon::Down, cell(1.0, 2.0, 0.0)),
                (Axis::Z, 1.0, "Z+", Icon::Up, cell(3.0, 0.0, z_extra).translate(vec2(0.0, z_mid / 2.0))),
                (Axis::Z, -1.0, "Z–", Icon::Down, cell(3.0, 2.0, z_extra).translate(vec2(0.0, -z_mid / 2.0))),
            ];
            for (axis, sign, text, icon, rect) in buttons {
                let enabled = can_jog && th.is_homed(axis);
                theme::place(ui, rect, |ui| {
                    let btn = Btn::new(text).icon(icon).width(rect.width()).height(rect.height()).size(17.0);
                    let label = if sign > 0.0 {
                        tr!("tool.jog_plus_a11y", axis.letter())
                    } else {
                        tr!("tool.jog_minus_a11y", axis.letter())
                    };
                    if ui.add_enabled(enabled, btn.label(label)).clicked() {
                        self.bridge.printer(PrinterCommand::Jog { axis, distance: sign * step });
                    }
                });
            }
            let mid = cell(1.0, 1.0, 0.0).shrink(3.0);
            ui.painter().rect_filled(mid, 10.0, theme::FIELD);
            ui.painter().rect_stroke(mid, 10.0, egui::Stroke::new(1.0_f32, theme::LINE), egui::StrokeKind::Inside);
            theme::text_semibold_at(ui, mid.center(), egui::Align2::CENTER_CENTER, &format!("{step_text} mm"), 13.5, theme::ACCENT_TEXT);
        });
    }

    // ───────────── Regler ─────────────

    fn factors_card(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let speed_spec = Spec { label: l.get("factor.speed"), min: 10.0, max: 200.0, step: 5.0 };
        let flow_spec = Spec { label: l.get("factor.flow"), min: 50.0, max: 150.0, step: 1.0 };
        let fan_spec = Spec { label: l.get("factor.fan"), min: 0.0, max: 100.0, step: 5.0 };
        let t = self.snap.telemetry.clone();
        let ready = self.ready();
        theme::card(ui, l.get("factor.card_title"), |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;
            if let Some(v) = self.dash.speed.show(ui, &speed_spec, t.gcode_move.speed_factor * 100.0, ready) {
                self.bridge.printer(PrinterCommand::SetSpeedPercent(v));
            }
            if let Some(v) = self.dash.flow.show(ui, &flow_spec, t.gcode_move.extrude_factor * 100.0, ready) {
                self.bridge.printer(PrinterCommand::SetFlowPercent(v));
            }
            if let Some(v) = self.dash.fan.show(ui, &fan_spec, t.fan.unwrap_or(0.0) * 100.0, ready && t.fan.is_some()) {
                self.bridge.printer(PrinterCommand::SetFanPercent(v));
            }
            if ready && t.fan.is_none() {
                ui.label(theme::small(l.get("factor.no_fan")));
            }
        });
    }
}
