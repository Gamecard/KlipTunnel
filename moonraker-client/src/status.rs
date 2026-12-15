//! Zusammenführen der Teil-Updates und Ableitung des [`PrinterTelemetry`]. Reine Funktionen ohne E/A.

use core_types::{GcodeMove, Heater, KlippyState, PrintJob, PrintState, PrinterTelemetry, Toolhead};
use serde_json::{json, Map, Value};

/// Letzter bekannter Stand aller abonnierten Objekte.
#[derive(Debug, Default)]
pub(crate) struct StatusStore(Map<String, Value>);

impl StatusStore {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Klipper schickt geänderte Felder immer vollständig, daher reicht das Zusammenführen auf Feldebene.
    pub fn merge(&mut self, update: &Value) {
        let Some(update) = update.as_object() else { return };
        for (object, fields) in update {
            let Some(fields) = fields.as_object() else { continue };
            let entry = self.0.entry(object.clone()).or_insert_with(|| Value::Object(Map::new()));
            if let Some(entry) = entry.as_object_mut() {
                for (key, value) in fields {
                    entry.insert(key.clone(), value.clone());
                }
            }
        }
    }

    pub fn get(&self, object: &str, field: &str) -> Option<&Value> {
        self.0.get(object)?.get(field).filter(|v| !v.is_null())
    }

    pub fn num(&self, object: &str, field: &str) -> Option<f64> {
        number(self.get(object, field)?)
    }

    pub fn text(&self, object: &str, field: &str) -> &str {
        self.get(object, field).and_then(Value::as_str).unwrap_or_default()
    }

    fn vector<const N: usize>(&self, object: &str, field: &str) -> [f64; N] {
        let values = self.get(object, field).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        std::array::from_fn(|i| values.get(i).and_then(number).unwrap_or(0.0))
    }

