//! Bedienung der Oberfläche ohne Fenster: jeder Befehl, Sperren, Tastatur, Meldungen.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use core_types::*;
use egui::accesskit::Role;
use egui::{pos2, vec2, Event, Pos2, Rect, TouchPhase, Vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use printer_ui::PrinterApp;
use AppCommand as A;
use PrinterCommand as P;

type H = Harness<'static, PrinterApp>;

const PHONE: Vec2 = vec2(360.0, 800.0);
const LANDSCAPE: Vec2 = vec2(915.0, 412.0);
const TABS: [&str; 5] = ["Reiter Dashboard", "Reiter Webcam", "Reiter Konsole", "Reiter Dateien", "Reiter Verbindung"];

fn start(keyboard: bool, snap: AppSnapshot) -> (H, Engine) {
    harness(PHONE, 2.0, false, keyboard, snap)
}

fn print_snap() -> AppSnapshot {
    AppSnapshot { telemetry: Arc::new(printing()), ..snapshot() }
}

fn bounds(h: &H, role: Role, label: &str) -> Rect {
    h.get_by_role_and_label(role, label).rect()
}

/// Unterkante des Inhalts: Navigation oder Bildschirmtastatur
fn content_bottom(h: &H) -> f32 {
    let top = |l: &str| h.query_by_label(l).map(|n| n.rect().top());
    // Oberste Tastenreihe: „Fertig“ steht je nach Tastatur oben oder unten.
    let keyboard = h
        .query_all_by_label_contains("Taste ")
        .chain(h.query_all_by_label_contains("Key "))
        .map(|n| n.rect().top())
        .reduce(f32::min);
    let nav = top("Reiter Webcam").or_else(|| top("Tab Webcam"));
    keyboard.or(nav.filter(|y| *y > 300.0)).unwrap_or(h.ctx.viewport_rect().bottom())
}

/// Rollt wie ein Benutzer, bis das Element im sichtbaren Bereich liegt.
fn reveal(h: &mut H, role: Role, label: &str) {
    if label.starts_with("Reiter ") {
        return;
    }
    for _ in 0..40 {
        let r = bounds(h, role, label);
        let bottom = content_bottom(h);
        let by = if r.bottom() > bottom - 4.0 {
            (r.bottom() - bottom + 12.0).min(200.0)
        } else if r.top() < 58.0 && r.bottom() > 56.0 - 5000.0 && label != "NOT-AUS" {
            (r.top() - 66.0).max(-200.0)
        } else {
            return;
        };
        h.input_mut().events.push(Event::PointerMoved(pos2(180.0, 200.0)));
        h.step();
        h.input_mut().events.push(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -by), phase: TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() });
        h.run_steps(20);
    }
    panic!("„{label}“ lässt sich nicht in den sichtbaren Bereich rollen");
}

fn tap(h: &mut H, label: &str) {
    reveal(h, Role::Button, label);
    h.get_by_role_and_label(Role::Button, label).click();
    h.run_steps(5);
}

fn field_role(h: &H, label: &str) -> Role {
    let roles = [Role::TextInput, Role::PasswordInput, Role::MultilineTextInput];
    roles.into_iter().find(|r| h.query_by_role_and_label(*r, label).is_some()).unwrap_or(Role::TextInput)
}

fn tap_field(h: &mut H, label: &str) {
    let role = field_role(h, label);
    reveal(h, role, label);
    // Abstand zum vorigen Tipp, sonst zählt es als Doppeltipp und markiert ein Wort.
    h.run_steps(12);
    // Rechts ins Feld tippen, damit die Schreibmarke hinter dem vorhandenen Text steht.
    let r = h.get_by_role_and_label(role, label).rect();
    click_at(h, pos2(r.right() - 12.0, r.center().y));
    h.run_steps(6);
}

