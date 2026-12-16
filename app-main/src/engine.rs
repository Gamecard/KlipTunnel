//! Verbindet Oberfläche, Moonraker-Client, Tunnel und Profilspeicher.
//!
//! Ein einziger Tokio-Task besitzt den gesamten Zustand; alles Langsame läuft in eigenen Tasks und
//! meldet sich über [`Internal`] zurück. Meldungen alter Sitzungen erkennt man an der Generation.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use core_types::*;
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use wg_config::{PickedConf, PickedGcode, ProfileStore, SettingsStore};
use wg_tunnel::{HybridConnector, WgTunnel};

use crate::{
    platform::{Camera, CameraFrame, PickResult, Platform},
    scan,
};

pub type Repaint = Arc<dyn Fn() + Send + Sync>;

/// So lange bleibt die Verbindung im Hintergrund bestehen (Dateiauswahl, kurzer App-Wechsel).
const BACKGROUND_GRACE: Duration = Duration::from_secs(30);
/// So lange braucht der Freigabedialog höchstens, um den Fokus zu übernehmen.
const PERMISSION_SETTLE: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(500);

pub struct EngineParts {
    pub snapshot: watch::Receiver<AppSnapshot>,
    pub webcam: watch::Receiver<FrameSlot>,
    pub scan_preview: watch::Receiver<FrameSlot>,
    pub commands: mpsc::UnboundedSender<AppCommand>,
}

// Kurzlebige Nachrichten, höchstens einige Dutzend je Sekunde: Boxen brächte nichts.
#[allow(clippy::large_enum_variant)]
enum Internal {
    Link(u64, LinkState),
    Tunnel(u64, TunnelStatus),
    Moonraker(u64, MoonrakerEvent),
    WebcamError(u64, Option<String>),
    ImagePicked(PickResult<String>),
    ConfPicked(PickResult<PickedConf>),
    Discovered(u64, Vec<FoundPrinter>),
    GcodePicked { result: PickResult<PickedGcode>, start_print: bool },
    QrFound(u64, String),
    CameraStarted(u64, Result<Camera, String>),
    CameraFailed(u64, String),
    EmergencyStop(Result<(), String>),
}

/// Laufende Verbindung; beim Verwerfen enden alle zugehörigen Tasks und der Tunnel.
struct Link {
    commands: mpsc::UnboundedSender<PrinterCommand>,
    connector: watch::Receiver<Option<Arc<dyn Connector>>>,
    tunnel: watch::Receiver<Option<WgTunnel>>,
    /// Sofort neu versuchen, statt die Wartezeit abzuwarten
    retry_now: Arc<tokio::sync::Notify>,
    task: JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Scan {
    generation: u64,
    /// Kamera oder, solange die Freigabe aussteht, `None`
    camera: Option<Camera>,
    waiting_since: Instant,
    last_text: String,
}

struct Engine {
    platform: Arc<dyn Platform>,
    repaint: Repaint,
    settings_store: SettingsStore,
    profiles: ProfileStore,
    snap: AppSnapshot,
    snapshot_tx: watch::Sender<AppSnapshot>,
    webcam_tx: watch::Sender<FrameSlot>,
    preview_tx: watch::Sender<FrameSlot>,
    internal_tx: mpsc::UnboundedSender<Internal>,

    /// Der Benutzer will verbunden sein (bleibt im Hintergrund gesetzt)
    want_link: bool,
    generation: u64,
    link: Option<Link>,
    webcam_wanted: bool,
    webcam: Option<AbortOnDrop>,
    scan: Option<Scan>,
    scan_generation: u64,
    /// Hochgeladene Dateien am Leben halten, bis der Client fertig ist
    uploads: Vec<(String, PickedGcode)>,
    /// Zählt Druckersuchen, damit ein verworfenes Ergebnis nicht mehr ankommt
    discovery_generation: u64,
    notice_id: u64,
    console_history: Vec<ConsoleLine>,

