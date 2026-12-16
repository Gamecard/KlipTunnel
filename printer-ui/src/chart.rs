//! Temperaturverlauf der letzten Minuten.

use std::collections::VecDeque;

use core_types::{i18n, PrinterTelemetry};
use egui::epaint::{Mesh, Vertex};
use egui::{pos2, vec2, Align2, Color32, Pos2, Rect, Role, Sense, Shape, Stroke, StrokeKind, Ui, WidgetInfo};

use crate::theme;

const WINDOW: f64 = 300.0;

/// Ist- und Solltemperatur
type Pair = Option<(f64, f64)>;

#[derive(Clone, Copy, Debug)]
struct Sample {
    t: f64,
    extruder: Pair,
    bed: Pair,
    /// Davor fehlen Daten (Verbindung war weg): Linie unterbrechen.
    gap: bool,
}

#[derive(Default)]
pub struct TempHistory {
    samples: VecDeque<Sample>,
    gap: bool,
}

impl TempHistory {
    pub fn disconnected(&mut self) {
        self.gap = true;
    }

    pub fn push(&mut self, t: f64, telemetry: &PrinterTelemetry) {
        let pair = |h: &Option<core_types::Heater>| h.map(|h| (h.temperature, h.target));
        let new = Sample { t, extruder: pair(&telemetry.extruder), bed: pair(&telemetry.heater_bed), gap: self.gap };
        if let Some(last) = self.samples.back().copied() {
            if t - last.t < 1.0 && !self.gap {
                return;
            }
            // Klipper meldet nur Änderungen: in der Pause dazwischen galt der alte Wert.
            if t - last.t > 3.0 && !self.gap {
                self.samples.push_back(Sample { t: t - 0.5, gap: false, ..last });
            }
        }
        self.gap = false;
        self.samples.push_back(new);
        // Ein Wert vor dem Fenster bleibt, damit die Linie am linken Rand beginnt.
        while self.samples.len() > 1 && self.samples[1].t < t - WINDOW {
            self.samples.pop_front();
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.samples.len()
    }
}

pub fn show(ui: &mut Ui, history: &TempHistory, now: f64, height: f32) {
    let l = i18n::current();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, l.get("chart.a11y")));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let plot = Rect::from_min_max(rect.min + vec2(32.0, 6.0), rect.max - vec2(2.0, 18.0));
    let p = ui.painter();
    p.rect_filled(plot, 10.0, theme::FIELD);
    p.rect_stroke(plot, 10.0, Stroke::new(1.0_f32, theme::LINE), StrokeKind::Inside);

    let max = history
        .samples
        .iter()
        .flat_map(|s| [s.extruder, s.bed])
        .flatten()
        .flat_map(|(a, b)| [a, b])
        .filter(|v| v.is_finite())
        .fold(44.0, f64::max);
    let step = [10.0, 25.0, 50.0, 100.0, 200.0].into_iter().find(|s| (max + 5.0) / s <= 4.0).unwrap_or(500.0);
    let top = (((max + 5.0) / step).ceil() * step).max(step);
    let x = |t: f64| plot.right() - ((now - t) / WINDOW) as f32 * plot.width();
    let y = |v: f64| plot.bottom() - (v / top) as f32 * plot.height();

    let grid = Stroke::new(1.0_f32, Color32::from_rgb(28, 34, 46));
    let mut v = 0.0;
    while v <= top + 0.1 {
        let yy = y(v);
        if v > 0.1 && v < top - 0.1 {
            p.hline(plot.left() + 1.0..=plot.right() - 1.0, yy, grid);
        }
        theme::text_at(ui, pos2(plot.left() - 6.0, yy), Align2::RIGHT_CENTER, &format!("{v:.0}"), 11.0, theme::WEAK);
        v += step;
    }
    let below = plot.bottom() + 4.0;
    theme::text_at(ui, pos2(plot.left(), below), Align2::LEFT_TOP, l.get("chart.5min_ago"), 11.0, theme::WEAK);
    theme::text_at(ui, pos2(plot.right(), below), Align2::RIGHT_TOP, l.get("chart.now"), 11.0, theme::WEAK);

    let painter = p.with_clip_rect(plot.shrink(1.0));
    for (is_bed, color) in [(true, theme::BED), (false, theme::EXTRUDER)] {
        // Zusammenhängende Stücke einzeln zeichnen.
        let mut actual: Vec<Pos2> = Vec::new();
        let mut target: Vec<Pos2> = Vec::new();
        let mut last_dot: Option<Pos2> = None;
        let flush = |actual: &mut Vec<Pos2>, target: &mut Vec<Pos2>| {
            if actual.len() > 1 {
                paint_area(&painter, actual, plot.bottom(), color);
                painter.add(Shape::line(std::mem::take(actual), Stroke::new(2.2_f32, color)));
            }
            if target.len() > 1 {
                painter.extend(Shape::dashed_line(target, Stroke::new(1.2_f32, color.gamma_multiply(0.65)), 5.0, 4.0));
            }
            actual.clear();
            target.clear();
        };
        let mut last_target = f64::NAN;
        for s in &history.samples {
            let pair = if is_bed { s.bed } else { s.extruder }.filter(|(a, b)| a.is_finite() && b.is_finite());
            if s.gap || pair.is_none() {
                flush(&mut actual, &mut target);
            }
            let Some((value, goal)) = pair else { continue };
            actual.push(pos2(x(s.t), y(value)));
            if goal != last_target {
                flush(&mut Vec::new(), &mut target);
                last_target = goal;
            }
            if goal > 0.0 {
                target.push(pos2(x(s.t), y(goal)));
            }
        }
        if let (Some(a), false) = (actual.last().copied(), history.gap) {
            let end = pos2(x(now), a.y);
            actual.push(end);
            last_dot = Some(pos2(
                (end.x - 5.5).clamp(plot.left() + 5.5, plot.right() - 5.5),
                end.y.clamp(plot.top() + 5.5, plot.bottom() - 5.5),
            ));
            if let Some(t) = target.last().copied() {
                target.push(pos2(x(now), t.y));
            }
        }
        flush(&mut actual, &mut target);
        if let Some(dot) = last_dot {
            painter.circle_filled(dot, 4.5, color);
            painter.circle_filled(dot, 2.0, Color32::WHITE);
        }
    }
}

