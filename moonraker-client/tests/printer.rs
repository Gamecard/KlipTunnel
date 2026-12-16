//! Abläufe gegen den simulierten Drucker.

mod common;
#[path = "../examples/mock/mod.rs"]
mod mock;

use std::time::{Duration, Instant};

use common::{config, lan, Client};
use core_types::{Axis, ConsoleKind, KlippyState, MoonrakerConfig, MoonrakerEvent, PrintState, PrinterCommand as C, TEMP_PRESETS};
use mock::{Mock, Options};
use moonraker_client::{emergency_stop, run_mjpeg, run_mjpeg_limited, MoonrakerError};
use tokio::{sync::watch, time::timeout};

/// Schneller Drucker mit kleinem Kamerabild
fn quick() -> Options {
    Options {
        home_seconds: 0.2,
        print_seconds: 3.0,
        restart_seconds: 0.6,
        heat_rate: 800.0,
        webcam_size: (160, 90),
        ..Options::default()
    }
}

async fn connect(options: Options) -> (Mock, Client) {
    let mock = Mock::local(options).await;
    let mut client = Client::start(lan(), config(mock.addr));
    client.connected().await;
    (mock, client)
}

fn count_connected(client: &Client) -> usize {
    client.seen.iter().filter(|e| matches!(e, MoonrakerEvent::Connected)).count()
}

#[tokio::test(flavor = "multi_thread")]
async fn initial_data() {
    let mock = Mock::local(quick()).await;
    let mut c = Client::start(lan(), config(mock.addr));
    let t = c.telemetry("bereit", |_| true).await;
    assert_eq!(count_connected(&c), 1, "Connected kommt vor der ersten Telemetrie");
    assert_eq!((t.klippy, t.klippy_message.as_str()), (KlippyState::Ready, ""));
    assert_eq!((t.hostname.as_str(), t.fan), ("simulator", Some(0.0)));
    assert!(t.extruder.is_some() && t.heater_bed.is_some() && t.toolhead.axis_maximum == [350.0, 350.0, 340.0], "{t:?}");

    let (mut files, mut macros, mut webcams) = (None, None, None);
    let mut early = std::mem::take(&mut c.seen).into_iter();
    while files.is_none() || macros.is_none() || webcams.is_none() {
        let event = match early.next() {
            Some(e) => e,
            None => timeout(Duration::from_secs(10), c.events.recv()).await.expect("Listen").expect("Sitzung läuft"),
        };
        match event {
            MoonrakerEvent::Files(f) => files = Some(f),
            MoonrakerEvent::Macros(m) => macros = Some(m),
            MoonrakerEvent::Webcams(w) => webcams = Some(w),
            MoonrakerEvent::CommandFailed { command, error } => panic!("{command}: {error}"),
            _ => {}
        }
    }
    let files = files.unwrap();
    assert_eq!(files[0].path, "3DBenchy_PLA_0.2mm.gcode");
    assert!(files.windows(2).all(|w| w[0].modified >= w[1].modified));
    let macros = macros.unwrap();
    assert!(macros.iter().all(|m| !m.name.starts_with('_')) && macros.len() == 8, "{macros:?}");
    let start = macros.iter().find(|m| m.name == "START_PRINT").unwrap();
    assert_eq!(start.description, "Druckstart mit Aufheizen");
    assert_eq!(start.params, [("BED_TEMP".to_owned(), Some("60".to_owned())), ("EXTRUDER_TEMP".to_owned(), Some("210".to_owned()))]);
    let webcams = webcams.unwrap();
    assert_eq!(webcams.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["Druckraum", "Schnappschuss"]);
    assert_eq!(webcams[0].stream_url, format!("http://127.0.0.1:{}/?action=stream", mock.webcam_addr.port()));
}