fn click_at(h: &mut H, pos: Pos2) {
    let ev = &mut h.input_mut().events;
    ev.push(Event::PointerMoved(pos));
    for pressed in [true, false] {
        ev.push(Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
}

fn key(h: &mut H, name: &str) {
    h.get_by_role_and_label(Role::Button, &format!("Taste {name}")).click();
    h.run_steps(2);
}

fn has(h: &H, label: &str) -> bool {
    h.query_by_label(label).is_some()
}

fn has_part(h: &H, label: &str) -> bool {
    h.query_all_by_label_contains(label).next().is_some()
}

fn enabled(h: &H, label: &str) -> bool {
    !h.get_by_role_and_label(Role::Button, label).accesskit_node().is_disabled()
}

/// Tippt auf eine gesperrte Taste; es darf nichts gesendet werden.
fn blocked(h: &mut H, e: &mut Engine, label: &str) {
    assert!(!enabled(h, label), "{label} sollte gesperrt sein");
    tap(h, label);
    assert_eq!(e.drain(), [], "{label}");
}

fn sends(h: &mut H, e: &mut Engine, label: &str, want: A) {
    e.drain();
    tap(h, label);
    assert_eq!(e.drain(), [want], "{label}");
}

/// Ein Finger, so wie egui-winit ihn unter Android meldet: Berührung und Zeiger zugleich.
fn finger(h: &mut H, phase: TouchPhase, pos: Pos2) {
    let ev = &mut h.input_mut().events;
    ev.push(Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase, pos, force: None });
    ev.push(Event::PointerMoved(pos));
    let button = |pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    match phase {
        TouchPhase::Start => ev.push(button(true)),
        TouchPhase::End => ev.extend([button(false), Event::PointerGone]),
        _ => {}
    }
    h.step();
}

fn swipe(h: &mut H, from: Pos2, by: Vec2) {
    finger(h, TouchPhase::Start, from);
    for i in 1..=10 {
        finger(h, TouchPhase::Move, from + by * (i as f32 / 10.0));
    }
    finger(h, TouchPhase::End, from + by);
    h.run_steps(4);
}

/// Android-Zurück, wie egui-winit es liefert.
fn back(h: &mut H) {
    press(h, egui::Key::BrowserBack);
}

fn press(h: &mut H, key: egui::Key) {
    for pressed in [true, false] {
        h.input_mut().events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
    }
    h.run_steps(4);
}

fn value(h: &H, label: &str) -> String {
    h.get_by_role_and_label(Role::TextInput, label).value().unwrap_or_default()
}

fn field_value_where(h: &H, pred: impl Fn(&str) -> bool) -> bool {
    [Role::TextInput, Role::PasswordInput, Role::MultilineTextInput]
        .into_iter()
        .any(|r| h.query_all_by_role(r).any(|n| n.value().is_some_and(|v| pred(&v))))
}

// ───────────── NOT-AUS ─────────────

#[test]
fn emergency_stop_from_every_tab() {
    for size in [PHONE, LANDSCAPE] {
        for connected in [true, false] {
            for tab in TABS {
                let snap = AppSnapshot { link: if connected { LinkState::Connected } else { LinkState::Disconnected }, ..print_snap() };
                let (mut h, mut e) = harness(size, 2.0, false, true, snap);
                h.get_by_label(tab).click();
                h.run_steps(4);
                e.drain();
                h.get_by_label("NOT-AUS").click();
                h.run_steps(4);
                assert_eq!(e.drain(), [], "erst nach der Rückfrage");
                h.get_by_label("JETZT STOPPEN").click();
                h.run_steps(4);
                assert_eq!(e.drain(), [A::Printer(P::EmergencyStop)], "{tab}");
                assert!(!has(&h, "JETZT STOPPEN"));
            }
        }
    }
}

#[test]
fn emergency_stop_with_keyboard_and_dialogs_open() {
    // Offene Tastatur: ein einziger Tipp muss reichen
    for size in [PHONE, LANDSCAPE] {
        let (mut h, mut e) = harness(size, 2.0, false, true, snapshot());
        h.get_by_label("Reiter Dateien").click();
        h.run_steps(3);
        h.get_all_by_role(Role::TextInput).next().unwrap().click();
        h.run_steps(5);
        assert!(has(&h, "Taste Fertig"));
        h.get_by_label("NOT-AUS").click();
        h.run_steps(4);
        h.get_by_label("JETZT STOPPEN").click();
        h.run_steps(4);
        assert_eq!(e.drain(), [A::Printer(P::EmergencyStop)]);
    }
    // Jeder Dialog
    let dialogs: [(&str, &str, bool); 6] = [
        (TABS[0], "Soll Extruder", true),
        (TABS[0], "Abbrechen", false),
        (TABS[2], "PRINT_START", true),
        (TABS[3], "Datei Benchy.gcode", true),
        (TABS[4], "Text einfügen", true),
        (TABS[4], "QR-Code scannen", true),
    ];
    for (tab, button, idle) in dialogs {
        let (mut h, mut e) = start(true, if idle { snapshot() } else { print_snap() });
        tap(&mut h, tab);
        if tab == TABS[2] {
            tap(&mut h, "Makros");
        }
        tap(&mut h, button);
        e.drain();
        h.get_by_label("NOT-AUS").click();
        h.run_steps(4);
        h.get_by_label("JETZT STOPPEN").click();
        h.run_steps(4);
        assert_eq!(e.drain(), [A::Printer(P::EmergencyStop)], "{button}");
    }
}

#[test]
fn emergency_dialog_survives_double_tap_and_can_be_left() {
    let (mut h, mut e) = start(true, print_snap());
    let pos = bounds(&h, Role::Button, "NOT-AUS").center();
    for _ in 0..2 {
        finger(&mut h, TouchPhase::Start, pos);
        finger(&mut h, TouchPhase::End, pos);
    }
    h.run_steps(4);
    assert!(has(&h, "JETZT STOPPEN"));
    tap(&mut h, "Zurück, nicht stoppen");
    assert!(!has(&h, "JETZT STOPPEN"));
    assert_eq!(e.drain(), []);
}

// ───────────── Dashboard ─────────────

#[test]
fn dashboard_commands() {
    let (mut h, mut e) = start(true, snapshot());
    for p in TEMP_PRESETS {
        sends(&mut h, &mut e, p.name, A::Printer(P::ApplyPreset(p)));
    }
    sends(&mut h, &mut e, "Abkühlen", A::Printer(P::Cooldown));
    sends(&mut h, &mut e, "Home alle", A::Printer(P::HomeAll));
    for axis in Axis::ALL {
        sends(&mut h, &mut e, &format!("Home {}", axis.letter()), A::Printer(P::Home(axis)));
    }
    for (text, step) in [("0,1", 0.1), ("1", 1.0), ("10", 10.0), ("50", 50.0)] {
        tap(&mut h, text);
        for axis in Axis::ALL {
            let l = axis.letter();
            sends(&mut h, &mut e, &format!("{l} plus"), A::Printer(P::Jog { axis, distance: step }));
            sends(&mut h, &mut e, &format!("{l} minus"), A::Printer(P::Jog { axis, distance: -step }));
        }
    }
    sends(&mut h, &mut e, "Geschwindigkeit erhöhen", A::Printer(P::SetSpeedPercent(105.0)));
    sends(&mut h, &mut e, "Fluss verringern", A::Printer(P::SetFlowPercent(99.0)));
    sends(&mut h, &mut e, "Bauteillüfter erhöhen", A::Printer(P::SetFanPercent(90.0)));
}

#[test]
fn target_temperature() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, "Soll Extruder");
    // Die erste Ziffer ersetzt den markierten alten Wert.
    for k in ["2", "0", "7", ",", "5"] {
        key(&mut h, k);
    }
    sends(&mut h, &mut e, "Setzen", A::Printer(P::SetExtruderTemp(207.5)));
    assert!(!has(&h, "Setzen"), "Dialog muss zu sein");

    tap(&mut h, "Soll Heizbett");
    for k in ["9", "9", "9"] {
        key(&mut h, k);
    }
    tap(&mut h, "Setzen");
    assert_eq!(e.drain(), [], "über der Grenze");
    assert!(has_part(&h, "zwischen 0 und 130"));
    for _ in 0..3 {
        key(&mut h, "Löschen");
    }
    key(&mut h, "7");
    key(&mut h, "0");
    sends(&mut h, &mut e, "Setzen", A::Printer(P::SetBedTemp(70.0)));
    tap(&mut h, "Soll Heizbett");
    sends(&mut h, &mut e, "Aus (0 °C)", A::Printer(P::SetBedTemp(0.0)));
}

#[test]
fn print_job_controls() {
    let (mut h, mut e) = start(true, print_snap());
    sends(&mut h, &mut e, "Pause", A::Printer(P::PrintPause));
    e.telemetry(|t| t.job.state = PrintState::Paused);
    h.run_steps(3);
    sends(&mut h, &mut e, "Fortsetzen", A::Printer(P::PrintResume));
    tap(&mut h, "Abbrechen");
    assert_eq!(e.drain(), []);
    sends(&mut h, &mut e, "Druck abbrechen", A::Printer(P::PrintCancel));

    // Endet der Druck bei offener Rückfrage, darf sie nichts mehr auslösen.
    tap(&mut h, "Abbrechen");
    e.telemetry(|t| t.job.state = PrintState::Complete);
    h.run_steps(3);
    blocked(&mut h, &mut e, "Druck abbrechen");
}

