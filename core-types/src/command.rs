//! Druckerbefehle und ihre Übersetzung in G-Code.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Axis;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TempPreset {
    pub name: &'static str,
    pub extruder: f64,
    pub bed: f64,
}

pub const TEMP_PRESETS: [TempPreset; 3] = [
    TempPreset { name: "PLA", extruder: 200.0, bed: 60.0 },
    TempPreset { name: "PETG", extruder: 235.0, bed: 80.0 },
    TempPreset { name: "ABS/ASA", extruder: 255.0, bed: 100.0 },
];

/// Oberste Grenzen für die Eingabe; die echte Grenze setzt `max_temp` in der printer.cfg.
pub const MAX_EXTRUDER_TEMP: f64 = 350.0;
pub const MAX_BED_TEMP: f64 = 130.0;

/// Verfahrgeschwindigkeiten der Jog-Tasten in mm/min.
pub const JOG_FEEDRATE_XY: f64 = 6000.0;
pub const JOG_FEEDRATE_Z: f64 = 600.0;

#[derive(Clone, Debug, PartialEq)]
pub enum PrinterCommand {
    /// Beliebiger G-Code aus der Konsole (darf mehrzeilig sein)
    Gcode(String),
    SetExtruderTemp(f64),
    SetBedTemp(f64),
    ApplyPreset(TempPreset),
    Cooldown,
    HomeAll,
    Home(Axis),
    /// Relative Bewegung in mm
    Jog { axis: Axis, distance: f64 },
    /// M220, Prozent
    SetSpeedPercent(f64),
    /// M221, Prozent
    SetFlowPercent(f64),
    /// M106, Prozent
    SetFanPercent(f64),
    RunMacro { name: String, params: String },

    /// `/printer/print/start`, Pfad relativ zum gcodes-Verzeichnis
    PrintStart(String),
    PrintPause,
    PrintResume,
    PrintCancel,
    /// `/printer/emergency_stop` (entspricht M112, umgeht aber die G-Code-Warteschlange)
    EmergencyStop,
    FirmwareRestart,
    KlipperRestart,

    RefreshFiles,
    RefreshMacros,
    /// Lokale Datei in das gcodes-Verzeichnis laden
    Upload { path: PathBuf, file_name: String, start_print: bool },
}

impl PrinterCommand {
    /// G-Code für alle Befehle, die als Skript gesendet werden; `None` = eigener API-Endpunkt.
    pub fn to_gcode(&self) -> Option<String> {
        Some(match self {
            Self::Gcode(s) => s.trim().to_owned(),
            Self::SetExtruderTemp(t) => format!("M104 S{}", num(t.clamp(0.0, MAX_EXTRUDER_TEMP))),
            Self::SetBedTemp(t) => format!("M140 S{}", num(t.clamp(0.0, MAX_BED_TEMP))),
            Self::ApplyPreset(p) => format!("M104 S{}\nM140 S{}", num(p.extruder), num(p.bed)),
            Self::Cooldown => "TURN_OFF_HEATERS".to_owned(),
            Self::HomeAll => "G28".to_owned(),
            Self::Home(axis) => format!("G28 {}", axis.letter()),
            Self::Jog { axis, distance } => {
                let feed = if *axis == Axis::Z { JOG_FEEDRATE_Z } else { JOG_FEEDRATE_XY };
                format!(
                    "SAVE_GCODE_STATE NAME=_klipper_remote_jog\nG91\nG1 {}{} F{}\nRESTORE_GCODE_STATE NAME=_klipper_remote_jog",
                    axis.letter(),
                    num(*distance),
                    num(feed)
                )
            }
            Self::SetSpeedPercent(p) => format!("M220 S{}", num(p.clamp(1.0, 300.0))),
            Self::SetFlowPercent(p) => format!("M221 S{}", num(p.clamp(1.0, 200.0))),
            Self::SetFanPercent(p) => format!("M106 S{}", (p.clamp(0.0, 100.0) * 2.55).round() as u32),
            Self::RunMacro { name, params } => {
                let params = params.trim();
                if params.is_empty() { name.clone() } else { format!("{name} {params}") }
            }
            _ => return None,
        })
    }
}

/// Kurze Dezimaldarstellung ohne Exponent und ohne überflüssige Nullen.
fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gcode_mapping() {
        assert_eq!(PrinterCommand::SetExtruderTemp(200.0).to_gcode().unwrap(), "M104 S200");
        assert_eq!(PrinterCommand::SetExtruderTemp(9999.0).to_gcode().unwrap(), "M104 S350");
        assert_eq!(PrinterCommand::SetBedTemp(0.0).to_gcode().unwrap(), "M140 S0");
        assert_eq!(PrinterCommand::ApplyPreset(TEMP_PRESETS[1]).to_gcode().unwrap(), "M104 S235\nM140 S80");
        assert_eq!(PrinterCommand::SetFanPercent(100.0).to_gcode().unwrap(), "M106 S255");
        assert_eq!(PrinterCommand::SetSpeedPercent(110.0).to_gcode().unwrap(), "M220 S110");
        assert_eq!(PrinterCommand::Home(Axis::Y).to_gcode().unwrap(), "G28 Y");
        let jog = PrinterCommand::Jog { axis: Axis::Z, distance: -0.1 }.to_gcode().unwrap();
        assert!(jog.contains("G91\nG1 Z-0.1 F600\nRESTORE_GCODE_STATE"), "{jog}");
        assert_eq!(PrinterCommand::EmergencyStop.to_gcode(), None);
        let m = PrinterCommand::RunMacro { name: "PURGE".into(), params: " LEN=5 ".into() };
        assert_eq!(m.to_gcode().unwrap(), "PURGE LEN=5");
    }
}
