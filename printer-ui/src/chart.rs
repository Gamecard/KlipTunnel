//! Temperaturverlauf der letzten Minuten.

use std::collections::VecDeque;

use core_types::PrinterTelemetry;
use egui::{pos2, vec2, Align2, Color32, Pos2, Rect, Sense, Shape, Stroke, Ui, WidgetInfo, WidgetType};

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
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, "Temperaturverlauf"));
    if !ui.is_rect_visible(rect) {
        return;
    }
    let plot = Rect::from_min_max(rect.min + vec2(30.0, 6.0), rect.max - vec2(2.0, 18.0));
    let p = ui.painter();
    p.rect_filled(plot, 4.0, theme::FIELD);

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

    let grid = Stroke::new(1.0_f32, Color32::from_rgb(38, 46, 56));
    let mut v = 0.0;
    while v <= top + 0.1 {
        p.hline(plot.x_range(), y(v), grid);
        theme::text_at(ui, pos2(plot.left() - 5.0, y(v)), Align2::RIGHT_CENTER, &format!("{v:.0}"), 11.5, theme::WEAK);
        v += step;
    }
    let below = plot.bottom() + 3.0;
    theme::text_at(ui, pos2(plot.left(), below), Align2::LEFT_TOP, "vor 5 min", 11.5, theme::WEAK);
    theme::text_at(ui, pos2(plot.right(), below), Align2::RIGHT_TOP, "jetzt", 11.5, theme::WEAK);

    let painter = p.with_clip_rect(plot);
    for (is_bed, color) in [(true, theme::BED), (false, theme::EXTRUDER)] {
        // Zusammenhängende Stücke einzeln zeichnen.
        let mut actual: Vec<Pos2> = Vec::new();
        let mut target: Vec<Pos2> = Vec::new();
        let flush = |actual: &mut Vec<Pos2>, target: &mut Vec<Pos2>| {
            if actual.len() > 1 {
                painter.add(Shape::line(std::mem::take(actual), Stroke::new(2.0_f32, color)));
            }
            if target.len() > 1 {
                painter.extend(Shape::dashed_line(target, Stroke::new(1.2_f32, color.gamma_multiply(0.7)), 5.0, 4.0));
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
            actual.push(pos2(x(now), a.y));
            if let Some(t) = target.last().copied() {
                target.push(pos2(x(now), t.y));
            }
        }
        flush(&mut actual, &mut target);
    }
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
