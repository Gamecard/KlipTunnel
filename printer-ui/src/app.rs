//! Rahmen der App: Kopfleiste mit NOT-AUS, Navigation, Dialog- und Meldungsebene.

use std::collections::HashMap;

use core_types::{
    i18n, tr, AppCommand, AppSnapshot, ConnectionMode, KlippyState, LinkState, Notice, NoticeLevel, PrintState, PrinterCommand,
    ScanState, Settings, TunnelState, UiBridge,
};
use egui::{
    pos2, vec2, Align, Align2, CentralPanel, Color32, Context, Event, Frame, Id, Key, Order, Panel, Rect,
    Sense, Stroke, StrokeKind, Ui, UiBuilder, WidgetInfo, Role,
};

use crate::icons::{self, Icon};
use crate::keyboard::Keyboard;
use crate::theme::{self, Btn};
use crate::{chart, connection, console, dashboard, dialogs, files, fmt, webcam};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Dashboard,
    Webcam,
    Console,
    Files,
    Connection,
}

impl Tab {
    const ALL: [(Tab, &'static str, Icon); 5] = [
        (Tab::Dashboard, "tab.dashboard", Icon::Dashboard),
        (Tab::Webcam, "tab.webcam", Icon::Camera),
        (Tab::Console, "tab.console", Icon::Console),
        (Tab::Files, "tab.files", Icon::Files),
        (Tab::Connection, "tab.connection", Icon::Link),
    ];
}

const HEADER: f32 = 56.0;
const NAV_BOTTOM: f32 = 60.0;
const NAV_SIDE: f32 = 88.0;
/// Info- und Erfolgsmeldungen verschwinden nach dieser Zeit von selbst.
const NOTICE_SECS: f64 = 4.0;

pub struct PrinterApp {
    pub(crate) bridge: UiBridge,
    pub(crate) snap: AppSnapshot,
    pub(crate) tab: Tab,
    pub(crate) kb: Keyboard,
    pub(crate) dialog: Option<dialogs::Dialog>,
    emergency: bool,
    /// Gesendete, von der Engine noch nicht bestätigte Einstellungen und Ablaufzeit
    pending_settings: Option<(Settings, f64)>,
    pub(crate) history: chart::TempHistory,
    pub(crate) dash: dashboard::State,
    pub(crate) cam: webcam::State,
    pub(crate) console: console::State,
    pub(crate) files: files::State,
    pub(crate) conn: connection::State,
    /// Wann eine Meldung zuerst gezeigt wurde; `None` = schon geschlossen
    notices: HashMap<u64, Option<f64>>,
    /// Zuletzt kopierte Fehlermeldung (ID)
    copied_notice: Option<u64>,
    webcam_active: bool,
}

impl PrinterApp {
    pub fn new(cc: &eframe::CreationContext<'_>, bridge: UiBridge) -> Self {
        Self::with_context(&cc.egui_ctx, bridge)
    }

    /// Wie [`PrinterApp::new`], aber ohne eframe (Tests, Bildschirmfotos).
    pub fn with_context(ctx: &Context, bridge: UiBridge) -> Self {
        theme::install(ctx);
        let snap = bridge.snapshot.borrow().clone();
        Self {
            conn: connection::State::new(&snap.settings),
            bridge,
            snap,
            tab: Tab::Dashboard,
            kb: Keyboard::new(cfg!(target_os = "android")),
            dialog: None,
            emergency: false,
            pending_settings: None,
            history: Default::default(),
            dash: Default::default(),
            cam: Default::default(),
            console: Default::default(),
            files: Default::default(),
            notices: HashMap::new(),
            copied_notice: None,
            webcam_active: false,
        }
    }

    /// Eigene Bildschirmtastatur ein- oder ausschalten (auf Android ab Werk an, sonst aus).
    pub fn set_onscreen_keyboard(&mut self, enabled: bool) {
        self.kb.enabled = enabled;
    }

