//! Touch-Oberfläche der Drucker-Fernsteuerung (egui).
//!
//! Die Oberfläche macht kein Netzwerk: Sie liest den letzten [`AppSnapshot`] und sendet [`AppCommand`]s.

mod app;
mod chart;
mod connection;
mod console;
mod dashboard;
mod dialogs;
mod files;
mod fmt;
mod icons;
mod keyboard;
mod slider;
mod theme;
mod webcam;

pub use app::PrinterApp;

#[cfg(doc)]
use core_types::{AppCommand, AppSnapshot};
