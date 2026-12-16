//! Reiter „Dateien“: Liste, Druckstart, Hochladen.

use std::sync::Arc;

use core_types::{i18n, tr, AppCommand, GcodeFile, PrinterCommand};
use egui::{pos2, vec2, Align, Sense, Ui, WidgetInfo, Role};

use crate::app::PrinterApp;
use crate::dialogs::Guard;
use crate::fmt;
use crate::icons::{self, Icon};
use crate::keyboard::{Field, FieldKind};
use crate::theme::{self, Btn, GAP, TOUCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Date,
    Name,
}

#[derive(Default)]
pub struct State {
    filter: String,
    sort: Sort,
    /// Sichtbare Dateien als Index in die Liste, neu berechnet bei Änderungen
    order: Vec<usize>,
    order_for: Option<(Arc<Vec<GcodeFile>>, String, Sort)>,
}

impl State {
    fn refresh(&mut self, files: &Arc<Vec<GcodeFile>>) {
        let needle = self.filter.trim().to_lowercase();
        if self.order_for.as_ref().is_some_and(|(f, n, s)| Arc::ptr_eq(f, files) && *n == needle && *s == self.sort) {
            return;
        }
        self.order = (0..files.len()).filter(|i| needle.is_empty() || files[*i].path.to_lowercase().contains(&needle)).collect();
        match self.sort {
            Sort::Date => self.order.sort_by(|a, b| files[*b].modified.total_cmp(&files[*a].modified)),
            Sort::Name => self.order.sort_by_cached_key(|i| files[*i].path.to_lowercase()),
        }
        self.order_for = Some((files.clone(), needle, self.sort));
    }
}

impl PrinterApp {
    pub(crate) fn files(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let connected = self.connected();
        let typing = self.kb.visible();
        ui.add_space(8.0);

        let sort_buttons = |ui: &mut Ui, me: &mut Self, w: f32| {
            for (s, text) in [(Sort::Date, l.get("files.sort_newest")), (Sort::Name, l.get("files.sort_name"))] {
                if ui.add(Btn::new(text).width(w).selected(me.files.sort == s).label(tr!("files.sort_a11y", text))).clicked() {
                    me.files.sort = s;
                }
            }
        };
        let wide = ui.available_width() >= 620.0;
        ui.horizontal(|ui| {
            let mut w = ui.available_width() - TOUCH - GAP;
            if wide {
                w -= 2.0 * (92.0 + GAP);
            }
            self.kb.field(ui, Field::new("datei-suche", "", &mut self.files.filter, FieldKind::Text).hint(l.get("files.search_hint")).width(w.max(40.0)));
            if wide {
                sort_buttons(ui, self, 92.0);
            }
            if ui.add_enabled(connected, Btn::icon_only(Icon::Refresh, l.get("files.refresh_a11y"))).clicked() {
                self.bridge.printer(PrinterCommand::RefreshFiles);
            }
        });
        if !wide && !typing {
            let w = ((ui.available_width() - GAP) / 2.0).floor().max(40.0);
            ui.horizontal(|ui| sort_buttons(ui, self, w));
        }
        if !typing {
            self.upload_bar(ui);
        }

        let files = self.snap.files.clone();
        self.files.refresh(&files);
        if self.files.order.is_empty() {
            let text = match (files.is_empty(), connected) {
                (false, _) => l.get("files.none_found"),
                (true, true) => l.get("files.none_on_printer"),
                (true, false) => l.get("files.disconnected"),
            };
            theme::empty(ui, text);
            return;
        }
        let mut chosen = None;
        let order = &self.files.order;
        let h = 62.0;
        theme::scroll().id_salt("dateien").auto_shrink(false).show_rows(ui, h, order.len(), |ui, range| {
            for &i in &order[range] {
                if file_row(ui, &files[i], h, connected) {
                    chosen = Some(files[i].path.clone());
                }
            }
        });
        if let Some(path) = chosen {
            self.ask_print(ui.ctx(), &path);
        }
    }

