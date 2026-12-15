//! Druckermodell: Klipper-Zustand, Heizungen, Bewegung, Druckauftrag und die Moonraker-Methoden.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use hyper::body::Bytes;
use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use super::{lock, Options, RpcResult};

const TICK: Duration = Duration::from_millis(100);
const AXIS_MAX: [f64; 3] = [350.0, 350.0, 340.0];
const SHUTDOWN_HELP: &str = "\nOnce the underlying issue is corrected, use the\n\"FIRMWARE_RESTART\" command to reset the firmware, reload the\nconfig, and restart the host software.\nPrinter is shutdown\n";
const CONFIG_ERROR: &str = "Option 'pin' in section 'fan' must be specified\n\nOnce the underlying issue is corrected, use the \"RESTART\"\ncommand to reload the config and restart the host software.\nPrinter is halted\n";

/// Name, Beschreibung, G-Code
const MACROS: [(&str, &str, &str); 9] = [
    ("START_PRINT", "Druckstart mit Aufheizen", "{% set BED = params.BED_TEMP|default(60)|float %}\n{% set HOTEND = params.EXTRUDER_TEMP|default(210)|float %}\nM140 S{BED}\nM104 S{HOTEND}"),
    ("PURGE_LINE", "Spüllinie drucken", "{% set LEN = params.LENGTH|default(100)|float %}\nG1 X{LEN} E20 F{params.SPEED|default(1500)}"),
    ("LOAD_FILAMENT", "Filament laden", "{% set T = params.TEMP|default(220)|int %}\n{% set M = params.MATERIAL|default('PLA') %}\nM109 S{T}"),
    ("LAMPE", "Licht schalten", "SET_PIN PIN=LED VALUE={params.S|default(1)|float}"),
    ("PARKEN", "", "G1 X10 Y340"),
    ("PAUSE", "Pause the actual running print", "PAUSE_BASE"),
    ("RESUME", "Resume the actual running print", "RESUME_BASE {rawparams}"),
    ("CANCEL_PRINT", "Cancel the actual running print", "TURN_OFF_HEATERS\nCANCEL_PRINT_BASE"),
    ("_INTERN", "nur intern", "M117 x"),
];

struct MockFile {
    size: u64,
    modified: f64,
    content: Bytes,
    layers: u32,
    /// Slicer setzt SET_PRINT_STATS_INFO
    layer_info: bool,
}

#[derive(Clone, Default)]
struct Job {
    state: &'static str,
    filename: String,
    message: String,
    print_duration: f64,
    total_duration: f64,
    progress: f64,
}

struct State {
    klippy: &'static str,
    message: String,
    /// Steigt mit jedem Neustart von Klipper
    generation: u64,
    extruder: (f64, f64),
    bed: (f64, f64),
    position: [f64; 4],
    homed: String,
    absolute: bool,
    saved: BTreeMap<String, bool>,
    speed: f64,
    flow: f64,
    fan: f64,
    job: Job,
    display: String,
    files: BTreeMap<String, MockFile>,
    store: VecDeque<Value>,
    commands: VecDeque<String>,
}