    // ───────────── Zustand, auf den sich alle Reiter beziehen ─────────────

    pub(crate) fn connected(&self) -> bool {
        self.snap.link == LinkState::Connected
    }
    /// Klipper nimmt G-Code an.
    pub(crate) fn ready(&self) -> bool {
        self.connected() && self.snap.telemetry.klippy == KlippyState::Ready
    }
    pub(crate) fn job_state(&self) -> PrintState {
        self.snap.telemetry.job.state
    }
    pub(crate) fn job_active(&self) -> bool {
        self.job_state().is_active()
    }

    /// Einstellungen einschließlich noch unbestätigter Änderungen.
    pub(crate) fn settings(&self) -> &Settings {
        self.pending_settings.as_ref().map_or(&self.snap.settings, |p| &p.0)
    }

    pub(crate) fn save_settings(&mut self, ctx: &Context, settings: Settings) {
        self.bridge.send(AppCommand::SaveSettings(settings.clone()));
        self.pending_settings = Some((settings, ctx.input(|i| i.time) + 3.0));
        ctx.request_repaint_after(std::time::Duration::from_secs(3));
    }

    pub(crate) fn go(&mut self, tab: Tab) {
        self.tab = tab;
    }

    // ───────────── Ein Frame ─────────────

    /// Zeichnet die gesamte Oberfläche; braucht kein Fenster.
    pub fn ui(&mut self, root: &mut Ui) {
        let ctx = &root.ctx().clone();
        let now = ctx.input(|i| i.time);
        self.sync(now);
        let lang = i18n::Lang::resolve(&self.settings().language, self.snap.custom_lang.as_ref());
        i18n::scope(&lang, || self.ui_scoped(root, ctx, now));
    }

    fn ui_scoped(&mut self, root: &mut Ui, ctx: &Context, now: f64) {
        self.handle_back(ctx);
        self.kb.begin(ctx);

        let ppp = ctx.pixels_per_point().max(0.1);
        let i = self.bridge.host.insets();
        let insets = theme::Edges {
            left: i.left as f32 / ppp,
            right: i.right as f32 / ppp,
            top: i.top as f32 / ppp,
            bottom: i.bottom as f32 / ppp,
        };
        let screen = ctx.viewport_rect();
        let side_nav = screen.width() > screen.height() && screen.width() >= 560.0;

        let header = Panel::top("kopf")
            .exact_size(insets.top + HEADER)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(theme::BAR))
            .show(root, |ui| {
                let full = ui.max_rect();
                ui.painter().hline(full.x_range(), full.bottom() - 0.5, Stroke::new(1.0_f32, theme::LINE));
                let r = Rect::from_min_max(
                    pos2(full.left() + insets.left + 12.0, full.top() + insets.top),
                    pos2(full.right() - insets.right - 10.0, full.bottom()),
                );
                self.header(ui, r);
            })
            .response
            .rect;

        self.kb.show(root, &*self.bridge.host, insets);
        // Solange getippt wird, gehört der knappe Platz dem Inhalt.
        let mut content_insets = insets;
        content_insets.top = 0.0;
        if self.kb.visible() {
            content_insets.bottom = 0.0;
        } else if side_nav {
            self.nav_side(root, insets);
            content_insets.left = 0.0;
        } else {
            self.nav_bottom(root, insets);
            content_insets.bottom = 0.0;
        }

        self.track_webcam();
        CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(root, |ui| {
            let r = ui.max_rect();
            let r = Rect::from_min_max(
                pos2(r.left() + content_insets.left + 10.0, r.top()),
                pos2(r.right() - content_insets.right - 10.0, r.bottom() - content_insets.bottom),
            );
            ui.scope_builder(UiBuilder::new().max_rect(r).layout(egui::Layout::top_down(Align::Min)), |ui| {
                ui.set_clip_rect(r.expand2(vec2(10.0, 0.0)));
                match self.tab {
                    Tab::Dashboard => self.dashboard(ui),
                    Tab::Webcam => self.webcam(ui),
                    Tab::Console => self.console(ui),
                    Tab::Files => self.files(ui),
                    Tab::Connection => self.connection(ui),
                }
            });
        });