    fn heater(&self, object: &str) -> Option<Heater> {
        self.0.get(object)?;
        let n = |field| self.num(object, field).unwrap_or(0.0);
        Some(Heater { temperature: n("temperature"), target: n("target"), power: n("power") })
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

/// Objekt, das den Bauteillüfter beschreibt. Ohne `[fan]` heißt er je nach Hersteller anders.
pub(crate) fn find_part_fan(objects: &[String]) -> Option<String> {
    if objects.iter().any(|o| o == "fan") {
        return Some("fan".to_owned());
    }
    const PART_FANS: [&str; 8] =
        ["part_fan", "partfan", "part_cooling_fan", "part_cooling", "model_fan", "cooling_fan", "fan0", "fan"];
    const OTHER: [&str; 16] = [
        "chamber", "exhaust", "filter", "nevermore", "aux", "side", "hotend", "heat", "mcu", "board", "electronic",
        "controller", "host", "bed", "psu", "dry",
    ];
    for kind in ["fan_generic ", "output_pin "] {
        let of_kind = || objects.iter().filter_map(move |o| o.strip_prefix(kind).map(|n| (o, n.trim().to_lowercase())));
        for wanted in PART_FANS {
            if let Some((object, _)) = of_kind().find(|(_, name)| name == wanted) {
                return Some(object.clone());
            }
        }
        // Ein einzelner unverdächtiger Lüfter; output_pin kann alles Mögliche sein und wird nicht geraten.
        if kind == "fan_generic " {
            let mut rest = of_kind().filter(|(_, name)| !OTHER.iter().any(|o| name.contains(o)));
            if let (Some((object, _)), None) = (rest.next(), rest.next()) {
                return Some(object.clone());
            }
        }
    }
    None
}

/// Parameter für `printer.objects.subscribe`: nur vorhandene Objekte und nur die benutzten Felder.
pub(crate) fn subscription(objects: &[String], part_fan: Option<&str>) -> Value {
    const WANTED: [(&str, &[&str]); 8] = [
        ("extruder", &["temperature", "target", "power"]),
        ("heater_bed", &["temperature", "target", "power"]),
        ("print_stats", &[]),
        ("toolhead", &["position", "homed_axes", "axis_minimum", "axis_maximum"]),
        ("gcode_move", &["speed_factor", "extrude_factor", "gcode_position", "homing_origin"]),
        ("display_status", &["progress", "message"]),
        ("virtual_sdcard", &["progress", "file_position"]),
        ("webhooks", &["state", "state_message"]),
    ];
    let mut map = Map::new();
    for (name, fields) in WANTED {
        if objects.iter().any(|o| o == name) {
            map.insert(name.to_owned(), if fields.is_empty() { Value::Null } else { json!(fields) });
        }
    }
    if let Some(fan) = part_fan {
        map.insert(fan.to_owned(), if fan.starts_with("output_pin") { json!(["value"]) } else { json!(["speed"]) });
    }
    json!({ "objects": map })
}

/// Auszug aus `server.files.metadata`; 0 oder fehlend gilt als unbekannt.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FileMeta {
    pub estimated_time: Option<f64>,
    /// Erstes und letztes Byte des eigentlichen G-Codes
    pub gcode_range: Option<(f64, f64)>,
    pub layer_count: Option<u32>,
    pub object_height: Option<f64>,
    pub layer_height: Option<f64>,
    pub first_layer_height: Option<f64>,
}

impl FileMeta {
    pub fn parse(v: &Value) -> Self {
        let n = |key: &str| v.get(key).and_then(number);
        let positive = |key: &str| n(key).filter(|n| *n > 0.0);
        Self {
            estimated_time: positive("estimated_time"),
            gcode_range: n("gcode_start_byte").zip(positive("gcode_end_byte")).filter(|(start, end)| end > start),
            layer_count: positive("layer_count").map(|n| n as u32),
            object_height: positive("object_height"),
            layer_height: positive("layer_height"),
            first_layer_height: positive("first_layer_height"),
        }
    }
}

/// Fortschritt relativ zu den G-Code-Bytes (ohne Kopf mit Vorschaubildern), sonst wie von Klipper gemeldet.
pub(crate) fn progress(
    position: Option<f64>,
    range: Option<(f64, f64)>,
    display: Option<f64>,
    sdcard: Option<f64>,
) -> f64 {
    let p = match (position, range) {
        (Some(position), Some((start, end))) => (position - start) / (end - start),
        _ => display.filter(|p| *p > 0.0).or(sdcard).unwrap_or(0.0),
    };
    p.clamp(0.0, 1.0)
}

/// Mittel aus Datei- und Slicer-Schätzung in Sekunden.
pub(crate) fn remaining(print_duration: f64, progress: f64, estimated_time: Option<f64>) -> Option<f64> {
    if progress >= 1.0 {
        return Some(0.0);
    }
    // Ganz am Anfang schwankt die Hochrechnung aus dem Fortschritt zu stark.
    let by_file = (print_duration >= 30.0 && progress >= 0.005).then(|| print_duration / progress - print_duration);
    // Läuft der Druck schon länger als geschätzt, sagt die Slicer-Zeit nichts mehr aus.
    let by_slicer = estimated_time.map(|t| t - print_duration.max(0.0)).filter(|t| *t > 0.0);
    match (by_file, by_slicer) {
        (Some(a), Some(b)) => Some((a + b) / 2.0),
        (a, b) => a.or(b),
    }
}

/// Aktuelle Schicht und Schichtzahl; Vorrang haben die Angaben aus `SET_PRINT_STATS_INFO`.
pub(crate) fn layers(
    current: Option<f64>,
    total: Option<f64>,
    z: f64,
    print_duration: f64,
    meta: Option<&FileMeta>,
) -> (Option<u32>, Option<u32>) {
    let count = |n: f64| n.clamp(0.0, f64::from(u32::MAX)) as u32;
    let height = meta.and_then(|m| m.layer_height);
    let first = meta.and_then(|m| m.first_layer_height).or(height);
    // Der kleine Abzug fängt Rundungsfehler und Bett-Ausgleich ab.
    let layer_at = |z: f64| Some(count(((z - first?) / height? - 0.05).ceil() + 1.0));
    let total = total
        .filter(|n| *n > 0.0)
        .map(count)
        .or_else(|| meta?.layer_count)
        .or_else(|| layer_at(meta?.object_height?));
    let current = current.map(count).or_else(|| {
        let layer = if print_duration > 0.0 && z > 0.0 { layer_at(z)? } else { 0 };
        Some(layer.min(total?))
    });
    (current, total)
}

pub(crate) struct Context<'a> {
    pub klippy: KlippyState,
    pub klippy_message: &'a str,
    pub hostname: &'a str,
    pub software_version: &'a str,
    pub part_fan: Option<&'a str>,
    pub meta: Option<&'a FileMeta>,
}

