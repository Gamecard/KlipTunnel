//! Farben, Schriften und gemeinsame Bausteine (Modern & Industrial Dark).

use egui::{
    pos2, vec2, Align, Align2, Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Frame, Galley, Id, Margin,
    Order, Pos2, Rect, Response, RichText, Role, ScrollArea, Sense, Stroke, StrokeKind, TextStyle, Ui, UiBuilder, Vec2, Widget,
    WidgetInfo,
};
use std::sync::Arc;

use crate::icons::{self, Icon};

const INTER_REGULAR: &[u8] = include_bytes!("../fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../fonts/Inter-SemiBold.ttf");
const INTER_BOLD: &[u8] = include_bytes!("../fonts/Inter-Bold.ttf");

// Carbon-/Graphit-Flächen
pub const BG: Color32 = Color32::from_rgb(10, 12, 16);
pub const BAR: Color32 = Color32::from_rgb(15, 18, 25);
pub const CARD: Color32 = Color32::from_rgb(20, 24, 33);
pub const SURFACE: Color32 = Color32::from_rgb(26, 32, 44);
pub const FIELD: Color32 = Color32::from_rgb(12, 15, 21);
pub const LINE: Color32 = Color32::from_rgb(38, 46, 61);
pub const LINE_STRONG: Color32 = Color32::from_rgb(56, 68, 90);
pub const BUTTON: Color32 = Color32::from_rgb(33, 40, 54);
pub const BUTTON_LINE: Color32 = Color32::from_rgb(52, 63, 84);

// Text
pub const TEXT: Color32 = Color32::from_rgb(241, 245, 250);
pub const WEAK: Color32 = Color32::from_rgb(148, 162, 182);

// Steuerung & Semantik
pub const ACCENT: Color32 = Color32::from_rgb(28, 126, 236);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(102, 186, 255);
pub const ACCENT_BG: Color32 = Color32::from_rgb(21, 41, 68);
pub const DANGER: Color32 = Color32::from_rgb(212, 38, 48);
pub const DANGER_TEXT: Color32 = Color32::from_rgb(255, 128, 126);
pub const DANGER_BG: Color32 = Color32::from_rgb(56, 20, 24);
pub const OK: Color32 = Color32::from_rgb(52, 212, 138);
pub const OK_BG: Color32 = Color32::from_rgb(18, 48, 36);
pub const WARN: Color32 = Color32::from_rgb(246, 184, 62);
pub const WARN_BG: Color32 = Color32::from_rgb(54, 41, 18);

// Heizer (Thermische Akzente)
pub const EXTRUDER: Color32 = Color32::from_rgb(255, 122, 56);
pub const BED: Color32 = Color32::from_rgb(56, 186, 255);

/// Mindestmaß aller Bedienflächen in Punkten.
pub const TOUCH: f32 = 46.0;
pub const GAP: f32 = 8.0;

/// Vom System belegte Ränder in Punkten.
#[derive(Clone, Copy, Debug, Default)]
pub struct Edges {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

pub fn font_regular(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn font_bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}

pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 { (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8 };
    Color32::from_rgba_unmultiplied(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()), mix(a.a(), b.a()))
}

pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("Inter-Regular".to_owned(), Arc::new(FontData::from_static(INTER_REGULAR)));
    fonts.font_data.insert("Inter-SemiBold".to_owned(), Arc::new(FontData::from_static(INTER_SEMIBOLD)));
    fonts.font_data.insert("Inter-Bold".to_owned(), Arc::new(FontData::from_static(INTER_BOLD)));

    // Hack deckt Pfeile u. a. ab, die der Textschrift fehlen (z. B. in Meldungen des Druckers).
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    prop.insert(0, "Inter-Regular".to_owned());
    if fonts.font_data.contains_key("Hack") {
        if !prop.iter().any(|n| n == "Hack") {
            prop.push("Hack".to_owned());
        }
    } else {
        log::warn!("Schrift „Hack“ fehlt in den egui-Standardschriften");
    }
    let fallbacks = prop.clone();

    let mut semibold = vec!["Inter-SemiBold".to_owned()];
    semibold.extend(fallbacks.iter().cloned());
    fonts.families.insert(FontFamily::Name("semibold".into()), semibold);

    let mut bold = vec!["Inter-Bold".to_owned(), "Inter-SemiBold".to_owned()];
    bold.extend(fallbacks);
    fonts.families.insert(FontFamily::Name("bold".into()), bold);

    ctx.set_fonts(fonts);

    ctx.options_mut(|o| {
        o.theme_preference = egui::ThemePreference::Dark;
        // Kräftiges oder langes Drücken muss als Tippen zählen, gerade beim NOT-AUS.
        o.input_options.max_click_duration = f64::INFINITY;
        o.input_options.max_click_dist = 10.0;
        // Textfelder geben den Fokus schon beim Drücken ab; die Bildschirmtastatur holt ihn im selben Frame zurück.
        o.input_options.surrender_focus_on = egui::SurrenderFocusOn::Presses;
    });
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.text_styles = [
            (TextStyle::Heading, font_semibold(17.5)),
            (TextStyle::Body, font_regular(15.0)),
            (TextStyle::Button, font_semibold(15.0)),
            (TextStyle::Small, font_regular(12.5)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(GAP, GAP);
        // Zeilenhöhe in waagerechten Anordnungen; die Tasten bringen ihre Größe selbst mit.
        s.spacing.interact_size = vec2(TOUCH, 20.0);
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        // Auswählbarer Text würde Wischgesten abfangen.
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.extreme_bg_color = FIELD;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = ACCENT;
        v.selection.stroke = Stroke::new(1.5_f32, ACCENT_TEXT);
        v.text_cursor.stroke = Stroke::new(2.0_f32, ACCENT_TEXT);
        v.widgets.inactive.corner_radius = 10.0.into();
        v.widgets.hovered.corner_radius = 10.0.into();
        v.widgets.active.corner_radius = 10.0.into();
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, LINE_STRONG);
    });
}

/// Senkrechter Rollbereich, der sich auch mit der Maus und schon vor der ersten Berührung durch Ziehen rollen lässt.
pub fn scroll() -> ScrollArea {
    ScrollArea::vertical().scroll_source(egui::containers::scroll_area::ScrollSource::ALL)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).font(font_regular(12.5)).color(WEAK)
}

pub fn semibold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(font_semibold(size))
}

pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(font_bold(size))
}

pub fn card<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_colored(ui, title, LINE, TEXT, add)
}

pub fn card_colored<R>(ui: &mut Ui, title: &str, line: Color32, title_color: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let accented = line != LINE;
    let fill = if accented { blend(CARD, line, 0.07) } else { CARD };
    let border = if accented { blend(LINE, line, 0.55) } else { LINE };
    let r = Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(14)
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.horizontal(|ui| {
                    if accented {
                        let (bar, _) = ui.allocate_exact_size(vec2(3.5, 17.0), Sense::hover());
                        ui.painter().rect_filled(bar, 2.0, line);
                    }
                    ui.label(RichText::new(title).font(font_semibold(16.0)).color(title_color));
                });
                ui.add_space(4.0);
            }
            add(ui)
        });
    ui.add_space(3.0);
    r.inner
}

/// Kompakte Status-Kapsel mit Leuchtpunkt.
pub fn pill(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) {
    let galley = layout_font(ui, text, font_semibold(12.5), fg, f32::INFINITY, 1, Align::Min);
    let w = galley.size().x + 28.0;
    let h = 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    let p = ui.painter();
    p.rect_filled(rect, h / 2.0, bg);
    p.rect_stroke(rect, h / 2.0, Stroke::new(1.0_f32, blend(bg, fg, 0.38)), StrokeKind::Inside);
    let c = pos2(rect.left() + 11.0, rect.center().y);
    p.circle_filled(c, 3.5, fg);
    p.galley(pos2(rect.left() + 19.0, rect.center().y - galley.size().y / 2.0), galley, fg);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Normal,
    Primary,
    Danger,
}

