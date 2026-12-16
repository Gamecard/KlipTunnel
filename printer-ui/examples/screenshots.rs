//! Rendert alle Reiter und Dialoge ohne Fenster als PNG.
//!
//! Aufruf: `cargo run -p printer-ui --example screenshots [Zielordner] [Namensfilter]`

#[path = "../tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use core_types::*;
use egui::{vec2, Vec2};
use egui_kittest::{kittest::Queryable, Harness};
use printer_ui::PrinterApp;

type H = Harness<'static, PrinterApp>;

const SIZES: [(&str, Vec2); 4] = [
    ("360x800", vec2(360.0, 800.0)),
    ("412x915", vec2(412.0, 915.0)),
    ("915x412", vec2(915.0, 412.0)),
    ("1280x800", vec2(1280.0, 800.0)),
];

fn tap(h: &mut H, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// Rollt, bis das Feld sichtbar ist, und tippt es an.
fn tap_field(h: &mut H, label: &str) {
    for _ in 0..8 {
        let node = h.get_by_role_and_label(egui::accesskit::Role::TextInput, label);
        if node.rect().bottom() < h.ctx.viewport_rect().bottom() - 70.0 {
            break;
        }
        scroll(h, 90.0);
    }
    // Rechts ins Feld tippen, damit die Schreibmarke hinter dem vorhandenen Text steht.
    let r = h.get_by_role_and_label(egui::accesskit::Role::TextInput, label).rect();
    let pos = egui::pos2(r.right() - 12.0, r.center().y);
    let ev = &mut h.input_mut().events;
    ev.push(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        ev.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
    }
    settle(h);
}

fn settle(h: &mut H) {
    h.run_steps(12);
}

fn scroll(h: &mut H, by: f32) {
    let c = h.ctx.viewport_rect().center();
    h.input_mut().events.push(egui::Event::PointerMoved(c));
    h.step();
    h.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -by),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Default::default(),
    });
    h.run_steps(40);
}

fn history(h: &mut H, e: &Engine) {
    for i in 0..280 {
        let x = i as f64;
        e.telemetry(|t| {
            let warm = |from: f64, to: f64, tau: f64| to - (to - from) * (-x / tau).exp() + (x * 0.7).sin() * 0.4;
            t.extruder = Some(Heater { temperature: warm(25.0, 215.0, 45.0), target: 215.0, power: 0.4 });
            t.heater_bed = Some(Heater { temperature: warm(24.0, 60.0, 70.0), target: if x < 40.0 { 0.0 } else { 60.0 }, power: 0.2 });
        });
        h.input_mut().time = Some(x + 1.0);
        h.step();
    }
    h.input_mut().time = None;
}

