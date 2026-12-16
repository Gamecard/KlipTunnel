//! Farben, Schriften und gemeinsame Bausteine.

use egui::{
    pos2, vec2, Align, Align2, Color32, Context, FontDefinitions, FontFamily, FontId, Frame, Galley, Id, Margin,
    Order, Pos2, Rect, Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextStyle, Ui, UiBuilder, Vec2, Widget,
    WidgetInfo, Role,
};
use std::sync::Arc;

use crate::icons::{self, Icon};

pub const BG: Color32 = Color32::from_rgb(14, 17, 22);
pub const BAR: Color32 = Color32::from_rgb(22, 27, 34);
pub const CARD: Color32 = Color32::from_rgb(26, 32, 40);
pub const LINE: Color32 = Color32::from_rgb(50, 60, 73);
pub const FIELD: Color32 = Color32::from_rgb(15, 19, 24);
pub const BUTTON: Color32 = Color32::from_rgb(48, 58, 71);
pub const TEXT: Color32 = Color32::from_rgb(236, 240, 245);
pub const WEAK: Color32 = Color32::from_rgb(170, 181, 195);
pub const ACCENT: Color32 = Color32::from_rgb(32, 110, 196);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(120, 186, 255);
pub const DANGER: Color32 = Color32::from_rgb(200, 34, 42);
pub const DANGER_TEXT: Color32 = Color32::from_rgb(255, 138, 132);
pub const OK: Color32 = Color32::from_rgb(92, 206, 146);
pub const WARN: Color32 = Color32::from_rgb(246, 192, 92);
pub const EXTRUDER: Color32 = Color32::from_rgb(255, 146, 92);
pub const BED: Color32 = Color32::from_rgb(98, 172, 255);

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

pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    // Hack deckt Pfeile u. a. ab, die der Textschrift fehlen (z. B. in Meldungen des Druckers).
    if fonts.font_data.contains_key("Hack") {
        fonts.families.entry(FontFamily::Proportional).or_default().push("Hack".to_owned());
    } else {
        log::warn!("Schrift „Hack“ fehlt in den egui-Standardschriften");
    }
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
            (TextStyle::Heading, FontId::proportional(18.0)),
            (TextStyle::Body, FontId::proportional(15.5)),
            (TextStyle::Button, FontId::proportional(15.5)),
            (TextStyle::Small, FontId::proportional(13.0)),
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
    });
}

/// Senkrechter Rollbereich, der sich auch mit der Maus und schon vor der ersten Berührung durch Ziehen rollen lässt.
pub fn scroll() -> ScrollArea {
    ScrollArea::vertical().scroll_source(egui::containers::scroll_area::ScrollSource::ALL)
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).color(WEAK)
}

pub fn card<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_colored(ui, title, LINE, TEXT, add)
}

pub fn card_colored<R>(ui: &mut Ui, title: &str, line: Color32, title_color: Color32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let r = Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, line))
        .corner_radius(10)
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !title.is_empty() {
                ui.label(RichText::new(title).size(17.0).color(title_color));
                ui.add_space(2.0);
            }
            add(ui)
        });
    ui.add_space(2.0);
    r.inner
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
            selected: false,
            width: None,
            height: TOUCH,
            size: 15.5,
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
        let pad = if self.width.is_some_and(|w| w < 100.0) { 5.0 } else { 10.0 };
        let (fill, fg) = match (self.selected, self.kind) {
            (true, _) | (false, Kind::Primary) => (ACCENT, Color32::WHITE),
            (false, Kind::Normal) => (BUTTON, TEXT),
            (false, Kind::Danger) => (DANGER, Color32::WHITE),
        };
        let icon_w = match (self.icon, self.text.is_empty()) {
            (None, _) => 0.0,
            (Some(_), true) => 22.0,
            (Some(_), false) => 20.0 + 7.0,
        };
        let max_text = (self.width.unwrap_or(ui.available_width()) - 2.0 * pad - icon_w).max(8.0);
        let galley = layout(ui, self.text, self.size, fg, max_text, self.rows, self.align);
        let sub = self.sub.as_ref().map(|s| {
            let c = if fill == ACCENT || fill == DANGER { Color32::from_white_alpha(225) } else { WEAK };
            layout(ui, s, 13.0, c, max_text, 1, self.align)
        });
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
        let mut bg = fill;
        if resp.is_pointer_button_down_on() {
            bg = lighten(fill, 28);
        } else if resp.hovered() {
            bg = lighten(fill, 10);
        }
        p.rect_filled(rect, 8.0, bg);
        if resp.has_focus() {
            p.rect_stroke(rect, 8.0, Stroke::new(2.0_f32, ACCENT_TEXT), StrokeKind::Inside);
        }

        let total = text_w + icon_w;
        let mut x = match self.align {
            Align::Min => rect.left() + pad,
            _ => rect.center().x - total / 2.0,
        };
        if let Some(icon) = self.icon {
            let s = if self.text.is_empty() { 22.0 } else { 20.0 };
            icons::paint(p, icon, Rect::from_center_size(pos2(x + s / 2.0, rect.center().y), Vec2::splat(s)), fg);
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
    Color32::from_rgb(c.r().saturating_add(by), c.g().saturating_add(by), c.b().saturating_add(by))
}