#[test]
fn movement_is_locked_while_printing() {
    let (mut h, mut e) = start(true, print_snap());
    for l in ["Home alle", "Home X", "Home Y", "Home Z", "X plus", "X minus", "Y plus", "Y minus", "Z plus", "Z minus"] {
        blocked(&mut h, &mut e, l);
    }
}

#[test]
fn unhomed_axes_are_locked() {
    let (mut h, mut e) = start(true, snapshot());
    e.telemetry(|t| t.toolhead.homed_axes = "xy".into());
    h.run_steps(3);
    assert!(has_part(&h, "Nicht referenziert: Z"));
    blocked(&mut h, &mut e, "Z plus");
    blocked(&mut h, &mut e, "Z minus");
    assert!(enabled(&h, "X plus") && enabled(&h, "Home Z"));
}

#[test]
fn everything_is_locked_without_connection() {
    let (mut h, mut e) = start(true, AppSnapshot { link: LinkState::Disconnected, ..snapshot() });
    for l in ["PLA", "Abkühlen", "Soll Extruder", "Home alle", "X plus", "Geschwindigkeit erhöhen", "Bauteillüfter verringern"] {
        blocked(&mut h, &mut e, l);
    }
    tap(&mut h, TABS[3]);
    e.drain();
    for l in ["Hochladen", "Hochladen und drucken", "Dateien aktualisieren"] {
        blocked(&mut h, &mut e, l);
    }
    tap(&mut h, "Datei Benchy.gcode");
    assert!(!has(&h, "Druck starten"));
    assert_eq!(e.drain(), []);
}

#[test]
fn klipper_restart_after_shutdown() {
    let (mut h, mut e) = start(true, snapshot());
    e.telemetry(|t| {
        t.klippy = KlippyState::Shutdown;
        t.klippy_message = "MCU 'mcu' shutdown: Timer too close".into();
    });
    h.run_steps(3);
    assert!(has_part(&h, "Timer too close"));
    blocked(&mut h, &mut e, "Home alle");
    sends(&mut h, &mut e, "Firmware-Neustart", A::Printer(P::FirmwareRestart));
    sends(&mut h, &mut e, "Klipper-Neustart", A::Printer(P::KlipperRestart));
}

#[test]
fn restart_while_printing_asks_first() {
    let (mut h, mut e) = start(true, print_snap());
    tap(&mut h, TABS[4]);
    e.drain();
    for (label, want) in [("Firmware-Neustart", P::FirmwareRestart), ("Klipper-Neustart", P::KlipperRestart)] {
        tap(&mut h, label);
        assert_eq!(e.drain(), [], "{label} erst nach Rückfrage");
        let confirm = h
            .get_all_by_role(Role::Button)
            .rfind(|n| n.accesskit_node().label().is_some_and(|l| l.to_lowercase().contains("neustart") || l.to_lowercase().contains("neu starten")))
            .unwrap();
        confirm.click();
        h.run_steps(4);
        assert_eq!(e.drain(), [A::Printer(want)]);
    }
}

// ───────────── Schieber ─────────────

#[test]
fn slider_sends_on_release_and_waits_for_telemetry() {
    let (mut h, mut e) = start(true, snapshot());
    reveal(&mut h, Role::Button, "Bauteillüfter erhöhen");
    let r = bounds(&h, Role::Slider, "Geschwindigkeit");
    finger(&mut h, TouchPhase::Start, r.center());
    for i in 1..=6 {
        finger(&mut h, TouchPhase::Move, r.center() + vec2(i as f32 * 10.0, 1.0));
        assert_eq!(e.drain(), [], "beim Ziehen wird nichts gesendet");
    }
    finger(&mut h, TouchPhase::End, r.center() + vec2(60.0, 1.0));
    h.run_steps(2);
    let sent = e.drain();
    let [A::Printer(P::SetSpeedPercent(v))] = sent[..] else { panic!("{sent:?}") };
    assert!(v > 115.0 && v <= 200.0, "{v}");
    let shown = |h: &H| h.get_by_role_and_label(Role::Slider, "Geschwindigkeit").accesskit_node().numeric_value().unwrap();
    // Alte Telemetrie darf den Schieber nicht zurückspringen lassen.
    e.telemetry(|t| t.gcode_move.speed_factor = 1.0);
    h.run_steps(10);
    assert_eq!(shown(&h), v);
    e.telemetry(|t| t.gcode_move.speed_factor = v / 100.0);
    h.run_steps(3);
    e.telemetry(|t| t.gcode_move.speed_factor = 0.8);
    h.run_steps(3);
    assert!((shown(&h) - 80.0).abs() < 0.01, "folgt danach wieder der Telemetrie");
    assert_eq!(e.drain(), []);

    // Lehnt der Drucker ab, zeigt der Schieber nach Ablauf der Frist wieder den wahren Wert.
    tap(&mut h, "Geschwindigkeit erhöhen");
    assert_eq!(e.drain(), [A::Printer(P::SetSpeedPercent(85.0))]);
    assert_eq!(shown(&h), 85.0);
    h.run_steps(130);
    assert!((shown(&h) - 80.0).abs() < 0.01);
}

// ───────────── Wischen ─────────────

#[test]
fn swiping_scrolls_without_triggering() {
    let (mut h, mut e) = start(true, snapshot());
    for (role, label) in [(Role::Button, "PLA"), (Role::Button, "Home alle"), (Role::Slider, "Geschwindigkeit"), (Role::Button, "Soll Extruder")] {
        reveal(&mut h, role, label);
        let before = bounds(&h, role, label);
        let dir = if before.center().y > 400.0 { -120.0 } else { 120.0 };
        swipe(&mut h, before.center(), vec2(3.0, dir));
        assert_eq!(e.drain(), [], "{label}");
        assert!(!has(&h, "Setzen"));
        h.run_steps(40);
    }
    // Kleiner Fehlgriff mit der Hand bleibt ein Tipp.
    reveal(&mut h, Role::Button, "PLA");
    let p = bounds(&h, Role::Button, "PLA").center();
    finger(&mut h, TouchPhase::Start, p);
    finger(&mut h, TouchPhase::Move, p + vec2(3.0, 4.0));
    finger(&mut h, TouchPhase::End, p + vec2(3.0, 4.0));
    h.run_steps(2);
    assert_eq!(e.drain(), [A::Printer(P::ApplyPreset(TEMP_PRESETS[0]))]);
}