        // Dialoge lassen die Kopfleiste mit dem NOT-AUS und die Tastatur frei.
        let area = Rect::from_min_max(pos2(screen.left(), header.bottom()), pos2(screen.right(), self.kb.top(screen)));
        let safe = Rect::from_min_max(
            pos2(area.left() + insets.left, area.top()),
            pos2(area.right() - insets.right, area.bottom() - if self.kb.visible() { 0.0 } else { insets.bottom }),
        );
        self.show_dialog(ctx, (area, safe));
        self.show_notices(ctx, safe, now);
        if self.emergency {
            let full = Rect::from_min_max(
                pos2(screen.left() + insets.left, screen.top() + insets.top),
                pos2(screen.right() - insets.right, screen.bottom() - insets.bottom),
            );
            self.emergency_dialog(ctx, (screen, full));
        }
        self.kb.end(ctx);
    }

    fn sync(&mut self, now: f64) {
        if self.bridge.snapshot.has_changed().unwrap_or(false) {
            self.snap = self.bridge.snapshot.borrow_and_update().clone();
        }
        if self.pending_settings.as_ref().is_some_and(|(s, until)| *s == self.snap.settings || now > *until) {
            self.pending_settings = None;
        }
        if self.connected() {
            self.history.push(now, &self.snap.telemetry);
        } else {
            self.history.disconnected();
        }
    }

    /// Android-Zurück (kommt als `BrowserBack` an) und Escape schließen jeweils die oberste Ebene.
    fn handle_back(&mut self, ctx: &Context) {
        let back = ctx.input_mut(|i| {
            let hit = i
                .events
                .iter()
                .any(|e| matches!(e, Event::Key { key: Key::BrowserBack | Key::Escape, pressed: true, .. }));
            i.events.retain(|e| !matches!(e, Event::Key { key: Key::BrowserBack | Key::Escape, .. }));
            hit
        });
        if !back {
            return;
        }
        if self.emergency {
            self.emergency = false;
        } else if self.kb.visible() {
            self.kb.close(ctx);
        } else if self.dialog.is_some() {
            self.close_dialog(ctx);
        } else if self.tab != Tab::Dashboard {
            self.tab = Tab::Dashboard;
        } else {
            self.bridge.host.leave_app();
        }
    }

    /// Der Stream läuft genau so lange, wie der Reiter offen ist.
    fn track_webcam(&mut self) {
        let active = self.tab == Tab::Webcam;
        if active != self.webcam_active {
            self.webcam_active = active;
            self.bridge.send(AppCommand::WebcamActive(active));
            if !active {
                self.cam.release();
            }
        }
    }

    // ───────────── Kopfleiste und Navigation ─────────────

    fn status_line(&self) -> (String, Color32) {
        let l = i18n::current();
        let t = &self.snap.telemetry;
        match &self.snap.link {
            LinkState::Disconnected => (l.get("status.disconnected").to_owned(), theme::WEAK),
            LinkState::Connecting => (l.get("status.connecting").to_owned(), theme::WARN),
            LinkState::Retrying { attempt, .. } => (tr!("status.retrying", attempt), theme::DANGER_TEXT),
            LinkState::Connected => match t.klippy {
                KlippyState::Ready => match t.job.state {
                    PrintState::Printing => (tr!("status.printing_pct", fmt::num(t.job.progress * 100.0, 0)), theme::OK),
                    PrintState::Paused => (tr!("status.paused_pct", fmt::num(t.job.progress * 100.0, 0)), theme::WARN),
                    _ => (l.get("status.ready").to_owned(), theme::OK),
                },
                KlippyState::Startup => (l.get("status.klipper_startup").to_owned(), theme::WARN),
                KlippyState::Shutdown => (l.get("status.klipper_shutdown").to_owned(), theme::DANGER_TEXT),
                KlippyState::Error => (l.get("status.klipper_error").to_owned(), theme::DANGER_TEXT),
                KlippyState::Disconnected => (l.get("status.klipper_disconnected").to_owned(), theme::DANGER_TEXT),
                KlippyState::Unknown => (l.get("status.klipper_waiting").to_owned(), theme::WARN),
            },
        }
    }