    foreground: bool,
    background_since: Option<Instant>,
    network: Option<i64>,
}

/// Startet die Engine in der aktuellen Tokio-Runtime.
pub fn spawn(data_dir: PathBuf, platform: Arc<dyn Platform>, repaint: Repaint) -> EngineParts {
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (internal_tx, internal_rx) = mpsc::unbounded_channel();
    let (snapshot_tx, snapshot) = watch::channel(AppSnapshot::default());
    let (webcam_tx, webcam) = watch::channel(None);
    let (preview_tx, scan_preview) = watch::channel(None);

    let settings_store = SettingsStore::new(&data_dir);
    let configured = settings_store.exists();
    let engine = Engine {
        profiles: ProfileStore::new(&data_dir),
        snap: AppSnapshot { settings: settings_store.load(), ..Default::default() },
        settings_store,
        network: platform.network_id(),
        platform,
        repaint,
        snapshot_tx,
        webcam_tx,
        preview_tx,
        internal_tx,
        want_link: configured,
        generation: 0,
        link: None,
        webcam_wanted: false,
        webcam: None,
        scan: None,
        scan_generation: 0,
        uploads: Vec::new(),
        discovery_generation: 0,
        notice_id: 0,
        console_history: Vec::new(),
        foreground: true,
        background_since: None,
    };
    tokio::spawn(engine.run(command_rx, internal_rx));
    EngineParts { snapshot, webcam, scan_preview, commands: command_tx }
}

impl Engine {
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<AppCommand>, mut internal: mpsc::UnboundedReceiver<Internal>) {
        self.reload_profiles();
        if self.want_link {
            self.start_link();
        }
        self.publish();

        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let changed = tokio::select! {
                // Befehle zuerst: der Not-Aus darf nie hinter Telemetrie warten.
                biased;
                command = commands.recv() => match command {
                    Some(command) => { self.handle_command(command); true }
                    None => return,
                },
                Some(event) = internal.recv() => { self.handle_internal(event); true }
                _ = tick.tick() => self.handle_tick(),
            };
            if changed {
                self.publish();
            }
        }
    }

    fn publish(&self) {
        self.snapshot_tx.send_replace(self.snap.clone());
        (self.repaint)();
    }

    fn notice(&mut self, level: NoticeLevel, text: impl Into<String>) {
        let text = text.into();
        match level {
            NoticeLevel::Error => log::warn!("{text}"),
            _ => log::info!("{text}"),
        }
        self.notice_id += 1;
        let notices = Arc::make_mut(&mut self.snap.notices);
        // Dieselbe Meldung nicht stapeln
        notices.retain(|n| n.text != text);
        notices.push(Notice { id: self.notice_id, level, text });
        let excess = notices.len().saturating_sub(5);
        notices.drain(..excess);
    }

    fn error(&mut self, text: impl Into<String>) {
        self.notice(NoticeLevel::Error, text);
    }

    // ───────────── Befehle der Oberfläche ─────────────

    fn handle_command(&mut self, command: AppCommand) {
        match command {
            AppCommand::Connect => {
                self.want_link = true;
                self.start_link();
            }
            AppCommand::Disconnect => {
                self.want_link = false;
                self.stop_link();
            }
            AppCommand::Printer(PrinterCommand::EmergencyStop) => self.emergency_stop(),
            AppCommand::Printer(command) => self.printer(command),
            AppCommand::SaveSettings(settings) => self.save_settings(settings),
            AppCommand::WebcamActive(active) => {
                self.webcam_wanted = active;
                self.update_webcam();
            }
            AppCommand::ImportWgText { name, text } => {
                self.import_profile(&name, &text);
            }
            AppCommand::PickWgImage => {
                let tx = self.internal_tx.clone();
                self.platform.pick_image(Box::new(move |result| {
                    // Läuft in einem Hintergrund-Thread: Dekodieren ist hier erlaubt.
                    let result = match result {
                        Ok(Some(bytes)) => wg_config::decode_qr_image(&bytes).map(Some).map_err(|e| e.to_string()),
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    };
                    let _ = tx.send(Internal::ImagePicked(result));
                }));
            }
            AppCommand::PickWgFile => {
                let tx = self.internal_tx.clone();
                self.platform.pick_conf(Box::new(move |result| {
                    let _ = tx.send(Internal::ConfPicked(result));
                }));
            }
            AppCommand::FindPrinters => self.find_printers(),
            AppCommand::ClearDiscovery => {
                self.discovery_generation += 1;
                self.snap.discovery = Discovery::Idle;
            }
            AppCommand::StartCameraScan => self.start_scan(),
            AppCommand::StopCameraScan => self.stop_scan(ScanState::Idle),
            AppCommand::DeleteProfile(name) => self.delete_profile(&name),
            AppCommand::PickGcodeUpload { start_print } => {
                let tx = self.internal_tx.clone();
                self.platform.pick_gcode(Box::new(move |result| {
                    let _ = tx.send(Internal::GcodePicked { result, start_print });
                }));
            }
            AppCommand::ClearConsole => self.snap.console = Arc::default(),
            AppCommand::DismissNotice(id) => Arc::make_mut(&mut self.snap.notices).retain(|n| n.id != id),
            AppCommand::AppResumed => {
                self.set_foreground(true);
            }
            AppCommand::AppPaused => {
                self.set_foreground(false);
            }
        }
    }

    fn printer(&mut self, command: PrinterCommand) {
        // Während des Verbindungsaufbaus nichts einreihen: Es würde später unerwartet ausgeführt.
        let connected = self.snap.link == LinkState::Connected;
        if !connected || !self.link.as_ref().is_some_and(|l| l.commands.send(command).is_ok()) {
            self.error("Nicht mit dem Drucker verbunden – Befehl wurde nicht ausgeführt.");
        }
    }

    /// Eigene TCP-Verbindung, unabhängig vom Zustand der WebSocket-Sitzung, mit Wiederholungen.
    fn emergency_stop(&mut self) {
        let config = MoonrakerConfig::from(&self.snap.settings);
        let connector: Arc<dyn Connector> = match self.link.as_ref().and_then(|l| l.connector.borrow().clone()) {
            Some(c) => c,
            None if self.snap.settings.mode == ConnectionMode::Lan => Arc::new(HybridConnector::lan()),
            None => {
                self.error("NOT-AUS nicht gesendet: Der WireGuard-Tunnel ist nicht aktiv!");
                return;
            }
        };
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let mut result = Ok(());
            for attempt in 0..3u32 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                result = moonraker_client::emergency_stop(connector.clone(), &config).await.map_err(|e| e.to_string());
                if result.is_ok() {
                    break;
                }
            }
            let _ = tx.send(Internal::EmergencyStop(result));
        });
    }

    fn save_settings(&mut self, settings: Settings) {
        let old = std::mem::replace(&mut self.snap.settings, settings);
        let new = &self.snap.settings;
        let target = |s: &Settings| {
            (s.mode, s.host.clone(), s.port, s.api_key.clone(), (s.mode == ConnectionMode::WireGuard).then(|| s.wg_profile.clone()))
        };
        let target_changed = target(&old) != target(new);
        let webcam_changed = old.webcam_url != new.webcam_url;
        if let Err(e) = self.settings_store.save(&self.snap.settings) {
            self.error(format!("Einstellungen konnten nicht gespeichert werden: {e}"));
        }
        if target_changed && self.want_link {
            self.start_link();
        } else if webcam_changed {
            self.webcam = None;
            self.update_webcam();
        }
    }

    // ───────────── Verbindung ─────────────

    fn start_link(&mut self) {
        self.stop_link();
        let settings = self.snap.settings.clone();
        let profile = match settings.mode {
            ConnectionMode::Lan => None,
            ConnectionMode::WireGuard => match self.profiles.load(&settings.wg_profile) {
                Ok(profile) => Some(profile),
                Err(_) if settings.wg_profile.is_empty() => {
                    self.want_link = false;
                    self.error("Für den WireGuard-Modus muss zuerst ein Profil importiert und ausgewählt werden.");
                    return;
                }
                Err(e) => {
                    self.want_link = false;
                    self.error(format!("WireGuard-Profil „{}“ ist nicht lesbar: {e}", settings.wg_profile));
                    return;
                }
            },
        };
        self.generation += 1;
        let generation = self.generation;
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (connector_tx, connector) = watch::channel(None);
        let (tunnel_tx, tunnel) = watch::channel(None);
        let retry_now = Arc::new(tokio::sync::Notify::new());
        let supervisor = Supervisor {
            generation,
            config: MoonrakerConfig::from(&settings),
            profile,
            connector_tx,
            tunnel_tx,
            internal: self.internal_tx.clone(),
            retry_now: retry_now.clone(),
        };
        self.snap.link = LinkState::Connecting;
        let task = tokio::spawn(supervisor.run(command_rx));
        self.link = Some(Link { commands, connector, tunnel, retry_now, task });
    }

    fn stop_link(&mut self) {
        self.link = None;
        self.webcam = None;
        self.generation += 1;
        self.snap.link = LinkState::Disconnected;
        self.console_history.clear();
        self.snap.tunnel = TunnelStatus::default();
        self.snap.webcam_error = None;
        self.drop_session();
    }

    /// Daten verwerfen, die nur während einer Sitzung stimmen.
    fn drop_session(&mut self) {
        self.snap.telemetry = Arc::default();
        if let Some(upload) = self.snap.upload.take() {
            self.error(format!("Hochladen von „{}“ abgebrochen: Verbindung getrennt.", upload.file_name));
        }
        self.uploads.clear();
    }

    fn handle_internal(&mut self, event: Internal) {
        match event {
            Internal::Link(generation, state) if generation == self.generation => {
                if matches!(state, LinkState::Retrying { .. }) && self.snap.link == LinkState::Connected {
                    self.drop_session();
                }
                self.snap.link = state;
                self.console_history.clear();
                self.update_webcam();
            }
            Internal::Tunnel(generation, status) if generation == self.generation => self.snap.tunnel = status,
            Internal::Moonraker(generation, event) if generation == self.generation => self.handle_moonraker(event),
            Internal::WebcamError(generation, error) if generation == self.generation && self.webcam.is_some() => {
                self.snap.webcam_error = error;
            }
            Internal::Link(..) | Internal::Tunnel(..) | Internal::Moonraker(..) | Internal::WebcamError(..) => {}

            Internal::ImagePicked(Ok(Some(text))) => {
                self.import_profile("QR-Import", &text);
            }
            Internal::ImagePicked(Ok(None)) => {}
            Internal::ImagePicked(Err(e)) => self.error(e),

            Internal::ConfPicked(Ok(Some(conf))) => {
                self.import_profile(&wg_config::sanitize_profile_name(&conf.name), &conf.text);
            }
            Internal::ConfPicked(Ok(None)) => {}
            Internal::ConfPicked(Err(e)) => self.error(e),

            Internal::GcodePicked { result: Ok(Some(file)), start_print } => self.upload(file, start_print),
            Internal::GcodePicked { result: Ok(None), .. } => {}
            Internal::GcodePicked { result: Err(e), .. } => self.error(e),

            Internal::Discovered(generation, found) => {
                if generation == self.discovery_generation {
                    self.snap.discovery = Discovery::Finished(Arc::new(found));
                }
            }

            Internal::QrFound(generation, text) => self.handle_qr(generation, text),
            Internal::CameraStarted(generation, result) => {
                match (self.scan.as_mut().filter(|s| s.generation == generation), result) {
                    (Some(scan), Ok(camera)) => scan.camera = Some(camera),
                    (Some(_), Err(e)) => self.stop_scan(ScanState::Failed(e)),
                    // Der Scan wurde während des Öffnens schon wieder beendet.
                    (None, Ok(camera)) => close_camera(camera),
                    (None, Err(_)) => {}
                }
            }
            Internal::CameraFailed(generation, error) => {
                if self.scan.as_ref().is_some_and(|s| s.generation == generation) {
                    self.stop_scan(ScanState::Failed(error));
                }
            }

            Internal::EmergencyStop(Ok(())) => self.notice(NoticeLevel::Success, "NOT-AUS ausgelöst – Klipper ist gestoppt."),
            Internal::EmergencyStop(Err(e)) => self.error(format!("NOT-AUS FEHLGESCHLAGEN: {e}. Drucker am Netzschalter ausschalten!")),
        }
    }

    fn handle_moonraker(&mut self, event: MoonrakerEvent) {
        match event {
            MoonrakerEvent::Connected => {
                let history = std::mem::take(&mut self.console_history);
                if !history.is_empty() {
                    self.snap.console = Arc::new(history);
                }
                self.snap.link = LinkState::Connected;
                self.update_webcam();
            }
            MoonrakerEvent::Telemetry(t) => self.snap.telemetry = Arc::new(t),
            MoonrakerEvent::Files(f) => self.snap.files = Arc::new(f),
            MoonrakerEvent::Macros(m) => self.snap.macros = Arc::new(m),
            MoonrakerEvent::Webcams(w) => self.snap.webcams = Arc::new(w),
            MoonrakerEvent::Console(line) => {
                // Vor `Connected` spielt der Client den Verlauf des Servers ein. Er ersetzt die bisherige
                // Konsole als Ganzes, sonst stünde nach jedem Wiederverbinden alles doppelt da.
                let console = if self.snap.link == LinkState::Connected {
                    Arc::make_mut(&mut self.snap.console)
                } else {
                    &mut self.console_history
                };
                if console.len() >= CONSOLE_CAPACITY {
                    // In Blöcken kürzen, damit nicht jede Zeile alles verschiebt
                    console.drain(..CONSOLE_CAPACITY / 10);
                }
                console.push(line);
            }
            MoonrakerEvent::Upload(progress) => self.snap.upload = Some(progress),
            MoonrakerEvent::UploadFinished { file_name, result } => {
                self.snap.upload = None;
                if let Some(i) = self.uploads.iter().position(|(name, _)| *name == file_name) {
                    self.uploads.swap_remove(i);
                }
                match result {
                    Ok(()) => self.notice(NoticeLevel::Success, format!("„{file_name}“ wurde hochgeladen.")),
                    Err(e) => self.error(format!("Hochladen von „{file_name}“ fehlgeschlagen: {e}")),
                }
            }
            MoonrakerEvent::CommandFailed { command, error } => self.error(format!("{command}: {error}")),
        }
    }

    fn upload(&mut self, file: PickedGcode, start_print: bool) {
        let name = file.file_name.clone();
        let total = std::fs::metadata(&file.path).map(|m| m.len()).unwrap_or(0);
        let command = PrinterCommand::Upload { path: file.path.clone(), file_name: name.clone(), start_print };
        let sent = self.snap.link == LinkState::Connected && self.link.as_ref().is_some_and(|l| l.commands.send(command).is_ok());
        if sent {
            self.snap.upload = Some(UploadProgress { file_name: name.clone(), sent: 0, total });
            self.uploads.push((name, file));
        } else {
            self.error(format!("„{name}“ wurde nicht hochgeladen: keine Verbindung zum Drucker."));
        }
    }

    // ───────────── Webcam ─────────────

    /// Der Stream läuft nur, solange der Reiter sichtbar, die App vorn und die Verbindung da ist.
    fn update_webcam(&mut self) {
        let wanted = self.webcam_wanted && self.foreground && self.snap.link == LinkState::Connected;
        if !wanted {
            if self.webcam.take().is_some() || self.webcam_tx.borrow().is_some() {
                self.webcam_tx.send_replace(None);
            }
            self.snap.webcam_error = None;
            return;
        }
        if self.webcam.is_some() {
            return;
        }
        let Some(connector) = self.link.as_ref().and_then(|l| l.connector.borrow().clone()) else { return };
        self.snap.webcam_error = None;
        let config = MoonrakerConfig::from(&self.snap.settings);
        let url = self.snap.settings.webcam_url.clone();
        let frames = self.webcam_tx.clone();
        let internal = self.internal_tx.clone();
        let generation = self.generation;
        let repaint = self.repaint.clone();
        let mut watcher = self.webcam_tx.subscribe();
        self.webcam = Some(AbortOnDrop(tokio::spawn(async move {
            let stream = async {
                loop {
                    let result = moonraker_client::run_mjpeg(connector.clone(), &config, &url, frames.clone()).await;
                    let error = result.err().map_or_else(|| "Der Webcam-Stream wurde beendet.".to_owned(), |e| e.to_string());
                    let _ = internal.send(Internal::WebcamError(generation, Some(error)));
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            };
            let notify = async {
                let mut had_error = false;
                while watcher.changed().await.is_ok() {
                    if watcher.borrow_and_update().is_some() {
                        if !had_error {
                            // Erstes Bild (auch nach einem Fehler): Fehlertext löschen
                            let _ = internal.send(Internal::WebcamError(generation, None));
                        }
                        had_error = true;
                        repaint();
                    }
                }
            };
            tokio::join!(stream, notify);
        })));
    }

    // ───────────── Profile ─────────────

    /// Sucht im WLAN nach Moonraker. Immer direkt, nie durch den Tunnel: dort gibt es keine Nachbarn.
    fn find_printers(&mut self) {
        if self.snap.discovery == Discovery::Searching {
            return;
        }
        let hosts = self.platform.lan_hosts();
        if hosts.is_empty() {
            self.snap.discovery = Discovery::Failed(
                "Die Suche geht nur im WLAN. Von unterwegs gilt die Adresse, die der Drucker zu Hause hat.".to_owned(),
            );
            return;
        }
        self.discovery_generation += 1;
        self.snap.discovery = Discovery::Searching;
        let (generation, port, tx) = (self.discovery_generation, self.snap.settings.port, self.internal_tx.clone());
        tokio::spawn(async move {
            let found = moonraker_client::discover(Arc::new(HybridConnector::lan()), hosts, port).await;
            let _ = tx.send(Internal::Discovered(generation, found));
        });
    }

    fn reload_profiles(&mut self) {
        self.snap.profiles = Arc::new(self.profiles.list().iter().map(WgProfile::summary).collect());
    }

    fn import_profile(&mut self, name: &str, text: &str) -> bool {
        let name = if name.trim().is_empty() { "WireGuard" } else { name.trim() };
        let profile = match wg_config::parse_conf(&self.profiles.unique_name(name), text) {
            Ok(profile) => profile,
            Err(e) => {
                self.error(format!("Keine gültige WireGuard-Konfiguration: {e}"));
                return false;
            }
        };
        if let Err(e) = self.profiles.save(&profile) {
            self.error(format!("Profil konnte nicht gespeichert werden: {e}"));
            return false;
        }
        self.reload_profiles();
        let active = &self.snap.settings.wg_profile;
        if !self.snap.profiles.iter().any(|p| p.name == *active) {
            let settings = Settings { wg_profile: profile.name.clone(), ..self.snap.settings.clone() };
            self.save_settings(settings);
        }
        self.notice(NoticeLevel::Success, format!("WireGuard-Profil „{}“ importiert.", profile.name));
        true
    }

    fn delete_profile(&mut self, name: &str) {
        if let Err(e) = self.profiles.delete(name) {
            self.error(format!("Profil konnte nicht gelöscht werden: {e}"));
        }
        self.reload_profiles();
        if self.snap.settings.wg_profile == name {
            if self.snap.settings.mode == ConnectionMode::WireGuard {
                self.want_link = false;
                self.stop_link();
            }
            self.save_settings(Settings { wg_profile: String::new(), ..self.snap.settings.clone() });
        }
    }

    // ───────────── Kamera-Scan ─────────────

    fn start_scan(&mut self) {
        self.stop_scan(ScanState::Idle);
        self.scan_generation += 1;
        self.scan = Some(Scan {
            generation: self.scan_generation,
            camera: None,
            waiting_since: Instant::now(),
            last_text: String::new(),
        });
        if self.platform.has_camera_permission() {
            self.open_camera();
        } else {
            self.snap.scan = ScanState::WaitingForPermission;
            self.platform.request_camera_permission();
        }
    }

    fn open_camera(&mut self) {
        let Some(scan) = &self.scan else { return };
        let generation = scan.generation;
        let internal = self.internal_tx.clone();
        let sink = scan::spawn_decoder(self.preview_tx.clone(), self.repaint.clone(), move |text| {
            let _ = internal.send(Internal::QrFound(generation, text));
        });
        self.snap.scan = ScanState::Scanning;
        let (platform, started, failed) = (self.platform.clone(), self.internal_tx.clone(), self.internal_tx.clone());
        tokio::task::spawn_blocking(move || {
            let result = platform.start_camera(
                Box::new(move |frame: CameraFrame| sink.offer(frame)),
                Box::new(move |error| {
                    let _ = failed.send(Internal::CameraFailed(generation, error));
                }),
            );
            let _ = started.send(Internal::CameraStarted(generation, result));
        });
    }

    fn stop_scan(&mut self, state: ScanState) {
        if let Some(Scan { camera: Some(camera), .. }) = self.scan.take() {
            close_camera(camera);
        }
        self.preview_tx.send_replace(None);
        self.snap.scan = state;
    }

    fn handle_qr(&mut self, generation: u64, text: String) {
        let Some(scan) = self.scan.as_mut().filter(|s| s.generation == generation) else { return };
        // Derselbe Code bleibt viele Bilder lang sichtbar, nur einmal auswerten.
        if scan.last_text == text {
            return;
        }
        scan.last_text.clone_from(&text);
        if self.import_profile("QR-Scan", &text) {
            self.stop_scan(ScanState::Idle);
        }
    }

    // ───────────── Lifecycle ─────────────

    fn set_foreground(&mut self, foreground: bool) -> bool {
        if self.foreground == foreground {
            return false;
        }
        self.foreground = foreground;
        if foreground {
            self.background_since = None;
            if self.want_link {
                match &self.link {
                    None => self.start_link(),
                    Some(link) => {
                        if let Some(tunnel) = &*link.tunnel.borrow() {
                            tunnel.rebind();
                        }
                        link.retry_now.notify_one();
                    }
                }
            }
        } else {
            self.background_since = Some(Instant::now());
            if self.snap.scan == ScanState::Scanning {
                self.stop_scan(ScanState::Idle);
            }
        }
        self.update_webcam();
        true
    }

    fn handle_tick(&mut self) -> bool {
        let mut changed = self.set_foreground(self.platform.is_foreground());

        if self.background_since.is_some_and(|t| t.elapsed() >= BACKGROUND_GRACE) && self.link.is_some() && self.snap.upload.is_none() {
            log::info!("App im Hintergrund, Verbindung wird getrennt");
            self.stop_link();
            changed = true;
        }

        if self.foreground {
            let network = self.platform.network_id();
            if network.is_some() && network != self.network {
                log::info!("Netzwerk gewechselt");
                self.network = network;
                if let Some(link) = &self.link {
                    let tunnel = link.tunnel.borrow().clone();
                    match tunnel {
                        // Die Verbindungen im Tunnel überleben den Wechsel.
                        Some(tunnel) => {
                            tunnel.rebind();
                            link.retry_now.notify_one();
                        }
                        // Direkte TCP-Verbindungen hängen an der alten Adresse.
                        None => self.start_link(),
                    }
                    changed = true;
                }
            }
        }

        if self.snap.scan == ScanState::WaitingForPermission {
            let waiting = self.scan.as_ref().map(|s| s.waiting_since.elapsed()).unwrap_or_default();
            if self.platform.has_camera_permission() {
                self.open_camera();
                changed = true;
            } else if waiting > PERMISSION_SETTLE && self.platform.has_focus() {
                // Der Systemdialog ist wieder zu (oder wurde gar nicht erst angezeigt): abgelehnt.
                self.stop_scan(ScanState::Failed(
                    "Keine Kamerafreigabe. Sie lässt sich in den Android-Einstellungen unter Apps → KlipTunnel → Berechtigungen erteilen.".into(),
                ));
                changed = true;
            }
        }
        changed
    }
}