pub(crate) fn telemetry(s: &StatusStore, cx: &Context<'_>) -> PrinterTelemetry {
    let factor = |field| s.num("gcode_move", field).unwrap_or(1.0);
    let gcode_move = GcodeMove {
        speed_factor: factor("speed_factor"),
        extrude_factor: factor("extrude_factor"),
        gcode_position: s.vector("gcode_move", "gcode_position"),
        z_offset: s.vector::<3>("gcode_move", "homing_origin")[2],
    };
    let fan = cx.part_fan.and_then(|f| {
        let value = s.num(f, "speed").or_else(|| s.num(f, "value"))?;
        // Manche Firmware meldet output_pin mit scale: 255 unskaliert.
        Some(if value > 1.0 { (value / 255.0).min(1.0) } else { value.max(0.0) })
    });
    PrinterTelemetry {
        klippy: cx.klippy,
        klippy_message: cx.klippy_message.to_owned(),
        hostname: cx.hostname.to_owned(),
        software_version: cx.software_version.to_owned(),
        extruder: s.heater("extruder"),
        heater_bed: s.heater("heater_bed"),
        toolhead: Toolhead {
            position: s.vector("toolhead", "position"),
            homed_axes: s.text("toolhead", "homed_axes").to_lowercase(),
            axis_minimum: s.vector("toolhead", "axis_minimum"),
            axis_maximum: s.vector("toolhead", "axis_maximum"),
        },
        job: job(s, gcode_move.gcode_position[2], cx.meta),
        gcode_move,
        fan,
        display_message: s.text("display_status", "message").to_owned(),
    }
}