#[test]
fn swiping_actually_moves_the_page() {
    let (mut h, mut e) = start(true, snapshot());
    for start_on in [(Role::Button, "PLA", -150.0), (Role::Slider, "Fluss", 150.0)] {
        reveal(&mut h, start_on.0, start_on.1);
        let before = bounds(&h, start_on.0, start_on.1);
        swipe(&mut h, before.center(), vec2(0.0, start_on.2));
        h.run_steps(40);
        let moved = bounds(&h, start_on.0, start_on.1).top() - before.top();
        assert!(moved * start_on.2.signum() > 60.0, "{}: {moved}", start_on.1);
    }
    assert_eq!(e.drain(), []);
}

// ───────────── Webcam ─────────────

#[test]
fn webcam_stream_follows_tab() {
    let (mut h, mut e) = start(true, snapshot());
    assert_eq!(e.drain(), []);
    tap(&mut h, TABS[1]);
    assert_eq!(e.drain(), [A::WebcamActive(true)]);
    e.webcam.send_replace(frame(1));
    h.run_steps(10);
    assert!(has_part(&h, "640 × 360"));
    tap(&mut h, TABS[1]);
    assert_eq!(e.drain(), [], "kein zweites Mal");
    tap(&mut h, TABS[0]);
    assert_eq!(e.drain(), [A::WebcamActive(false)]);
    tap(&mut h, TABS[1]);
    back(&mut h);
    assert_eq!(e.drain(), [A::WebcamActive(true), A::WebcamActive(false)], "Zurück-Taste verlässt den Reiter");
}

#[test]
fn webcam_settings_are_saved() {
    let (mut h, mut e) = start(true, snapshot());
    let base = snapshot().settings;
    tap(&mut h, TABS[1]);
    e.drain();
    sends(&mut h, &mut e, "Spiegeln horizontal", A::SaveSettings(Settings { webcam_flip_h: true, ..base.clone() }));
    sends(
        &mut h,
        &mut e,
        "Spiegeln vertikal",
        A::SaveSettings(Settings { webcam_flip_h: true, webcam_flip_v: true, ..base.clone() }),
    );
    tap(&mut h, "Düse");
    let sent = e.drain();
    let [A::SaveSettings(s)] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(s.webcam_url, "/webcam2/?action=stream");
    assert!(s.webcam_flip_h && s.webcam_flip_v, "Spiegelung kommt aus der Druckerkonfiguration");
}

#[test]
fn broken_frames_do_not_crash() {
    let (mut h, e) = start(true, snapshot());
    tap(&mut h, TABS[1]);
    for (w, hh, len) in [(0, 0, 0), (10, 10, 3), (u32::MAX, u32::MAX, 4)] {
        e.webcam.send_replace(Some(Arc::new(VideoFrame { width: w, height: hh, data: vec![0; len], seq: 1 })));
        h.run_steps(3);
    }
    assert!(has_part(&h, "Kein Bild"));
}

// ───────────── Konsole und Makros ─────────────

#[test]
fn console_input_and_history() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[2]);
    let field = h.get_all_by_role(Role::TextInput).next().unwrap();
    field.click();
    h.run_steps(5);
    for k in ["M", "Leerzeichen", "1", "Löschen", "Löschen", "1", "0", "5"] {
        key(&mut h, k);
    }
    key(&mut h, "Enter");
    h.run_steps(3);
    assert_eq!(e.drain(), [A::Printer(P::Gcode("M105".into()))]);
    assert!(has(&h, "Taste Enter"), "Tastatur bleibt für den nächsten Befehl offen");
    for k in ["G", "2", "8"] {
        key(&mut h, k);
    }
    sends(&mut h, &mut e, "Senden", A::Printer(P::Gcode("G28".into())));
    tap(&mut h, "Verlauf zurück");
    assert!(field_value_where(&h, |v| v == "G28"));
    tap(&mut h, "Verlauf zurück");
    assert!(field_value_where(&h, |v| v == "M105"));
    tap(&mut h, "Verlauf vor");
    assert!(field_value_where(&h, |v| v == "G28"));
    key(&mut h, "Fertig");
    h.run_steps(4);
    assert!(!has(&h, "Taste Enter"));
    assert_eq!(e.drain(), []);
    sends(&mut h, &mut e, "Konsole leeren", A::ClearConsole);
}

#[test]
fn console_stays_put_when_scrolled_up() {
    let (mut h, e) = start(true, snapshot());
    tap(&mut h, TABS[2]);
    assert!(has_part(&h, "ok T:214.8"), "zeigt das Ende");
    assert!(!has(&h, "Zum Ende"));
    h.input_mut().events.push(Event::PointerMoved(pos2(150.0, 400.0)));
    h.step();
    h.input_mut().events.push(Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 400.0), phase: TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() });
    h.run_steps(30);
    assert!(has(&h, "Zum Ende"));
    let add = |e: &Engine, text: &str| {
        e.edit(|s| {
            Arc::make_mut(&mut s.console).push(ConsoleLine {
                time: std::time::SystemTime::now(),
                kind: ConsoleKind::Response,
                text: text.into(),
            })
        })
    };
    add(&e, "neue Zeile A");
    h.run_steps(5);
    assert!(!has_part(&h, "neue Zeile A"), "kein Sprung, solange hochgerollt");
    tap(&mut h, "Zum Ende");
    h.run_steps(10);
    assert!(has_part(&h, "neue Zeile A"));
    add(&e, "neue Zeile B");
    h.run_steps(5);
    assert!(has_part(&h, "neue Zeile B"), "rollt wieder mit");
}

#[test]
fn macros() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[2]);
    tap(&mut h, "Makros");
    sends(&mut h, &mut e, "Makros neu laden", A::Printer(P::RefreshMacros));
    sends(&mut h, &mut e, "LIGHT_ON", A::Printer(P::RunMacro { name: "LIGHT_ON".into(), params: String::new() }));
    tap(&mut h, "PRINT_START");
    assert_eq!(e.drain(), []);
    assert_eq!(value(&h, "EXTRUDER"), "200", "Vorgabe eingetragen");
    tap_field(&mut h, "MATERIAL");
    for k in ["P", "E", "T", "G"] {
        key(&mut h, k);
    }
    sends(&mut h, &mut e, "Ausführen", A::Printer(P::RunMacro { name: "PRINT_START".into(), params: "MATERIAL=PETG".into() }));

    h.get_all_by_role(Role::TextInput).next().unwrap().click();
    h.run_steps(5);
    for k in ["l", "o", "a", "d"] {
        key(&mut h, k);
    }
    key(&mut h, "Fertig");
    h.run_steps(4);
    assert!(has(&h, "UNLOAD_FILAMENT") && !has(&h, "PARK"));
}

