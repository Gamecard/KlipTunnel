//! Gemeinsame Testumgebung: Kanäle, Ersatz-Host und realistische Druckerdaten.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use core_types::*;
use egui_kittest::Harness;
use printer_ui::PrinterApp;
use tokio::sync::{mpsc, watch};

#[derive(Default)]
pub struct Host {
    pub insets: Mutex<Insets>,
    pub clipboard: Mutex<Option<String>>,
    pub camera: Mutex<bool>,
}

impl UiHost for Host {
    fn insets(&self) -> Insets {
        *self.insets.lock().unwrap()
    }
    fn clipboard_text(&self) -> Option<String> {
        self.clipboard.lock().unwrap().clone()
    }
    fn set_clipboard_text(&self, text: &str) {
        *self.clipboard.lock().unwrap() = Some(text.to_owned());
    }
    fn has_camera(&self) -> bool {
        *self.camera.lock().unwrap()
    }
}

/// Gegenstelle der Oberfläche
pub struct Engine {
    pub snapshot: watch::Sender<AppSnapshot>,
    pub webcam: watch::Sender<FrameSlot>,
    pub scan: watch::Sender<FrameSlot>,
    pub commands: mpsc::UnboundedReceiver<AppCommand>,
    pub host: Arc<Host>,
}

impl Engine {
    pub fn new(snap: AppSnapshot) -> (Self, UiBridge) {
        let (snapshot, snapshot_rx) = watch::channel(snap);
        let (webcam, webcam_rx) = watch::channel(None);
        let (scan, scan_rx) = watch::channel(None);
        let (tx, commands) = mpsc::unbounded_channel();
        let host = Arc::new(Host { camera: Mutex::new(true), ..Default::default() });
        let bridge = UiBridge { snapshot: snapshot_rx, webcam: webcam_rx, scan_preview: scan_rx, commands: tx, host: host.clone() };
        (Self { snapshot, webcam, scan, commands, host }, bridge)
    }

    pub fn edit(&self, f: impl FnOnce(&mut AppSnapshot)) {
        self.snapshot.send_modify(f);
    }

    pub fn telemetry(&self, f: impl FnOnce(&mut PrinterTelemetry)) {
        self.snapshot.send_modify(|s| f(Arc::make_mut(&mut s.telemetry)));
    }

    pub fn drain(&mut self) -> Vec<AppCommand> {
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }
}

pub fn harness(size: egui::Vec2, ppp: f32, wgpu: bool, keyboard: bool, snap: AppSnapshot) -> (Harness<'static, PrinterApp>, Engine) {
    let (engine, bridge) = Engine::new(snap);
    let builder = Harness::builder().with_size(size).with_pixels_per_point(ppp).with_step_dt(1.0 / 30.0).with_max_steps(40).with_render_cursor(false);
    let builder = if wgpu { builder.wgpu() } else { builder };
    // Wie auf dem Gerät über `eframe::App`, ohne die Testränder von `build_ui_state`.
    let mut h = builder.build_eframe(move |cc| {
        let mut app = PrinterApp::with_context(&cc.egui_ctx, bridge);
        app.set_onscreen_keyboard(keyboard);
        app
    });
    h.run_steps(3);
    (h, engine)
}

pub fn telemetry() -> PrinterTelemetry {
    PrinterTelemetry {
        klippy: KlippyState::Ready,
        hostname: "Drucker-01".into(),
        software_version: "v0.12.0-417-g9c1a5f2b-dirty".into(),
        extruder: Some(Heater { temperature: 214.83, target: 215.0, power: 0.42 }),
        heater_bed: Some(Heater { temperature: 59.97, target: 60.0, power: 0.11 }),
        toolhead: Toolhead {
            position: [175.253, 182.4, 24.6, 4821.3],
            homed_axes: "xyz".into(),
            axis_minimum: [0.0; 3],
            axis_maximum: [350.0; 3],
        },
        fan: Some(0.85),
        ..Default::default()
    }
}

pub fn printing() -> PrinterTelemetry {
    PrinterTelemetry {
        job: PrintJob {
            state: PrintState::Printing,
            filename: "Gehaeuse/Halterung_Schreibtischlampe_v2_PETG_0.2mm_Drucker_4h12m.gcode".into(),
            print_duration: 4920.0,
            total_duration: 5412.0,
            filament_used: 14_200.0,
            progress: 0.4537,
            current_layer: Some(87),
            total_layer: Some(212),
            remaining: Some(6480.0),
            ..Default::default()
        },
        display_message: "Schicht 87 von 212".into(),
        ..telemetry()
    }
}

pub fn files() -> Vec<GcodeFile> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs_f64();
    let mut v: Vec<GcodeFile> = [
        ("Halterung_Schreibtischlampe_v2_PETG_0.2mm_Drucker_4h12m_Seitenwand_links_verstaerkt.gcode", 38_412_000, 0.2),
        ("Benchy.gcode", 3_120_400, 1.3),
        ("Deckelaufsatz/kompakt_v4_Ecke_hinten_rechts.gcode", 12_940_000, 2.1),
        ("Kalibrierung/Fluss_PLA.gcode", 884_000, 5.0),
        ("Kopfhoerer_Muschel_links.gcode", 21_040_000, 8.4),
        ("Klemmhaken x8.gcode", 2_480_000, 9.0),
    ]
    .into_iter()
    .map(|(p, s, d)| GcodeFile { path: p.into(), size: s, modified: now - d * 86_400.0 })
    .collect();
    v.extend((0..40).map(|i| GcodeFile { path: format!("Archiv/Teil_{i:02}.gcode"), size: 1_000_000 + i * 73_000, modified: now - 2e6 - i as f64 * 9e4 }));
    v
}

