//! Reiter „Webcam“ und wiederverwendbare Bildtextur.

use std::collections::VecDeque;

use core_types::{i18n, tr, VideoFrame};
use egui::{pos2, vec2, Color32, ColorImage, Context, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui};

use crate::app::PrinterApp;
use crate::fmt;
use crate::icons::Icon;
use crate::theme::{self, Btn};

/// Eine Textur, die für alle Bilder eines Streams wiederverwendet wird.
pub struct FrameTexture {
    name: &'static str,
    texture: Option<TextureHandle>,
    seq: Option<u64>,
    size: (u32, u32),
}

impl FrameTexture {
    pub fn new(name: &'static str) -> Self {
        Self { name, texture: None, seq: None, size: (0, 0) }
    }

    pub fn is_empty(&self) -> bool {
        self.texture.is_none()
    }

    /// Lädt ein neues Bild hoch; `true`, wenn es wirklich neu war.
    pub fn update(&mut self, ctx: &Context, frame: Option<&VideoFrame>) -> bool {
        let Some(f) = frame else { return false };
        if self.seq == Some(f.seq) && self.texture.is_some() {
            return false;
        }
        let max_side = ctx.input(|i| i.max_texture_side).max(1);
        let Some(image) = to_image(f, max_side) else {
            log::warn!("{}: Bild mit falscher Größe verworfen ({f:?}, {} Byte)", self.name, f.data.len());
            return false;
        };
        match &mut self.texture {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture(self.name, image, TextureOptions::LINEAR)),
        }
        self.seq = Some(f.seq);
        self.size = (f.width, f.height);
        true
    }

    /// Zeichnet mit erhaltenem Seitenverhältnis; `false`, wenn noch kein Bild da ist.
    pub fn paint(&self, ui: &Ui, rect: Rect, flip_h: bool, flip_v: bool) -> bool {
        let Some(t) = &self.texture else { return false };
        let (w, h) = (self.size.0.max(1) as f32, self.size.1.max(1) as f32);
        let scale = (rect.width() / w).min(rect.height() / h);
        let target = Rect::from_center_size(rect.center(), vec2(w, h) * scale);
        let (u0, u1) = if flip_h { (1.0, 0.0) } else { (0.0, 1.0) };
        let (v0, v1) = if flip_v { (1.0, 0.0) } else { (0.0, 1.0) };
        let uv = Rect { min: pos2(u0, v0), max: pos2(u1, v1) };
        ui.painter().add(egui::Shape::Rect(
            egui::epaint::RectShape::filled(target, 11.0, Color32::WHITE).with_texture(t.id(), uv),
        ));
        true
    }

    /// Höhe geteilt durch Breite
    pub fn aspect(&self) -> f32 {
        if self.size.0 == 0 { 9.0 / 16.0 } else { self.size.1 as f32 / self.size.0 as f32 }
    }
}

/// Verkleinert ganzzahlig, wenn die GPU so große Texturen nicht annimmt.
fn to_image(f: &VideoFrame, max_side: usize) -> Option<ColorImage> {
    let (w, h) = (f.width as usize, f.height as usize);
    if w == 0 || h == 0 || Some(f.data.len()) != w.checked_mul(h).and_then(|n| n.checked_mul(4)) {
        return None;
    }
    let n = w.max(h).div_ceil(max_side);
    if n <= 1 {
        // Kamerabilder sind deckend, die Umrechnung des Alphakanals entfällt damit.
        return Some(ColorImage::from_rgba_premultiplied([w, h], &f.data));
    }
    let size = [w.div_ceil(n), h.div_ceil(n)];
    let pixels = (0..h)
        .step_by(n)
        .flat_map(|y| (0..w).step_by(n).map(move |x| (y * w + x) * 4))
        .map(|i| Color32::from_rgb(f.data[i], f.data[i + 1], f.data[i + 2]))
        .collect();
    Some(ColorImage::new(size, pixels))
}

pub struct State {
    texture: FrameTexture,
    /// Ankunftszeiten der letzten Bilder
    arrivals: VecDeque<f64>,
    opened: Option<f64>,
}