    fn header(&mut self, ui: &mut Ui, r: Rect) {
        const STOP_W: f32 = 112.0;
        let l = i18n::current();
        let (status, color) = self.status_line();
        let name = match self.snap.telemetry.hostname.as_str() {
            "" if self.snap.settings.host.trim().is_empty() => "KlipTunnel".to_owned(),
            "" => fmt::host_label(&self.snap.settings.host, self.snap.settings.port),
            h => h.to_owned(),
        };
        let show_wg_mode =
            self.snap.settings.mode == ConnectionMode::WireGuard || self.conn.mode() == ConnectionMode::WireGuard;
        let wg_badge = match &self.snap.tunnel.state {
            TunnelState::Up => Some((l.get("header.wg_up"), theme::OK, theme::OK_BG)),
            TunnelState::Handshaking => Some((l.get("header.wg_handshaking"), theme::WARN, theme::WARN_BG)),
            TunnelState::Failed(_) => Some((l.get("header.wg_failed"), theme::DANGER_TEXT, theme::DANGER_BG)),
            TunnelState::Down if self.snap.settings.mode == ConnectionMode::WireGuard && self.connected() => {
                Some((l.get("header.home_wifi"), theme::OK, theme::OK_BG))
            }
            TunnelState::Down if show_wg_mode => Some((l.get("header.wg_down"), theme::WEAK, theme::SURFACE)),
            TunnelState::Down => None,
        };
        let badge_w = wg_badge
            .map(|(text, fg, _)| theme::layout_semibold(ui, text, 11.5, fg, f32::INFINITY, 1, Align::Min).size().x + 22.0)
            .unwrap_or(0.0);
        let badge_gap = if wg_badge.is_some() { 8.0 } else { 0.0 };
        let text_w = (r.width() - STOP_W - badge_w - badge_gap - 34.0).max(40.0);
        theme::dot_at(ui.painter(), pos2(r.left() + 8.0, r.center().y), color);
        let title = theme::layout_semibold(ui, &name, 16.5, theme::TEXT, text_w, 1, Align::Min);
        let sub = theme::layout_semibold(ui, &status, 12.5, color, text_w, 1, Align::Min);
        ui.painter().galley(pos2(r.left() + 24.0, r.center().y - 19.0), title, theme::TEXT);
        ui.painter().galley(pos2(r.left() + 24.0, r.center().y + 2.0), sub, color);
        let status_rect = Rect::from_min_size(r.min, vec2(text_w + 24.0, r.height()));
        ui.interact(status_rect, ui.scope_id().with("status"), Sense::hover())
            .widget_info(|| WidgetInfo::labeled(Role::Label, true, tr!("header.status_a11y", status)));

        if let Some((label, fg, bg)) = wg_badge {
            let b_rect = Rect::from_min_size(
                pos2(r.right() - STOP_W - badge_gap - badge_w, r.center().y - 12.0),
                vec2(badge_w, 24.0),
            );
            let p = ui.painter();
            p.rect_filled(b_rect, 12.0, bg);
            p.rect_stroke(b_rect, 12.0, Stroke::new(1.0_f32, theme::blend(bg, fg, 0.42)), StrokeKind::Inside);
            p.circle_filled(pos2(b_rect.left() + 9.0, b_rect.center().y), 3.0, fg);
            let g = theme::layout_semibold(ui, label, 11.5, fg, badge_w, 1, Align::Min);
            p.galley(pos2(b_rect.left() + 16.0, b_rect.center().y - g.size().y / 2.0), g, fg);
            ui.interact(b_rect, ui.scope_id().with("wg-status"), Sense::hover())
                .widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("WireGuard: {label}")));
        }

        let estop_text = l.get("header.estop");
        let rect = Rect::from_min_max(pos2(r.right() - STOP_W, r.top() + 5.0), pos2(r.right(), r.bottom() - 5.0));
        let resp = ui.interact(rect, ui.scope_id().with("not-aus"), Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, estop_text));
        let fill = if resp.is_pointer_button_down_on() {
            Color32::from_rgb(238, 62, 70)
        } else if resp.hovered() {
            Color32::from_rgb(224, 48, 56)
        } else {
            theme::DANGER
        };
        ui.painter().rect_filled(rect, 10.0, fill);
        ui.painter().rect_stroke(
            rect,
            10.0,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 175, 175, 105)),
            StrokeKind::Inside,
        );
        theme::text_bold_at(ui, rect.center(), Align2::CENTER_CENTER, estop_text, 16.5, Color32::WHITE);
        if resp.clicked() {
            self.kb.close(ui.ctx());
            self.emergency = true;
            theme::forget_dialog(ui.ctx(), "notaus");
        }
    }

    fn nav_item(&mut self, ui: &mut Ui, rect: Rect, side: bool, (tab, key, icon): (Tab, &str, Icon)) {
        let l = i18n::current();
        let label = l.get(key);
        let resp = ui.interact(rect, Id::unique(("nav", key)), Sense::click());
        let selected = self.tab == tab;
        resp.widget_info(|| WidgetInfo::selected(Role::Button, true, selected, tr!("nav.tab_a11y", label)));
        let color = if selected { theme::ACCENT_TEXT } else { theme::WEAK };
        let p = ui.painter();
        let icon_center = rect.center() - vec2(0.0, 9.0);
        if selected {
            let pill = Rect::from_center_size(icon_center, vec2(52.0, 28.0));
            p.rect_filled(pill, 14.0, theme::ACCENT_BG);
            p.rect_stroke(
                pill,
                14.0,
                Stroke::new(1.0_f32, theme::blend(theme::ACCENT_BG, theme::ACCENT_TEXT, 0.28)),
                StrokeKind::Inside,
            );
            if side {
                let bar = Rect::from_min_size(pos2(rect.left(), rect.center().y - 16.0), vec2(3.0, 32.0));
                p.rect_filled(bar, 1.5, theme::ACCENT_TEXT);
            } else {
                let bar = Rect::from_min_size(pos2(rect.center().x - 16.0, rect.top()), vec2(32.0, 2.5));
                p.rect_filled(bar, 1.5, theme::ACCENT_TEXT);
            }
        } else if resp.is_pointer_button_down_on() || resp.hovered() {
            let pill = Rect::from_center_size(icon_center, vec2(52.0, 28.0));
            p.rect_filled(pill, 14.0, theme::SURFACE);
        }
        icons::paint(p, icon, Rect::from_center_size(icon_center, vec2(21.0, 21.0)), color);
        if selected {
            theme::text_semibold_at(ui, rect.center() + vec2(0.0, 15.0), Align2::CENTER_CENTER, label, 11.5, color);
        } else {
            theme::text_at(ui, rect.center() + vec2(0.0, 15.0), Align2::CENTER_CENTER, label, 11.5, color);
        }
        if resp.clicked() {
            self.go(tab);
        }
    }

    fn nav_bottom(&mut self, root: &mut Ui, insets: theme::Edges) {
        Panel::bottom("nav_unten")
            .exact_size(NAV_BOTTOM + insets.bottom)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(theme::BAR))
            .show(root, |ui| {
                let r = ui.max_rect();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0_f32, theme::LINE));
                let left = r.left() + insets.left;
                let w = (r.width() - insets.left - insets.right) / Tab::ALL.len() as f32;
                for (i, item) in Tab::ALL.into_iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(left + i as f32 * w, r.top()), vec2(w, NAV_BOTTOM));
                    self.nav_item(ui, rect, false, item);
                }
            });
    }

    fn nav_side(&mut self, root: &mut Ui, insets: theme::Edges) {
        Panel::left("nav_seite")
            .exact_size(NAV_SIDE + insets.left)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(theme::BAR))
            .show(root, |ui| {
                let r = ui.max_rect();
                ui.painter().vline(r.right(), r.y_range(), Stroke::new(1.0_f32, theme::LINE));
                let usable = r.height() - insets.bottom;
                let h = (usable / Tab::ALL.len() as f32).clamp(50.0, 76.0);
                let mut items = |ui: &mut Ui, top: f32| {
                    for (i, item) in Tab::ALL.into_iter().enumerate() {
                        let min = pos2(r.left() + insets.left, top + i as f32 * h);
                        self.nav_item(ui, Rect::from_min_size(min, vec2(NAV_SIDE, h)), true, item);
                    }
                };
                let total = h * Tab::ALL.len() as f32;
                if total <= usable + 0.5 {
                    items(ui, r.top());
                } else {
                    theme::scroll().max_height(usable).show(ui, |ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(NAV_SIDE, total), Sense::hover());
                        items(ui, rect.top());
                    });
                }
            });
    }

    // ───────────── NOT-AUS und Meldungen ─────────────

    fn emergency_dialog(&mut self, ctx: &Context, area: (Rect, Rect)) {
        let l = i18n::current();
        let mut close = false;
        let connected = self.connected();
        // Neben den Dialog tippen schließt hier bewusst nicht: ein hastiger Doppeltipp soll ihn nicht wieder wegwischen.
        theme::dialog(ctx, "notaus", area, Order::Tooltip, 460.0, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(theme::bold(l.get("estop.title"), 21.0));
            });
            ui.label(egui::RichText::new(l.get("estop.body")).color(theme::WEAK));
            if !connected {
                theme::hint(ui, l.get("estop.disconnected_warn"), theme::WARN);
            }
            ui.add_space(6.0);
            let w = ui.available_width();
            if ui.add(Btn::new(l.get("estop.confirm")).danger().width(w).height(82.0).size(22.0)).clicked() {
                self.bridge.printer(PrinterCommand::EmergencyStop);
                close = true;
            }
            if ui.add(Btn::new(l.get("estop.cancel")).width(w).height(54.0)).clicked() {
                close = true;
            }
        });
        if close {
            self.emergency = false;
        }
    }

    fn show_notices(&mut self, ctx: &Context, area: Rect, now: f64) {
        let all = self.snap.notices.clone();
        self.notices.retain(|id, _| all.iter().any(|n| n.id == *id));
        let mut dismiss = Vec::new();
        let mut open: Vec<&Notice> = Vec::new();
        for n in all.iter() {
            let Some(first_seen) = *self.notices.entry(n.id).or_insert(Some(now)) else { continue };
            if n.level != NoticeLevel::Error {
                let left = first_seen + NOTICE_SECS - now;
                if left <= 0.0 {
                    dismiss.push(n.id);
                    continue;
                }
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
            }
            open.push(n);
        }

        if !open.is_empty() {
            let width = (area.width() - 20.0).min(520.0);
            // Neueste zuerst, höchstens drei
            let hidden = open.len().saturating_sub(3);
            egui::Area::new(Id::unique("meldungen"))
                .order(Order::Foreground)
                .fixed_pos(pos2(area.center().x - width / 2.0, area.top() + 6.0))
                .constrain(false)
                .movable(false)
                .fade_in(false)
                .show(ctx, |ui| {
                    ui.set_width(width);
                    for n in open.iter().rev().take(3) {
                        let copied = self.copied_notice == Some(n.id);
                        match notice(ui, n, width, area.height(), copied) {
                            NoticeAction::None => {}
                            NoticeAction::Dismiss => dismiss.push(n.id),
                            NoticeAction::Copy => {
                                self.bridge.host.set_clipboard_text(&n.text);
                                self.copied_notice = Some(n.id);
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                    if hidden > 0 {
                        let text = if hidden == 1 { tr!("notice.one_more") } else { tr!("notice.many_more", hidden) };
                        let (r, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
                        let pill = Rect::from_center_size(r.center(), vec2(170.0, 22.0));
                        ui.painter().rect_filled(pill, 11.0, theme::BAR);
                        theme::text_at(ui, r.center(), Align2::CENTER_CENTER, &text, 13.0, theme::WEAK);
                    }
                });
        }
        for id in dismiss {
            self.notices.insert(id, None);
            self.bridge.send(AppCommand::DismissNotice(id));
            ctx.request_repaint();
        }
    }

    pub(crate) fn scan_state(&self) -> &ScanState {
        &self.snap.scan
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeAction {
    None,
    Dismiss,
    Copy,
}

/// Eine Meldung; Fehler lassen sich zusätzlich per Knopf in die Zwischenablage kopieren.
fn notice(ui: &mut Ui, n: &Notice, width: f32, max_height: f32, copied: bool) -> NoticeAction {
    let (fill, accent) = match n.level {
        NoticeLevel::Info => (theme::ACCENT_BG, theme::ACCENT_TEXT),
        NoticeLevel::Success => (theme::OK_BG, theme::OK),
        NoticeLevel::Error => (theme::DANGER_BG, theme::DANGER_TEXT),
    };
    let copyable = n.level == NoticeLevel::Error;
    let copy_h = 44.0;
    let rows = ((max_height * 0.4 / 20.0) as usize).clamp(2, 14);
    let galley = theme::layout_semibold(ui, &n.text, 14.5, theme::TEXT, width - 62.0, rows, Align::Min);
    let text_h = (galley.size().y + 22.0).max(theme::TOUCH);
    let total_h = text_h + if copyable { copy_h + 8.0 } else { 0.0 };

    let (outer, _) = ui.allocate_exact_size(vec2(width, total_h), Sense::hover());
    let p = ui.painter();
    p.rect_filled(outer, 11.0, fill);
    p.rect_stroke(outer, 11.0, Stroke::new(1.0_f32, theme::blend(fill, accent, 0.55)), StrokeKind::Inside);
    let bar = Rect::from_min_size(outer.min + vec2(6.0, 9.0), vec2(3.5, outer.height() - 18.0));
    p.rect_filled(bar, 2.0, accent);

    let l = i18n::current();
    let head = Rect::from_min_size(outer.min, vec2(width, text_h));
    let resp = ui.interact(head, ui.scope_id().with(("meldung", n.id)), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("notice.a11y", n.text)));
    let y = head.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(head.left() + 18.0, y), galley, theme::TEXT);
    let x = Rect::from_center_size(pos2(head.right() - 22.0, head.center().y), vec2(16.0, 16.0));
    icons::paint(ui.painter(), Icon::Close, x, theme::WEAK);

    if copyable {
        let btn_rect = Rect::from_min_max(
            pos2(outer.left() + 18.0, outer.bottom() - copy_h - 8.0),
            pos2(outer.right() - 12.0, outer.bottom() - 8.0),
        );
        let label = if copied { l.get("notice.copied") } else { l.get("notice.copy_error") };
        let clicked = theme::place(ui, btn_rect, |ui| {
            let mut b = Btn::new(label).width(btn_rect.width()).height(copy_h).size(14.0);
            if copied {
                b = b.icon(Icon::Check).tint(theme::OK);
            }
            ui.add(b).clicked()
        });
        if clicked {
            return NoticeAction::Copy;
        }
    }
    if resp.clicked() { NoticeAction::Dismiss } else { NoticeAction::None }
}

impl eframe::App for PrinterApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        PrinterApp::ui(self, ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG.to_normalized_gamma_f32()
    }
}
