//! Reiter „Konsole & Makros“.

use std::sync::Arc;

use core_types::{i18n, tr, AppCommand, ConsoleKind, ConsoleLine, MacroInfo, PrinterCommand};
use egui::{pos2, Color32, FontId, Id, Key, Ui};

use crate::app::PrinterApp;
use crate::dialogs::Guard;
use crate::fmt;
use crate::icons::Icon;
use crate::keyboard::{Field, FieldKind};
use crate::theme::{self, Btn, GAP, TOUCH};

const FONT: f32 = 13.0;
const ROW: f32 = 18.0;
const HISTORY: usize = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum View {
    #[default]
    Console,
    Macros,
}

/// Eine Bildschirmzeile der umbrochenen Ausgabe
struct Row {
    text: String,
    color: Color32,
}

#[derive(Default)]
pub struct State {
    view: View,
    input: String,
    history: Vec<String>,
    /// Position beim Blättern; `None` = eigene Eingabe
    browse: Option<usize>,
    filter: String,
    rows: Vec<Row>,
    /// Wofür `rows` berechnet wurde: Ausgabe und Zeichen je Zeile
    rows_for: Option<(Arc<Vec<ConsoleLine>>, usize)>,
    at_end: bool,
    jump: bool,
}

impl State {
    fn wrap(&mut self, lines: &Arc<Vec<ConsoleLine>>, cols: usize) {
        if self.rows_for.as_ref().is_some_and(|(l, c)| Arc::ptr_eq(l, lines) && *c == cols) {
            return;
        }
        self.rows.clear();
        for line in lines.iter() {
            let (mark, color) = match line.kind {
                ConsoleKind::Sent => ("> ", theme::ACCENT_TEXT),
                ConsoleKind::Response => ("", theme::TEXT),
                ConsoleKind::Error => ("", theme::DANGER_TEXT),
            };
            let time = fmt::clock(line.time);
            let mut prefix = format!("{time} {mark}");
            for part in line.text.lines().chain(line.text.is_empty().then_some("")) {
                wrap_line(&prefix, part, cols, |text| self.rows.push(Row { text, color }));
                prefix = "  ".to_owned();
            }
        }
        self.rows_for = Some((lines.clone(), cols));
    }

    fn remember(&mut self, text: &str) {
        self.history.retain(|h| h != text);
        self.history.push(text.to_owned());
        if self.history.len() > HISTORY {
            self.history.remove(0);
        }
        self.browse = None;
    }

    fn older(&mut self) {
        let next = match self.browse {
            None => self.history.len().checked_sub(1),
            Some(i) => Some(i.saturating_sub(1)),
        };
        if let Some(i) = next {
            self.browse = Some(i);
            self.input = self.history[i].clone();
        }
    }

    fn newer(&mut self) {
        match self.browse {
            Some(i) if i + 1 < self.history.len() => {
                self.browse = Some(i + 1);
                self.input = self.history[i + 1].clone();
            }
            Some(_) => {
                self.browse = None;
                self.input.clear();
            }
            None => {}
        }
    }
}

/// Bricht möglichst an Leerzeichen um; Folgezeilen sind eingerückt.
fn wrap_line(prefix: &str, text: &str, cols: usize, mut push: impl FnMut(String)) {
    let cols = cols.max(8);
    let mut current = prefix.to_owned();
    let mut used = current.chars().count();
    let mut has_word = false;
    for word in text.split_inclusive(' ') {
        let len = word.trim_end().chars().count();
        if used + len > cols && has_word {
            push(std::mem::replace(&mut current, "  ".to_owned()));
            used = 2;
        }
        for c in word.chars() {
            if used >= cols {
                if c == ' ' {
                    continue;
                }
                push(std::mem::replace(&mut current, "  ".to_owned()));
                used = 2;
            }
            current.push(if c == '\t' { ' ' } else { c });
            used += 1;
        }
        has_word = true;
    }
    push(current);
}

impl PrinterApp {
    pub(crate) fn console(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        // Mit offener Tastatur bleibt nur Platz für den Teil, in dem getippt wird.
        if ui.available_width() >= 700.0 && !self.kb.visible() {
            let h = ui.available_height() - 8.0;
            ui.horizontal_top(|ui| {
                let w = ((ui.available_width() - 12.0) * 0.58).floor();
                let rest = ui.available_width() - 12.0 - w;
                theme::column(ui, egui::vec2(w, h), |ui| {
                    self.console_view(ui);
                });
                ui.add_space(4.0);
                theme::column(ui, egui::vec2(rest, h), |ui| {
                    self.macro_view(ui);
                });
            });
            return;
        }
        let l = i18n::current();
        if !self.kb.visible() {
            theme::segments(
                ui,
                &mut self.console.view,
                &[(View::Console, l.get("con.tab_console")), (View::Macros, l.get("con.tab_macros"))],
            );
        }
        match self.console.view {
            View::Console => self.console_view(ui),
            View::Macros => self.macro_view(ui),
        }
    }