pub struct Btn<'a> {
    text: &'a str,
    sub: Option<String>,
    icon: Option<Icon>,
    kind: Kind,
    tint: Option<Color32>,
    selected: bool,
    width: Option<f32>,
    height: f32,
    size: f32,
    rows: usize,
    align: Align,
    label: Option<String>,
}

impl<'a> Btn<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            sub: None,
            icon: None,
            kind: Kind::Normal,
            tint: None,
            selected: false,
            width: None,
            height: TOUCH,
            size: 15.0,
            rows: 1,
            align: Align::Center,
            label: None,
        }
    }

    /// Nur Symbol; `label` benennt die Taste für Bedienhilfen.
    pub fn icon_only(icon: Icon, label: impl Into<String>) -> Self {
        Self { icon: Some(icon), label: Some(label.into()), width: Some(TOUCH), ..Self::new("") }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }
    pub fn primary(self) -> Self {
        self.kind(Kind::Primary)
    }
    pub fn danger(self) -> Self {
        self.kind(Kind::Danger)
    }
    /// Dezenter Farbakzent für Rahmen und Fläche bei Normal-Tasten.
    pub fn tint(mut self, color: Color32) -> Self {
        self.tint = Some(color);
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = rows;
        self
    }
    pub fn left(mut self) -> Self {
        self.align = Align::Min;
        self
    }
    pub fn sub(mut self, sub: impl Into<String>) -> Self {
        self.sub = Some(sub.into());
        self
    }
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

impl Widget for Btn<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        // Schmale Tasten brauchen den Platz für den Text.
        let pad = if self.width.is_some_and(|w| w < 100.0) { 6.0 } else { 12.0 };
        let (fill, border, fg, sub_fg) = match (self.selected, self.kind, self.tint) {
            (true, _, _) | (false, Kind::Primary, _) => (
                ACCENT,
                Color32::from_rgba_unmultiplied(150, 208, 255, 72),
                Color32::WHITE,
                Color32::from_white_alpha(220),
            ),
            (false, Kind::Danger, _) => (
                DANGER,
                Color32::from_rgba_unmultiplied(255, 165, 165, 95),
                Color32::WHITE,
                Color32::from_white_alpha(220),
            ),
            (false, Kind::Normal, Some(tint)) => (
                blend(SURFACE, tint, 0.14),
                blend(BUTTON_LINE, tint, 0.55),
                TEXT,
                blend(WEAK, tint, 0.35),
            ),
            (false, Kind::Normal, None) => (BUTTON, BUTTON_LINE, TEXT, WEAK),
        };
        let icon_w = match (self.icon, self.text.is_empty()) {
            (None, _) => 0.0,
            (Some(_), true) => 20.0,
            (Some(_), false) => 19.0 + 7.0,
        };
        let max_text = (self.width.unwrap_or(ui.available_width()) - 2.0 * pad - icon_w).max(8.0);
        let galley = layout_font(ui, self.text, font_semibold(self.size), fg, max_text, self.rows, self.align);
        let sub = self.sub.as_ref().map(|s| layout_font(ui, s, font_regular(12.5), sub_fg, max_text, 1, self.align));
        let text_w = galley.size().x.max(sub.as_ref().map_or(0.0, |g| g.size().x));
        let width = self.width.unwrap_or((text_w + icon_w + 2.0 * pad).max(TOUCH));
        let (rect, resp) = ui.allocate_exact_size(vec2(width, self.height), Sense::click());
        resp.widget_info(|| {
            let label = self.label.clone().unwrap_or_else(|| self.text.to_owned());
            WidgetInfo::selected(Role::Button, ui.is_enabled(), self.selected, label)
        });
        if !ui.is_rect_visible(rect) {
            return resp;
        }

        let p = ui.painter();
        let (bg, stroke_col) = if resp.is_pointer_button_down_on() {
            (lighten(fill, 24), lighten(border, 26))
        } else if resp.hovered() {
            (lighten(fill, 10), lighten(border, 12))
        } else {
            (fill, border)
        };
        p.rect_filled(rect, 10.0, bg);
        p.rect_stroke(rect, 10.0, Stroke::new(1.0_f32, stroke_col), StrokeKind::Inside);
        if resp.has_focus() {
            p.rect_stroke(rect, 10.0, Stroke::new(2.0_f32, ACCENT_TEXT), StrokeKind::Inside);
        }

        let total = text_w + icon_w;
        let mut x = match self.align {
            Align::Min => rect.left() + pad,
            _ => rect.center().x - total / 2.0,
        };
        if let Some(icon) = self.icon {
            let s = if self.text.is_empty() { 20.0 } else { 19.0 };
            let icon_color = match (self.selected, self.kind, self.tint) {
                (false, Kind::Normal, Some(t)) => t,
                _ => fg,
            };
            icons::paint(p, icon, Rect::from_center_size(pos2(x + s / 2.0, rect.center().y), Vec2::splat(s)), icon_color);
            x += icon_w;
        }
        let gap = 2.0;
        let h = galley.size().y + sub.as_ref().map_or(0.0, |g| g.size().y + gap);
        let mut y = rect.center().y - h / 2.0;
        for g in std::iter::once(galley).chain(sub) {
            let gx = match self.align {
                Align::Min => x,
                _ => x + text_w / 2.0,
            };
            let h = g.size().y;
            p.galley(pos2(gx, y), g, fg);
            y += h + gap;
        }
        resp
    }
}