#[test]
fn macro_during_print_asks_first() {
    let (mut h, mut e) = start(true, print_snap());
    tap(&mut h, TABS[2]);
    tap(&mut h, "Makros");
    tap(&mut h, "PARK");
    assert_eq!(e.drain(), []);
    tap(&mut h, "Zurück");
    assert_eq!(e.drain(), []);
}

// ───────────── Dateien ─────────────

#[test]
fn files() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[3]);
    sends(&mut h, &mut e, "Dateien aktualisieren", A::Printer(P::RefreshFiles));
    sends(&mut h, &mut e, "Hochladen", A::PickGcodeUpload { start_print: false });
    tap(&mut h, "Hochladen und drucken");
    assert_eq!(e.drain(), []);
    sends(&mut h, &mut e, "Datei wählen", A::PickGcodeUpload { start_print: true });
    tap(&mut h, "Datei Deckelaufsatz/kompakt_v4_Ecke_hinten_rechts.gcode");
    assert_eq!(e.drain(), []);
    sends(&mut h, &mut e, "Druck starten", A::Printer(P::PrintStart("Deckelaufsatz/kompakt_v4_Ecke_hinten_rechts.gcode".into())));

    h.get_all_by_role(Role::TextInput).next().unwrap().click();
    h.run_steps(5);
    for k in ["b", "e", "n", "c"] {
        key(&mut h, k);
    }
    assert!(has(&h, "Datei Benchy.gcode") && !has(&h, "Datei Klemmhaken x8.gcode"));
    // Tipp auf die Datei bei offener Tastatur kommt beim ersten Mal an.
    tap(&mut h, "Datei Benchy.gcode");
    assert!(has(&h, "Druck starten"));
}

#[test]
fn no_second_print() {
    let (mut h, mut e) = start(true, print_snap());
    tap(&mut h, TABS[3]);
    e.drain();
    blocked(&mut h, &mut e, "Hochladen und drucken");
    tap(&mut h, "Datei Benchy.gcode");
    if has(&h, "Druck starten") {
        blocked(&mut h, &mut e, "Druck starten");
    }
    assert_eq!(e.drain(), []);
}

#[test]
fn upload_progress_is_shown() {
    let (mut h, e) = start(true, snapshot());
    tap(&mut h, TABS[3]);
    e.edit(|s| s.upload = Some(UploadProgress { file_name: "Teil.gcode".into(), sent: 0, total: 0 }));
    h.run_steps(3);
    e.edit(|s| s.upload = Some(UploadProgress { file_name: "Teil.gcode".into(), sent: 500_000, total: 1_000_000 }));
    h.run_steps(3);
    assert!(has_part(&h, "50 %"));
    assert!(!has(&h, "Hochladen"));
}

// ───────────── Verbindung ─────────────

#[test]
fn connect_and_disconnect() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    sends(&mut h, &mut e, "Trennen", A::Disconnect);
    e.edit(|s| s.link = LinkState::Disconnected);
    h.run_steps(3);
    sends(&mut h, &mut e, "Verbinden", A::Connect);
    e.edit(|s| s.link = LinkState::Retrying { attempt: 7, error: "Zeitüberschreitung".into() });
    h.run_steps(3);
    assert!(has_part(&h, "Versuch 7") && has_part(&h, "Zeitüberschreitung"));
}

#[test]
fn edit_connection_settings() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    tap_field(&mut h, "IP-Adresse oder Name");
    for _ in 0..20 {
        key(&mut h, "Löschen");
    }
    for c in "10.0.0.7:7130".chars() {
        key(&mut h, &c.to_string());
    }
    key(&mut h, "Fertig");
    h.run_steps(4);
    assert_eq!(value(&h, "IP-Adresse oder Name"), "10.0.0.7");
    assert_eq!(value(&h, "Port"), "7130");

    tap_field(&mut h, "Port");
    key(&mut h, "Löschen");
    key(&mut h, "1");
    tap_field(&mut h, "Webcam-URL");
    key(&mut h, "Symbole");
    key(&mut h, "&");
    key(&mut h, "Buchstaben");
    for k in ["Umschalt", "Q", "x"] {
        key(&mut h, k);
    }
    tap_field(&mut h, "API-Schlüssel (meist nicht nötig)");
    for k in ["a", "b", "1"] {
        key(&mut h, k);
    }
    assert!(!field_value_where(&h, |v| v.contains("ab1")), "Schlüssel bleibt verdeckt");
    tap(&mut h, "WireGuard (App-Tunnel)");
    tap(&mut h, "Speichern");
    let want = Settings {
        mode: ConnectionMode::WireGuard,
        host: "10.0.0.7".into(),
        port: 7131,
        api_key: "ab1".into(),
        webcam_url: "/webcam/?action=stream&Qx".into(),
        ..snapshot().settings
    };
    assert_eq!(e.drain(), [A::SaveSettings(want)]);
}

#[test]
fn invalid_settings_are_refused() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    tap_field(&mut h, "Port");
    key(&mut h, "9");
    tap(&mut h, "Speichern");
    assert_eq!(e.drain(), []);
    assert!(has_part(&h, "Port muss zwischen"));
    tap(&mut h, "Verwerfen");
    assert_eq!(value(&h, "Port"), "7125");
    assert_eq!(e.drain(), []);
}

#[test]
fn wireguard_profiles() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    sends(&mut h, &mut e, "QR-Bild öffnen", A::PickWgImage);
    sends(&mut h, &mut e, "Datei öffnen", A::PickWgFile);
    tap(&mut h, "Profil Zuhause löschen");
    assert_eq!(e.drain(), []);
    sends(&mut h, &mut e, "Löschen", A::DeleteProfile("Zuhause".into()));
    let other = "Werkstatt mit einem ziemlich langen Profilnamen";
    let label = h.get_all_by_role(Role::RadioButton).chain(h.get_all_by_role(Role::Button)).filter_map(|n| n.accesskit_node().label().map(|l| (n.accesskit_node().role(), l))).find(|(_, l)| l.contains(other) && !l.contains("löschen")).unwrap();
    reveal(&mut h, label.0, &label.1);
    h.get_by_role_and_label(label.0, &label.1).click();
    h.run_steps(4);
    assert_eq!(e.drain(), [A::SaveSettings(Settings { wg_profile: other.into(), ..snapshot().settings })]);
}