#[tokio::test(flavor = "multi_thread")]
async fn complete_print() {
    let (mock, mut c) = connect(quick()).await;
    let file = "Würfel 20mm #1 + Test & Co.gcode";
    c.send(C::PrintStart(file.to_owned()));
    c.telemetry("druckt", |t| t.job.state == PrintState::Printing && t.job.filename == file).await;
    assert!(mock.printer.commands().contains(&format!("print/start {file}")), "{:?}", mock.printer.commands());

    // Schichten kommen hier aus Höhe und Metadaten, nicht aus print_stats.info.
    let t = c.telemetry("Fortschritt", |t| t.job.progress > 0.3 && t.job.total_layer.is_some()).await;
    assert_eq!(t.job.total_layer, Some(100));
    let (layer, expected) = (t.job.current_layer.unwrap(), t.job.progress * 100.0);
    assert!((f64::from(layer) - expected).abs() <= 12.0, "Schicht {layer}, Fortschritt {expected}");
    let left = t.job.remaining.expect("Restzeit");
    assert!((left - (3.0 - t.job.print_duration)).abs() < 0.5, "Restzeit {left} bei {}", t.job.print_duration);

    c.send(C::PrintPause);
    let paused = c.telemetry("Pause", |t| t.job.state == PrintState::Paused).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    c.send(C::SetSpeedPercent(150.0));
    let t = c.telemetry("Tempo", |t| t.gcode_move.speed_factor == 1.5).await;
    assert_eq!(t.job.state, PrintState::Paused);
    assert!((t.job.progress - paused.job.progress).abs() < 0.05, "in der Pause geht nichts weiter");
    c.send(C::PrintResume);
    c.telemetry("weiter", |t| t.job.state == PrintState::Printing).await;
    let t = c.telemetry("fertig", |t| t.job.state == PrintState::Complete).await;
    assert_eq!((t.job.progress, t.job.remaining), (1.0, None));
    c.ensure("Ende in der Konsole", |e| matches!(e, MoonrakerEvent::Console(l) if l.text == "Done printing file").then_some(())).await;

    // Zweiter Druck mit Schichtangabe vom Slicer, dann Abbruch
    c.send(C::PrintStart("Gehäuse/Deckel_PETG.gcode".to_owned()));
    let t = c.telemetry("zweiter Druck", |t| t.job.state == PrintState::Printing && t.job.current_layer > Some(3)).await;
    assert_eq!(t.job.total_layer, Some(60));
    c.send(C::PrintCancel);
    c.telemetry("abgebrochen", |t| t.job.state == PrintState::Cancelled).await;
    assert!(!c.seen.iter().any(|e| matches!(e, MoonrakerEvent::CommandFailed { .. })), "{:?}", c.seen);

    c.send(C::PrintStart("gibt es nicht.gcode".to_owned()));
    let (command, error) = c.failure().await;
    assert_eq!((command.as_str(), error.as_str()), ("Druck starten: gibt es nicht.gcode", "Unable to open file"));
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_control() {
    let (mock, mut c) = connect(quick()).await;
    c.send(C::Jog { axis: Axis::X, distance: 10.0 });
    let (command, error) = c.failure().await;
    assert_eq!(command, "X um +10 mm bewegen");
    assert!(error.starts_with("Must home axis first: "), "{error}");
    let sent = c.seen.iter().find_map(|e| match e {
        MoonrakerEvent::Console(l) if l.kind == ConsoleKind::Sent => Some(l.text.clone()),
        _ => None,
    });
    assert!(sent.is_some_and(|s| s.contains("G1 X10 F6000")));
    c.ensure("Fehlerzeile", |e| matches!(e, MoonrakerEvent::Console(l) if l.kind == ConsoleKind::Error && l.text.starts_with("Must home")).then_some(())).await;

    c.send(C::HomeAll);
    let t = c.telemetry("referenziert", |t| t.toolhead.homed_axes == "xyz").await;
    assert!(t.toolhead.is_homed(Axis::Z));
    c.send(C::Jog { axis: Axis::Z, distance: -2.5 });
    c.telemetry("Z bewegt", |t| t.toolhead.position[2] == 7.5).await;
    c.send(C::Jog { axis: Axis::Y, distance: 10.0 });
    c.telemetry("Y bewegt", |t| t.toolhead.position[1] == 185.0).await;

    c.send(C::ApplyPreset(TEMP_PRESETS[0]));
    c.telemetry("heizt", |t| t.extruder.is_some_and(|e| e.target == 200.0) && t.heater_bed.is_some_and(|b| b.target == 60.0)).await;
    c.telemetry("heiß", |t| t.extruder.is_some_and(|e| e.temperature > 195.0)).await;
    c.send(C::Cooldown);
    c.telemetry("aus", |t| t.extruder.is_some_and(|e| e.target == 0.0)).await;
    c.send(C::SetFanPercent(40.0));
    c.telemetry("Lüfter", |t| t.fan == Some(0.4)).await;
    c.send(C::SetFlowPercent(95.0));
    c.telemetry("Fluss", |t| t.gcode_move.extrude_factor == 0.95).await;

    c.send(C::RunMacro { name: "PURGE_LINE".to_owned(), params: "LENGTH=50 SPEED=900".to_owned() });
    assert_eq!(c.console("ausgeführt").await.text, "PURGE_LINE ausgeführt (LENGTH=50 SPEED=900)");
    c.gcode("M117 Hallo Wörld\nG4 P10");
    c.telemetry("Meldung", |t| t.display_message == "Hallo Wörld").await;
    c.gcode("GIBTSNICHT");
    assert_eq!(c.console("Unknown").await.kind, ConsoleKind::Response);
    c.gcode("   ");
    c.gcode("M104 S999");
    assert_eq!(c.failure().await.1, "Requested temperature (999.0) out of range (0.0:350.0)");
    assert!(!mock.printer.commands().iter().any(|s| s.trim().is_empty()), "leere Eingaben werden nicht gesendet");
}

#[tokio::test(flavor = "multi_thread")]
async fn emergency_stop_during_long_homing_and_restart() {
    let (mock, mut c) = connect(Options { home_seconds: 60.0, ..quick() }).await;
    c.send(C::HomeAll);
    c.send(C::SetBedTemp(50.0)); // wartet im Drucker hinter dem G28
    while mock.printer.commands().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pressed = Instant::now();
    c.send(C::EmergencyStop);
    let t = c.telemetry("Shutdown", |t| t.klippy == KlippyState::Shutdown).await;
    assert!(pressed.elapsed() < Duration::from_millis(500), "Not-Aus braucht {:?}", pressed.elapsed());
    let t = if t.klippy_message.is_empty() { c.telemetry("Grund", |t| !t.klippy_message.is_empty()).await } else { t };
    assert!(t.klippy_message.starts_with("Shutdown due to webhooks request"), "{}", t.klippy_message);
    let failed = c.failures(2).await;
    assert!(failed.contains(&"Alle Achsen referenzieren".to_owned()) && failed.contains(&"M140 S50".to_owned()), "{failed:?}");

    c.send(C::FirmwareRestart);
    c.telemetry("getrennt", |t| t.klippy == KlippyState::Disconnected && t.extruder.is_none()).await;
    c.seen.clear();
    let t = c.telemetry("wieder bereit", |t| t.klippy == KlippyState::Ready && t.extruder.is_some()).await;
    assert_eq!((t.klippy_message.as_str(), t.toolhead.homed_axes.as_str()), ("", ""));
    c.ensure("Makros neu", |e| matches!(e, MoonrakerEvent::Macros(m) if m.len() == 8).then_some(())).await;
    // Das Abonnement lebt wieder.
    c.send(C::SetExtruderTemp(123.0));
    c.telemetry("Ziel", |t| t.extruder.is_some_and(|e| e.target == 123.0)).await;
    assert!(!c.seen.iter().any(|e| matches!(e, MoonrakerEvent::CommandFailed { .. } | MoonrakerEvent::Connected)), "{:?}", c.seen);

    // Aus der Konsole: Die abgerissene Antwort auf einen Neustart ist kein Fehler.
    c.seen.clear();
    c.gcode("RESTART");
    c.telemetry("Neustart", |t| t.klippy == KlippyState::Disconnected).await;
    c.telemetry("bereit", |t| t.klippy == KlippyState::Ready && t.extruder.is_some()).await;
    assert!(!c.seen.iter().any(|e| matches!(e, MoonrakerEvent::CommandFailed { .. })), "{:?}", c.seen);
}

#[tokio::test(flavor = "multi_thread")]
async fn standalone_emergency_stop() {
    let mock = Mock::local(quick()).await;
    emergency_stop(lan(), &config(mock.addr)).await.unwrap();
    assert_eq!(mock.printer.klippy(), "shutdown");
    let addr = mock.addr;
    drop(mock);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let e = emergency_stop(lan(), &config(addr)).await.unwrap_err();
    assert!(matches!(&e, MoonrakerError::Connect(m) if m.contains("verweigert")), "{e}");
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_and_start() {
    let (mock, mut c) = connect(quick()).await;
    let name = "Größe Ä–50% #1 & \"neu\"+.gcode";
    let stored = "Größe Ä–50% #1 & _neu_+.gcode";
    // Enthält Zeilenumbrüche und Striche, wie sie auch im multipart-Rahmen vorkommen.
    let content: Vec<u8> = (0..9_000_011u32).map(|i| if i % 97 < 4 { b"\r\n--"[(i % 97) as usize] } else { (i.wrapping_mul(2_654_435_761) >> 13) as u8 }).collect();
    let path = std::env::temp_dir().join(format!("moonraker-client-upload-{}.bin", std::process::id()));
    std::fs::write(&path, &content).unwrap();

    c.send(C::Upload { path: path.clone(), file_name: name.to_owned(), start_print: true });
    let result = c.wait("Upload fertig", |e| match e {
        MoonrakerEvent::UploadFinished { file_name, result } => Some((file_name.clone(), result.clone())),
        _ => None,
    }).await;
    assert_eq!(result, (name.to_owned(), Ok(())));
    let progress: Vec<(u64, u64)> = c.seen.iter().filter_map(|e| match e {
        MoonrakerEvent::Upload(p) => Some((p.sent, p.total)),
        _ => None,
    }).collect();
    let total = content.len() as u64;
    assert_eq!((progress.first(), progress.last()), (Some(&(0, total)), Some(&(total, total))));
    assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0));
    assert!(mock.printer.file(stored).is_some_and(|f| f[..] == content[..]), "Inhalt stimmt Byte für Byte");
    c.telemetry("Druck läuft", |t| t.job.state == PrintState::Printing && t.job.filename == stored).await;
    c.ensure("neue Liste", |e| matches!(e, MoonrakerEvent::Files(f) if f[0].path == stored).then_some(())).await;

    // Datei wird gerade gedruckt: Moonraker lehnt ab.
    let finished = |e: &MoonrakerEvent| match e {
        MoonrakerEvent::UploadFinished { result, .. } => Some(result.clone()),
        _ => None,
    };
    c.send(C::Upload { path: path.clone(), file_name: stored.to_owned(), start_print: false });
    let error = c.wait("abgelehnt", finished).await.unwrap_err();
    assert!(error.contains("File is loaded, upload not permitted"), "{error}");
    c.send(C::Upload { path: path.with_extension("fehlt"), file_name: "x.gcode".to_owned(), start_print: false });
    let error = c.wait("fehlt", finished).await.unwrap_err();
    assert!(error.contains("kann nicht gelesen werden"), "{error}");
    std::fs::remove_file(&path).unwrap();

    // Leere Datei
    std::fs::write(&path, b"").unwrap();
    c.send(C::Upload { path: path.clone(), file_name: "leer.gcode".to_owned(), start_print: false });
    assert_eq!(c.wait("leer", finished).await, Ok(()));
    assert_eq!(mock.printer.file("leer.gcode").map(|f| f.len()), Some(0));
    std::fs::remove_file(&path).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_too_large() {
    let (_mock, mut c) = connect(Options { max_upload: 1_000_000, ..quick() }).await;
    let path = std::env::temp_dir().join(format!("moonraker-client-gross-{}.bin", std::process::id()));
    std::fs::write(&path, vec![b'x'; 30_000_000]).unwrap();
    for _ in 0..5 {
        c.send(C::Upload { path: path.clone(), file_name: "gross.gcode".to_owned(), start_print: false });
        let error = c.wait("413", |e| match e {
            MoonrakerEvent::UploadFinished { result, .. } => Some(result.clone()),
            _ => None,
        }).await.unwrap_err();
        assert!(error.contains("größer, als der Server erlaubt"), "{error}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_loss_and_history() {
    let (mock, mut c) = connect(Options { home_seconds: 30.0, ..quick() }).await;
    c.gcode("M118 eins");
    c.console("echo: eins").await;
    c.send(C::HomeAll);
    while mock.printer.commands().len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    mock.printer.disconnect_clients();
    let error = c.end().await.unwrap_err();
    assert!(matches!(error, MoonrakerError::ConnectionLost(_)), "{error}");
    let rest = c.drain().await;
    assert!(rest.iter().any(|e| matches!(e, MoonrakerEvent::CommandFailed { command, error } if command == "Alle Achsen referenzieren" && error.contains("Verbindung getrennt"))), "{rest:?}");

    // Neue Sitzung: Vor Connected steht der ganze Verlauf genau einmal, danach nur Neues.
    let mut c = Client::start(lan(), config(mock.addr));
    c.connected().await;
    let lines = |events: &[MoonrakerEvent]| -> Vec<(ConsoleKind, String)> {
        events.iter().filter_map(|e| match e {
            MoonrakerEvent::Console(l) => Some((l.kind, l.text.clone())),
            _ => None,
        }).collect()
    };
    let history = lines(&c.seen);
    assert_eq!(history, [
        (ConsoleKind::Sent, "M118 eins".to_owned()),
        (ConsoleKind::Response, "echo: eins".to_owned()),
        (ConsoleKind::Sent, "G28".to_owned()),
    ]);
    c.seen.clear();
    mock.printer.respond("echo: zwei");
    c.console("echo: zwei").await;
    assert_eq!(lines(&c.seen).len(), 1, "{:?}", c.seen);
}

#[tokio::test(flavor = "multi_thread")]
async fn klippy_not_ready_at_start() {
    for (state, expected, message) in [
        ("disconnected", KlippyState::Disconnected, "keine Verbindung zu Klipper"),
        ("startup", KlippyState::Startup, "Printer is not ready"),
        ("error", KlippyState::Error, "Option 'pin' in section 'fan'"),
        ("shutdown", KlippyState::Shutdown, "Timer too close"),
    ] {
        let (mock, mut c) = connect(Options { start_state: state.to_owned(), ..quick() }).await;
        let t = c.telemetry(state, |_| true).await;
        assert_eq!(t.klippy, expected);
        assert!(t.klippy_message.contains(message), "{state}: {}", t.klippy_message);
        // Im Shutdown gibt es weiterhin Temperaturen.
        assert_eq!(t.extruder.is_some(), state == "shutdown", "{state}");
        if state == "disconnected" {
            c.send(C::HomeAll);
            assert!(c.failure().await.1.contains("Klipper ist nicht bereit"));
            mock.printer.restart();
        } else {
            c.send(C::FirmwareRestart);
        }
        c.telemetry("bereit", |t| t.klippy == KlippyState::Ready && t.extruder.is_some()).await;
        assert_eq!(count_connected(&c), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_key() {
    let mock = Mock::local(Options { api_key: Some("geheim".to_owned()), ..quick() }).await;
    let with = |key: &str| MoonrakerConfig { api_key: key.to_owned(), ..config(mock.addr) };
    for wrong in ["", "falsch"] {
        assert_eq!(Client::start(lan(), with(wrong)).end().await, Err(MoonrakerError::Unauthorized));
        assert_eq!(emergency_stop(lan(), &with(wrong)).await, Err(MoonrakerError::Unauthorized));
    }
    let error = Client::start(lan(), with("ä\n")).end().await.unwrap_err();
    assert!(matches!(error, MoonrakerError::InvalidAddress(_)), "{error}");
    let mut c = Client::start(lan(), with(" geheim "));
    c.connected().await;
    c.send(C::PrintStart("Vase.gcode".to_owned()));
    c.telemetry("druckt", |t| t.job.state == PrintState::Printing).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_targets_and_orderly_end() {
    let mock = Mock::local(quick()).await;
    // Port der Kamera statt Moonraker
    let error = Client::start(lan(), config(mock.webcam_addr)).end().await.unwrap_err();
    assert!(matches!(&error, MoonrakerError::Protocol(m) if m.contains("stimmt der Port")), "{error}");

    // Ein direkt vor dem Trennen gesendeter Befehl kommt noch an, über WebSocket wie über HTTP.
    let mut c = Client::start(lan(), config(mock.addr));
    c.connected().await;
    let commands = std::mem::replace(&mut c.commands, tokio::sync::mpsc::unbounded_channel().0);
    commands.send(C::Cooldown).unwrap();
    commands.send(C::PrintCancel).unwrap();
    drop(commands);
    assert_eq!(c.end().await, Ok(()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seen = mock.printer.commands();
    assert!(seen.contains(&"TURN_OFF_HEATERS".to_owned()) && seen.contains(&"print/cancel".to_owned()), "{seen:?}");

    // Niemand hört mehr zu
    let mut c = Client::start(lan(), config(mock.addr));
    c.connected().await;
    let (_, closed) = tokio::sync::mpsc::unbounded_channel();
    drop(std::mem::replace(&mut c.events, closed));
    assert_eq!(c.end().await, Ok(()));

    // Während G28 läuft, wird die Sitzung verworfen und der Not-Aus kommt trotzdem an.
    let mut c = Client::start(lan(), config(mock.addr));
    c.connected().await;
    c.send(C::EmergencyStop);
    tokio::time::sleep(Duration::from_millis(5)).await;
    c.task.abort();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(mock.printer.klippy(), "shutdown");
}

#[tokio::test(flavor = "multi_thread")]
async fn creality_fan() {
    let (_mock, mut c) = connect(Options { fan_object: "output_pin fan0".to_owned(), ..quick() }).await;
    c.send(C::SetFanPercent(100.0));
    c.telemetry("Lüfter", |t| t.fan == Some(1.0)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn webcam_of_the_simulator() {
    let mock = Mock::local(Options { webcam_size: (1280, 720), ..quick() }).await;
    for action in ["stream", "snapshot"] {
        let url = format!("http://127.0.0.1:{}/?action={action}", mock.webcam_addr.port());
        let (tx, mut rx) = watch::channel(None);
        let cfg = config(mock.addr);
        let run = tokio::spawn(async move { run_mjpeg(lan(), &cfg, &url, tx).await });
        let mut last = 0;
        for _ in 0..4 {
            timeout(Duration::from_secs(10), rx.changed()).await.expect("Bild kommt").unwrap();
            let frame = rx.borrow_and_update().clone().expect("Bild");
            assert_eq!((frame.width, frame.height, frame.data.len()), (1280, 720, 1280 * 720 * 4));
            assert!(frame.seq > last);
            last = frame.seq;
        }
        // Ohne Zuschauer endet der Stream von selbst.
        drop(rx);
        assert_eq!(timeout(Duration::from_secs(5), run).await.expect("endet").unwrap(), Ok(()));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn webcam_fps_limit_throttles_frames() {
    let mock = Mock::local(Options { webcam_size: (320, 180), ..quick() }).await;
    let url = format!("http://127.0.0.1:{}/?action=stream", mock.webcam_addr.port());
    let (tx, mut rx) = watch::channel(None);
    let cfg = config(mock.addr);
    // 2 Bilder/s -> nutzt automatisch Einzelbilder im 500-ms-Takt statt vollem 15-FPS-Dauerstream
    let run = tokio::spawn(async move { run_mjpeg_limited(lan(), &cfg, &url, None, 2, tx).await });
    timeout(Duration::from_secs(5), rx.changed()).await.expect("erstes Bild").unwrap();
    let start = Instant::now();
    for _ in 0..2 {
        timeout(Duration::from_secs(5), rx.changed()).await.expect("Folgebild").unwrap();
        let _ = rx.borrow_and_update();
    }
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(800), "zu schnell für 2 Bilder/s: {elapsed:?}");
    drop(rx);
    assert_eq!(timeout(Duration::from_secs(5), run).await.expect("endet").unwrap(), Ok(()));
}

/// Dauerlauf mit Sitzung, Kamera und laufenden Befehlen gegen einen schon gestarteten Simulator:
/// `SIMULATOR=127.0.0.1:7125 KAMERA=8080 DAUER=600 cargo test -p moonraker-client --test printer -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "braucht einen laufenden Simulator"]
async fn endurance() {
    let var = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let cfg = config(var("SIMULATOR", "127.0.0.1:7125").parse().unwrap());
    let end = Instant::now() + Duration::from_secs(var("DAUER", "300").parse().unwrap());
    let url = format!("http://{}:{}/?action=stream", cfg.host, var("KAMERA", "8080"));
    let (tx, rx) = watch::channel(None);
    let camera = tokio::spawn({
        let cfg = cfg.clone();
        async move { run_mjpeg(lan(), &cfg, &url, tx).await }
    });
    let mut c = Client::start(lan(), cfg);
    c.connected().await;
    let (mut round, mut telemetry, mut images, mut last) = (0u32, 0u32, 0u32, 0);
    while Instant::now() < end {
        round += 1;
        match round % 60 {
            1 => c.send(C::FirmwareRestart),
            10 => c.send(C::HomeAll),
            30 => c.send(C::PrintStart("Vase.gcode".to_owned())),
            40 => c.send(C::PrintPause),
            45 => c.send(C::PrintResume),
            55 => c.send(C::PrintCancel),
            n => c.gcode(&format!("M117 Runde {n}")),
        }
        let second = Instant::now() + Duration::from_secs(1);
        while let Ok(event) = tokio::time::timeout_at(second.into(), c.events.recv()).await {
            match event.expect("Sitzung läuft") {
                MoonrakerEvent::Telemetry(_) => telemetry += 1,
                MoonrakerEvent::CommandFailed { command, error } if round % 60 > 9 => panic!("{command}: {error}"),
                _ => {}
            }
            let seq = rx.borrow().as_ref().map_or(0, |f| f.seq);
            images += u32::from(seq != last);
            last = seq;
        }
        assert!(!camera.is_finished(), "Kamera beendet");
    }
    println!("{round} Runden, {telemetry} Telemetrien, mindestens {images} Bilder");
    assert!(telemetry > round && images > round);
}