fn lighten(c: Color32, by: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(
        c.r().saturating_add(by),
        c.g().saturating_add(by),
        c.b().saturating_add(by),
        c.a(),
    )
}

/// Text mit Zeilengrenze; was nicht passt, endet mit „…“.
pub fn layout(ui: &Ui, text: &str, size: f32, color: Color32, max_width: f32, rows: usize, align: Align) -> Arc<Galley> {
    layout_font(ui, text, font_regular(size), color, max_width, rows, align)
}

pub fn layout_semibold(ui: &Ui, text: &str, size: f32, color: Color32, max_width: f32, rows: usize, align: Align) -> Arc<Galley> {
    layout_font(ui, text, font_semibold(size), color, max_width, rows, align)
}

pub fn layout_bold(ui: &Ui, text: &str, size: f32, color: Color32, max_width: f32, rows: usize, align: Align) -> Arc<Galley> {
    layout_font(ui, text, font_bold(size), color, max_width, rows, align)
}

pub fn layout_font(ui: &Ui, text: &str, font: FontId, color: Color32, max_width: f32, rows: usize, align: Align) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, max_width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    job.halign = align;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// `n` gleich breite Tasten nebeneinander; die Closure bekommt Index und Breite.
pub fn row(ui: &mut Ui, n: usize, mut add: impl FnMut(&mut Ui, usize, f32)) {
    let w = ((ui.available_width() - GAP * (n as f32 - 1.0)) / n as f32).floor().max(TOUCH);
    ui.horizontal(|ui| {
        for i in 0..n {
            add(ui, i, w);
        }
    });
}

/// Zeichnet an fester Stelle über bereits belegtem Platz, ohne die laufende Anordnung zu verschieben.
pub fn place<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(Align::Min)));
    add(&mut child)
}

/// Bereich fester Größe, der seinen Inhalt untereinander anordnet (für Spalten in einer waagerechten Anordnung).
pub fn column<R>(ui: &mut Ui, size: Vec2, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(size.max(Vec2::ZERO), egui::Layout::top_down(Align::Min), |ui| {
        ui.set_width(size.x.max(0.0));
        add(ui)
    })
    .inner
}