    fn upload_bar(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        if let Some(u) = self.snap.upload.clone() {
            theme::card(ui, "", |ui| {
                let f = if u.total > 0 { u.sent as f64 / u.total as f64 } else { 0.0 };
                let text = tr!("files.uploading", u.file_name);
                let w = ui.available_width();
                let g = theme::layout(ui, &text, 15.0, theme::TEXT, w, 2, Align::Min);
                ui.label(g);
                theme::progress(ui, f as f32, theme::ACCENT);
                let detail = tr!(
                    "files.upload_progress",
                    fmt::bytes(u.sent),
                    fmt::bytes(u.total),
                    fmt::num(f.min(1.0) * 100.0, 0)
                );
                ui.label(theme::small(detail));
            });
            return;
        }
        let connected = self.connected();
        let can_print = self.ready() && !self.job_active();
        theme::row(ui, 2, |ui, i, w| {
            if i == 0 {
                if ui.add_enabled(connected, Btn::new(l.get("files.upload_btn")).icon(Icon::Upload).width(w).height(50.0)).clicked() {
                    self.bridge.send(AppCommand::PickGcodeUpload { start_print: false });
                }
            } else if ui.add_enabled(can_print, Btn::new(l.get("files.upload_print_btn")).rows(2).width(w).height(50.0)).clicked() {
                self.confirm(
                    ui.ctx(),
                    l.get("files.upload_print_title"),
                    l.get("files.upload_print_body").to_owned(),
                    l.get("files.choose_file_btn"),
                    Guard::Idle,
                    vec![AppCommand::PickGcodeUpload { start_print: true }],
                );
            }
        });
    }
}

fn file_row(ui: &mut Ui, f: &GcodeFile, h: f32, enabled: bool) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, tr!("files.row_a11y", f.path)));
    let fill = if resp.is_pointer_button_down_on() {
        theme::BUTTON
    } else if resp.hovered() && enabled {
        theme::SURFACE
    } else {
        theme::CARD
    };
    let p = ui.painter();
    p.rect_filled(rect, 11.0, fill);
    p.rect_stroke(rect, 11.0, egui::Stroke::new(1.0_f32, theme::LINE), egui::StrokeKind::Inside);
    let badge = egui::Rect::from_center_size(pos2(rect.left() + 26.0, rect.center().y), vec2(34.0, 34.0));
    p.rect_filled(badge, 8.0, theme::SURFACE);
    icons::paint(p, Icon::Files, egui::Rect::from_center_size(badge.center(), vec2(18.0, 18.0)), if enabled { theme::ACCENT_TEXT } else { theme::WEAK });
    let (dir, name) = match f.path.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/ · "), n),
        None => (String::new(), f.path.as_str()),
    };
    let w = (rect.width() - 64.0).max(20.0);
    let color = if enabled { theme::TEXT } else { theme::WEAK };
    let title = middle_ellipsis(ui, name, 15.0, color, w);
    p.galley(pos2(rect.left() + 52.0, rect.top() + 10.0), title, color);
    let info = format!("{} · {} · {dir}", fmt::bytes(f.size), fmt::date(f.modified));
    let info = theme::layout(ui, info.trim_end_matches(" · "), 12.5, theme::WEAK, w, 1, Align::Min);
    p.galley(pos2(rect.left() + 52.0, rect.top() + 33.0), info, theme::WEAK);
    resp.clicked()
}

/// Kürzt in der Mitte: bei G-Code-Namen unterscheiden sich oft nur die letzten Zeichen.
fn middle_ellipsis(ui: &Ui, text: &str, size: f32, color: egui::Color32, width: f32) -> Arc<egui::Galley> {
    let layout = |s: &str| ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), theme::font_semibold(size), color));
    let full = layout(text);
    if full.size().x <= width {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut keep = ((width / full.size().x) * chars.len() as f32) as usize;
    loop {
        keep = keep.saturating_sub(1);
        let tail = keep * 2 / 5;
        let head = keep - tail;
        let s: String = chars[..head].iter().chain(std::iter::once(&'…')).chain(&chars[chars.len() - tail..]).collect();
        let g = layout(&s);
        if g.size().x <= width || keep == 0 {
            return g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_and_sort() {
        let f = |p: &str, m: f64| GcodeFile { path: p.into(), size: 1, modified: m };
        let files = Arc::new(vec![f("b.gcode", 5.0), f("Ordner/A.gcode", 9.0), f("c.gcode", f64::NAN)]);
        let mut s = State::default();
        s.refresh(&files);
        assert_eq!(s.order.len(), 3);
        s.sort = Sort::Name;
        s.refresh(&files);
        assert_eq!(s.order, [0, 2, 1]);
        s.filter = " a.G ".into();
        s.refresh(&files);
        assert_eq!(s.order, [1]);
    }
}