const CONF: &str = "[Interface]\r\nPrivateKey = GEHEIM=\r\nAddress = 10.8.0.2/32\r\n\r\n[Peer]\r\nPublicKey = OFFEN=\r\nEndpoint = vpn.example.org:51820\r\n";

#[test]
fn wireguard_text_import() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    tap(&mut h, "Text einfügen");
    tap(&mut h, "Importieren");
    assert_eq!(e.drain(), [], "leer wird nicht gesendet");
    tap(&mut h, "Aus Zwischenablage");
    assert!(has_part(&h, "Zwischenablage enthält keinen Text"));
    *e.host.clipboard.lock().unwrap() = Some(CONF.into());
    tap(&mut h, "Aus Zwischenablage");
    assert!(field_value_where(&h, |v| v.contains("GEHEIM")));
    tap_field(&mut h, "Profilname");
    for k in ["Löschen", "Umschalt", "A"] {
        key(&mut h, k);
    }
    tap(&mut h, "Importieren");
    assert_eq!(e.drain(), [A::ImportWgText { name: "Tunnel A".into(), text: CONF.replace("\r\n", "\n") }]);
    h.run_steps(3);
    assert!(!has(&h, "Importieren"));

    // Beim nächsten Öffnen darf vom Schlüssel nichts übrig sein, auch nicht über „Rückgängig“.
    tap(&mut h, "Text einfügen");
    assert!(!field_value_where(&h, |v| v.contains("GEHEIM")));
    tap_field(&mut h, "Inhalt der .conf-Datei");
    h.input_mut().events.push(Event::Key {
        key: egui::Key::Z,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    });
    h.run_steps(3);
    assert!(!field_value_where(&h, |v| v.contains("GEHEIM")));
    // Mehrzeilige Eingabe mit den Tasten, Einfügen über die Tastatur
    key(&mut h, "x");
    key(&mut h, "Enter");
    key(&mut h, "y");
    assert!(field_value_where(&h, |v| v == "x\ny"));
    key(&mut h, "Einfügen");
    assert!(field_value_where(&h, |v| v.starts_with("x\ny[Interface]\nPrivateKey = GEHEIM=\n")));
    tap(&mut h, "Feld leeren");
    assert!(!field_value_where(&h, |v| v.contains("GEHEIM")));
}

#[test]
fn camera_scan() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    sends(&mut h, &mut e, "QR-Code scannen", A::StartCameraScan);
    e.edit(|s| s.scan = ScanState::Scanning);
    e.scan.send_replace(frame(1));
    h.run_steps(4);
    sends(&mut h, &mut e, "Abbrechen", A::StopCameraScan);
    e.edit(|s| s.scan = ScanState::Idle);
    h.run_steps(3);

    // Fehler, erneuter Versuch, Erfolg: danach schließt der Dialog von selbst.
    tap(&mut h, "QR-Code scannen");
    e.edit(|s| s.scan = ScanState::Failed("Kamera belegt".into()));
    h.run_steps(4);
    assert!(has_part(&h, "Kamera belegt"));
    sends(&mut h, &mut e, "Erneut scannen", A::StartCameraScan);
    e.edit(|s| s.scan = ScanState::Scanning);
    h.run_steps(3);
    e.edit(|s| s.scan = ScanState::Idle);
    h.run_steps(4);
    assert!(!has(&h, "Abbrechen"));
    assert_eq!(e.drain(), []);

    // Ohne Kamera gibt es die Taste nicht.
    *e.host.camera.lock().unwrap() = false;
    h.run_steps(3);
    assert!(!has(&h, "QR-Code scannen") && has(&h, "QR-Bild öffnen"));
}

// ───────────── Tastatur ─────────────

#[test]
fn backspace_repeats_while_held() {
    let (mut h, _e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    tap_field(&mut h, "Webcam-URL");
    let before = value(&h, "Webcam-URL").len();
    let p = bounds(&h, Role::Button, "Taste Löschen").center();
    finger(&mut h, TouchPhase::Start, p);
    h.run_steps(6);
    assert_eq!(value(&h, "Webcam-URL").len(), before - 1, "zuerst nur ein Zeichen");
    h.run_steps(30);
    finger(&mut h, TouchPhase::End, p);
    h.run_steps(3);
    let after = value(&h, "Webcam-URL").len();
    assert!(after < before - 6, "{before} -> {after}");
    h.run_steps(20);
    assert_eq!(value(&h, "Webcam-URL").len(), after, "nach dem Loslassen ist Schluss");
}

#[test]
fn cursor_keys_and_fast_two_finger_typing() {
    let (mut h, _e) = start(true, snapshot());
    tap(&mut h, TABS[3]);
    h.get_all_by_role(Role::TextInput).next().unwrap().click();
    h.run_steps(5);
    key(&mut h, "a");
    key(&mut h, "c");
    key(&mut h, "Cursor links");
    key(&mut h, "b");
    assert!(field_value_where(&h, |v| v == "abc"));
    key(&mut h, "Cursor rechts");
    // Zweiter Finger drückt, während der erste noch liegt
    let (d, f) = (bounds(&h, Role::Button, "Taste d").center(), bounds(&h, Role::Button, "Taste f").center());
    finger(&mut h, TouchPhase::Start, d);
    let second = |phase| Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(2), phase, pos: f, force: None };
    h.input_mut().events.push(second(TouchPhase::Start));
    h.step();
    finger(&mut h, TouchPhase::End, d);
    h.input_mut().events.push(second(TouchPhase::End));
    h.run_steps(4);
    assert!(field_value_where(&h, |v| v == "abcdf"));
}

#[test]
fn field_stays_above_keyboard() {
    for size in [PHONE, LANDSCAPE] {
        let (mut h, _e) = harness(size, 2.0, false, true, snapshot());
        h.get_by_label("Reiter Verbindung").click();
        h.run_steps(4);
        for label in ["IP-Adresse oder Name", "Port", "Webcam-URL", "API-Schlüssel (meist nicht nötig)"] {
            tap_field(&mut h, label);
            let r = bounds(&h, field_role(&h, label), label);
            assert!(r.bottom() <= content_bottom(&h) && r.top() >= 56.0, "{size} {label}: {r}");
            assert!(!has(&h, "Reiter Webcam"), "Navigation weicht der Tastatur");
            key(&mut h, "Fertig");
            h.run_steps(4);
        }
    }
}