    fn console_view(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let enabled = self.connected();
        let lines = self.snap.console.clone();
        let input_h = TOUCH + 12.0;
        let list_h = (ui.available_height() - input_h - GAP).max(40.0);
        let compact = self.kb.visible();

        let width = ui.available_width();
        let char_w = ui.fonts_mut(|f| f.glyph_width(&FontId::monospace(FONT), 'M')).max(1.0);
        let cols = ((width - 20.0) / char_w).floor().max(8.0) as usize;
        self.console.wrap(&lines, cols);

        let (outer, _) = ui.allocate_exact_size(egui::vec2(width, list_h), egui::Sense::hover());
        ui.painter().rect_filled(outer, 12.0, theme::FIELD);
        ui.painter().rect_stroke(outer, 12.0, egui::Stroke::new(1.0_f32, theme::LINE_STRONG), egui::StrokeKind::Inside);
        let inner = outer.shrink2(egui::vec2(12.0, 8.0));
        theme::place(ui, inner, |ui| {
            if self.console.rows.is_empty() {
                theme::empty(ui, l.get("con.empty"));
                return;
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut area = theme::scroll().id_salt("konsole").auto_shrink(false).stick_to_bottom(true);
            if std::mem::take(&mut self.console.jump) {
                area = area.vertical_scroll_offset(self.console.rows.len() as f32 * ROW);
            }
            let rows = &self.console.rows;
            let out = area.show_rows(ui, ROW, rows.len(), |ui, range| {
                for row in &rows[range] {
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::hover());
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &row.text));
                    let font = FontId::monospace(FONT);
                    ui.painter().text(rect.left_top(), egui::Align2::LEFT_TOP, &row.text, font, row.color);
                }
            });
            self.console.at_end = out.state.clamped_offset().y + out.inner_rect.height() >= out.content_size.y - ROW;
        });

        // Schwebende Tasten über der Ausgabe
        if !self.console.rows.is_empty() && !compact {
            let rect = egui::Rect::from_min_size(pos2(outer.right() - 8.0 - TOUCH, outer.top() + 8.0), egui::vec2(TOUCH, TOUCH));
            if theme::place(ui, rect, |ui| ui.add(Btn::icon_only(Icon::Trash, l.get("con.clear_a11y"))).clicked()) {
                self.bridge.send(AppCommand::ClearConsole);
            }
        }
        if !self.console.rows.is_empty() && !self.console.at_end {
            let w = 128.0;
            let rect = egui::Rect::from_min_size(outer.right_bottom() - egui::vec2(w + 8.0, TOUCH + 8.0), egui::vec2(w, TOUCH));
            if theme::place(ui, rect, |ui| ui.add(Btn::new(l.get("con.to_bottom")).icon(Icon::Down).primary().width(w)).clicked()) {
                self.console.jump = true;
                ui.ctx().request_repaint();
            }
        }

        let id = Id::unique("konsole-eingabe");
        let focused = ui.memory(|m| m.has_focus(id));
        if focused {
            // Verlauf auch mit einer angeschlossenen Tastatur
            let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
            if up {
                self.console.older();
            }
            if down {
                self.console.newer();
            }
        }
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 3.0 * (TOUCH + GAP)).max(60.0);
                let hint = if enabled { l.get("con.input_hint") } else { l.get("con.disconnected_hint") };
                let resp =
                    self.kb.field(ui, Field::new("konsole-eingabe", "", &mut self.console.input, FieldKind::Gcode).hint(hint).width(w));
                let has = !self.console.history.is_empty();
                let up = ui.add_enabled(has, Btn::icon_only(Icon::Up, l.get("con.history_prev_a11y"))).clicked();
                let down = ui.add_enabled(self.console.browse.is_some(), Btn::icon_only(Icon::Down, l.get("con.history_next_a11y"))).clicked();
                if up {
                    self.console.older();
                }
                if down {
                    self.console.newer();
                }
                if up || down {
                    let mut s = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                    let end = egui::text::CCursor::new(self.console.input.chars().count());
                    s.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                    s.store(ui.ctx(), id);
                    if resp.lost_focus() || self.kb.visible() {
                        self.kb.focus(ui.ctx(), id);
                    }
                }
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let ok = !self.console.input.trim().is_empty();
                let tapped = ui.add_enabled(ok, Btn::icon_only(Icon::Send, l.get("con.send_a11y")).primary()).clicked();
                if (enter || tapped) && ok {
                    let text = std::mem::take(&mut self.console.input).trim().to_owned();
                    self.console.remember(&text);
                    self.console.jump = true;
                    self.bridge.printer(PrinterCommand::Gcode(text));
                }
                if enter || (tapped && self.kb.visible()) {
                    // Für den nächsten Befehl offen bleiben.
                    self.kb.focus(ui.ctx(), id);
                }
            });
        });
    }

    fn macro_view(&mut self, ui: &mut Ui) {
        let l = i18n::current();
        let macros = self.snap.macros.clone();
        let ready = self.ready();
        ui.horizontal(|ui| {
            let w = (ui.available_width() - TOUCH - GAP).max(40.0);
            self.kb.field(ui, Field::new("makro-suche", "", &mut self.console.filter, FieldKind::Text).hint(l.get("con.macro_search_hint")).width(w));
            if ui.add_enabled(self.connected(), Btn::icon_only(Icon::Refresh, l.get("con.macro_refresh_a11y"))).clicked() {
                self.bridge.printer(PrinterCommand::RefreshMacros);
            }
        });
        let needle = self.console.filter.trim().to_lowercase();
        let found: Vec<&MacroInfo> = macros.iter().filter(|m| needle.is_empty() || m.name.to_lowercase().contains(&needle)).collect();
        if found.is_empty() {
            theme::empty(ui, if macros.is_empty() { l.get("con.no_macros") } else { l.get("con.no_macro_found") });
            return;
        }
        let mut chosen: Option<MacroInfo> = None;
        let per_row = (ui.available_width() / 170.0).floor().max(1.0) as usize;
        let per_row = per_row.max(if ui.available_width() >= 310.0 { 2 } else { 1 });
        let h = 60.0;
        theme::scroll().id_salt("makros").auto_shrink(false).show_rows(ui, h, found.len().div_ceil(per_row), |ui, range| {
            for r in range {
                theme::row(ui, per_row, |ui, i, w| {
                    let Some(m) = found.get(r * per_row + i) else { return };
                    // Lange Namen kleiner statt gekürzt: oft unterscheidet sie erst das Ende.
                    let size = match m.name.len() {
                        0..=18 => 14.5,
                        19..=26 => 13.5,
                        _ => 12.0,
                    };
                    let mut btn = Btn::new(&m.name).width(w).height(h).size(size).rows(2);
                    if !m.params.is_empty() {
                        let n = m.params.len();
                        btn = btn.sub(if n == 1 { l.get("con.one_param").to_owned() } else { tr!("con.many_params", n) });
                    }
                    if ui.add_enabled(ready, btn).clicked() {
                        chosen = Some((*m).clone());
                    }
                });
            }
        });
        if let Some(m) = chosen {
            let command = PrinterCommand::RunMacro { name: m.name.clone(), params: String::new() };
            if !m.params.is_empty() {
                self.open_macro(ui.ctx(), m);
            } else if self.job_active() {
                self.confirm_danger(
                    ui.ctx(),
                    &tr!("con.run_macro_title", m.name),
                    l.get("con.run_macro_body").to_owned(),
                    l.get("con.run_btn"),
                    Guard::Ready,
                    vec![AppCommand::Printer(command)],
                );
            } else {
                self.bridge.printer(command);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(text: &str, cols: usize) -> Vec<String> {
        let mut v = Vec::new();
        wrap_line("> ", text, cols, |s| v.push(s));
        v
    }

    #[test]
    fn wrapping() {
        assert_eq!(wrapped("", 20), ["> "]);
        assert_eq!(wrapped("G28 X Y", 20), ["> G28 X Y"]);
        assert_eq!(wrapped("aaaa bbbb cccc", 10), ["> aaaa ", "  bbbb ", "  cccc"]);
        let long = wrapped(&"x".repeat(50), 12);
        assert!(long.iter().all(|l| l.chars().count() <= 12), "{long:?}");
        assert_eq!(long.iter().map(|l| l.trim_start_matches(['>', ' ']).len()).sum::<usize>(), 50);
    }

    #[test]
    fn history() {
        let mut s = State::default();
        s.older();
        assert_eq!(s.input, "");
        for c in ["G28", "M114", "G28"] {
            s.remember(c);
        }
        assert_eq!(s.history, ["M114", "G28"]);
        s.older();
        s.older();
        s.older();
        assert_eq!(s.input, "M114");
        s.newer();
        assert_eq!(s.input, "G28");
        s.newer();
        assert_eq!(s.input, "");
    }
}
