//! Eigene Bildschirmtastatur: erzeugt egui-Ereignisse für das fokussierte Textfeld.
//!
//! Android liefert mit `native-activity` keine Texteingabe der Systemtastatur. egui nimmt einem Feld bei jedem
//! Druck außerhalb den Fokus; deshalb merkt sich die Tastatur das Ziel, gibt ihm den Fokus am Frame-Ende zurück und
//! stellt die Tasten erst im nächsten Frame zu.

use std::collections::HashMap;

use core_types::{i18n, tr, UiHost};
use egui::text::CCursorRange;
use egui::text_edit::TextEditState;
use egui::{
    pos2, vec2, Align2, Context, Event, Frame, Id, Key, Modifiers, Pos2, Rect, Response, RichText,
    Role, Sense, TextEdit, Ui, WidgetInfo,
};

use crate::icons::{self, Icon};
use crate::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    /// Großbuchstaben als Voreinstellung
    Gcode,
    Url,
    /// IP/Hostname: Ziffernblock mit Punkt und Doppelpunkt, umschaltbar auf Buchstaben
    Host,
    Integer,
    Decimal,
    Multiline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    Letters,
    Symbols,
    Pad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shift {
    Off,
    Once,
    Lock,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum K {
    Ch(char),
    Space,
    Shift,
    Backspace,
    Left,
    Right,
    Paste,
    Enter,
    Done,
    To(Layer),
    None,
}

/// Taste mit Breite in Rastereinheiten.
type Row = Vec<(K, f32)>;

#[derive(Clone, Copy)]
struct Repeat {
    key: K,
    next: f64,
}

pub struct Keyboard {
    pub enabled: bool,
    target: Option<(Id, FieldKind)>,
    registry: HashMap<Id, FieldKind>,
    layer: Layer,
    shift: Shift,
    last_shift_tap: f64,
    queue: Vec<Event>,
    /// Feld, das am Ende des Frames den Fokus zurückbekommt, samt seiner Markierung von vorher
    refocus: Option<(Id, Option<CCursorRange>)>,
    /// Feld, das in diesem Frame den Fokus endgültig verloren hat
    blurred: Option<Id>,
    unfocused_frames: u8,
    scroll_frames: u8,
    last_screen: egui::Vec2,
    repeat: Option<Repeat>,
    pressed: Option<(K, f64)>,
    message: Option<(String, f64)>,
    rect: Rect,
}

pub struct Field<'a> {
    pub id: Id,
    pub label: &'a str,
    pub text: &'a mut String,
    pub kind: FieldKind,
    pub hint: &'a str,
    pub password: bool,
    pub width: f32,
}

impl<'a> Field<'a> {
    pub fn new(id: impl std::hash::Hash + std::fmt::Debug, label: &'a str, text: &'a mut String, kind: FieldKind) -> Self {
        Self { id: Id::unique(id), label, text, kind, hint: "", password: false, width: f32::INFINITY }
    }
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }
    pub fn password(mut self) -> Self {
        self.password = true;
        self
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
}

fn chars_scaled(s: &str, target_width: f32) -> Row {
    let count = s.chars().count();
    if count == 0 {
        return vec![(K::None, target_width)];
    }
    let w = target_width / count as f32;
    s.chars().map(|c| (K::Ch(c), w)).collect()
}

fn chars_centered(s: &str, target_width: f32) -> Row {
    let count = s.chars().count();
    if count == 0 {
        return vec![(K::None, target_width)];
    }
    let total = count as f32;
    if total >= target_width - 0.01 {
        return chars_scaled(s, target_width);
    }
    let pad = (target_width - total) / 2.0;
    let mut row = Vec::with_capacity(count + 2);
    row.push((K::None, pad));
    row.extend(s.chars().map(|c| (K::Ch(c), 1.0)));
    row.push((K::None, pad));
    row
}