/// Text mit Zeilengrenze; was nicht passt, endet mit „…“.
pub fn layout(ui: &Ui, text: &str, size: f32, color: Color32, max_width: f32, rows: usize, align: Align) -> Arc<Galley> {
    layout_font(ui, text, FontId::proportional(size), color, max_width, rows, align)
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

/// Umschalter mit mehreren Möglichkeiten; `true`, wenn sich die Auswahl geändert hat.
pub fn segments<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let before = *value;
    row(ui, options.len(), |ui, i, w| {
        let (v, text) = options[i];
        if ui.add(Btn::new(text).width(w).selected(*value == v)).clicked() {
            *value = v;
        }
    });
    *value != before
}

pub fn progress(ui: &mut Ui, fraction: f32, color: Color32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
    let f = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    resp.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, "Fortschritt"));
    ui.painter().rect_filled(rect, 7.0, FIELD);
    if f > 0.0 {
        let w = (rect.width() * f).max(14.0);
        ui.painter().rect_filled(Rect::from_min_size(rect.min, vec2(w, rect.height())), 7.0, color);
    }
}

/// Kennzahl: kleine Beschriftung über dem Wert.
pub fn stat(ui: &mut Ui, width: f32, label: &str, value: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 42.0), Sense::hover());
    let a = layout(ui, label, 13.0, WEAK, width, 1, Align::Min);
    let b = layout(ui, value, 16.5, TEXT, width, 1, Align::Min);
    ui.painter().galley(rect.min, a, WEAK);
    ui.painter().galley(rect.min + vec2(0.0, 18.0), b, TEXT);
}

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

/// Hinweiszeile mit Warnzeichen.
pub fn hint(ui: &mut Ui, text: &str, color: Color32) {
    let w = ui.available_width();
    let galley = layout(ui, text, 14.0, color, w - 28.0, 20, Align::Min);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, galley.size().y.max(20.0)), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    icons::warning(ui.painter(), rect.left_top() + vec2(10.0, 10.0), 15.0, color);
    ui.painter().galley(pos2(rect.left() + 28.0, rect.top()), galley, color);
}

/// Mittiger Text für leere Zustände.
pub fn empty(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).color(WEAK)));
    ui.add_space(14.0);
}

/// Dialog in `area` über abgedunkeltem Hintergrund `cover`; `true`, wenn daneben getippt wurde.
///
/// Bewusst kein `egui::Modal`: das würde auch den NOT-AUS in der Kopfleiste sperren.
pub fn dialog(ctx: &Context, id: &str, (cover, area): (Rect, Rect), order: Order, max_width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let id = Id::unique(("dialog", id));
    let last_height: Option<f32> = ctx.data(|d| d.get_temp(id));
    let margin = 14.0;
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
            ui.painter().rect_filled(cover, 0.0, Color32::from_black_alpha(175));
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
                .stroke(Stroke::new(1.0_f32, LINE))
                .corner_radius(12)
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
    ui.painter().text(pos, anchor, text, FontId::proportional(size), color)
}