/// Umschalter mit mehreren Möglichkeiten als zusammenhängende Leiste; `true`, wenn sich die Auswahl geändert hat.
pub fn segments<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let before = *value;
    Frame::new()
        .fill(FIELD)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(11)
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            let n = options.len().max(1);
            let gap = 3.0;
            let w = ((ui.available_width() - gap * (n as f32 - 1.0)) / n as f32).floor().max(TOUCH);
            ui.spacing_mut().item_spacing.x = gap;
            ui.horizontal(|ui| {
                for &(v, text) in options {
                    let selected = *value == v;
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, TOUCH), Sense::click());
                    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, text));
                    let p = ui.painter();
                    if selected {
                        p.rect_filled(rect, 8.0, ACCENT);
                        p.rect_stroke(rect, 8.0, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(150, 208, 255, 72)), StrokeKind::Inside);
                    } else if resp.is_pointer_button_down_on() {
                        p.rect_filled(rect, 8.0, BUTTON);
                    } else if resp.hovered() {
                        p.rect_filled(rect, 8.0, SURFACE);
                    }
                    let fg = if selected { Color32::WHITE } else { WEAK };
                    let g = layout_semibold(ui, text, 14.5, fg, (w - 8.0).max(8.0), 1, Align::Center);
                    p.galley(pos2(rect.center().x, rect.center().y - g.size().y / 2.0), g, fg);
                    if resp.clicked() {
                        *value = v;
                    }
                }
            });
        });
    *value != before
}

pub fn progress(ui: &mut Ui, fraction: f32, color: Color32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    resp.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, "Fortschritt"));
    let p = ui.painter();
    p.rect_filled(rect, 5.0, FIELD);
    p.rect_stroke(rect, 5.0, Stroke::new(1.0_f32, LINE), StrokeKind::Inside);
    if f > 0.0 {
        let w = (rect.width() * f).max(10.0);
        let fill_rect = Rect::from_min_size(rect.min, vec2(w, rect.height()));
        p.rect_filled(fill_rect, 5.0, color);
        let gloss = Rect::from_min_size(rect.min + vec2(2.0, 1.0), vec2((w - 4.0).max(0.0), 2.5));
        if gloss.width() > 2.0 {
            p.rect_filled(gloss, 1.5, Color32::from_white_alpha(48));
        }
    }
}

/// Kennzahl-Kachel: kleine Beschriftung über dem Wert.
pub fn stat(ui: &mut Ui, width: f32, label: &str, value: &str) {
    stat_colored(ui, width, label, value, None);
}

/// Kennzahl-Kachel mit optionalem farbigem Akzentstreifen links.
pub fn stat_colored(ui: &mut Ui, width: f32, label: &str, value: &str, accent: Option<Color32>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{label}: {value}")));
    let p = ui.painter();
    p.rect_filled(rect, 10.0, SURFACE);
    p.rect_stroke(rect, 10.0, Stroke::new(1.0_f32, LINE), StrokeKind::Inside);
    let left_pad = if let Some(c) = accent {
        let bar = Rect::from_min_size(rect.min + vec2(6.0, 10.0), vec2(3.0, rect.height() - 20.0));
        p.rect_filled(bar, 1.5, c);
        15.0
    } else {
        11.0
    };
    let text_w = (width - left_pad - 10.0).max(12.0);
    let a = layout(ui, label, 12.0, WEAK, text_w, 1, Align::Min);
    let b = layout_semibold(ui, value, 15.5, TEXT, text_w, 1, Align::Min);
    p.galley(rect.min + vec2(left_pad, 7.0), a, WEAK);
    p.galley(rect.min + vec2(left_pad, 25.0), b, TEXT);
}

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 20.0), Sense::hover());
    dot_at(ui.painter(), rect.center(), color);
}

pub fn dot_at(p: &egui::Painter, center: Pos2, color: Color32) {
    p.circle_filled(center, 8.5, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 42));
    p.circle_filled(center, 4.5, color);
}

/// Hinweisbox mit Warnzeichen.
pub fn hint(ui: &mut Ui, text: &str, color: Color32) {
    let w = ui.available_width();
    let pad_x = 11.0;
    let pad_y = 9.0;
    let galley = layout(ui, text, 13.5, color, (w - 2.0 * pad_x - 26.0).max(20.0), 20, Align::Min);
    let h = (galley.size().y + 2.0 * pad_y).max(36.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    let p = ui.painter();
    p.rect_filled(rect, 10.0, blend(FIELD, color, 0.12));
    p.rect_stroke(rect, 10.0, Stroke::new(1.0_f32, blend(LINE, color, 0.42)), StrokeKind::Inside);
    icons::warning(p, rect.left_top() + vec2(pad_x + 8.0, pad_y + 9.0), 15.0, color);
    p.galley(pos2(rect.left() + pad_x + 25.0, rect.top() + pad_y), galley, color);
}

/// Mittiger Text für leere Zustände.
pub fn empty(ui: &mut Ui, text: &str) {
    ui.add_space(16.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).color(WEAK)));
    ui.add_space(16.0);
}