impl Default for State {
    fn default() -> Self {
        Self { texture: FrameTexture::new("webcam"), arrivals: VecDeque::new(), opened: None }
    }
}

impl State {
    /// Gibt die Textur frei, sobald der Reiter verlassen wird.
    pub fn release(&mut self) {
        *self = Self::default();
    }

    fn fps(&self, now: f64) -> f64 {
        let recent: Vec<f64> = self.arrivals.iter().copied().filter(|t| now - t <= 3.0).collect();
        match (recent.first(), recent.last()) {
            (Some(a), Some(b)) if b - a > 0.05 => (recent.len() - 1) as f64 / (b - a),
            _ => 0.0,
        }
    }
}

impl PrinterApp {
    pub(crate) fn webcam(&mut self, ui: &mut Ui) {
        let now = ui.input(|i| i.time);
        let first = self.cam.opened.is_none();
        let opened = *self.cam.opened.get_or_insert(now);
        let changed = self.bridge.webcam.has_changed().unwrap_or(false);
        // Beim Öffnen kann noch ein altes Bild vom letzten Besuch im Kanal liegen; es wird gezeigt, zählt aber nicht.
        if changed || first {
            let frame = self.bridge.webcam.borrow_and_update().clone();
            if self.cam.texture.update(ui.ctx(), frame.as_deref()) {
                self.cam.arrivals.push_back(now);
                while self.cam.arrivals.len() > 120 {
                    self.cam.arrivals.pop_front();
                }
            }
        }
        // Damit Bildrate und „keine neuen Bilder“ auch ohne eintreffende Bilder stimmen.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));

        let size = ui.available_size();
        if size.x > size.y && size.x >= 560.0 {
            ui.add_space(8.0);
            let side = 250.0;
            let h = ui.available_height() - 8.0;
            ui.horizontal_top(|ui| {
                let w = (ui.available_width() - side - theme::GAP).max(40.0);
                self.picture(ui, vec2(w, h), now, opened);
                theme::column(ui, vec2(side, h), |ui| {
                    theme::scroll().id_salt("webcam-seite").auto_shrink(false).show(ui, |ui| self.webcam_controls(ui, now));
                });
            });
        } else {
            theme::scroll().id_salt("webcam").auto_shrink(false).show(ui, |ui| {
                ui.add_space(8.0);
                let w = ui.available_width();
                let h = (w * self.cam.texture.aspect()).min(size.y * 0.7).max(120.0);
                self.picture(ui, vec2(w, h), now, opened);
                self.webcam_controls(ui, now);
            });
        }
    }