/// Halbtransparente Verlaufsfläche unter einer Temperaturkurve.
fn paint_area(painter: &egui::Painter, pts: &[Pos2], bottom: f32, color: Color32) {
    if pts.len() < 2 {
        return;
    }
    let top_col = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 52);
    let bot_col = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 0);
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(pts.len() * 2);
    mesh.indices.reserve((pts.len() - 1) * 6);
    for (i, &pt) in pts.iter().enumerate() {
        let base = (i * 2) as u32;
        mesh.vertices.push(Vertex { pos: pt, uv: egui::epaint::WHITE_UV, color: top_col });
        mesh.vertices.push(Vertex { pos: pos2(pt.x, bottom), uv: egui::epaint::WHITE_UV, color: bot_col });
        if i > 0 {
            let prev = base - 2;
            mesh.indices.extend_from_slice(&[prev, prev + 1, base, prev + 1, base + 1, base]);
        }
    }
    painter.add(Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::Heater;

    #[test]
    fn bounded_and_thinned() {
        let mut h = TempHistory::default();
        let tele = PrinterTelemetry {
            extruder: Some(Heater { temperature: 200.0, target: 200.0, power: 0.5 }),
            ..Default::default()
        };
        for i in 0..20_000 {
            h.push(i as f64 * 0.1, &tele);
        }
        assert!((290..=305).contains(&h.len()), "{}", h.len());
        h.disconnected();
        h.push(2100.0, &tele);
        assert!(h.samples.back().is_some_and(|s| s.gap));
    }
}