/// Dialog in `area` über abgedunkeltem Hintergrund `cover`; `true`, wenn daneben getippt wurde.
///
/// Bewusst kein `egui::Modal`: das würde auch den NOT-AUS in der Kopfleiste sperren.
pub fn dialog(ctx: &Context, id: &str, (cover, area): (Rect, Rect), order: Order, max_width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let id = Id::unique(("dialog", id));
    let last_height: Option<f32> = ctx.data(|d| d.get_temp(id));
    let margin = 16.0;
    let width = (area.width() - 20.0).min(max_width);
    let max_height = (area.height() - 12.0).max(80.0);
    let height = last_height.unwrap_or(max_height).min(max_height);
    let top_left = pos2(area.center().x - width / 2.0, (area.center().y - height / 2.0).max(area.top() + 6.0));

    let out = egui::Area::new(id)
        .order(order)
        .fixed_pos(cover.min)
        .constrain(false)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_clip_rect(cover);
            // Auch Ziehen abfangen, sonst rollt der Inhalt dahinter.
            let backdrop = ui.allocate_rect(cover, Sense::click_and_drag());
            ui.painter().rect_filled(cover, 0.0, Color32::from_black_alpha(195));
            let mut child = ui.new_child(
                UiBuilder::new().max_rect(Rect::from_min_size(top_left, vec2(width, max_height))).layout(egui::Layout::top_down(Align::Min)),
            );
            if last_height.is_none() {
                // Höhe noch unbekannt: einen Durchlauf unsichtbar messen.
                child.set_invisible();
                ctx.request_repaint();
            }
            let frame = Frame::new()
                .fill(CARD)
                .stroke(Stroke::new(1.0_f32, LINE_STRONG))
                .corner_radius(16)
                .inner_margin(Margin::same(margin as i8))
                .show(&mut child, |ui| {
                    ui.set_width(width - 2.0 * margin);
                    scroll()
                        .id_salt(id)
                        .max_height(max_height - 2.0 * margin - 2.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            // Rand, sonst schneidet der Rollbereich die Feldrahmen an oder der Rollbalken verdeckt sie.
                            let right = if last_height.is_some_and(|h| h > max_height) { 7 } else { 1 };
                            Frame::new().inner_margin(Margin { left: 1, right, top: 1, bottom: 1 }).show(ui, add);
                        })
                        .content_size
                        .y
                });
            let needed = frame.inner + 2.0 * margin + 2.0;
            let tapped_outside = backdrop.clicked()
                && backdrop.interact_pointer_pos().is_some_and(|p| !frame.response.rect.contains(p));
            (needed, tapped_outside)
        });
    let (needed, tapped_outside) = out.inner;
    if last_height.is_none_or(|h| (h - needed).abs() > 0.5) {
        ctx.data_mut(|d| d.insert_temp(id, needed));
        ctx.request_repaint();
    }
    tapped_outside
}

/// Nach dem Schließen vergessen, damit der nächste Dialog gleicher Art neu gemessen wird.
pub fn forget_dialog(ctx: &Context, id: &str) {
    ctx.data_mut(|d| d.remove::<f32>(Id::unique(("dialog", id))));
}

pub fn text_at(ui: &Ui, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) -> Rect {
    ui.painter().text(pos, anchor, text, font_regular(size), color)
}

pub fn text_semibold_at(ui: &Ui, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) -> Rect {
    ui.painter().text(pos, anchor, text, font_semibold(size), color)
}

pub fn text_bold_at(ui: &Ui, pos: Pos2, anchor: Align2, text: &str, size: f32, color: Color32) -> Rect {
    ui.painter().text(pos, anchor, text, font_bold(size), color)
}