type Scene = (&'static str, bool, fn() -> AppSnapshot, fn(&mut H, &mut Engine));

fn print_snap() -> AppSnapshot {
    AppSnapshot { telemetry: Arc::new(printing()), ..snapshot() }
}

fn scenes() -> Vec<Scene> {
    vec![
        ("dash", false, print_snap, |h, e| history(h, e)),
        ("dash-unten", false, print_snap, |h, e| {
            history(h, e);
            scroll(h, 3000.0);
        }),
        ("dash-bereit", false, snapshot, |h, e| {
            e.telemetry(|t| t.toolhead.homed_axes = "xy".into());
            scroll(h, 380.0);
        }),
        ("dash-pausiert", false, print_snap, |h, e| {
            e.telemetry(|t| {
                t.job.state = PrintState::Paused;
                t.job.message = "Filament zu Ende".into();
            });
            settle(h);
        }),
        ("dash-fehler", false, print_snap, |h, e| {
            e.telemetry(|t| {
                t.klippy = KlippyState::Shutdown;
                t.klippy_message = "MCU 'mcu' shutdown: Timer too close\nThis often indicates the host computer is overloaded. Check\nfor other processes consuming excessive CPU time, high swap\nusage, disk errors, overheating, unstable voltage, or\nsimilar system problems on the host computer.\nOnce the underlying issue is corrected, use the\n\"FIRMWARE_RESTART\" command to reset the firmware, reload the\nconfig, and restart the host software.\nPrinter is shutdown".into();
            });
            settle(h);
        }),
        ("dash-getrennt", false, || AppSnapshot { link: LinkState::Disconnected, telemetry: Default::default(), files: Default::default(), ..snapshot() }, |h, _| settle(h)),
        ("dash-neuversuch", false, snapshot, |h, e| {
            e.edit(|s| s.link = LinkState::Retrying { attempt: 12, error: "WireGuard: Keine Antwort von vpn.example.org:51820 (Handshake nach 5 s ohne Ergebnis). Stimmen Endpunkt und Schlüssel?".into() });
            settle(h);
        }),
        ("notaus", false, print_snap, |h, _| tap(h, "NOT-AUS")),
        ("notaus-getrennt", false, snapshot, |h, e| {
            e.edit(|s| s.link = LinkState::Disconnected);
            settle(h);
            tap(h, "NOT-AUS");
        }),
        ("dlg-abbrechen", false, print_snap, |h, _| tap(h, "Abbrechen")),
        ("dlg-temp", true, snapshot, |h, _| tap(h, "Soll Extruder")),
        ("meldungen", false, snapshot, |h, e| {
            e.edit(|s| s.notices = Arc::new(vec![
                Notice { id: 1, level: NoticeLevel::Info, text: "Druckerdaten geladen".into() },
                Notice { id: 2, level: NoticeLevel::Success, text: "„Benchy.gcode“ hochgeladen".into() },
                Notice { id: 3, level: NoticeLevel::Error, text: "G-Code abgelehnt: Must home axis first: 175.253 182.400 24.600 [4821.300]. Bitte zuerst referenzieren und dann die Bewegung wiederholen.".into() },
                Notice { id: 4, level: NoticeLevel::Error, text: "Upload fehlgeschlagen: Verbindung zurückgesetzt".into() },
            ]));
            settle(h);
        }),
        ("webcam", false, snapshot, |h, e| {
            tap(h, "Reiter Webcam");
            for i in 1..40 {
                e.webcam.send_replace(frame(i));
                h.run_steps(2);
            }
        }),
        ("webcam-fehler", false, snapshot, |h, e| {
            e.edit(|s| { s.webcam_error = Some("HTTP 404: http://192.168.1.50/webcam/?action=stream nicht gefunden".into()); s.webcams = Default::default(); });
            tap(h, "Reiter Webcam");
        }),
        ("konsole", false, snapshot, |h, _| tap(h, "Reiter Konsole")),
        ("konsole-tippen", true, snapshot, |h, _| {
            tap(h, "Reiter Konsole");
            let field = h.query_all_by_role(egui::accesskit::Role::TextInput).next().expect("Eingabefeld");
            field.click();
            settle(h);
            for k in ["M", "1", "1", "7"] {
                tap(h, &format!("Taste {k}"));
            }
        }),
        ("makro-dialog", true, snapshot, |h, _| {
            tap(h, "Reiter Konsole");
            if h.query_by_label("Makros").is_some() {
                tap(h, "Makros");
            }
            tap(h, "PRINT_START");
        }),
        ("makros", false, print_snap, |h, _| {
            tap(h, "Reiter Konsole");
            if h.query_by_label("Makros").is_some() {
                tap(h, "Makros");
            }
        }),
        ("makros-leer", false, || AppSnapshot { macros: Default::default(), console: Default::default(), ..snapshot() }, |h, _| tap(h, "Reiter Konsole")),
        ("dateien", false, snapshot, |h, _| tap(h, "Reiter Dateien")),
        ("dateien-upload", false, snapshot, |h, e| {
            e.edit(|s| s.upload = Some(UploadProgress { file_name: "Halterung_Schreibtischlampe_v2_PETG_0.2mm_Drucker_4h12m.gcode".into(), sent: 14_800_000, total: 38_412_000 }));
            tap(h, "Reiter Dateien");
        }),
        ("dateien-leer", false, || AppSnapshot { files: Default::default(), ..snapshot() }, |h, _| tap(h, "Reiter Dateien")),
        ("dlg-drucken", false, snapshot, |h, _| {
            tap(h, "Reiter Dateien");
            tap(h, "Datei Halterung_Schreibtischlampe_v2_PETG_0.2mm_Drucker_4h12m_Seitenwand_links_verstaerkt.gcode");
        }),
        ("verbindung", false, snapshot, |h, e| {
            e.edit(|s| s.settings.mode = ConnectionMode::WireGuard);
            tap(h, "Reiter Verbindung");
        }),
        ("verbindung-suche", false, snapshot, |h, e| {
            e.edit(|s| {
                s.link = LinkState::Disconnected;
                s.discovery = Discovery::Finished(Arc::new(vec![
                    FoundPrinter { host: "192.168.1.44".into(), port: 7125, name: "drucker".into(), state: "ready".into(), needs_key: false },
                    FoundPrinter { host: "192.168.1.60".into(), port: 7125, name: String::new(), state: String::new(), needs_key: true },
                ]));
            });
            tap(h, "Reiter Verbindung");
            scroll(h, 260.0);
        }),
        ("verbindung-unten", false, snapshot, |h, _| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
        }),
        ("verbindung-host", true, snapshot, |h, _| {
            tap(h, "Reiter Verbindung");
            tap_field(h, "IP-Adresse oder Name");
        }),
        ("verbindung-url", true, snapshot, |h, _| {
            tap(h, "Reiter Verbindung");
            tap_field(h, "Webcam-URL");
            tap(h, "Taste Symbole");
        }),
        ("wg-text", true, snapshot, |h, e| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
            *e.host.clipboard.lock().unwrap() = Some("[Interface]\nPrivateKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\nAddress = 10.8.0.2/32\nDNS = 10.8.0.1\n\n[Peer]\nPublicKey = BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=\nAllowedIPs = 192.168.1.0/24\nEndpoint = vpn.example.org:51820\n".into());
            tap(h, "Text einfügen");
            tap(h, "Aus Zwischenablage");
        }),
        ("wg-text-tastatur", true, snapshot, |h, _| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
            tap(h, "Text einfügen");
            h.get_by_role(egui::accesskit::Role::MultilineTextInput).click();
            settle(h);
        }),
        ("scan", false, snapshot, |h, e| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
            tap(h, "QR-Code scannen");
            e.edit(|s| s.scan = ScanState::Scanning);
            e.scan.send_replace(frame(1));
            settle(h);
        }),
        ("scan-fehler", false, snapshot, |h, e| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
            tap(h, "QR-Code scannen");
            e.edit(|s| s.scan = ScanState::Failed("Die Kamerafreigabe wurde verweigert. Sie lässt sich in den Android-Einstellungen unter Apps wieder erlauben.".into()));
            settle(h);
        }),
        ("profil-loeschen", false, snapshot, |h, _| {
            tap(h, "Reiter Verbindung");
            scroll(h, 3000.0);
            let y = h.get_by_label("Profil Zuhause löschen").rect().top();
            if y < 80.0 {
                scroll(h, y - 120.0);
            }
            tap(h, "Profil Zuhause löschen");
            assert!(h.query_by_label("Löschen").is_some(), "Rückfrage fehlt");
        }),
    ]
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().unwrap_or_else(|| "target/screenshots".to_owned()));
    let filter = args.next().unwrap_or_default();
    std::fs::create_dir_all(&dir).expect("Zielordner");
    let start = Instant::now();
    let mut n = 0;
    for (name, keyboard, snap, setup) in scenes() {
        for (size_name, size) in SIZES {
            let file = format!("{name}_{size_name}.png");
            if !file.contains(&filter) {
                continue;
            }
            let (mut h, mut engine) = harness(size, 2.0, true, keyboard, snap());
            // Statusleiste und Gestenleiste eines typischen Handys
            let landscape = size.x > size.y && size.y < 500.0;
            *engine.host.insets.lock().unwrap() = if size_name == "1280x800" {
                Insets { top: 48, bottom: 0, ..Default::default() }
            } else if landscape {
                Insets { left: 64, bottom: 42, ..Default::default() }
            } else {
                Insets { top: 64, bottom: 48, ..Default::default() }
            };
            settle(&mut h);
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| setup(&mut h, &mut engine)));
            if done.is_err() {
                eprintln!("FEHLER in Szene {file}");
            }
            h.render().expect("Rendern").save(dir.join(&file)).expect("Speichern");
            n += 1;
        }
    }
    println!("{n} Bilder in {} ({:.1} s)", dir.display(), start.elapsed().max(Duration::from_millis(1)).as_secs_f32());
}
