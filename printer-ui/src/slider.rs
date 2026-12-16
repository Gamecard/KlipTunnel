//! Schieber für Geschwindigkeit, Fluss und Lüfter.

use core_types::tr;
use egui::{pos2, vec2, Align, Event, Rect, Sense, TouchPhase, Ui, WidgetInfo};

use crate::icons::Icon;
use crate::theme::{self, Btn, GAP, TOUCH};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Axis {
    Undecided,
    Horizontal,
    /// Wischen zum Rollen der Seite, kein Verstellen
    Vertical,
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    axis: Axis,
    origin: f32,
    start: f64,
    value: f64,
}

/// Gesendeter Wert, den die Telemetrie noch nicht bestätigt hat
#[derive(Clone, Copy, Debug)]
struct Pending {
    value: f64,
    before: f64,
    at: f64,
}

#[derive(Default)]
pub struct Slider {
    drag: Option<Drag>,
    pending: Option<Pending>,
}

pub struct Spec<'a> {
    pub label: &'a str,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

impl Slider {
    /// Zeigt den Schieber; gibt einen Wert zurück, wenn er gesendet werden soll (beim Loslassen).
    pub fn show(&mut self, ui: &mut Ui, spec: &Spec<'_>, current: f64, enabled: bool) -> Option<f64> {
        let now = ui.input(|i| i.time);
        if let Some(p) = self.pending {
            let reached = (current - p.value).abs() < 0.6;
            let changed_otherwise = (current - p.before).abs() > 0.6 && now - p.at > 1.0;
            let left = p.at + 4.0 - now;
            if reached || changed_otherwise || left <= 0.0 || !enabled {
                self.pending = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
            }
        }
        let base = self.pending.map_or(current, |p| p.value);
        // Ein Makro darf außerhalb des Bereichs liegende Werte setzen; dann wächst die Skala mit.
        let max = spec.max.max(current);
        let min = spec.min.min(current);
        let mut send = None;

        ui.add_enabled_ui(enabled, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let shown = self.drag.filter(|d| d.axis == Axis::Horizontal).map_or(base, |d| d.value);
            let (title, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
            let name = theme::layout_semibold(ui, spec.label, 14.5, theme::TEXT, title.width() - 72.0, 1, Align::Min);
            ui.painter().galley(title.min, name, theme::TEXT);
            let text = format!("{} %", crate::fmt::num(shown, 0));
            let val_col = if self.drag.is_some_and(|d| d.axis == Axis::Horizontal) { theme::ACCENT_TEXT } else { theme::TEXT };
            theme::text_bold_at(ui, title.right_top(), egui::Align2::RIGHT_TOP, &text, 15.5, val_col);

            ui.horizontal(|ui| {
                let step = |dir: f64| {
                    // Auf das Raster der Schrittweite springen
                    let next = if dir > 0.0 { (base / spec.step + 1e-6).floor() + 1.0 } else { (base / spec.step - 1e-6).ceil() - 1.0 };
                    (next * spec.step).clamp(spec.min, spec.max)
                };
                if ui.add(Btn::icon_only(Icon::Minus, tr!("slider.decrease_a11y", spec.label))).clicked() {
                    send = Some(step(-1.0));
                }
                let w = (ui.available_width() - TOUCH - GAP).max(40.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(w, TOUCH), Sense::drag());
                resp.widget_info(|| WidgetInfo::slider(ui.is_enabled(), shown, spec.label));
                if ui.add(Btn::icon_only(Icon::Plus, tr!("slider.increase_a11y", spec.label))).clicked() {
                    send = Some(step(1.0));
                }

                let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 24.0, 8.0));
                if ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Touch { phase: TouchPhase::Cancel, .. }))) {
                    self.drag = None;
                }
                if resp.drag_started() {
                    if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
                        self.drag = Some(Drag { axis: Axis::Undecided, origin: p.x, start: base, value: base });
                    }
                }
                if let (Some(drag), Some(pos), Some(origin)) =
                    (self.drag.as_mut(), resp.interact_pointer_pos(), ui.input(|i| i.pointer.press_origin()))
                {
                    let moved = pos - origin;
                    if drag.axis == Axis::Undecided && moved.length() > 8.0 {
                        drag.axis = if moved.x.abs() > moved.y.abs() { Axis::Horizontal } else { Axis::Vertical };
                    }
                    match drag.axis {
                        Axis::Horizontal => {
                            let v = drag.start + f64::from((pos.x - drag.origin) / track.width()) * (max - min);
                            drag.value = ((v / spec.step).round() * spec.step).clamp(spec.min, spec.max);
                        }
                        Axis::Vertical => {
                            let dy = ui.input(|i| i.pointer.delta().y);
                            ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
                        }
                        Axis::Undecided => {}
                    }
                }
                if resp.drag_stopped() {
                    if let Some(d) = self.drag.take().filter(|d| d.axis == Axis::Horizontal && (d.value - d.start).abs() > 0.01) {
                        send = Some(d.value);
                    }
                } else if !resp.dragged() {
                    self.drag = None;
                }

                let dragging = self.drag.is_some_and(|d| d.axis == Axis::Horizontal);
                let shown = self.drag.filter(|_| dragging).map_or(send.unwrap_or(base), |d| d.value);
                let f = ((shown - min) / (max - min).max(0.001)).clamp(0.0, 1.0) as f32;
                let x = track.left() + f * track.width();
                let p = ui.painter();
                p.rect_filled(track, 4.0, theme::FIELD);
                p.rect_stroke(track, 4.0, egui::Stroke::new(1.0_f32, theme::LINE), egui::StrokeKind::Inside);
                p.rect_filled(Rect::from_min_max(track.min, pos2(x, track.bottom())), 4.0, theme::ACCENT);
                if min < 100.0 && max > 100.0 {
                    // Marke bei 100 %
                    let m = track.left() + ((100.0 - min) / (max - min)) as f32 * track.width();
                    p.vline(m, track.bottom() + 4.0..=track.bottom() + 9.0, egui::Stroke::new(1.5_f32, theme::LINE_STRONG));
                }
                let center = pos2(x, track.center().y);
                if dragging {
                    p.circle_filled(center, 18.0, egui::Color32::from_rgba_unmultiplied(102, 186, 255, 42));
                }
                let r = if dragging { 12.5 } else { 10.5 };
                p.circle_filled(center, r, theme::TEXT);
                p.circle_stroke(center, r, egui::Stroke::new(2.5_f32, theme::ACCENT));
            });
        });
        if let Some(v) = send {
            if (v - base).abs() < 0.01 {
                return None;
            }
            self.pending = Some(Pending { value: v, before: current, at: now });
            ui.ctx().request_repaint();
        }
        send
    }
}
