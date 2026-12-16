//! Vertrag zwischen Oberfläche, Engine und Moonraker-Client.

use std::{path::PathBuf, sync::Arc, time::SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::{ConnectionMode, PrinterCommand, PrinterTelemetry, TunnelStatus, WgProfileSummary};

pub const DEFAULT_MOONRAKER_PORT: u16 = 7125;
/// Älteste Konsolenzeilen werden oberhalb dieser Anzahl verworfen.
pub const CONSOLE_CAPACITY: usize = 500;

/// Dauerhaft gespeicherte Einstellungen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: ConnectionMode,
    /// IP oder Hostname ohne Port
    pub host: String,
    pub port: u16,
    /// Moonraker-API-Schlüssel, leer = keiner
    pub api_key: String,
    /// Absolut (`http://host:port/pfad`) oder relativ zum Druckerhost (`/webcam/?action=stream`, Port 80)
    pub webcam_url: String,
    pub webcam_flip_h: bool,
    pub webcam_flip_v: bool,
    /// Maximale Bildrate der Webcam in Bildern/s (0 = unbegrenzt)
    pub webcam_max_fps: u8,
    /// Name des aktiven WireGuard-Profils, leer = keins
    pub wg_profile: String,
    /// Sprachcode (`"de"`, `"en"` oder `"custom"`)
    pub language: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: ConnectionMode::Lan,
            host: String::new(),
            port: DEFAULT_MOONRAKER_PORT,
            api_key: String::new(),
            webcam_url: "/webcam/?action=stream".to_owned(),
            webcam_flip_h: false,
            webcam_flip_v: false,
            webcam_max_fps: 0,
            wg_profile: String::new(),
            language: crate::LANG_DE.to_owned(),
        }
    }
}

// ───────────────────────────── Moonraker-Client ─────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoonrakerConfig {
    pub host: String,
    pub port: u16,
    pub api_key: String,
}