pub struct Printer {
    pub options: Options,
    pub images: Arc<Vec<Bytes>>,
    pub notify: broadcast::Sender<Arc<str>>,
    /// Trennt alle Verbindungen hart
    pub kill: broadcast::Sender<()>,
    webcam_port: u16,
    started: Instant,
    state: Mutex<State>,
    /// Klipper führt Skripte streng nacheinander aus.
    gcode: tokio::sync::Mutex<()>,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn round(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (v * f).round() / f
}

fn error<T>(message: impl Into<String>) -> Result<T, (i64, String)> {
    Err((400, message.into()))
}

impl Printer {
    pub fn new(options: Options, webcam_port: u16, images: Arc<Vec<Bytes>>) -> Arc<Self> {
        let mut files = BTreeMap::new();
        let demo: [(&str, u64, f64, u32, bool); 6] = [
            ("3DBenchy_PLA_0.2mm.gcode", 4_812_345, 3_600.0, 240, true),
            ("Würfel 20mm #1 + Test & Co.gcode", 812_345, 7_200.0, 100, false),
            ("Gehäuse/Deckel_PETG.gcode", 12_345_678, 86_400.0, 60, true),
            ("Gehäuse/Unterteil_PETG_0.28mm_sehr_langer_Dateiname_mit_vielen_Angaben_v12_final.gcode", 45_345_678, 90_000.0, 310, true),
            ("Vase.gcode", 2_000_000, 400_000.0, 500, false),
            ("calibration/flow_test.gcode", 345_678, 900_000.0, 20, false),
        ];
        for (name, size, age, layers, layer_info) in demo {
            files.insert(name.to_owned(), MockFile { size, modified: now() - age, content: Bytes::new(), layers, layer_info });
        }
        let klippy = match options.start_state.as_str() {
            "startup" => "startup",
            "error" => "error",
            "shutdown" => "shutdown",
            "disconnected" => "disconnected",
            _ => "ready",
        };
        let message = match klippy {
            "ready" => "Printer is ready".to_owned(),
            "error" => CONFIG_ERROR.to_owned(),
            "shutdown" => format!("MCU 'mcu' shutdown: Timer too close{SHUTDOWN_HELP}"),
            _ => "Printer is not ready\nThe klippy host software is attempting to connect. Please\nretry in a few moments.\n".to_owned(),
        };
        Arc::new(Self {
            options,
            images,
            notify: broadcast::channel(4096).0,
            kill: broadcast::channel(4).0,
            webcam_port,
            started: Instant::now(),
            state: Mutex::new(State {
                klippy,
                message,
                generation: 0,
                extruder: (24.6, 0.0),
                bed: (23.9, 0.0),
                position: [0.0; 4],
                homed: String::new(),
                absolute: true,
                saved: BTreeMap::new(),
                speed: 1.0,
                flow: 1.0,
                fan: 0.0,
                job: Job { state: "standby", ..Job::default() },
                display: String::new(),
                files,
                store: VecDeque::new(),
                commands: VecDeque::new(),
            }),
            gcode: tokio::sync::Mutex::new(()),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    pub fn uptime(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn log(&self, text: &str) {
        if self.options.verbose {
            println!("[{:9.3}] {}", self.uptime(), text.replace('\n', " ⏎ "));
        }
    }

    /// Alle bisher empfangenen Befehle (Skripte und Endpunkte)
    pub fn commands(&self) -> Vec<String> {
        self.state().commands.iter().cloned().collect()
    }

    pub fn file(&self, name: &str) -> Option<Bytes> {
        self.state().files.get(name).map(|f| f.content.clone())
    }

    pub fn klippy(&self) -> &'static str {
        self.state().klippy
    }

    pub fn disconnect_clients(&self) {
        let _ = self.kill.send(());
    }

    fn record(&self, command: String) {
        self.log(&format!("BEFEHL {command}"));
        let mut s = self.state();
        s.commands.push_back(command);
        if s.commands.len() > 10_000 {
            s.commands.pop_front();
        }
    }

    fn notify(&self, method: &str, params: Value) {
        let mut note = json!({"jsonrpc": "2.0", "method": method});
        if !params.is_null() {
            note["params"] = params;
        }
        // Scheitert nur, wenn gerade niemand verbunden ist.
        let _ = self.notify.send(note.to_string().into());
    }

    fn remember(&self, message: &str, kind: &str) {
        let mut s = self.state();
        s.store.push_back(json!({"message": message, "time": now(), "type": kind}));
        if s.store.len() > 1000 {
            s.store.pop_front();
        }
    }

    pub fn respond(&self, message: &str) {
        self.remember(message, "response");
        self.notify("notify_gcode_response", json!([message]));
    }

    // ───────────── Zeitlauf ─────────────

    pub async fn run(self: Arc<Self>) {
        let mut tick = tokio::time::interval(TICK);
        let mut last = Instant::now();
        let mut count = 0u64;
        loop {
            tick.tick().await;
            let dt = last.elapsed().as_secs_f64();
            last = Instant::now();
            count += 1;
            self.advance(dt);
            if count.is_multiple_of(10) {
                self.notify("notify_proc_stat_update", json!([{"moonraker_stats": {"cpu_usage": 2.5}, "cpu_temp": 45.2}]));
            }
        }
    }

    fn advance(&self, dt: f64) {
        let mut finished = false;
        {
            let t = self.uptime();
            let rate = self.options.heat_rate;
            let mut s = self.state();
            if matches!(s.klippy, "ready" | "shutdown") {
                for (heater, speed) in [(0, rate), (1, rate * 0.35)] {
                    let h = if heater == 0 { &mut s.extruder } else { &mut s.bed };
                    if h.1 > h.0 {
                        h.0 = (h.0 + speed * dt).min(h.1);
                    } else {
                        let floor = h.1.max(22.0);
                        h.0 = floor + (h.0 - floor) * (-dt * rate / 400.0).exp();
                    }
                }
            }
            if matches!(s.job.state, "printing" | "paused") && s.klippy == "ready" {
                s.job.total_duration += dt;
            }
            let heated = s.extruder.0 >= s.extruder.1 - 2.0 && s.bed.0 >= s.bed.1 - 2.0;
            if s.job.state == "printing" && s.klippy == "ready" && heated {
                let advance = dt * s.speed;
                s.job.print_duration += dt;
                s.job.progress = (s.job.progress + advance / self.options.print_seconds).min(1.0);
                let layers = s.files.get(&s.job.filename).map_or(1, |f| f.layers);
                let layer = (s.job.progress * f64::from(layers)).floor().min(f64::from(layers) - 1.0) + 1.0;
                let e = s.job.progress * 4200.0;
                s.position = [175.0 + 40.0 * (t * 2.0).cos(), 175.0 + 40.0 * (t * 2.0).sin(), layer * 0.2, e];
                if s.job.progress >= 1.0 {
                    s.job.state = "complete";
                    s.extruder.1 = 0.0;
                    s.bed.1 = 0.0;
                    s.fan = 0.0;
                    s.position[2] = (s.position[2] + 10.0).min(AXIS_MAX[2]);
                    finished = true;
                }
            }
        }
        if finished {
            self.log("Druck fertig");
            self.respond("// Done printing file");
        }
    }

    // ───────────── Statusobjekte ─────────────

    fn objects(&self) -> Vec<String> {
        let mut list: Vec<String> = [
            "webhooks", "configfile", "mcu", "gcode", "heaters", "heater_bed", "gcode_move", "toolhead", "extruder",
            "heater_fan hotend_fan", "fan_generic chamber_fan", "output_pin LED", "virtual_sdcard", "print_stats", "pause_resume",
            "display_status", "idle_timeout", "bed_mesh", "system_stats",
        ]
        .map(str::to_owned)
        .to_vec();
        list.push(self.options.fan_object.clone());
        list.extend(MACROS.iter().map(|(name, ..)| format!("gcode_macro {name}")));
        list
    }

    fn status(&self, object: &str) -> Value {
        let s = self.state();
        let wobble = |seed: f64| ((self.uptime() * 0.7 + seed).sin() * 0.15 * 100.0).round() / 100.0;
        let heater = |(temperature, target): (f64, f64), seed: f64| {
            let power = if target <= 0.0 { 0.0 } else if target > temperature + 1.0 { 1.0 } else { 0.35 + wobble(seed) };
            json!({"temperature": round(temperature + wobble(seed), 2), "target": target, "power": round(power, 3), "can_extrude": temperature >= 170.0})
        };
        let file = s.files.get(&s.job.filename);
        let size = file.map_or(0, |f| f.size);
        let position = file_range(size).0 + s.job.progress * (file_range(size).1 - file_range(size).0);
        match object {
            "webhooks" => json!({"state": s.klippy, "state_message": s.message}),
            "extruder" => heater(s.extruder, 0.0),
            "heater_bed" => heater(s.bed, 2.0),
            "toolhead" => json!({
                "position": s.position.map(|p| round(p, 3)), "homed_axes": s.homed, "print_time": round(self.uptime(), 3),
                "axis_minimum": [0.0, 0.0, 0.0, 0.0], "axis_maximum": [AXIS_MAX[0], AXIS_MAX[1], AXIS_MAX[2], 0.0],
                "max_velocity": 600.0
            }),
            "gcode_move" => json!({
                "speed_factor": s.speed, "extrude_factor": s.flow, "gcode_position": s.position.map(|p| round(p, 3)),
                "homing_origin": [0.0, 0.0, 0.0, 0.0], "absolute_coordinates": s.absolute
            }),
            "print_stats" => {
                let info = match file {
                    Some(f) if f.layer_info && s.job.state != "standby" => {
                        let layer = (s.job.progress * f64::from(f.layers)).floor().min(f64::from(f.layers) - 1.0) + 1.0;
                        json!({"total_layer": f.layers, "current_layer": layer as u32})
                    }
                    _ => json!({"total_layer": null, "current_layer": null}),
                };
                json!({
                    "filename": s.job.filename, "state": s.job.state, "message": s.job.message, "info": info,
                    "print_duration": round(s.job.print_duration, 3), "total_duration": round(s.job.total_duration, 3),
                    "filament_used": round(s.job.progress * 4200.0, 2)
                })
            }
            "virtual_sdcard" => json!({
                "file_position": position as u64, "file_size": size, "is_active": s.job.state == "printing",
                "progress": if size == 0 { 0.0 } else { round(position / size as f64, 5) }
            }),
            "display_status" => json!({"message": if s.display.is_empty() { Value::Null } else { json!(s.display) }, "progress": round(s.job.progress, 4)}),
            "configfile" => json!({"config": config(), "settings": {}, "save_config_pending": false}),
            o if o == self.options.fan_object => {
                if o.starts_with("output_pin") { json!({"value": s.fan}) } else { json!({"speed": s.fan, "rpm": null}) }
            }
            _ => json!({}),
        }
    }

    /// Gewünschte Objekte und Felder samt Neustart-Zähler
    pub fn query(&self, wanted: &Map<String, Value>) -> Result<(Map<String, Value>, u64), (i64, String)> {
        let generation = {
            let s = self.state();
            if s.klippy == "disconnected" {
                return Err((503, "Klippy Host not connected".to_owned()));
            }
            s.generation
        };
        let known = self.objects();
        let status = wanted
            .iter()
            .map(|(object, fields)| {
                let full = if known.contains(object) { self.status(object) } else { json!({}) };
                let value = match fields.as_array() {
                    Some(fields) => Value::Object(
                        fields.iter().filter_map(Value::as_str).map(|f| (f.to_owned(), full.get(f).cloned().unwrap_or_default())).collect(),
                    ),
                    None => full,
                };
                (object.clone(), value)
            })
            .collect();
        Ok((status, generation))
    }

    // ───────────── Moonraker-Methoden ─────────────

    pub async fn call(self: &Arc<Self>, method: &str, params: &Value, host: &str) -> RpcResult {
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        if method.starts_with("printer.") && self.klippy() == "disconnected" {
            return Err((503, "Klippy Host not connected".to_owned()));
        }
        match method {
            "server.connection.identify" => {
                for key in ["client_name", "version", "type", "url"] {
                    if text(key).is_none() {
                        return error(format!("No data for argument: {key}"));
                    }
                }
                self.log(&format!("Anmeldung: {params}"));
                Ok(json!({"connection_id": 1_730_367_696}))
            }
            "server.info" => {
                let klippy = self.klippy();
                Ok(json!({
                    "klippy_connected": klippy != "disconnected", "klippy_state": klippy, "components": ["webcam", "file_manager"],
                    "failed_components": [], "warnings": [], "websocket_count": 1, "moonraker_version": "v0.9.3-simuliert",
                    "api_version": [1, 5, 0], "api_version_string": "1.5.0"
                }))
            }
            "printer.info" => {
                let s = self.state();
                Ok(json!({"state": s.klippy, "state_message": s.message, "hostname": "simulator", "software_version": "v0.13.0-simuliert", "process_id": 1}))
            }
            "printer.objects.list" => Ok(json!({"objects": self.objects()})),
            "printer.objects.query" => {
                let objects = params.get("objects").and_then(Value::as_object).cloned().unwrap_or_default();
                Ok(json!({"eventtime": self.uptime(), "status": self.query(&objects)?.0}))
            }
            "printer.gcode.script" => {
                let Some(script) = text("script") else { return error("No data for argument: script") };
                self.record(script.to_owned());
                self.remember(script, "command");
                self.script(script).await.map(|()| json!("ok"))
            }
            "printer.print.start" => {
                let Some(file) = text("filename") else { return error("No data for argument: filename") };
                self.record(format!("print/start {file}"));
                self.script(&format!("SDCARD_PRINT_FILE FILENAME=\"{file}\"")).await.map(|()| json!("ok"))
            }
            "printer.print.pause" | "printer.print.resume" | "printer.print.cancel" => {
                let action = method.trim_start_matches("printer.print.");
                self.record(format!("print/{action}"));
                let script = match action {
                    "pause" => "PAUSE",
                    "resume" => "RESUME",
                    _ => "CANCEL_PRINT",
                };
                self.script(script).await.map(|()| json!("ok"))
            }
            "printer.emergency_stop" => {
                self.record("emergency_stop".to_owned());
                self.shutdown("Shutdown due to webhooks request");
                Ok(json!("ok"))
            }
            "printer.restart" | "printer.firmware_restart" => {
                self.record(method.trim_start_matches("printer.").to_owned());
                self.restart();
                Ok(json!("ok"))
            }
            "server.files.list" => {
                let s = self.state();
                Ok(s.files.iter().map(|(path, f)| json!({"path": path, "modified": f.modified, "size": f.size, "permissions": "rw"})).collect())
            }
            "server.files.metadata" => {
                let name = text("filename").unwrap_or_default();
                let s = self.state();
                let Some(f) = s.files.get(name) else { return Err((-32601, format!("Metadata not available for <{name}>"))) };
                let (start, end) = file_range(f.size);
                Ok(json!({
                    "filename": name, "size": f.size, "modified": f.modified, "slicer": "OrcaSlicer", "slicer_version": "2.5.2",
                    "layer_height": 0.2, "first_layer_height": 0.2, "object_height": round(f64::from(f.layers) * 0.2, 3),
                    "filament_total": 4200.0, "estimated_time": self.options.print_seconds, "gcode_start_byte": start as u64, "gcode_end_byte": end as u64,
                    "first_layer_bed_temp": 60.0, "first_layer_extr_temp": 210.0
                }))
            }
            "server.webcams.list" => {
                let camera = |name: &str, service: &str, url: &str, enabled: bool| {
                    json!({"name": name, "service": service, "enabled": enabled, "stream_url": url, "snapshot_url": "", "target_fps": 15,
                           "flip_horizontal": false, "flip_vertical": false, "rotation": 0, "source": "config", "uid": name})
                };
                let base = format!("http://{host}:{}", self.webcam_port);
                Ok(json!({"webcams": [
                    camera("Druckraum", "mjpegstreamer", &format!("{base}/?action=stream"), true),
                    camera("Schnappschuss", "mjpegstreamer-adaptive", &format!("{base}/?action=snapshot"), true),
                    camera("WebRTC", "webrtc-camerastreamer", "/webcam/webrtc", true),
                    camera("Aus", "mjpegstreamer", "/webcam2/?action=stream", false)
                ]}))
            }
            "server.gcode_store" => {
                let count = params.get("count").and_then(|c| c.as_u64().or_else(|| c.as_str()?.parse().ok())).unwrap_or(1000) as usize;
                let s = self.state();
                let skip = s.store.len().saturating_sub(count);
                Ok(json!({"gcode_store": s.store.iter().skip(skip).collect::<Vec<_>>()}))
            }
            _ => Err((-32601, "Method not found".to_owned())),
        }
    }

    pub async fn add_upload(self: &Arc<Self>, name: &str, content: Bytes, print: bool) -> RpcResult {
        let name = name.trim().trim_start_matches('/').to_owned();
        let (size, modified) = (content.len() as u64, now());
        self.record(format!("upload {name} ({size} Byte, print={print})"));
        {
            let mut s = self.state();
            if matches!(s.job.state, "printing" | "paused") && s.job.filename == name {
                return Err((403, "File is loaded, upload not permitted".to_owned()));
            }
            s.files.insert(name.clone(), MockFile { size, modified, content, layers: 75, layer_info: true });
        }
        let item = json!({"root": "gcodes", "path": name, "modified": modified, "size": size, "permissions": "rw"});
        self.notify("notify_filelist_changed", json!([{"action": "create_file", "item": item}]));
        let started = print && self.script(&format!("SDCARD_PRINT_FILE FILENAME=\"{name}\"")).await.is_ok();
        Ok(json!({"item": item, "print_started": started, "print_queued": false, "action": "create_file"}))
    }

    // ───────────── Klipper ─────────────

    pub fn shutdown(&self, reason: &str) {
        {
            let mut s = self.state();
            if !matches!(s.klippy, "ready" | "startup") {
                return;
            }
            s.klippy = "shutdown";
            s.message = format!("{reason}{SHUTDOWN_HELP}");
            s.extruder.1 = 0.0;
            s.bed.1 = 0.0;
            s.fan = 0.0;
            if matches!(s.job.state, "printing" | "paused") {
                s.job.state = "error";
                s.job.message = reason.to_owned();
            }
        }
        self.log("Klipper: shutdown");
        self.respond("// Klipper state: Shutdown");
        self.notify("notify_klippy_shutdown", Value::Null);
    }

    pub fn restart(self: &Arc<Self>) {
        let generation = {
            let mut s = self.state();
            s.klippy = "disconnected";
            s.generation += 1;
            s.generation
        };
        self.log("Klipper: Neustart");
        self.notify("notify_klippy_disconnected", Value::Null);
        let this = self.clone();
        tokio::spawn(async move {
            let step = Duration::from_secs_f64(this.options.restart_seconds / 2.0);
            for phase in ["startup", "ready"] {
                tokio::time::sleep(step).await;
                let mut s = this.state();
                if s.generation != generation {
                    return; // inzwischen erneut neu gestartet
                }
                s.klippy = phase;
                s.message = if phase == "ready" { "Printer is ready".to_owned() } else { "Printer is not ready".to_owned() };
                s.homed.clear();
                s.position = [0.0; 4];
                s.job = Job { state: "standby", ..Job::default() };
                s.extruder.1 = 0.0;
                s.bed.1 = 0.0;
                (s.speed, s.flow, s.fan, s.absolute) = (1.0, 1.0, 0.0, true);
                s.display.clear();
            }
            this.log("Klipper: bereit");
            this.notify("notify_klippy_ready", Value::Null);
            this.respond("// Klipper state: Ready");
        });
    }

    /// Bricht ab, wenn Klipper währenddessen ausfällt.
    async fn busy(&self, seconds: f64) -> Result<(), (i64, String)> {
        let generation = self.state().generation;
        let end = Instant::now() + Duration::from_secs_f64(seconds);
        loop {
            self.check_ready(generation)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            tokio::time::sleep(left.min(Duration::from_millis(25))).await;
        }
    }

    fn check_ready(&self, generation: u64) -> Result<(), (i64, String)> {
        let s = self.state();
        if s.klippy == "disconnected" || s.generation != generation {
            Err((503, "Klippy Disconnected".to_owned()))
        } else if s.klippy != "ready" {
            error(s.message.clone())
        } else {
            Ok(())
        }
    }

    async fn script(self: &Arc<Self>, script: &str) -> Result<(), (i64, String)> {
        // M112 und Neustarts warten nicht auf laufende Befehle.
        let first = script.trim().to_ascii_uppercase();
        if first == "M112" {
            self.shutdown("Shutdown due to M112 command");
            return Ok(());
        }
        if matches!(first.as_str(), "RESTART" | "FIRMWARE_RESTART") {
            self.restart();
            return Err((503, "Klippy Disconnected".to_owned()));
        }
        let _turn = self.gcode.lock().await;
        for line in script.lines() {
            let line = line.split(';').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let generation = self.state().generation;
            self.check_ready(generation)?;
            if let Err((code, message)) = self.line(line).await {
                if code == 400 && self.klippy() == "ready" {
                    for l in message.lines() {
                        self.respond(&format!("!! {l}"));
                    }
                }
                return Err((code, message));
            }
        }
        Ok(())
    }

    async fn line(&self, line: &str) -> Result<(), (i64, String)> {
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let name = name.to_ascii_uppercase();
        let args = Args::parse(rest);
        match name.as_str() {
            "G28" => {
                let axes: String = ['x', 'y', 'z'].into_iter().filter(|a| args.has(*a)).collect();
                let axes = if axes.is_empty() { "xyz".to_owned() } else { axes };
                self.state().homed.retain(|c| !axes.contains(c));
                self.busy(self.options.home_seconds * axes.len() as f64 / 3.0).await?;
                let mut s = self.state();
                for (i, axis) in ['x', 'y', 'z'].into_iter().enumerate() {
                    if axes.contains(axis) {
                        s.homed.push(axis);
                        s.position[i] = if i == 2 { 10.0 } else { AXIS_MAX[i] / 2.0 };
                    }
                }
                let mut homed: Vec<char> = s.homed.chars().collect();
                homed.sort_unstable();
                s.homed = homed.into_iter().collect();
            }
            "G0" | "G1" => self.travel(&args).await?,
            "G4" => self.busy(args.num('p').map_or(0.0, |p| p / 1000.0) + args.num('s').unwrap_or(0.0)).await?,
            "G90" => self.state().absolute = true,
            "G91" => self.state().absolute = false,
            "G92" | "M82" | "M83" | "G21" | "M400" | "M84" | "M18" => {
                if matches!(name.as_str(), "M84" | "M18") {
                    self.state().homed.clear();
                }
            }
            "SAVE_GCODE_STATE" => {
                let mut s = self.state();
                let absolute = s.absolute;
                s.saved.insert(args.key("NAME").unwrap_or_default(), absolute);
            }
            "RESTORE_GCODE_STATE" => {
                let mut s = self.state();
                let key = args.key("NAME").unwrap_or_default();
                let Some(absolute) = s.saved.get(&key).copied() else { return error(format!("Unknown g-code state: {key}")) };
                s.absolute = absolute;
            }
            "M104" | "M109" => self.heat(true, args.num('s').unwrap_or(0.0), name == "M109").await?,
            "M140" | "M190" => self.heat(false, args.num('s').unwrap_or(0.0), name == "M190").await?,
            "TURN_OFF_HEATERS" => {
                let mut s = self.state();
                s.extruder.1 = 0.0;
                s.bed.1 = 0.0;
            }
            "M106" => self.state().fan = round((args.num('s').unwrap_or(255.0) / 255.0).clamp(0.0, 1.0), 4),
            "M107" => self.state().fan = 0.0,
            "M220" => self.state().speed = args.num('s').unwrap_or(100.0) / 100.0,
            "M221" => self.state().flow = args.num('s').unwrap_or(100.0) / 100.0,
            "M117" => self.state().display = rest.trim().to_owned(),
            "M118" => self.respond(&format!("echo: {}", rest.trim())),
            "M105" => {
                let line = {
                    let s = self.state();
                    format!("B:{:.1} /{:.1} T0:{:.1} /{:.1}", s.bed.0, s.bed.1, s.extruder.0, s.extruder.1)
                };
                self.respond(&line);
            }
            "M115" => self.respond("// FIRMWARE_VERSION:v0.13.0-simuliert FIRMWARE_NAME:Klipper"),
            "STATUS" => self.respond("// Klipper state: Ready"),
            "HELP" => {
                let names: Vec<_> = MACROS.iter().map(|(n, d, _)| format!("// {n}: {d}")).collect();
                self.respond(&format!("// Available extended commands:\n{}", names.join("\n")));
            }
            "SDCARD_PRINT_FILE" => self.start_print(&args.key("FILENAME").unwrap_or_default())?,
            "PAUSE" => {
                let mut s = self.state();
                if s.job.state != "printing" {
                    drop(s);
                    self.respond("// Print already paused");
                    return Ok(());
                }
                s.job.state = "paused";
            }
            "RESUME" => {
                let mut s = self.state();
                if s.job.state != "paused" {
                    return error("Print is not paused, resume aborted");
                }
                s.job.state = "printing";
            }
            "CANCEL_PRINT" => {
                let mut s = self.state();
                if matches!(s.job.state, "printing" | "paused") {
                    s.job.state = "cancelled";
                    s.job.progress = 0.0;
                }
                s.extruder.1 = 0.0;
                s.bed.1 = 0.0;
                s.fan = 0.0;
            }
            "SDCARD_RESET_FILE" => self.state().job = Job { state: "standby", ..Job::default() },
            "START_PRINT" => {
                let value = |key: &str, default: f64| args.key(key).and_then(|v| v.parse().ok()).unwrap_or(default);
                self.heat(false, value("BED_TEMP", 60.0), false).await?;
                self.heat(true, value("EXTRUDER_TEMP", 210.0), false).await?;
                self.respond("// START_PRINT: heize auf");
            }
            "LOAD_FILAMENT" => {
                self.heat(true, args.key("TEMP").and_then(|v| v.parse().ok()).unwrap_or(220.0), true).await?;
                self.respond(&format!("// {} geladen", args.key("MATERIAL").unwrap_or_else(|| "PLA".to_owned())));
            }
            _ if MACROS.iter().any(|(n, ..)| *n == name) => {
                self.busy(0.2).await?;
                self.respond(&format!("// {name} ausgeführt ({})", if rest.is_empty() { "ohne Parameter" } else { rest.trim() }));
            }
            // Wie Klipper: nur eine Meldung in der Konsole, kein Fehler
            _ => self.respond(&format!("// Unknown command:\"{name}\"")),
        }
        Ok(())
    }

    async fn heat(&self, extruder: bool, target: f64, wait: bool) -> Result<(), (i64, String)> {
        let max = if extruder { 350.0 } else { 120.0 };
        if !(0.0..=max).contains(&target) {
            return error(format!("Requested temperature ({target:.1}) out of range (0.0:{max:.1})"));
        }
        {
            let mut s = self.state();
            if extruder { s.extruder.1 = target } else { s.bed.1 = target }
        }
        if !wait {
            return Ok(());
        }
        loop {
            let (now, target) = {
                let s = self.state();
                if extruder { s.extruder } else { s.bed }
            };
            if now >= target - 1.0 {
                return Ok(());
            }
            self.busy(0.1).await?;
        }
    }

    async fn travel(&self, args: &Args) -> Result<(), (i64, String)> {
        let (target, distance) = {
            let s = self.state();
            let mut target = s.position;
            for (i, axis) in ['x', 'y', 'z', 'e'].into_iter().enumerate() {
                if let Some(v) = args.num(axis) {
                    target[i] = if s.absolute && i < 3 { v } else { target[i] + v };
                }
            }
            let shown = format!("{:.3} {:.3} {:.3} [{:.3}]", target[0], target[1], target[2], target[3]);
            for (i, axis) in ['x', 'y', 'z'].into_iter().enumerate() {
                if args.has(axis) {
                    if !s.homed.contains(axis) {
                        return error(format!("Must home axis first: {shown}"));
                    }
                    if !(0.0..=AXIS_MAX[i]).contains(&target[i]) {
                        return error(format!("Move out of range: {shown}"));
                    }
                }
            }
            if args.has('e') && s.extruder.0 < 170.0 {
                return error("Extrude below minimum temp\nSee the 'min_extrude_temp' config option for details");
            }
            let distance = (0..4).map(|i| (target[i] - s.position[i]).powi(2)).sum::<f64>().sqrt();
            (target, distance)
        };
        let speed = args.num('f').unwrap_or(6000.0).max(60.0) / 60.0;
        self.state().position = target;
        self.busy((distance / speed).min(5.0)).await
    }

    fn start_print(&self, name: &str) -> Result<(), (i64, String)> {
        let name = name.trim_start_matches('/');
        let mut s = self.state();
        if matches!(s.job.state, "printing" | "paused") {
            return error("SD busy");
        }
        if !s.files.contains_key(name) {
            return error("Unable to open file");
        }
        s.job = Job { state: "printing", filename: name.to_owned(), ..Job::default() };
        s.homed = "xyz".to_owned();
        s.extruder.1 = 210.0;
        s.bed.1 = 60.0;
        s.fan = 1.0;
        drop(s);
        self.log(&format!("Druck gestartet: {name}"));
        self.respond(&format!("// File opened:{name}"));
        self.respond("// File selected");
        Ok(())
    }
}

/// Anfang und Ende des G-Codes in der Datei (davor Vorschaubilder, danach Slicer-Einstellungen)
fn file_range(size: u64) -> (f64, f64) {
    let size = size as f64;
    ((size * 0.1).floor(), (size * 0.95).floor())
}

fn config() -> Value {
    let mut sections = json!({
        "printer": {"kinematics": "corexy", "max_velocity": "600"},
        "extruder": {"max_temp": "350", "min_extrude_temp": "170"},
        "heater_bed": {"max_temp": "120"},
        // Füllt die Antwort auf eine realistische Größe auf.
        "save_variables": {"filename": "x".repeat(300_000)}
    });
    for (name, description, gcode) in MACROS {
        let mut section = json!({ "gcode": gcode });
        if !description.is_empty() {
            section["description"] = json!(description);
        }
        sections[format!("gcode_macro {name}")] = section;
    }
    sections
}

/// Parameter in beiden Schreibweisen: `X10 F600` und `TEMP=200 NAME="a b"`
struct Args(Vec<(String, String)>, Vec<String>);

impl Args {
    fn parse(text: &str) -> Self {
        let mut words: Vec<String> = Vec::new();
        let mut word = String::new();
        let mut quoted = false;
        for c in text.chars() {
            match c {
                '"' => quoted = !quoted,
                c if c.is_whitespace() && !quoted => words.push(std::mem::take(&mut word)),
                c => word.push(c),
            }
        }
        words.push(word);
        words.retain(|w| !w.is_empty());
        let (pairs, plain): (Vec<_>, Vec<_>) = words.into_iter().partition(|w| w.contains('='));
        Self(pairs.iter().filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_uppercase(), v.to_owned())).collect(), plain)
    }

    fn key(&self, key: &str) -> Option<String> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    fn letter(&self, letter: char) -> Option<&str> {
        self.1.iter().find_map(|w| w.strip_prefix([letter.to_ascii_lowercase(), letter.to_ascii_uppercase()]))
    }

    fn has(&self, letter: char) -> bool {
        self.letter(letter).is_some()
    }

    fn num(&self, letter: char) -> Option<f64> {
        self.letter(letter)?.parse().ok()
    }
}
