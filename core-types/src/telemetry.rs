//! Zustand des Druckers, wie ihn Moonraker meldet.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KlippyState {
    #[default]
    Unknown,
    /// Moonraker läuft, Klipper ist nicht verbunden.
    Disconnected,
    Startup,
    Ready,
    Shutdown,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrintState {
    #[default]
    Standby,
    Printing,
    Paused,
    Complete,
    Cancelled,
    Error,
}

impl PrintState {
    pub fn parse(s: &str) -> Self {
        match s {
            "printing" => Self::Printing,
            "paused" => Self::Paused,
            "complete" => Self::Complete,
            "cancelled" => Self::Cancelled,
            "error" => Self::Error,
            _ => Self::Standby,
        }
    }

    /// Druckauftrag läuft oder ist angehalten: Handbewegungen und Neustarts sind dann gefährlich.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Printing | Self::Paused)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Heater {
    pub temperature: f64,
    pub target: f64,
    /// Heizleistung 0.0..=1.0
    pub power: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Toolhead {
    /// X, Y, Z, E (Maschinenkoordinaten, `toolhead.position`)
    pub position: [f64; 4],
    /// z. B. "xyz"; leer = nichts referenziert
    pub homed_axes: String,
    pub axis_minimum: [f64; 3],
    pub axis_maximum: [f64; 3],
}

impl Toolhead {
    pub fn is_homed(&self, axis: Axis) -> bool {
        self.homed_axes.contains(axis.letter_lower())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GcodeMove {
    /// 1.0 = 100 %
    pub speed_factor: f64,
    /// 1.0 = 100 %
    pub extrude_factor: f64,
    /// X, Y, Z, E in G-Code-Koordinaten
    pub gcode_position: [f64; 4],
    pub z_offset: f64,
}

impl Default for GcodeMove {
    fn default() -> Self {
        Self { speed_factor: 1.0, extrude_factor: 1.0, gcode_position: [0.0; 4], z_offset: 0.0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrintJob {
    pub state: PrintState,
    /// Pfad relativ zum gcodes-Verzeichnis, leer = keine Datei geladen
    pub filename: String,
    pub message: String,
    /// Reine Druckzeit in Sekunden
    pub print_duration: f64,
    /// Druckzeit inkl. Pausen und Aufheizen in Sekunden
    pub total_duration: f64,
    /// mm
    pub filament_used: f64,
    /// 0.0..=1.0
    pub progress: f64,
    pub current_layer: Option<u32>,
    pub total_layer: Option<u32>,
    /// Geschätzte Restzeit in Sekunden; `None`, solange keine brauchbare Schätzung möglich ist
    pub remaining: Option<f64>,
}

/// Vollständiger, immer konsistenter Druckerzustand. `None` = der Drucker hat dieses Objekt nicht.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PrinterTelemetry {
    pub klippy: KlippyState,
    /// Klartext von Klipper, z. B. die Ursache eines Shutdowns
    pub klippy_message: String,
    pub hostname: String,
    pub software_version: String,
    pub extruder: Option<Heater>,
    pub heater_bed: Option<Heater>,
    pub toolhead: Toolhead,
    pub gcode_move: GcodeMove,
    /// Bauteillüfter 0.0..=1.0
    pub fan: Option<f64>,
    pub job: PrintJob,
    /// `display_status.message` (M117)
    pub display_message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub const ALL: [Axis; 3] = [Axis::X, Axis::Y, Axis::Z];

    pub fn letter(self) -> char {
        match self {
            Axis::X => 'X',
            Axis::Y => 'Y',
            Axis::Z => 'Z',
        }
    }

    pub fn letter_lower(self) -> char {
        self.letter().to_ascii_lowercase()
    }

    pub fn index(self) -> usize {
        self as usize
    }
}