impl From<&Settings> for MoonrakerConfig {
    fn from(s: &Settings) -> Self {
        Self { host: s.host.clone(), port: s.port, api_key: s.api_key.clone() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GcodeFile {
    /// Pfad relativ zum gcodes-Verzeichnis
    pub path: String,
    pub size: u64,
    /// Unix-Zeit in Sekunden
    pub modified: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroInfo {
    pub name: String,
    pub description: String,
    /// Erkannte Parameter (`params.NAME`) mit Vorgabewert, falls angegeben
    pub params: Vec<(String, Option<String>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebcamInfo {
    pub name: String,
    /// Absolut oder relativ, wie in [`Settings::webcam_url`]
    pub stream_url: String,
    /// Optionale Einzelbild-Adresse laut Moonraker (für datensparende niedrige Bildraten)
    pub snapshot_url: String,
    pub flip_h: bool,
    pub flip_v: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleKind {
    /// Vom Benutzer gesendet
    Sent,
    Response,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    pub time: SystemTime,
    pub kind: ConsoleKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadProgress {
    pub file_name: String,
    pub sent: u64,
    pub total: u64,
}

// Kurzlebige Nachrichten, höchstens einige Dutzend je Sekunde: Boxen brächte nichts.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum MoonrakerEvent {
    /// WebSocket steht und die Objekte sind abonniert
    Connected,
    /// Immer der vollständige, zusammengeführte Zustand
    Telemetry(PrinterTelemetry),
    Files(Vec<GcodeFile>),
    Macros(Vec<MacroInfo>),
    Webcams(Vec<WebcamInfo>),
    Console(ConsoleLine),
    Upload(UploadProgress),
    /// Upload beendet; `Err` enthält den Grund
    UploadFinished { file_name: String, result: Result<(), String> },
    /// Ein Befehl ist fehlgeschlagen; die Verbindung besteht weiter
    CommandFailed { command: String, error: String },
}

// ───────────────────────────── Video / Kamera ─────────────────────────────

/// Dekodiertes Bild, RGBA8, `data.len() == width * height * 4`.
#[derive(Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// Fortlaufend; ändert sich mit jedem neuen Bild
    pub seq: u64,
}

impl std::fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VideoFrame({}x{} #{})", self.width, self.height, self.seq)
    }
}

pub type FrameSlot = Option<Arc<VideoFrame>>;

// ───────────────────────────── Oberfläche ↔ Engine ─────────────────────────────

/// Alles, was die Oberfläche auslösen kann.
#[derive(Clone, Debug, PartialEq)]
pub enum AppCommand {
    /// Verbindung mit den gespeicherten Einstellungen herstellen und halten
    Connect,
    /// Drucker im gewählten Zugangsweg automatisch suchen und direkt verbinden
    AutoConnect(ConnectionMode),
    Disconnect,
    Printer(PrinterCommand),
    /// Speichert; verbindet neu, wenn sich Ziel, Modus oder Profil geändert haben
    SaveSettings(Settings),
    /// Webcam-Tab sichtbar: nur dann läuft der Stream
    WebcamActive(bool),
    ImportWgText { name: String, text: String },
    /// Systemauswahl für ein Bild mit WireGuard-QR-Code öffnen
    PickWgImage,
    /// Systemauswahl für eine WireGuard-Konfigurationsdatei (.conf) öffnen
    PickWgFile,
    StartCameraScan,
    StopCameraScan,
    DeleteProfile(String),
    /// Prüft ein WireGuard-Profil eigenständig (echter Handshake, unabhängig vom Drucker)
    TestWgProfile(String),
    /// Trennt einen eigenständig aufgebauten WireGuard-Tunnel bzw. bricht die Prüfung ab
    DisconnectWg,
    /// Im lokalen Netz nach Moonraker suchen; das Ergebnis steht in [`AppSnapshot::discovery`]
    FindPrinters,
    /// Durch den WireGuard-Tunnel im Heimnetz nach Moonraker suchen
    FindPrintersViaTunnel,
    /// Suchergebnis verwerfen
    ClearDiscovery,
    /// Systemauswahl für eine G-Code-Datei öffnen und hochladen
    PickGcodeUpload { start_print: bool },
    /// Systemauswahl für eine benutzerdefinierte Sprachdatei (.lang, .txt, .ini, .toml) öffnen
    PickLanguageFile,
    /// Eigene Sprachdatei direkt aus Text übernehmen
    ImportLanguageText { name: String, text: String },
    /// Gespeicherte eigene Sprachdatei löschen
    RemoveCustomLanguage,
    /// Kurzen Hinweis in der Oberfläche einblenden
    ShowInfo(String),
    ClearConsole,
    DismissNotice(u64),
    /// Android-Lifecycle
    AppResumed,
    AppPaused,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    /// Verbindung verloren, nächster Versuch läuft automatisch
    Retrying { attempt: u32, error: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ScanState {
    #[default]
    Idle,
    /// Wartet auf die Kamerafreigabe durch den Benutzer
    WaitingForPermission,
    Scanning,
    Failed(String),
}

/// Ein im lokalen Netz gefundener Moonraker-Dienst.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundPrinter {
    /// IP-Adresse
    pub host: String,
    pub port: u16,
    /// Rechnername laut Klipper; leer, wenn er sich nicht abfragen ließ
    pub name: String,
    /// Zustand von Klipper laut Moonraker, z. B. `ready`; leer, wenn unbekannt
    pub state: String,
    /// Moonraker antwortet, verlangt aber einen API-Schlüssel
    pub needs_key: bool,
}

/// Suche nach Druckern im lokalen Netz.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Discovery {
    #[default]
    Idle,
    Searching,
    /// Abgeschlossen, auch ohne Treffer
    Finished(Arc<Vec<FoundPrinter>>),
    /// Suche nicht möglich, z. B. ohne WLAN
    Failed(String),
}

/// Ergebnis der unabhängigen WireGuard-Verbindungsprüfung.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WgCheckState {
    #[default]
    Idle,
    Testing {
        profile: String,
    },
    Ok {
        profile: String,
        endpoint: String,
        rtt_ms: u64,
    },
    Failed {
        profile: String,
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub id: u64,
    pub level: NoticeLevel,
    pub text: String,
}

/// Unveränderliche Momentaufnahme für einen UI-Frame; große Teile sind geteilt, Klonen ist billig.
#[derive(Clone, Debug, Default)]
pub struct AppSnapshot {
    pub link: LinkState,
    pub settings: Settings,
    pub telemetry: Arc<PrinterTelemetry>,
    pub files: Arc<Vec<GcodeFile>>,
    pub macros: Arc<Vec<MacroInfo>>,
    pub webcams: Arc<Vec<WebcamInfo>>,
    pub console: Arc<Vec<ConsoleLine>>,
    pub profiles: Arc<Vec<WgProfileSummary>>,
    pub tunnel: TunnelStatus,
    pub upload: Option<UploadProgress>,
    pub webcam_error: Option<String>,
    pub scan: ScanState,
    pub discovery: Discovery,
    pub wg_check: WgCheckState,
    pub notices: Arc<Vec<Notice>>,
    pub custom_lang: Option<Arc<crate::i18n::Lang>>,
}

/// Systemränder (Statusleiste, Navigationsleiste, Kameraausschnitt) in physischen Pixeln.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Insets {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// Synchrone Plattformfunktionen für die Oberfläche; darf den UI-Thread nicht blockieren.
pub trait UiHost: Send + Sync + 'static {
    fn insets(&self) -> Insets;
    /// Text aus der Zwischenablage (Einfügen einer `.conf`)
    fn clipboard_text(&self) -> Option<String>;
    /// Text in die Zwischenablage kopieren (z. B. Fehlermeldungen)
    fn set_clipboard_text(&self, _text: &str) {}
    /// Live-Scan mit der Kamera möglich
    fn has_camera(&self) -> bool;
    /// Zurück-Taste auf der obersten Ebene: App in den Hintergrund legen
    fn leave_app(&self) {}
}

/// Enden der Kanäle, die die Oberfläche bekommt.
#[derive(Clone)]
pub struct UiBridge {
    pub snapshot: watch::Receiver<AppSnapshot>,
    pub webcam: watch::Receiver<FrameSlot>,
    pub scan_preview: watch::Receiver<FrameSlot>,
    pub commands: mpsc::UnboundedSender<AppCommand>,
    pub host: Arc<dyn UiHost>,
}

impl UiBridge {
    pub fn send(&self, command: AppCommand) {
        // Scheitert nur, wenn die Engine beim Beenden schon weg ist.
        let _ = self.commands.send(command);
    }

    pub fn printer(&self, command: PrinterCommand) {
        self.send(AppCommand::Printer(command));
    }
}

/// Vom System gewählte Datei, als lokale (temporäre) Kopie lesbar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    pub path: PathBuf,
    pub file_name: String,
}