pub fn macros() -> Vec<MacroInfo> {
    let m = |name: &str, description: &str, params: &[(&str, Option<&str>)]| MacroInfo {
        name: name.into(),
        description: description.into(),
        params: params.iter().map(|(a, b)| ((*a).to_owned(), b.map(str::to_owned))).collect(),
    };
    vec![
        m("PRINT_START", "Druck vorbereiten: aufheizen, referenzieren, Düse reinigen", &[("BED", Some("60")), ("EXTRUDER", Some("200")), ("MATERIAL", None)]),
        m("PRINT_END", "Druck beenden", &[]),
        m("LOAD_FILAMENT", "Filament laden", &[("LENGTH", Some("80"))]),
        m("UNLOAD_FILAMENT", "Filament entladen", &[]),
        m("CLEAN_NOZZLE", "", &[]),
        m("BED_MESH_CALIBRATE_ADAPTIVE", "", &[]),
        m("LIGHT_ON", "", &[]),
        m("LIGHT_OFF", "", &[]),
        m("SET_PRESSURE_ADVANCE_FOR_MATERIAL", "", &[("MATERIAL", None)]),
        m("PARK", "", &[]),
    ]
}

pub fn console() -> Vec<ConsoleLine> {
    let l = |ago: u64, kind, text: &str| ConsoleLine { time: SystemTime::now() - Duration::from_secs(ago), kind, text: text.into() };
    let mut v = Vec::new();
    for i in 0..30 {
        v.push(l(600 - i, ConsoleKind::Response, &format!("// probe at {}.000,180.000 is z=0.0{}", 20 + i * 10, 10 + i)));
    }
    v.extend([
        l(90, ConsoleKind::Sent, "G28"),
        l(60, ConsoleKind::Response, "ok"),
        l(50, ConsoleKind::Sent, "SET_PRESSURE_ADVANCE ADVANCE=0.042 SMOOTH_TIME=0.04"),
        l(50, ConsoleKind::Response, "// pressure_advance: 0.042000\n// pressure_advance_smooth_time: 0.040000"),
        l(30, ConsoleKind::Sent, "G1 X900"),
        l(30, ConsoleKind::Error, "!! Move out of range: 900.000 182.400 24.600 [4821.300]"),
        l(5, ConsoleKind::Sent, "M105"),
        l(5, ConsoleKind::Response, "ok T:214.8 /215.0 B:60.0 /60.0"),
    ]);
    v
}

pub fn profiles() -> Vec<WgProfileSummary> {
    vec![
        WgProfileSummary { name: "Zuhause".into(), address: "10.8.0.2/32".into(), endpoint: "vpn.example.org:51820".into() },
        WgProfileSummary {
            name: "Werkstatt mit einem ziemlich langen Profilnamen".into(),
            address: "10.9.0.14/32, fd00:abcd::14/128".into(),
            endpoint: "[2001:db8:85a3::8a2e:370:7334]:51820".into(),
        },
    ]
}

/// Verbunden, betriebsbereit, alle Listen gefüllt
pub fn snapshot() -> AppSnapshot {
    AppSnapshot {
        link: LinkState::Connected,
        settings: Settings { host: "192.168.1.50".into(), wg_profile: "Zuhause".into(), ..Default::default() },
        telemetry: Arc::new(telemetry()),
        files: Arc::new(files()),
        macros: Arc::new(macros()),
        webcams: Arc::new(vec![
            WebcamInfo {
                name: "Druckraum".into(),
                stream_url: "/webcam/?action=stream".into(),
                snapshot_url: "/webcam/?action=snapshot".into(),
                flip_h: false,
                flip_v: false,
            },
            WebcamInfo {
                name: "Düse".into(),
                stream_url: "/webcam2/?action=stream".into(),
                snapshot_url: String::new(),
                flip_h: true,
                flip_v: true,
            },
        ]),
        console: Arc::new(console()),
        profiles: Arc::new(profiles()),
        tunnel: TunnelStatus {
            state: TunnelState::Up,
            profile: "Zuhause".into(),
            endpoint: "203.0.113.7:51820".into(),
            handshake_age: Some(Duration::from_secs(47)),
            rx_bytes: 148_220_000,
            tx_bytes: 3_904_000,
        },
        ..Default::default()
    }
}

/// Testbild, an dem sich Spiegelung und Seitenverhältnis erkennen lassen
pub fn frame(seq: u64) -> FrameSlot {
    let (w, h) = (640u32, 360u32);
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as i32 - 130, y as i32 - 90);
            let c = if dx * dx + dy * dy < 50 * 50 {
                [255, 170, 60, 255]
            } else if y > 270 {
                [58, 62, 70, 255]
            } else {
                [(40 + x / 8) as u8, (60 + y / 4) as u8, 120, 255]
            };
            data.extend_from_slice(&c);
        }
    }
    Some(Arc::new(VideoFrame { width: w, height: h, data, seq }))
}