    fn picture(&mut self, ui: &mut Ui, size: egui::Vec2, now: f64, opened: f64) {
        let l = i18n::current();
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, l.get("cam.image_a11y")));
        ui.painter().rect_filled(rect, 12.0, Color32::BLACK);
        let s = self.settings();
        let (fh, fv) = (s.webcam_flip_h, s.webcam_flip_v);
        let has_picture = self.cam.texture.paint(ui, rect.shrink(1.0), fh, fv);
        ui.painter().rect_stroke(rect, 12.0, egui::Stroke::new(1.0_f32, theme::LINE), egui::StrokeKind::Inside);

        let idle = now - self.cam.arrivals.back().copied().unwrap_or(opened);
        let message = if let Some(e) = &self.snap.webcam_error {
            Some((e.clone(), theme::DANGER_TEXT))
        } else if !self.connected() {
            Some((l.get("cam.not_connected").to_owned(), theme::WARN))
        } else if self.settings().webcam_url.trim().is_empty() {
            Some((l.get("cam.no_url").to_owned(), theme::WARN))
        } else if has_picture && idle > 5.0 {
            Some((tr!("cam.stalled", fmt::duration(idle)), theme::WARN))
        } else {
            None
        };
        if let Some((text, color)) = message {
            let galley = theme::layout(ui, &text, 15.0, color, rect.width() - 32.0, 6, egui::Align::Center);
            let h = galley.size().y + 16.0;
            let center = if has_picture { pos2(rect.center().x, rect.bottom() - h / 2.0 - 8.0) } else { rect.center() };
            let bg = Rect::from_center_size(center, vec2(rect.width() - 16.0, h));
            ui.painter().rect_filled(bg, 6.0, Color32::from_black_alpha(200));
            ui.painter().galley(pos2(center.x, bg.top() + 8.0), galley, color);
        } else if !has_picture {
            let spinner = Rect::from_center_size(rect.center() - vec2(0.0, 16.0), vec2(32.0, 32.0));
            theme::place(ui, spinner, |ui| ui.add(egui::Spinner::new().size(32.0)));
            theme::text_at(ui, rect.center() + vec2(0.0, 22.0), egui::Align2::CENTER_CENTER, l.get("cam.waiting"), 14.0, theme::WEAK);
        }
    }

    fn webcam_controls(&mut self, ui: &mut Ui, now: f64) {
        let l = i18n::current();
        let mut settings = self.settings().clone();
        let before = settings.clone();
        theme::card(ui, "", |ui| {
            let (w, h) = self.cam.texture.size;
            let (info, live_col) = if w == 0 {
                (l.get("cam.no_image").to_owned(), theme::WEAK)
            } else {
                (tr!("cam.fps_info", fmt::num(self.cam.fps(now), 1), w, h), theme::OK)
            };
            ui.horizontal(|ui| {
                theme::dot(ui, live_col);
                ui.label(theme::semibold(info, 14.0).color(if w == 0 { theme::WEAK } else { theme::TEXT }));
            });

            ui.label(theme::small(l.get("cam.fps_limit_label")));
            let max_lbl = l.get("cam.fps_max");
            let fps_options: [(u8, &str); 5] = [(1, "1"), (2, "2"), (5, "5"), (15, "15"), (0, max_lbl)];
            theme::segments(ui, &mut settings.webcam_max_fps, &fps_options);
            if (1..=5).contains(&settings.webcam_max_fps) {
                ui.label(theme::small(l.get("cam.fps_saving_hint")).color(theme::OK));
            }

            ui.label(theme::small(l.get("cam.flip_label")));
            theme::row(ui, 2, |ui, i, w| {
                let (text, a11y, flag) = match i {
                    0 => (l.get("cam.flip_h"), l.get("cam.flip_h_a11y"), &mut settings.webcam_flip_h),
                    _ => (l.get("cam.flip_v"), l.get("cam.flip_v_a11y"), &mut settings.webcam_flip_v),
                };
                if ui.add(Btn::new(text).width(w).selected(*flag).label(a11y)).clicked() {
                    *flag = !*flag;
                }
            });
        });
        let webcams = self.snap.webcams.clone();
        theme::card(ui, l.get("cam.cameras_title"), |ui| {
            if webcams.is_empty() {
                ui.label(RichText::new(l.get("cam.no_cameras")).color(theme::WEAK));
            }
            for cam in webcams.iter() {
                let selected = cam.stream_url == settings.webcam_url;
                let w = ui.available_width();
                let name = if cam.name.is_empty() { l.get("cam.unnamed") } else { &cam.name };
                let mut btn = Btn::new(name).sub(&cam.stream_url).left().width(w).height(54.0).selected(selected);
                if selected {
                    btn = btn.icon(Icon::Check);
                }
                if ui.add(btn).clicked() && !selected {
                    settings.webcam_url = cam.stream_url.clone();
                    settings.webcam_flip_h = cam.flip_h;
                    settings.webcam_flip_v = cam.flip_v;
                }
            }
        });
        if settings != before {
            if settings.webcam_url != before.webcam_url {
                self.cam.release();
            }
            self.save_settings(ui.ctx(), settings);
        }
        ui.add_space(8.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_conversion() {
        let f = |w: u32, h: u32, n: usize| VideoFrame { width: w, height: h, data: vec![255; n], seq: 1 };
        assert!(to_image(&f(4, 4, 63), 100).is_none());
        assert!(to_image(&f(0, 4, 0), 100).is_none());
        assert_eq!(to_image(&f(4, 3, 48), 100).unwrap().resolution(), [4, 3]);
        let small = to_image(&f(5, 3, 60), 2).unwrap();
        assert_eq!(small.resolution(), [2, 1]);
        assert_eq!(small.pixels().len(), 2);
    }
}