impl Keyboard {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            target: None,
            registry: HashMap::new(),
            layer: Layer::Letters,
            shift: Shift::Off,
            last_shift_tap: f64::NEG_INFINITY,
            queue: Vec::new(),
            refocus: None,
            blurred: None,
            unfocused_frames: 0,
            scroll_frames: 0,
            last_screen: egui::Vec2::ZERO,
            repeat: None,
            pressed: None,
            message: None,
            rect: Rect::NOTHING,
        }
    }

    pub fn visible(&self) -> bool {
        self.enabled && self.target.is_some()
    }

    /// Oberkante der Tastatur, sonst die Unterkante des Bildschirms
    pub fn top(&self, screen: Rect) -> f32 {
        if self.visible() && self.rect.is_positive() { self.rect.top() } else { screen.bottom() }
    }

    /// Das Feld hat den Fokus verloren (nicht nur kurz durch einen Tastendruck der Bildschirmtastatur).
    pub fn blurred(&self, id: Id) -> bool {
        self.blurred == Some(id)
    }

    pub fn focus(&mut self, ctx: &Context, id: Id) {
        ctx.memory_mut(|m| m.request_focus(id));
    }

    pub fn close(&mut self, ctx: &Context) {
        if let Some((id, _)) = self.target.take() {
            ctx.memory_mut(|m| m.surrender_focus(id));
            self.blurred = Some(id);
        }
        self.queue.clear();
        self.refocus = None;
        self.repeat = None;
        ctx.request_repaint();
    }

    /// Vor allen Feldern aufrufen: Ziel bestimmen und wartende Tasten zustellen.
    pub fn begin(&mut self, ctx: &Context) {
        self.blurred = None;
        let focused = ctx
            .memory(|m| m.focused())
            .and_then(|id| self.registry.get(&id).map(|kind| (id, *kind)));
        self.registry.clear();

        match focused {
            Some(new) => {
                self.unfocused_frames = 0;
                if self.target != Some(new) {
                    self.blurred = self.target.map(|t| t.0).filter(|id| *id != new.0);
                    self.target = Some(new);
                    self.scroll_frames = 3;
                    self.repeat = None;
                    self.layer = match new.1 {
                        FieldKind::Integer | FieldKind::Decimal | FieldKind::Host => Layer::Pad,
                        _ => Layer::Letters,
                    };
                    self.shift = if new.1 == FieldKind::Gcode { Shift::Lock } else { Shift::Off };
                }
            }
            None => self.release_target(ctx),
        }

        if self.target.is_some() && focused.is_some() {
            if !self.queue.is_empty() {
                let queue = std::mem::take(&mut self.queue);
                ctx.input_mut(|i| i.events.extend(queue));
            }
        } else {
            self.queue.clear();
        }

        // Nach Drehen des Geräts liegt das Feld woanders.
        let screen = ctx.viewport_rect().size();
        if screen != self.last_screen {
            self.last_screen = screen;
            self.scroll_frames = 3;
        }
    }

    /// Verschwände die Tastatur schon beim Drücken, spränge der Inhalt unter dem Finger weg und der Tipp auf die
    /// eigentliche Taste ginge verloren. Deshalb erst nach dem Loslassen schließen; nach einem Wischen bleibt sie offen.
    fn release_target(&mut self, ctx: &Context) {
        let Some((id, _)) = self.target else { return };
        let (down, dragged) = ctx.input(|i| {
            let p = &i.pointer;
            let moved = p.press_origin().zip(p.latest_pos()).is_some_and(|(a, b)| a.distance(b) > 10.0);
            (p.any_down(), moved || p.is_decidedly_dragging())
        });
        if down {
            self.unfocused_frames = if dragged { u8::MAX } else { 0 };
            return;
        }
        if self.unfocused_frames == u8::MAX {
            self.unfocused_frames = 0;
            self.refocus = Some((id, None));
            ctx.request_repaint();
        } else if self.unfocused_frames >= 1 {
            self.target = None;
            self.blurred = Some(id);
            self.repeat = None;
            ctx.request_repaint();
        } else {
            self.unfocused_frames += 1;
            ctx.request_repaint();
        }
    }

    /// Textfeld mit Beschriftung. Alle Textfelder der App laufen hierüber.
    pub fn field(&mut self, ui: &mut Ui, field: Field<'_>) -> Response {
        let Field { id, label, text, kind, hint, password, width } = field;
        let width = width.min(ui.available_width());
        self.registry.insert(id, kind);
        let mut inner = |ui: &mut Ui, me: &mut Self| {
            let label_resp = (!label.is_empty()).then(|| ui.label(theme::small(label)));
            // Sichtbares Feld samt Rand
            let (resp, outer) = if kind == FieldKind::Multiline {
                let max = (ui.ctx().viewport_rect().height() * 0.28).clamp(90.0, 220.0);
                let focused = ui.memory(|m| m.has_focus(id));
                let frame = Frame::new()
                    .fill(theme::FIELD)
                    .stroke(egui::Stroke::new(if focused { 1.5_f32 } else { 1.0_f32 }, if focused { theme::ACCENT_TEXT } else { theme::LINE_STRONG }))
                    .corner_radius(10)
                    .show(ui, |ui| {
                        theme::scroll()
                            .id_salt(id.with("scroll"))
                            .max_height(max)
                            .show(ui, |ui| {
                                ui.add(
                                    TextEdit::multiline(text)
                                        .id(id)
                                        .frame(Frame::NONE.inner_margin(egui::Margin::symmetric(12, 10)))
                                        .font(egui::TextStyle::Monospace)
                                        .hint_text(RichText::new(hint).color(theme::WEAK))
                                        .desired_rows(5)
                                        .desired_width(width),
                                )
                            })
                            .inner
                    });
                (frame.inner, frame.response.rect)
            } else {
                let resp = ui.add(
                    TextEdit::singleline(text)
                        .id(id)
                        .password(password)
                        .margin(egui::Margin::symmetric(12, 4))
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(vec2(width, theme::TOUCH))
                        .hint_text(RichText::new(hint).color(theme::WEAK))
                        .desired_width(width),
                );
                let outer = resp.rect;
                (resp, outer)
            };
            if kind != FieldKind::Multiline {
                let (w_s, c_s) = if resp.has_focus() { (1.5_f32, theme::ACCENT_TEXT) } else { (1.0_f32, theme::LINE_STRONG) };
                ui.painter().rect_stroke(outer, 10.0, egui::Stroke::new(w_s, c_s), egui::StrokeKind::Inside);
            }
            if me.enabled && me.scroll_frames > 0 && me.target.is_some_and(|t| t.0 == id) {
                let rect = outer.expand2(vec2(0.0, 24.0));
                // Was nicht ganz hineinpasst, wenigstens mit dem Anfang zeigen.
                let fits = rect.height() <= ui.clip_rect().height();
                let align = Some(if fits { egui::Align::Center } else { egui::Align::Min });
                ui.scroll_to_rect_animation(rect, align, egui::style::ScrollAnimation::none());
            }
            match label_resp {
                Some(l) => resp.labelled_by(l.id),
                None => resp,
            }
        };
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            inner(ui, self)
        })
        .inner
    }

    /// Tastenreihen und ihre Gesamtbreite in Rastereinheiten.
    fn rows(&self, kind: FieldKind, wide: bool) -> (Vec<Row>, f32) {
        let l = i18n::current();
        let (toggle, row1, row2, c_str, left) = match self.layer {
            Layer::Pad => return (pad_rows(kind), 4.0),
            Layer::Symbols => (
                K::To(Layer::Letters),
                chars_scaled("!\"#$%&/()=?", 11.0),
                chars_centered("+-*_:;,.'@\\", 11.0),
                "[]{}<>|~",
                K::Ch('^'),
            ),
            Layer::Letters => (
                K::To(Layer::Symbols),
                chars_scaled(l.get("kb.row1"), 11.0),
                chars_centered(l.get("kb.row2"), 11.0),
                l.get("kb.row3"),
                K::Shift,
            ),
        };
        let c_count = c_str.chars().count();
        let (side_w, c_key_w) = if c_count <= 8 {
            ((11.0 - c_count as f32) / 2.0, 1.0)
        } else {
            (1.5, 8.0 / c_count as f32)
        };
        let mut third = vec![(left, side_w)];
        third.extend(c_str.chars().map(|c| (K::Ch(c), c_key_w)));
        third.push((K::Backspace, side_w));
        // Im Adressfeld führt diese Taste zurück zum Ziffernblock; „_“ kommt in Hostnamen nicht vor.
        let second = if kind == FieldKind::Host { K::To(Layer::Pad) } else { K::Ch('_') };
        let mut rows = vec![row1, row2, third, vec![(toggle, 1.7), (second, 1.0), (K::Ch('-'), 1.0)]];

        if wide {
            // Querformat: Ziffernblock und Werkzeuge rechts statt eigener Zeilen.
            rows[3].extend([(K::Space, 4.3), (K::Ch(':'), 1.0), (K::Ch('/'), 1.0), (K::Ch('='), 1.0)]);
            let tools = [
                vec![(K::Done, 1.5)],
                vec![(K::Paste, 1.5)],
                vec![(K::Left, 0.75), (K::Right, 0.75)],
                vec![(K::Enter, 1.5)],
            ];
            for ((row, digits), tools) in rows.iter_mut().zip(["789", "456", "123", ",0."]).zip(tools) {
                row.push((K::None, 0.3));
                row.extend(digits.chars().map(|c| (K::Ch(c), 1.0)));
                row.push((K::None, 0.2));
                row.extend(tools);
            }
            (rows, 16.0)
        } else {
            rows[3].extend([(K::Space, 3.3), (K::Ch(':'), 1.0), (K::Ch('.'), 1.0), (K::Enter, 2.0)]);
            rows.insert(0, "1234567890".chars().map(|c| (K::Ch(c), 1.1)).collect());
            rows.insert(0, vec![(K::Paste, 3.5), (K::Left, 2.0), (K::Right, 2.0), (K::Done, 3.5)]);
            (rows, 11.0)
        }
    }

    /// Zeichnet die Tastatur am unteren Rand. Vor dem Inhalt aufrufen, damit dieser den Restplatz bekommt.
    pub fn show(&mut self, root: &mut Ui, host: &dyn UiHost, insets: theme::Edges) {
        let ctx = &root.ctx().clone();
        let Some((id, kind)) = self.target.filter(|_| self.enabled) else {
            self.rect = Rect::NOTHING;
            return;
        };
        let screen = ctx.viewport_rect();
        let wide = screen.width() > screen.height() && screen.width() >= 600.0;
        let (rows, units) = self.rows(kind, wide);
        let key_h = if wide {
            ((screen.height() * 0.5) / rows.len() as f32).clamp(44.0, 56.0)
        } else if self.layer == Layer::Pad {
            56.0
        } else {
            (screen.height() * 0.058).clamp(44.0, 54.0)
        };
        let pad = 4.0;
        let height = rows.len() as f32 * key_h + 2.0 * pad + insets.bottom;

        egui::Panel::bottom("bildschirmtastatur")
            .exact_size(height)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(theme::BAR))
            .show(root, |ui| {
                let full = ui.max_rect();
                self.rect = full;
                // Fängt Drücke zwischen den Tasten ab.
                ui.interact(full, id.with("tastatur"), Sense::click_and_drag());
                ui.painter().hline(full.x_range(), full.top(), egui::Stroke::new(1.0_f32, theme::LINE));
                let mut area = Rect::from_min_max(
                    pos2(full.left() + insets.left + pad, full.top() + pad),
                    pos2(full.right() - insets.right - pad, full.bottom() - insets.bottom - pad),
                );
                if self.layer == Layer::Pad && area.width() > 520.0 {
                    area = Rect::from_center_size(area.center(), vec2(520.0, area.height()));
                }
                self.keys(ui, host, &rows, units, area, key_h);
            });
    }

    fn keys(&mut self, ui: &mut Ui, host: &dyn UiHost, rows: &[Row], units: f32, area: Rect, key_h: f32) {
        let unit = area.width() / units;
        let mut cells: Vec<(Rect, K)> = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            let mut x = area.left();
            for &(key, w) in row {
                let rect = Rect::from_min_size(pos2(x, area.top() + r as f32 * key_h), vec2(w * unit, key_h));
                x += w * unit;
                if key != K::None {
                    cells.push((rect, key));
                }
            }
        }

        let now = ui.input(|i| i.time);
        let (presses, down) = ui.input(|i| {
            let touches: Vec<Pos2> = i
                .events
                .iter()
                .filter_map(|e| match e {
                    Event::Touch { phase: egui::TouchPhase::Start, pos, .. } => Some(*pos),
                    _ => None,
                })
                .collect();
            // egui verfolgt nur den ersten Finger als Zeiger; beim schnellen Tippen zählen alle.
            let presses = if touches.is_empty() {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => Some(*pos),
                        _ => None,
                    })
                    .collect()
            } else {
                touches
            };
            (presses, i.pointer.primary_down().then(|| i.pointer.latest_pos()).flatten())
        });

        for pos in presses {
            if !self.rect.contains(pos) {
                continue;
            }
            self.refocus = self.target.map(|t| (t.0, TextEditState::load(ui.ctx(), t.0).and_then(|s| s.cursor.char_range())));
            if let Some((_, key)) = cells.iter().find(|(r, _)| r.contains(pos)) {
                self.pressed = Some((*key, now));
                self.press(ui.ctx(), host, *key, now);
                self.repeat = matches!(key, K::Backspace | K::Left | K::Right).then_some(Repeat { key: *key, next: now + 0.4 });
            }
            ui.ctx().request_repaint();
        }

        if let Some(rep) = self.repeat {
            let still_on = down.is_some_and(|p| cells.iter().any(|(r, k)| *k == rep.key && r.contains(p)));
            if !still_on {
                self.repeat = None;
            } else {
                if now >= rep.next {
                    self.press(ui.ctx(), host, rep.key, now);
                    self.repeat = Some(Repeat { key: rep.key, next: now + 0.05 });
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
            }
        }

        let lit = self.pressed.filter(|(_, t)| now - t < 0.12).map(|p| p.0);
        if lit.is_some() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(130));
        }
        for (index, (rect, key)) in cells.into_iter().enumerate() {
            let on = lit == Some(key) || down.is_some_and(|p| rect.contains(p));
            self.paint_key(ui, index, rect, key, on);
        }
        if self.message.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.message = None;
        } else if let Some((_, until)) = &self.message {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((*until - now).max(0.01)));
        }
    }

    fn paint_key(&self, ui: &mut Ui, index: usize, cell: Rect, key: K, on: bool) {
        let l = i18n::current();
        let shifted = self.shift != Shift::Off;
        let label = match key {
            K::Ch(c) => self.shifted(c).to_string(),
            K::Space => l.get("kb.space").to_owned(),
            K::Shift => l.get("kb.shift").to_owned(),
            K::Backspace => l.get("kb.backspace").to_owned(),
            K::Left => l.get("kb.left").to_owned(),
            K::Right => l.get("kb.right").to_owned(),
            K::Paste => l.get("kb.paste").to_owned(),
            K::Enter => l.get("kb.enter").to_owned(),
            K::Done => l.get("kb.done").to_owned(),
            K::To(Layer::Symbols) => l.get("kb.symbols").to_owned(),
            K::To(Layer::Letters) => l.get("kb.letters").to_owned(),
            K::To(Layer::Pad) => l.get("kb.digits").to_owned(),
            K::None => return,
        };
        let resp = ui.interact(cell, ui.scope_id().with(("taste", index)), Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("kb.key_a11y", label)));

        let rect = cell.shrink2(vec2(2.0, 3.0));
        let (fill, stroke) = match key {
            _ if on => (theme::ACCENT, theme::ACCENT_TEXT),
            K::Shift if shifted => (theme::ACCENT, theme::ACCENT_TEXT),
            K::Done => (theme::ACCENT, theme::blend(theme::ACCENT, theme::ACCENT_TEXT, 0.45)),
            K::Ch(_) | K::Space => (theme::BUTTON, theme::BUTTON_LINE),
            _ => (theme::SURFACE, theme::LINE),
        };
        ui.painter().rect_filled(rect, 7.0, fill);
        ui.painter().rect_stroke(rect, 7.0, egui::Stroke::new(1.0_f32, stroke), egui::StrokeKind::Inside);
        let icon = match key {
            K::Shift => Some(Icon::Shift),
            K::Backspace => Some(Icon::Backspace),
            K::Left => Some(Icon::Left),
            K::Right => Some(Icon::Right),
            K::Enter => Some(Icon::Enter),
            _ => None,
        };
        if let Some(icon) = icon {
            let r = Rect::from_center_size(rect.center(), vec2(20.0, 20.0));
            icons::paint(ui.painter(), icon, r, theme::TEXT);
            if key == K::Shift && self.shift == Shift::Lock {
                let y = rect.bottom() - 5.0;
                ui.painter().hline(rect.center().x - 8.0..=rect.center().x + 8.0, y, egui::Stroke::new(2.0_f32, theme::TEXT));
            }
            return;
        }
        let (text, size) = match key {
            K::Space => (String::new(), 14.0),
            K::To(Layer::Symbols) => ("!#+".to_owned(), 14.5),
            K::To(Layer::Letters) => ("ABC".to_owned(), 14.5),
            K::To(Layer::Pad) => ("123".to_owned(), 14.5),
            K::Paste => (self.message.as_ref().map_or(label, |m| m.0.clone()), 14.0),
            K::Done => (label, 15.0),
            _ => (label, 19.5),
        };
        theme::text_semibold_at(ui, rect.center(), Align2::CENTER_CENTER, &text, size, theme::TEXT);
    }

    fn shifted(&self, c: char) -> char {
        if self.shift == Shift::Off || c == 'ß' {
            c
        } else {
            c.to_uppercase().next().unwrap_or(c)
        }
    }

    fn press(&mut self, ctx: &Context, host: &dyn UiHost, key: K, now: f64) {
        let key_event = |key| Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        match key {
            K::Ch(c) => {
                self.queue.push(Event::Text(self.shifted(c).to_string()));
                if self.shift == Shift::Once {
                    self.shift = Shift::Off;
                }
            }
            K::Space => self.queue.push(Event::Text(" ".to_owned())),
            K::Backspace => self.queue.push(key_event(Key::Backspace)),
            K::Left => self.queue.push(key_event(Key::ArrowLeft)),
            K::Right => self.queue.push(key_event(Key::ArrowRight)),
            K::Enter => self.queue.push(key_event(Key::Enter)),
            K::Shift => {
                // Zweimal kurz nacheinander = Feststelltaste
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once if now - self.last_shift_tap < 0.5 => Shift::Lock,
                    _ => Shift::Off,
                };
                self.last_shift_tap = now;
            }
            K::To(layer) => {
                self.layer = layer;
                self.scroll_frames = 3;
            }
            K::Paste => match host.clipboard_text().filter(|t| !t.is_empty()) {
                Some(text) => {
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    let multiline = self.target.is_some_and(|t| t.1 == FieldKind::Multiline);
                    let text = if multiline { text } else { text.trim().replace('\n', " ") };
                    self.queue.push(Event::Paste(text));
                }
                None => self.message = Some((tr!("kb.nothing_copied"), now + 2.0)),
            },
            K::Done => self.close(ctx),
            K::None => {}
        }
        ctx.request_repaint();
    }

    /// Nach allen Feldern aufrufen.
    pub fn end(&mut self, ctx: &Context) {
        if let Some((id, range)) = self.refocus.take() {
            // Der Tastendruck nimmt dem Feld kurz den Fokus, und egui hebt dabei die Markierung auf. Nur diese
            // Änderung zurücknehmen; hat das Feld im selben Frame schon Text bekommen, gilt dessen Schreibmarke.
            let collapsed = |r: &CCursorRange| {
                TextEditState::load(ctx, id).is_some_and(|s| s.cursor.char_range() == Some(CCursorRange::one(r.primary)))
            };
            if let Some(range) = range.filter(|r| !r.is_empty() && collapsed(r)) {
                let mut state = TextEditState::load(ctx, id).unwrap_or_default();
                state.cursor.set_char_range(Some(range));
                state.store(ctx, id);
            }
            ctx.memory_mut(|m| m.request_focus(id));
            ctx.request_repaint();
        }
        if self.scroll_frames > 0 && self.target.is_some() {
            self.scroll_frames -= 1;
            ctx.request_repaint();
        }
        if self.enabled {
            // Sonst blendet winit auf Android zusätzlich die Systemtastatur ein.
            ctx.output_mut(|o| o.ime = None);
        }
    }
}

fn pad_rows(kind: FieldKind) -> Vec<Row> {
    let sep = i18n::current().decimal_sep();
    let mut rows = vec![chars_scaled("789", 3.0), chars_scaled("456", 3.0), chars_scaled("123", 3.0)];
    rows[0].push((K::Backspace, 1.0));
    rows[1].extend([(K::Left, 0.5), (K::Right, 0.5)]);
    rows[2].push((K::Paste, 1.0));
    rows.push(match kind {
        FieldKind::Host => {
            vec![(K::Ch('.'), 0.75), (K::Ch('0'), 0.75), (K::Ch(':'), 0.75), (K::To(Layer::Letters), 0.75)]
        }
        FieldKind::Decimal => vec![(K::Ch(sep), 1.0), (K::Ch('0'), 2.0)],
        _ => vec![(K::Ch('0'), 3.0)],
    });
    rows[3].push((K::Done, 1.0));
    rows
}