#[test]
fn keyboard_can_be_switched_off() {
    let (mut h, _e) = start(false, snapshot());
    tap(&mut h, TABS[3]);
    h.get_all_by_role(Role::TextInput).next().unwrap().click();
    h.run_steps(5);
    assert!(!has(&h, "Taste Fertig"));
    h.input_mut().events.push(Event::Text("ben".into()));
    h.run_steps(3);
    assert!(field_value_where(&h, |v| v == "ben"));
}

// ───────────── Zurück, Meldungen, Ruhe ─────────────

#[test]
fn back_closes_one_level_at_a_time() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    tap(&mut h, "Text einfügen");
    tap_field(&mut h, "Profilname");
    h.get_by_label("NOT-AUS").click();
    h.run_steps(4);
    back(&mut h);
    assert!(!has(&h, "JETZT STOPPEN") && has(&h, "Importieren"));
    tap_field(&mut h, "Profilname");
    back(&mut h);
    assert!(!has(&h, "Taste Fertig") && has(&h, "Importieren"));
    back(&mut h);
    assert!(!has(&h, "Importieren") && has(&h, "Trennen"));
    // Escape (Hardware-Tastatur) wirkt wie Zurück.
    press(&mut h, egui::Key::Escape);
    assert!(has(&h, "Home alle"));
    assert_eq!(e.drain(), []);
}

#[test]
fn notices() {
    let (mut h, mut e) = start(true, snapshot());
    let n = |id, level, text: &str| Notice { id, level, text: text.into() };
    e.edit(|s| {
        s.notices = Arc::new(vec![n(1, NoticeLevel::Info, "Hinweis"), n(2, NoticeLevel::Error, "Kaputt"), n(3, NoticeLevel::Success, "Fertig")])
    });
    h.run_steps(60);
    assert_eq!(e.drain(), []);
    h.run_steps(70);
    let mut gone = e.drain();
    gone.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(gone, [A::DismissNotice(1), A::DismissNotice(3)], "nach vier Sekunden, jeweils einmal");
    h.run_steps(100);
    assert_eq!(e.drain(), [], "Fehler bleibt stehen");
    tap(&mut h, "Meldung: Kaputt");
    assert_eq!(e.drain(), [A::DismissNotice(2)]);
    assert!(!has(&h, "Meldung: Kaputt"));
}

#[test]
fn idle_ui_does_not_repaint() {
    for (tab, limit) in [(TABS[0], 5), (TABS[1], 0), (TABS[2], 5), (TABS[3], 5), (TABS[4], 5)] {
        let (mut h, e) = start(true, snapshot());
        tap(&mut h, tab);
        e.webcam.send_replace(frame(1));
        h.run_steps(60);
        let delay = h.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
        assert!(delay > Duration::from_millis(if limit == 0 { 500 } else { 5000 }), "{tab}: {delay:?}");
    }
}

// ───────────── Darstellung ─────────────

#[test]
fn buttons_are_big_enough_for_fingers() {
    let check = |h: &H, what: &str| {
        for n in h.query_all_by_role(Role::Button).chain(h.query_all_by_role(Role::TextInput)) {
            let node = n.accesskit_node();
            let label = node.label().unwrap_or_default();
            if node.bounding_box().is_none() {
                continue;
            }
            let (w, hh) = (n.rect().width(), n.rect().height());
            // Buchstabentasten: elf nebeneinander sind auf 360 pt Breite nur schmaler möglich.
            let min_w = if label.starts_with("Taste ") { 31.0 } else { 43.9 };
            let min_h = if node.role() == Role::TextInput { 30.0 } else { 43.9 };
            assert!(w >= min_w && hh >= min_h, "{what}: {label} ist {w:.0}×{hh:.0}");
        }
    };
    for size in [PHONE, vec2(412.0, 915.0), LANDSCAPE, vec2(1280.0, 800.0)] {
        for tab in TABS {
            let (mut h, _e) = harness(size, 2.0, false, true, snapshot());
            h.get_by_label(tab).click();
            h.run_steps(4);
            check(&h, tab);
            let field = h.query_all_by_role(Role::TextInput).next().map(|n| n.click());
            if field.is_some() {
                h.run_steps(5);
                check(&h, tab);
            }
        }
    }
}

/// Jedes Zeichen aus dem Quelltext und den Sprachdateien muss in den eingebauten Schriften vorkommen, sonst erscheint ein Kästchen.
#[test]
fn all_characters_have_glyphs() {
    let (h, _e) = start(true, snapshot());
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut chars = std::collections::BTreeSet::new();
    for f in std::fs::read_dir(dir).unwrap() {
        let text = std::fs::read_to_string(f.unwrap().path()).unwrap();
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            chars.extend(line.chars().filter(|c| !c.is_control()));
        }
    }
    for tpl in [core_types::i18n::DE_TEMPLATE, core_types::i18n::EN_TEMPLATE] {
        for line in tpl.lines().filter(|l| !l.trim_start().starts_with('#')) {
            chars.extend(line.chars().filter(|c| !c.is_control()));
        }
    }
    for font in [egui::FontId::proportional(15.0), egui::FontId::monospace(13.0)] {
        let missing: String = h.ctx.fonts_mut(|f| chars.iter().filter(|c| !f.has_glyph(&font, **c)).collect());
        assert_eq!(missing, "", "{font:?}");
    }
}

#[test]
fn extreme_sizes_and_empty_state_do_not_panic() {
    for size in [vec2(200.0, 200.0), vec2(320.0, 480.0), vec2(480.0, 320.0), vec2(2000.0, 300.0)] {
        for snap in [AppSnapshot::default(), snapshot()] {
            let (mut h, e) = harness(size, 1.0, false, true, snap);
            *e.host.insets.lock().unwrap() = Insets { left: 30, top: 40, right: 30, bottom: 40 };
            for tab in TABS {
                if let Some(n) = h.query_by_label(tab) {
                    n.click();
                }
                h.run_steps(4);
                if let Some(n) = h.query_all_by_role(Role::TextInput).next() {
                    n.click();
                }
                h.run_steps(5);
                back(&mut h);
            }
        }
    }
}