fn job(s: &StatusStore, z: f64, meta: Option<&FileMeta>) -> PrintJob {
    let state = PrintState::parse(s.text("print_stats", "state"));
    let filename = s.text("print_stats", "filename").to_owned();
    let print_duration = s.num("print_stats", "print_duration").unwrap_or(0.0);
    let progress = match state {
        PrintState::Complete => 1.0,
        _ if filename.is_empty() => 0.0,
        _ => progress(
            s.num("virtual_sdcard", "file_position"),
            meta.and_then(|m| m.gcode_range),
            s.num("display_status", "progress"),
            s.num("virtual_sdcard", "progress"),
        ),
    };
    let info = |field: &str| s.get("print_stats", "info").and_then(|i| i.get(field)).and_then(number);
    let (current_layer, total_layer) = if filename.is_empty() {
        (None, None)
    } else {
        layers(info("current_layer"), info("total_layer"), z, print_duration, meta)
    };
    PrintJob {
        state,
        message: s.text("print_stats", "message").to_owned(),
        print_duration,
        total_duration: s.num("print_stats", "total_duration").unwrap_or(0.0),
        filament_used: s.num("print_stats", "filament_used").unwrap_or(0.0),
        progress,
        // Nach dem Druck fährt die Düse hoch; die Höhe sagt dann nichts mehr über die Schicht aus.
        current_layer: if state == PrintState::Complete { total_layer.or(current_layer) } else { current_layer },
        total_layer,
        remaining: if state.is_active() {
            remaining(print_duration, progress, meta.and_then(|m| m.estimated_time))
        } else {
            None
        },
        filename,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cx<'a>(meta: Option<&'a FileMeta>, fan: Option<&'a str>) -> Context<'a> {
        Context {
            klippy: KlippyState::Ready,
            klippy_message: "",
            hostname: "test",
            software_version: "v0.13",
            part_fan: fan,
            meta,
        }
    }

    #[test]
    fn partial_updates_are_merged() {
        let mut s = StatusStore::default();
        s.merge(&json!({
            "extruder": {"temperature": 20, "target": 0, "power": null},
            "toolhead": {"position": [1, 2.5, null], "homed_axes": "XY"},
            "gcode_move": {"speed_factor": 1, "homing_origin": [0, 0, -0.05, 0]},
            "fan": {"speed": 0.5},
            "print_stats": {"state": "standby", "filename": null}
        }));
        s.merge(&json!({"extruder": {"target": 210.0}, "unsinn": 5, "toolhead": {"homed_axes": "xyz"}}));
        s.merge(&json!([1]));
        let t = telemetry(&s, &cx(None, Some("fan")));
        assert_eq!(t.extruder, Some(Heater { temperature: 20.0, target: 210.0, power: 0.0 }));
        assert_eq!(t.heater_bed, None);
        assert_eq!((t.toolhead.position, t.toolhead.homed_axes.as_str()), ([1.0, 2.5, 0.0, 0.0], "xyz"));
        assert_eq!((t.gcode_move.speed_factor, t.gcode_move.extrude_factor, t.gcode_move.z_offset), (1.0, 1.0, -0.05));
        assert_eq!((t.fan, t.job.state, t.job.progress), (Some(0.5), PrintState::Standby, 0.0));
    }

    #[test]
    fn part_fan_candidates() {
        let f = |list: &[&str]| find_part_fan(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(f(&["fan_generic aux", "fan"]).as_deref(), Some("fan"));
        assert_eq!(f(&["output_pin fan0", "output_pin fan1", "output_pin light"]).as_deref(), Some("output_pin fan0"));
        assert_eq!(f(&["fan_generic chamber_fan", "fan_generic Part_Fan"]).as_deref(), Some("fan_generic Part_Fan"));
        assert_eq!(f(&["fan_generic chamber_fan", "fan_generic blower"]).as_deref(), Some("fan_generic blower"));
        assert_eq!(f(&["fan_generic a", "fan_generic b"]), None);
        assert_eq!(f(&["output_pin LED", "heater_fan hotend"]), None);
    }

    #[test]
    fn output_pin_fan_value() {
        let mut s = StatusStore::default();
        s.merge(&json!({"output_pin fan0": {"value": 0.4}}));
        assert_eq!(telemetry(&s, &cx(None, Some("output_pin fan0"))).fan, Some(0.4));
        s.merge(&json!({"output_pin fan0": {"value": 255}}));
        assert_eq!(telemetry(&s, &cx(None, Some("output_pin fan0"))).fan, Some(1.0));
    }

    #[test]
    fn only_existing_objects_are_subscribed() {
        let objects = ["extruder", "webhooks", "output_pin fan0"].map(str::to_owned);
        let v = subscription(&objects, Some("output_pin fan0"));
        let keys: Vec<_> = v["objects"].as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["extruder", "output_pin fan0", "webhooks"]);
        assert_eq!(v["objects"]["output_pin fan0"], json!(["value"]));
    }

    #[test]
    fn progress_sources() {
        assert_eq!(progress(Some(600.0), Some((200.0, 1000.0)), Some(0.9), Some(0.6)), 0.5);
        assert_eq!(progress(Some(100.0), Some((200.0, 1000.0)), None, None), 0.0);
        assert_eq!(progress(Some(2000.0), Some((200.0, 1000.0)), None, None), 1.0);
        assert_eq!(progress(Some(600.0), None, Some(0.3), Some(0.6)), 0.3);
        assert_eq!(progress(None, None, Some(0.0), Some(0.6)), 0.6);
        assert_eq!(progress(None, None, None, None), 0.0);
    }

    #[test]
    fn remaining_time() {
        // Datei: 1000/0.25-1000 = 3000, Slicer: 5000-1000 = 4000
        assert_eq!(remaining(1000.0, 0.25, Some(5000.0)), Some(3500.0));
        assert_eq!(remaining(1000.0, 0.25, None), Some(3000.0));
        assert_eq!(remaining(0.0, 0.0, Some(5000.0)), Some(5000.0));
        assert_eq!(remaining(6000.0, 0.9, Some(5000.0)).map(f64::round), Some(667.0));
        assert_eq!(remaining(5.0, 0.0, None), None);
        assert_eq!(remaining(5.0, 1.0, None), Some(0.0));
    }

    #[test]
    fn layer_numbers() {
        let meta = FileMeta::parse(&json!({"object_height": 20.0, "layer_height": 0.2, "first_layer_height": 0.2}));
        assert_eq!(layers(Some(3.0), Some(50.0), 9.0, 10.0, Some(&meta)), (Some(3), Some(50)));
        assert_eq!(layers(None, None, 0.2, 10.0, Some(&meta)), (Some(1), Some(100)));
        assert_eq!(layers(None, None, 0.1 + 0.2 + 0.1, 10.0, Some(&meta)), (Some(2), Some(100)));
        assert_eq!(layers(None, None, 20.0, 10.0, Some(&meta)), (Some(100), Some(100)));
        assert_eq!(layers(None, None, 50.0, 10.0, Some(&meta)), (Some(100), Some(100)));
        assert_eq!(layers(None, None, 5.0, 0.0, Some(&meta)), (Some(0), Some(100)));
        assert_eq!(layers(None, Some(0.0), 5.0, 1.0, None), (None, None));
        assert_eq!(layers(Some(4.0), None, 5.0, 1.0, None), (Some(4), None));
    }

    #[test]
    fn metadata_ignores_unusable_values() {
        let m = FileMeta::parse(&json!({"estimated_time": 0, "gcode_start_byte": 10, "gcode_end_byte": 5, "layer_count": "x"}));
        assert_eq!(m, FileMeta::default());
        assert_eq!(FileMeta::parse(&json!({"gcode_start_byte": 0, "gcode_end_byte": 5})).gcode_range, Some((0.0, 5.0)));
    }

    #[test]
    fn job_states() {
        let mut s = StatusStore::default();
        let meta = FileMeta { estimated_time: Some(1000.0), gcode_range: Some((100.0, 1100.0)), ..Default::default() };
        s.merge(&json!({"print_stats": {"state": "printing", "filename": "a.gcode", "print_duration": 400.0, "info": {"current_layer": null}},
                        "virtual_sdcard": {"file_position": 600, "progress": 0.54}}));
        let j = telemetry(&s, &cx(Some(&meta), None)).job;
        assert_eq!((j.progress, j.remaining), (0.5, Some(500.0)));
        s.merge(&json!({"print_stats": {"state": "complete"}}));
        let j = telemetry(&s, &cx(Some(&meta), None)).job;
        assert_eq!((j.progress, j.remaining), (1.0, None));
    }
}