/// Das Schließen der Kamera kann einige hundert Millisekunden dauern.
fn close_camera(camera: Camera) {
    tokio::task::spawn_blocking(move || drop(camera));
}

/// Hält eine Verbindung dauerhaft aufrecht: Tunnel aufbauen, Sitzung führen, nach Fehlern erneut versuchen.
struct Supervisor {
    generation: u64,
    config: MoonrakerConfig,
    profile: Option<WgProfile>,
    connector_tx: watch::Sender<Option<Arc<dyn Connector>>>,
    tunnel_tx: watch::Sender<Option<WgTunnel>>,
    internal: mpsc::UnboundedSender<Internal>,
    retry_now: Arc<tokio::sync::Notify>,
}

impl Supervisor {
    async fn run(self, mut commands: mpsc::UnboundedReceiver<PrinterCommand>) {
        let mut attempt = 0u32;
        let mut connector: Option<Arc<dyn Connector>> = None;
        // Task lebt so lange wie der Supervisor und endet mit ihm.
        let mut _tunnel_status = None;
        loop {
            if connector.is_none() {
                match self.build_connector().await {
                    Ok((c, status)) => {
                        _tunnel_status = status;
                        self.connector_tx.send_replace(Some(c.clone()));
                        connector = Some(c);
                    }
                    Err(e) => {
                        // Fehler im Profil ändern sich durch Warten nicht
                        self.link(LinkState::Retrying { attempt: attempt + 1, error: e });
                    }
                }
            }
            let mut was_connected = false;
            if let Some(connector) = connector.clone() {
                // In der Wartezeit aufgelaufene Befehle nie nachträglich ausführen.
                while commands.try_recv().is_ok() {}
                let (event_tx, mut event_rx) = mpsc::unbounded_channel();
                let session = moonraker_client::run_session(connector, self.config.clone(), &mut commands, event_tx);
                let forward = async {
                    while let Some(event) = event_rx.recv().await {
                        was_connected |= matches!(event, MoonrakerEvent::Connected);
                        let _ = self.internal.send(Internal::Moonraker(self.generation, event));
                    }
                };
                let (result, ()) = tokio::join!(session, forward);
                let error = match result {
                    Ok(()) => return,
                    Err(e) => e.to_string(),
                };
                attempt = if was_connected { 1 } else { attempt + 1 };
                self.link(LinkState::Retrying { attempt, error });
            } else {
                attempt += 1;
            }
            let delay = Duration::from_secs(u64::from(attempt.min(8)).max(1));
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = self.retry_now.notified() => {}
            }
        }
    }

    fn link(&self, state: LinkState) {
        let _ = self.internal.send(Internal::Link(self.generation, state));
    }

    async fn build_connector(&self) -> Result<(Arc<dyn Connector>, Option<AbortOnDrop>), String> {
        let Some(profile) = &self.profile else {
            return Ok((Arc::new(HybridConnector::lan()), None));
        };
        let tunnel = WgTunnel::start(profile).await.map_err(|e| e.to_string())?;
        let mut status = tunnel.status();
        let (internal, generation) = (self.internal.clone(), self.generation);
        let task = tokio::spawn(async move {
            loop {
                let current = status.borrow_and_update().clone();
                if internal.send(Internal::Tunnel(generation, current)).is_err() || status.changed().await.is_err() {
                    return;
                }
            }
        });
        self.tunnel_tx.send_replace(Some(tunnel.clone()));
        Ok((Arc::new(HybridConnector::wireguard(tunnel)), Some(AbortOnDrop(task))))
    }
}