#[test]
fn printer_search() {
    let (mut h, mut e) = start(true, AppSnapshot { link: LinkState::Disconnected, ..snapshot() });
    tap(&mut h, TABS[4]);
    sends(&mut h, &mut e, "Drucker im WLAN suchen", A::FindPrinters);
    e.edit(|s| s.discovery = Discovery::Searching);
    h.run_steps(3);
    assert!(has(&h, "Suche läuft …"));

    e.edit(|s| s.discovery = Discovery::Finished(Arc::new(Vec::new())));
    h.run_steps(3);
    assert!(has_part(&h, "Kein Drucker gefunden"));

    e.edit(|s| s.discovery = Discovery::Failed("Die Suche geht nur im WLAN.".into()));
    h.run_steps(3);
    assert!(has(&h, "Die Suche geht nur im WLAN."));

    let found = |name: &str, host: &str, needs_key| FoundPrinter { host: host.into(), port: 7125, name: name.into(), state: "ready".into(), needs_key };
    e.edit(|s| s.discovery = Discovery::Finished(Arc::new(vec![found("drucker", "192.168.1.44", false), found("", "192.168.1.60", true)])));
    h.run_steps(3);
    e.drain();
    tap(&mut h, "Drucker drucker 192.168.1.44");
    let want = Settings { host: "192.168.1.44".into(), mode: ConnectionMode::Lan, ..snapshot().settings };
    assert_eq!(e.drain(), [A::ClearDiscovery, A::SaveSettings(want), A::Connect]);

    // Mit API-Schlüssel wird nur übernommen, nicht verbunden.
    tap(&mut h, "Drucker Moonraker 192.168.1.60");
    let commands = e.drain();
    assert!(matches!(commands.as_slice(), [A::ClearDiscovery, A::SaveSettings(s)] if s.host == "192.168.1.60"), "{commands:?}");
}

#[test]
fn standalone_wireguard_connection_check() {
    let (mut h, mut e) = start(true, AppSnapshot { link: LinkState::Disconnected, ..snapshot() });
    tap(&mut h, TABS[4]);
    sends(&mut h, &mut e, "WireGuard-Verbindung prüfen", A::TestWgProfile("Zuhause".into()));

    e.edit(|s| s.wg_check = WgCheckState::Testing { profile: "Zuhause".into() });
    h.run_steps(3);
    sends(&mut h, &mut e, "Prüfung abbrechen", A::DisconnectWg);

    e.edit(|s| {
        s.wg_check = WgCheckState::Failed {
            profile: "Zuhause".into(),
            error: "Keine Antwort vom WireGuard-Server".into(),
        };
    });
    h.run_steps(3);
    assert!(has_part(&h, "Keine Antwort vom WireGuard-Server"));
    tap(&mut h, "Fehlertext kopieren");
    assert_eq!(e.host.clipboard.lock().unwrap().as_deref(), Some("Keine Antwort vom WireGuard-Server"));

    e.edit(|s| {
        s.wg_check = WgCheckState::Ok {
            profile: "Zuhause".into(),
            endpoint: "203.0.113.7:51820".into(),
            rtt_ms: 42,
        };
    });
    h.run_steps(3);
    assert!(has_part(&h, "Handshake mit 203.0.113.7:51820 erfolgreich (42 ms)"));
    sends(&mut h, &mut e, "WireGuard trennen", A::DisconnectWg);
}

#[test]
fn webcam_fps_limit_is_saved() {
    let (mut h, mut e) = start(true, snapshot());
    let base = snapshot().settings;
    tap(&mut h, TABS[1]);
    e.drain();
    sends(&mut h, &mut e, "2", A::SaveSettings(Settings { webcam_max_fps: 2, ..base.clone() }));
    e.edit(|s| s.settings.webcam_max_fps = 2);
    h.run_steps(3);
    assert!(has_part(&h, "Spart Datenvolumen"));

    sends(&mut h, &mut e, "15", A::SaveSettings(Settings { webcam_max_fps: 15, ..base.clone() }));
    e.edit(|s| s.settings.webcam_max_fps = 15);
    h.run_steps(3);
    assert!(!has_part(&h, "Spart Datenvolumen"));

    sends(&mut h, &mut e, "Max", A::SaveSettings(Settings { webcam_max_fps: 0, ..base }));
}

#[test]
fn language_switch_custom_translation_and_version() {
    let (mut h, mut e) = start(true, snapshot());
    tap(&mut h, TABS[4]);
    e.drain();
    reveal(&mut h, Role::Button, "English");
    assert!(has(&h, &format!("KlipTunnel-Version: {APP_VERSION}")), "App-Version muss sichtbar sein");

    // Umschalten auf Englisch
    tap(&mut h, "English");
    let want_en = Settings { language: LANG_EN.into(), ..snapshot().settings };
    assert_eq!(e.drain(), [A::SaveSettings(want_en.clone())]);
    e.edit(|s| s.settings = want_en);
    h.run_steps(4);
    assert!(has(&h, "E-STOP") && has(&h, "Tab Files") && !has(&h, "NOT-AUS"));

    // Vorlage kopieren & Sprachdatei-Auswahl öffnen
    tap(&mut h, "Copy template");
    let cmds = e.drain();
    assert!(matches!(cmds.as_slice(), [A::ShowInfo(_)]), "{cmds:?}");
    assert!(e.host.clipboard.lock().unwrap().as_deref().unwrap_or_default().contains("meta.code = en"));
    sends(&mut h, &mut e, "Load translation file", A::PickLanguageFile);

    // Auf dem Dashboard erscheinen englische Bezeichnungen und Dezimalpunkt 0.1
    h.get_by_label("Tab Dashboard").click();
    h.run_steps(4);
    assert!(has(&h, "Cooldown") && has(&h, "0.1"));

    // Eigene Sprachdatei mit Fallback auf Englisch
    let (custom, _) = core_types::i18n::Lang::parse_custom("fr", "meta.name = Français\nheader.estop = ARRÊT\ntab.files = Fichiers\n").unwrap();
    e.edit(|s| {
        s.custom_lang = Some(custom);
        s.settings.language = LANG_CUSTOM.into();
    });
    h.run_steps(4);
    assert!(has(&h, "ARRÊT") && has(&h, "Tab Fichiers") && has(&h, "Tab Connection"));

    h.get_by_label("Tab Connection").click();
    h.run_steps(4);
    sends(&mut h, &mut e, "Remove custom translation", A::RemoveCustomLanguage);
}
