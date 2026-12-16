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
use wg_config::{PickedConf, PickedGcode, PickedLang, ProfileStore, SettingsStore, StoredTranslation, TranslationStore};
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
    StandbyTunnel(u64, TunnelStatus),
    Moonraker(u64, MoonrakerEvent),
    WebcamError(u64, Option<String>),
    ImagePicked(PickResult<String>),
    ConfPicked(PickResult<PickedConf>),
    LangPicked(PickResult<PickedLang>),
    Discovered {
        generation: u64,
        result: Result<Vec<FoundPrinter>, String>,
        tunnel: Option<(String, WgTunnel)>,
    },
    DiscoveryTunnel(u64, TunnelStatus),
    WgChecked {
        generation: u64,
        profile: String,
        result: Result<(String, u64, Option<WgTunnel>), String>,
    },
    WgCheckTunnel(u64, TunnelStatus),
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

#[derive(Clone, Copy, Debug)]
struct AutoDiscovery {
    mode: ConnectionMode,
    /// Bei stiller Fallback-Suche nach fehlgeschlagenem Connect keine leere Trefferliste anzeigen
    silent_empty: bool,
}

struct StandbyTunnel {
    profile_name: String,
    tunnel: WgTunnel,
    _status_task: AbortOnDrop,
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
    translation_store: TranslationStore,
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
    /// Offener WireGuard-Tunnel vor/während der Druckersuche, solange noch keine Drucker-Sitzung läuft
    standby_tunnel: Option<StandbyTunnel>,
    standby_generation: u64,
    webcam_wanted: bool,
    webcam: Option<AbortOnDrop>,
    scan: Option<Scan>,
    scan_generation: u64,
    /// Hochgeladene Dateien am Leben halten, bis der Client fertig ist
    uploads: Vec<(String, PickedGcode)>,
    /// Zählt Druckersuchen, damit ein verworfenes Ergebnis nicht mehr ankommt
    discovery_generation: u64,
    discovery_task: Option<AbortOnDrop>,
    /// Nach erfolgreichem Einzeltreffer automatisch übernehmen und verbinden
    discovery_auto: Option<AutoDiscovery>,
    /// Unabhängige WireGuard-Verbindungsprüfung
    wg_check_generation: u64,
    wg_check_task: Option<AbortOnDrop>,
    /// Pro Verbindungsstart höchstens einmal automatisch suchen, falls die gespeicherte IP nicht antwortet
    auto_fallback_done: bool,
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
    let translation_store = TranslationStore::new(&data_dir);
    let configured = settings_store.exists();
    let mut settings = settings_store.load();
    if !configured {
        if let Some(sys) = platform.system_language() {
            if !sys.to_ascii_lowercase().starts_with("de") {
                settings.language = LANG_EN.to_owned();
            }
        }
    }
    let custom_lang = translation_store
        .load()
        .and_then(|s| i18n::Lang::parse_custom(&s.name, &s.text).map(|(l, _)| l));
    if settings.language == LANG_CUSTOM && custom_lang.is_none() {
        settings.language = LANG_DE.to_owned();
    }
    #[cfg(not(test))]
    i18n::set_global(i18n::Lang::resolve(&settings.language, custom_lang.as_ref()));
    let want_link = configured && !settings.host.trim().is_empty();
    let engine = Engine {
        profiles: ProfileStore::new(&data_dir),
        snap: AppSnapshot { settings, custom_lang, ..Default::default() },
        settings_store,
        translation_store,
        network: platform.network_id(),
        platform,
        repaint,
        snapshot_tx,
        webcam_tx,
        preview_tx,
        internal_tx,
        want_link,
        generation: 0,
        link: None,
        standby_tunnel: None,
        standby_generation: 0,
        webcam_wanted: false,
        webcam: None,
        scan: None,
        scan_generation: 0,
        uploads: Vec::new(),
        discovery_generation: 0,
        discovery_task: None,
        discovery_auto: None,
        wg_check_generation: 0,
        wg_check_task: None,
        auto_fallback_done: false,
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
        if !self.want_link
            && self.snap.settings.host.trim().is_empty()
            && self.snap.settings.mode == ConnectionMode::Lan
            && !self.snap.settings.wg_profile.is_empty()
            && self.snap.profiles.iter().any(|p| p.name == self.snap.settings.wg_profile)
        {
            self.snap.settings.mode = ConnectionMode::WireGuard;
            let _ = self.settings_store.save(&self.snap.settings);
        }
        if self.want_link {
            self.start_link();
        }
        self.publish();

        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let lang = self.current_lang();
            let changed = tokio::select! {
                // Befehle zuerst: der Not-Aus darf nie hinter Telemetrie warten.
                biased;
                command = commands.recv() => match command {
                    Some(command) => { i18n::scope(&lang, || self.handle_command(command)); true }
                    None => return,
                },
                Some(event) = internal.recv() => { i18n::scope(&lang, || self.handle_internal(event)); true }
                _ = tick.tick() => i18n::scope(&lang, || self.handle_tick()),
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
                self.auto_fallback_done = false;
                if self.snap.settings.host.trim().is_empty() {
                    self.start_auto_connect(self.snap.settings.mode, false);
                } else {
                    self.want_link = true;
                    self.start_link();
                }
            }
            AppCommand::AutoConnect(mode) => {
                self.auto_fallback_done = false;
                self.start_auto_connect(mode, false);
            }
            AppCommand::Disconnect => {
                self.want_link = false;
                self.discovery_generation += 1;
                self.discovery_task = None;
                self.discovery_auto = None;
                if self.snap.discovery == Discovery::Searching {
                    self.snap.discovery = Discovery::Idle;
                }
                self.wg_check_generation += 1;
                self.wg_check_task = None;
                if matches!(self.snap.wg_check, WgCheckState::Testing { .. }) {
                    self.snap.wg_check = WgCheckState::Idle;
                }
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
            AppCommand::FindPrinters => {
                self.discovery_auto = None;
                self.find_printers();
            }
            AppCommand::FindPrintersViaTunnel => {
                self.discovery_auto = None;
                self.find_printers_via_tunnel();
            }
            AppCommand::ClearDiscovery => {
                self.discovery_generation += 1;
                self.discovery_task = None;
                self.discovery_auto = None;
                self.snap.discovery = Discovery::Idle;
                if self.link.is_none() && self.standby_tunnel.is_none() {
                    self.snap.tunnel = TunnelStatus::default();
                }
            }
            AppCommand::StartCameraScan => self.start_scan(),
            AppCommand::StopCameraScan => self.stop_scan(ScanState::Idle),
            AppCommand::DeleteProfile(name) => self.delete_profile(&name),
            AppCommand::TestWgProfile(name) => self.test_wg_profile(&name),
            AppCommand::DisconnectWg => self.disconnect_wg(),
            AppCommand::PickGcodeUpload { start_print } => {
                let tx = self.internal_tx.clone();
                self.platform.pick_gcode(Box::new(move |result| {
                    let _ = tx.send(Internal::GcodePicked { result, start_print });
                }));
            }
            AppCommand::PickLanguageFile => {
                let tx = self.internal_tx.clone();
                self.platform.pick_lang(Box::new(move |result| {
                    let _ = tx.send(Internal::LangPicked(result));
                }));
            }
            AppCommand::ImportLanguageText { name, text } => {
                self.import_language(&name, &text);
            }
            AppCommand::RemoveCustomLanguage => {
                self.remove_custom_language();
            }
            AppCommand::ShowInfo(text) => {
                self.notice(NoticeLevel::Info, text);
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
            self.error(tr!("eng.not_connected"));
        }
    }

    /// Eigene TCP-Verbindung, unabhängig vom Zustand der WebSocket-Sitzung, mit Wiederholungen.
    fn emergency_stop(&mut self) {
        let config = MoonrakerConfig::from(&self.snap.settings);
        let connector: Arc<dyn Connector> = match self.link.as_ref().and_then(|l| l.connector.borrow().clone()) {
            Some(c) => c,
            None if self.standby_tunnel.is_some() => {
                Arc::new(HybridConnector::wireguard(self.standby_tunnel.as_ref().unwrap().tunnel.clone()))
            }
            None if self.snap.settings.mode == ConnectionMode::Lan => Arc::new(HybridConnector::lan()),
            None => {
                self.error(tr!("eng.estop_no_tunnel"));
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

    fn current_lang(&self) -> Arc<i18n::Lang> {
        i18n::Lang::resolve(&self.snap.settings.language, self.snap.custom_lang.as_ref())
    }

    fn sync_global_lang(&self) {
        #[cfg(not(test))]
        i18n::set_global(self.current_lang());
    }

    fn import_language(&mut self, name: &str, text: &str) {
        let Some((lang, count)) = i18n::Lang::parse_custom(name, text) else {
            self.error(tr!("lang.err_empty"));
            return;
        };
        let stored = StoredTranslation { name: lang.name().to_owned(), text: text.to_owned() };
        if let Err(e) = self.translation_store.save(&stored) {
            self.error(tr!("lang.err_save", e));
            return;
        }
        let lang_name = lang.name().to_owned();
        self.snap.custom_lang = Some(lang);
        let mut settings = self.snap.settings.clone();
        settings.language = LANG_CUSTOM.to_owned();
        self.save_settings(settings);
        self.sync_global_lang();
        self.notice(NoticeLevel::Success, tr!("app.custom_lang_loaded", lang_name, count));
    }

    fn remove_custom_language(&mut self) {
        let _ = self.translation_store.delete();
        self.snap.custom_lang = None;
        if self.snap.settings.language == LANG_CUSTOM {
            let mut settings = self.snap.settings.clone();
            settings.language = LANG_DE.to_owned();
            self.save_settings(settings);
        }
        self.sync_global_lang();
        self.notice(NoticeLevel::Info, tr!("app.custom_lang_removed"));
    }

    fn save_settings(&mut self, settings: Settings) {
        let old = std::mem::replace(&mut self.snap.settings, settings);
        let new = &self.snap.settings;
        let target = |s: &Settings| {
            (s.mode, s.host.clone(), s.port, s.api_key.clone(), (s.mode == ConnectionMode::WireGuard).then(|| s.wg_profile.clone()))
        };
        let target_changed = target(&old) != target(new);
        let webcam_changed = old.webcam_url != new.webcam_url || old.webcam_max_fps != new.webcam_max_fps;
        let lang_changed = old.language != new.language;
        if lang_changed {
            self.sync_global_lang();
        }
        if let Err(e) = self.settings_store.save(&self.snap.settings) {
            self.error(tr!("eng.save_failed", e));
        }
        if self.snap.settings.mode != ConnectionMode::WireGuard
            || self.standby_tunnel.as_ref().is_some_and(|s| s.profile_name != self.snap.settings.wg_profile)
        {
            self.clear_standby_tunnel(true);
        }
        if target_changed && self.want_link && !self.snap.settings.host.trim().is_empty() {
            self.start_link();
        } else if webcam_changed {
            self.webcam = None;
            self.update_webcam();
        }
    }

    // ───────────── Verbindung ─────────────

    fn set_standby_tunnel(&mut self, profile_name: String, tunnel: WgTunnel) {
        self.clear_standby_tunnel(false);
        self.standby_generation += 1;
        let generation = self.standby_generation;
        let mut status = tunnel.status();
        let initial = status.borrow().clone();
        if self.link.is_none() {
            self.snap.tunnel = initial;
        }
        let tx = self.internal_tx.clone();
        let task = tokio::spawn(async move {
            loop {
                if status.changed().await.is_err() {
                    return;
                }
                let cur = status.borrow_and_update().clone();
                if tx.send(Internal::StandbyTunnel(generation, cur)).is_err() {
                    return;
                }
            }
        });
        self.standby_tunnel = Some(StandbyTunnel { profile_name, tunnel, _status_task: AbortOnDrop(task) });
    }

    fn take_standby_tunnel(&mut self, profile_name: &str) -> Option<WgTunnel> {
        if self.standby_tunnel.as_ref().is_some_and(|s| s.profile_name == profile_name) {
            self.standby_generation += 1;
            self.standby_tunnel.take().map(|s| s.tunnel)
        } else {
            self.clear_standby_tunnel(true);
            None
        }
    }

    fn clear_standby_tunnel(&mut self, shutdown: bool) {
        self.standby_generation += 1;
        if let Some(st) = self.standby_tunnel.take() {
            if shutdown {
                st.tunnel.shutdown();
            }
        }
        if self.link.is_none() && self.discovery_task.is_none() {
            self.snap.tunnel = TunnelStatus::default();
        }
    }

    fn start_link(&mut self) {
        let settings = self.snap.settings.clone();
        let reused_tunnel = if settings.mode == ConnectionMode::WireGuard && !settings.wg_profile.is_empty() {
            self.take_standby_tunnel(&settings.wg_profile)
        } else {
            self.clear_standby_tunnel(true);
            None
        };
        self.stop_link_keep_standby();
        if settings.host.trim().is_empty() {
            if let Some(t) = reused_tunnel {
                t.shutdown();
            }
            self.want_link = false;
            self.error(tr!("eng.no_host"));
            return;
        }
        let profile = match settings.mode {
            ConnectionMode::Lan => None,
            ConnectionMode::WireGuard => match self.profiles.load(&settings.wg_profile) {
                Ok(profile) => Some(profile),
                Err(_) if settings.wg_profile.is_empty() => {
                    if let Some(t) = reused_tunnel {
                        t.shutdown();
                    }
                    self.want_link = false;
                    self.error(tr!("eng.no_wg_profile"));
                    return;
                }
                Err(e) => {
                    if let Some(t) = reused_tunnel {
                        t.shutdown();
                    }
                    self.want_link = false;
                    self.error(tr!("eng.wg_unreadable", settings.wg_profile, e));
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
            initial_tunnel: reused_tunnel,
            platform: self.platform.clone(),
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
        self.clear_standby_tunnel(true);
        self.stop_link_keep_standby();
    }

    fn stop_link_keep_standby(&mut self) {
        self.link = None;
        self.webcam = None;
        self.generation += 1;
        self.snap.link = LinkState::Disconnected;
        self.console_history.clear();
        if self.standby_tunnel.is_none() {
            self.snap.tunnel = TunnelStatus::default();
        }
        self.snap.webcam_error = None;
        self.drop_session();
    }

    /// Daten verwerfen, die nur während einer Sitzung stimmen.
    fn drop_session(&mut self) {
        self.snap.telemetry = Arc::default();
        if let Some(upload) = self.snap.upload.take() {
            self.error(tr!("eng.upload_aborted", upload.file_name));
        }
        self.uploads.clear();
    }

    fn handle_internal(&mut self, event: Internal) {
        match event {
            Internal::Link(generation, state) if generation == self.generation => {
                let first_retry = matches!(state, LinkState::Retrying { attempt: 1, .. });
                if matches!(state, LinkState::Retrying { .. }) && self.snap.link == LinkState::Connected {
                    self.drop_session();
                }
                self.snap.link = state;
                self.console_history.clear();
                self.update_webcam();
                if first_retry && !self.auto_fallback_done && self.snap.discovery != Discovery::Searching {
                    self.maybe_fallback_discover();
                }
            }
            Internal::Tunnel(generation, status) if generation == self.generation => self.snap.tunnel = status,
            Internal::StandbyTunnel(generation, status) if generation == self.standby_generation && self.link.is_none() => {
                self.snap.tunnel = status;
            }
            Internal::Moonraker(generation, event) if generation == self.generation => self.handle_moonraker(event),
            Internal::WebcamError(generation, error) if generation == self.generation && self.webcam.is_some() => {
                self.snap.webcam_error = error;
            }
            Internal::Link(..) | Internal::Tunnel(..) | Internal::StandbyTunnel(..) | Internal::Moonraker(..) | Internal::WebcamError(..) => {}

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

            Internal::LangPicked(Ok(Some(lang))) => {
                self.import_language(&lang.name, &lang.text);
            }
            Internal::LangPicked(Ok(None)) => {}
            Internal::LangPicked(Err(e)) => self.error(e),

            Internal::GcodePicked { result: Ok(Some(file)), start_print } => self.upload(file, start_print),
            Internal::GcodePicked { result: Ok(None), .. } => {}
            Internal::GcodePicked { result: Err(e), .. } => self.error(e),

            Internal::Discovered { generation, result, tunnel } => {
                if generation != self.discovery_generation {
                    if let Some((_, t)) = tunnel {
                        t.shutdown();
                    }
                } else {
                    self.discovery_task = None;
                    if let Some((profile_name, t)) = tunnel {
                        self.set_standby_tunnel(profile_name, t);
                    }
                    let auto = self.discovery_auto.take();
                    match (result, auto) {
                        (Ok(found), Some(auto)) if found.len() == 1 && !found[0].needs_key => {
                            let printer = &found[0];
                            let mut settings = self.snap.settings.clone();
                            settings.mode = auto.mode;
                            settings.host = printer.host.clone();
                            settings.port = printer.port;
                            if auto.mode == ConnectionMode::WireGuard && settings.wg_profile.is_empty() {
                                if let Some(st) = &self.standby_tunnel {
                                    settings.wg_profile = st.profile_name.clone();
                                } else if self.snap.profiles.len() == 1 {
                                    settings.wg_profile = self.snap.profiles[0].name.clone();
                                }
                            }
                            self.snap.discovery = Discovery::Idle;
                            self.auto_fallback_done = true;
                            self.want_link = true;
                            let label = if printer.name.is_empty() {
                                printer.host.clone()
                            } else {
                                format!("{} ({})", printer.name, printer.host)
                            };
                            self.notice(NoticeLevel::Success, tr!("eng.printer_found", label));
                            self.save_settings(settings);
                            if self.link.is_none() {
                                self.start_link();
                            }
                        }
                        (Ok(found), Some(auto)) if found.len() == 1 && found[0].needs_key => {
                            let printer = &found[0];
                            let mut settings = self.snap.settings.clone();
                            settings.mode = auto.mode;
                            settings.host = printer.host.clone();
                            settings.port = printer.port;
                            if auto.mode == ConnectionMode::WireGuard && settings.wg_profile.is_empty() {
                                if let Some(st) = &self.standby_tunnel {
                                    settings.wg_profile = st.profile_name.clone();
                                } else if self.snap.profiles.len() == 1 {
                                    settings.wg_profile = self.snap.profiles[0].name.clone();
                                }
                            }
                            let host_ip = printer.host.clone();
                            self.snap.discovery = Discovery::Finished(Arc::new(found));
                            self.save_settings(settings);
                            if !auto.silent_empty {
                                self.error(tr!("eng.printer_needs_auth", host_ip));
                            }
                        }
                        (Ok(found), Some(auto)) if found.is_empty() && auto.silent_empty => {
                            self.snap.discovery = Discovery::Idle;
                        }
                        (Ok(found), Some(_)) if found.is_empty() => {
                            let port = self.snap.settings.port;
                            let msg = if self.snap.tunnel.state == core_types::TunnelState::Up {
                                tr!("eng.wg_up_no_printer", port)
                            } else {
                                tr!("eng.no_printer_found")
                            };
                            self.snap.discovery = Discovery::Finished(Arc::new(found));
                            self.error(msg);
                        }
                        (Ok(found), Some(_)) => {
                            self.snap.discovery = Discovery::Finished(Arc::new(found));
                            self.notice(NoticeLevel::Info, tr!("eng.multiple_printers"));
                        }
                        (Ok(found), None) => {
                            self.snap.discovery = Discovery::Finished(Arc::new(found));
                        }
                        (Err(_), Some(auto)) if auto.silent_empty => {
                            self.snap.discovery = Discovery::Idle;
                        }
                        (Err(e), Some(_)) => {
                            self.snap.discovery = Discovery::Failed(e.clone());
                            self.error(e);
                        }
                        (Err(e), None) => {
                            self.snap.discovery = Discovery::Failed(e);
                        }
                    }
                }
            }
            Internal::DiscoveryTunnel(generation, status) => {
                if generation == self.discovery_generation && self.link.is_none() {
                    self.snap.tunnel = status;
                }
            }
            Internal::WgCheckTunnel(generation, status) => {
                if generation == self.wg_check_generation && self.link.is_none() {
                    self.snap.tunnel = status;
                }
            }
            Internal::WgChecked { generation, profile, result } => {
                if generation != self.wg_check_generation {
                    if let Ok((_, _, Some(t))) = result {
                        t.shutdown();
                    }
                } else {
                    self.wg_check_task = None;
                    match result {
                        Ok((endpoint, rtt_ms, owned_tunnel)) => {
                            if let Some(t) = owned_tunnel {
                                self.set_standby_tunnel(profile.clone(), t);
                            }
                            if self.snap.link == LinkState::Disconnected
                                && self.snap.settings.mode == ConnectionMode::Lan
                            {
                                let mut s = self.snap.settings.clone();
                                s.mode = ConnectionMode::WireGuard;
                                s.wg_profile = profile.clone();
                                self.save_settings(s);
                            }
                            let ep_label = if endpoint.is_empty() { tr!("conn.wg_server_fallback") } else { endpoint.clone() };
                            self.snap.wg_check = WgCheckState::Ok { profile: profile.clone(), endpoint, rtt_ms };
                            self.notice(NoticeLevel::Success, tr!("eng.wg_check_ok", profile, ep_label, rtt_ms));
                        }
                        Err(e) => {
                            if self.link.is_none() && self.standby_tunnel.is_none() {
                                self.snap.tunnel = TunnelStatus::default();
                            }
                            self.snap.wg_check = WgCheckState::Failed { profile, error: e.clone() };
                            self.error(e);
                        }
                    }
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

            Internal::EmergencyStop(Ok(())) => self.notice(NoticeLevel::Success, tr!("eng.estop_ok")),
            Internal::EmergencyStop(Err(e)) => self.error(tr!("eng.estop_failed", e)),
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
                    Ok(()) => self.notice(NoticeLevel::Success, tr!("eng.upload_ok", file_name)),
                    Err(e) => self.error(tr!("eng.upload_failed", file_name, e)),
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
            self.error(tr!("eng.upload_no_conn", name));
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
        let max_fps = self.snap.settings.webcam_max_fps;
        let snapshot_url = self
            .snap
            .webcams
            .iter()
            .find(|w| w.stream_url == url && !w.snapshot_url.is_empty())
            .map(|w| w.snapshot_url.clone());
        let frames = self.webcam_tx.clone();
        let internal = self.internal_tx.clone();
        let generation = self.generation;
        let repaint = self.repaint.clone();
        let mut watcher = self.webcam_tx.subscribe();
        self.webcam = Some(AbortOnDrop(tokio::spawn(async move {
            let stream = async {
                loop {
                    let result = moonraker_client::run_mjpeg_limited(
                        connector.clone(),
                        &config,
                        &url,
                        snapshot_url.as_deref(),
                        max_fps,
                        frames.clone(),
                    )
                    .await;
                    let error = result.err().map_or_else(|| tr!("eng.webcam_ended"), |e| e.to_string());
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

    /// Startet automatische Suche mit anschließendem Verbinden bei eindeutigem Treffer.
    fn start_auto_connect(&mut self, mut mode: ConnectionMode, silent_empty: bool) {
        // Unterwegs ohne WLAN, aber mit vorhandenem WireGuard-Profil: automatisch den Tunnel nutzen.
        if mode == ConnectionMode::Lan && !silent_empty && self.platform.lan_hosts().is_empty() {
            let has_wg = !self.snap.settings.wg_profile.is_empty() || self.snap.profiles.len() == 1;
            if has_wg {
                mode = ConnectionMode::WireGuard;
                let mut settings = self.snap.settings.clone();
                settings.mode = ConnectionMode::WireGuard;
                if settings.wg_profile.is_empty() && self.snap.profiles.len() == 1 {
                    settings.wg_profile = self.snap.profiles[0].name.clone();
                }
                self.save_settings(settings);
            }
        }
        self.discovery_auto = Some(AutoDiscovery { mode, silent_empty });
        match mode {
            ConnectionMode::Lan => self.find_printers(),
            ConnectionMode::WireGuard => self.find_printers_via_tunnel(),
        }
        if self.snap.discovery != Discovery::Searching {
            if let Some(auto) = self.discovery_auto.take() {
                if !auto.silent_empty {
                    if let Discovery::Failed(e) = self.snap.discovery.clone() {
                        self.error(e);
                    }
                }
            }
        }
    }

    /// Wenn die gespeicherte IP beim ersten Versuch nicht antwortet, einmal automatisch im Netz bzw. Tunnel suchen.
    fn maybe_fallback_discover(&mut self) {
        match self.snap.settings.mode {
            ConnectionMode::Lan => {
                if !self.platform.lan_hosts().is_empty() {
                    self.auto_fallback_done = true;
                    self.start_auto_connect(ConnectionMode::Lan, true);
                }
            }
            ConnectionMode::WireGuard => {
                if self.snap.tunnel.state == core_types::TunnelState::Up || !self.platform.lan_hosts().is_empty() {
                    self.auto_fallback_done = true;
                    self.start_auto_connect(ConnectionMode::WireGuard, true);
                }
            }
        }
    }

    /// Sucht im lokalen WLAN nach Moonraker.
    fn find_printers(&mut self) {
        if self.snap.discovery == Discovery::Searching {
            return;
        }
        let hosts = self.platform.lan_hosts();
        if hosts.is_empty() {
            self.snap.discovery = Discovery::Failed(tr!("eng.wifi_required"));
            return;
        }
        self.discovery_generation += 1;
        self.snap.discovery = Discovery::Searching;
        let (generation, port, tx) = (self.discovery_generation, self.snap.settings.port, self.internal_tx.clone());
        self.discovery_task = Some(AbortOnDrop(tokio::spawn(async move {
            let found = moonraker_client::discover(Arc::new(HybridConnector::lan()), hosts, port).await;
            let _ = tx.send(Internal::Discovered { generation, result: Ok(found), tunnel: None });
        })));
    }

    /// Baut bei Bedarf den WireGuard-Tunnel auf und sucht dahinter im Heimnetz nach Moonraker.
    fn find_printers_via_tunnel(&mut self) {
        if self.snap.discovery == Discovery::Searching {
            return;
        }
        let profile_name = if !self.snap.settings.wg_profile.is_empty() {
            self.snap.settings.wg_profile.clone()
        } else if self.snap.profiles.len() == 1 {
            self.snap.profiles[0].name.clone()
        } else {
            self.snap.discovery = Discovery::Failed(tr!("eng.import_wg_first"));
            return;
        };
        let profile = match self.profiles.load(&profile_name) {
            Ok(p) => p,
            Err(e) => {
                self.snap.discovery = Discovery::Failed(tr!("eng.wg_unreadable", profile_name, e));
                return;
            }
        };
        let groups = crate::netinfo::tunnel_host_groups(&profile, &self.snap.settings.host);
        if groups.is_empty() {
            self.snap.discovery = Discovery::Failed(tr!("eng.wg_no_private_net"));
            return;
        }
        // Laufenden Tunnel mit demselben Profil wiederverwenden (sonst konkurrieren zwei Sockets mit demselben Schlüssel).
        let existing = self
            .link
            .as_ref()
            .and_then(|l| l.tunnel.borrow().clone())
            .filter(|_| self.snap.settings.wg_profile == profile_name)
            .or_else(|| {
                self.standby_tunnel
                    .as_ref()
                    .filter(|s| s.profile_name == profile_name)
                    .map(|s| s.tunnel.clone())
            });
        let silent = self.discovery_auto.is_some_and(|a| a.silent_empty);
        let keep_alive = !silent && self.link.is_none();
        let lan_fallback = self.platform.lan_hosts();
        // Bei stiller Hintergrund-Suche nur das wahrscheinlichste Heimnetz prüfen, damit es in wenigen Sekunden fertig ist.
        let groups = if silent {
            groups.into_iter().take(1).collect()
        } else {
            groups
        };

        self.discovery_generation += 1;
        self.snap.discovery = Discovery::Searching;
        let (generation, port, tx) = (self.discovery_generation, self.snap.settings.port, self.internal_tx.clone());
        self.discovery_task = Some(AbortOnDrop(tokio::spawn(async move {
            let (result, tunnel) =
                discover_over_tunnel(profile, existing, keep_alive, groups, lan_fallback, port, generation, tx.clone()).await;
            let _ = tx.send(Internal::Discovered { generation, result, tunnel });
        })));
    }

    fn reload_profiles(&mut self) {
        self.snap.profiles = Arc::new(self.profiles.list().iter().map(WgProfile::summary).collect());
    }

    fn import_profile(&mut self, name: &str, text: &str) -> bool {
        let name = if name.trim().is_empty() { "WireGuard" } else { name.trim() };
        let profile = match wg_config::parse_conf(&self.profiles.unique_name(name), text) {
            Ok(profile) => profile,
            Err(e) => {
                self.error(tr!("eng.invalid_wg_conf", e));
                return false;
            }
        };
        if let Err(e) = self.profiles.save(&profile) {
            self.error(tr!("eng.profile_save_failed", e));
            return false;
        }
        self.reload_profiles();
        self.snap.wg_check = WgCheckState::Idle;
        let active = &self.snap.settings.wg_profile;
        let no_active = !self.snap.profiles.iter().any(|p| p.name == *active);
        let switch_profile = no_active || self.snap.link == LinkState::Disconnected;
        let unconfigured_printer = self.snap.link == LinkState::Disconnected && self.snap.settings.host.trim().is_empty();
        if switch_profile || unconfigured_printer {
            let mut settings = self.snap.settings.clone();
            if switch_profile {
                settings.wg_profile = profile.name.clone();
            }
            if unconfigured_printer {
                settings.mode = ConnectionMode::WireGuard;
            }
            self.save_settings(settings);
        }
        self.notice(NoticeLevel::Success, tr!("eng.profile_imported", profile.name));
        true
    }

    fn delete_profile(&mut self, name: &str) {
        if let Err(e) = self.profiles.delete(name) {
            self.error(tr!("eng.profile_delete_failed", e));
        }
        self.reload_profiles();
        if self.snap.settings.wg_profile == name {
            if self.snap.settings.mode == ConnectionMode::WireGuard {
                self.want_link = false;
                self.stop_link();
            }
            self.save_settings(Settings { wg_profile: String::new(), ..self.snap.settings.clone() });
        }
        if matches!(&self.snap.wg_check, WgCheckState::Testing { profile } | WgCheckState::Ok { profile, .. } | WgCheckState::Failed { profile, .. } if profile == name)
        {
            self.wg_check_generation += 1;
            self.wg_check_task = None;
            self.snap.wg_check = WgCheckState::Idle;
        }
    }

    fn test_wg_profile(&mut self, name: &str) {
        let profile_name = if !name.trim().is_empty() {
            name.trim().to_owned()
        } else if !self.snap.settings.wg_profile.is_empty() {
            self.snap.settings.wg_profile.clone()
        } else if let Some(first) = self.snap.profiles.first() {
            first.name.clone()
        } else {
            self.error(tr!("eng.add_wg_first"));
            return;
        };

        let profile = match self.profiles.load(&profile_name) {
            Ok(p) => p,
            Err(e) => {
                let msg = tr!("eng.wg_unreadable", profile_name, e);
                self.snap.wg_check = WgCheckState::Failed { profile: profile_name, error: msg.clone() };
                self.error(msg);
                return;
            }
        };

        if self.snap.settings.wg_profile != profile_name {
            let mut s = self.snap.settings.clone();
            s.wg_profile = profile_name.clone();
            self.save_settings(s);
        }

        // Niemals zwei Sockets gleichzeitig mit demselben WireGuard-Schlüssel offen halten:
        // Läuft gerade eine verbundene Sitzung über genau dieses Profil, erneuern wir den Handshake unterbrechungsfrei per rebind().
        let active_link_tunnel = if self.snap.link == LinkState::Connected
            && self.snap.settings.mode == ConnectionMode::WireGuard
            && self.snap.settings.wg_profile == profile_name
        {
            self.link.as_ref().and_then(|l| l.tunnel.borrow().clone())
        } else {
            if self.link.is_some() && self.snap.settings.mode == ConnectionMode::WireGuard {
                self.want_link = false;
                self.stop_link();
            } else {
                self.clear_standby_tunnel(true);
            }
            None
        };

        // Laufende Suche über Tunnel abbrechen, damit sie den Test nicht stört.
        if self.discovery_task.is_some() {
            self.discovery_generation += 1;
            self.discovery_task = None;
            self.discovery_auto = None;
            self.snap.discovery = Discovery::Idle;
        }

        self.wg_check_generation += 1;
        let generation = self.wg_check_generation;
        self.snap.wg_check = WgCheckState::Testing { profile: profile_name.clone() };
        let in_wifi = !self.platform.lan_hosts().is_empty();
        let tx = self.internal_tx.clone();
        self.wg_check_task = Some(AbortOnDrop(tokio::spawn(async move {
            let result = check_wg_connection(profile, active_link_tunnel, in_wifi, generation, tx.clone()).await;
            let _ = tx.send(Internal::WgChecked { generation, profile: profile_name, result });
        })));
    }

    fn disconnect_wg(&mut self) {
        self.wg_check_generation += 1;
        self.wg_check_task = None;
        self.snap.wg_check = WgCheckState::Idle;
        self.clear_standby_tunnel(true);
        if self.link.is_some() && self.snap.settings.mode == ConnectionMode::WireGuard {
            self.want_link = false;
            self.stop_link();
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

        if self.background_since.is_some_and(|t| t.elapsed() >= BACKGROUND_GRACE)
            && (self.link.is_some() || self.standby_tunnel.is_some())
            && self.snap.upload.is_none()
        {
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
                } else if let Some(st) = &self.standby_tunnel {
                    st.tunnel.rebind();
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
                self.stop_scan(ScanState::Failed(tr!("eng.no_camera_perm")));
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

async fn check_wg_connection(
    profile: WgProfile,
    existing_link: Option<WgTunnel>,
    in_wifi: bool,
    generation: u64,
    tx: mpsc::UnboundedSender<Internal>,
) -> Result<(String, u64, Option<WgTunnel>), String> {
    let configured_ep = profile
        .peers
        .iter()
        .find_map(|p| p.endpoint.clone())
        .unwrap_or_else(|| tr!("eng.peer_fallback"));
    let started = Instant::now();
    let (tunnel, owned) = match existing_link {
        Some(t) => {
            t.rebind();
            (t, false)
        }
        None => (WgTunnel::start(&profile).await.map_err(|e| e.to_string())?, true),
    };
    let mut status = tunnel.status();
    // 7,5 s erlauben einen zweiten Handshake-Versuch nach 5,0–5,2 s bei Paketverlust im Mobilfunk.
    let wait = tokio::time::timeout(Duration::from_millis(7500), async {
        loop {
            let cur = status.borrow_and_update().clone();
            if owned {
                let _ = tx.send(Internal::WgCheckTunnel(generation, cur.clone()));
            }
            match cur.state {
                core_types::TunnelState::Up => {
                    // Bei rebind() auf bestehender Sitzung warten, bis ein frischer Handshake (< 3 s) bestätigt ist.
                    if owned || cur.handshake_age.is_some_and(|age| age < Duration::from_secs(3)) {
                        let ep = if cur.endpoint.is_empty() { configured_ep.clone() } else { cur.endpoint };
                        return Ok(ep);
                    }
                }
                core_types::TunnelState::Failed(why) => {
                    return Err(tr!("eng.wg_conn_failed", configured_ep, why));
                }
                core_types::TunnelState::Down => {
                    return Err(tr!("eng.wg_tunnel_ended"));
                }
                core_types::TunnelState::Handshaking => {}
            }
            if status.changed().await.is_err() {
                return Err(tr!("eng.wg_tunnel_ended"));
            }
        }
    })
    .await;

    match wait {
        Ok(Ok(endpoint)) => {
            let rtt_ms = started.elapsed().as_millis().max(1) as u64;
            Ok((endpoint, rtt_ms, owned.then_some(tunnel)))
        }
        Ok(Err(e)) => {
            if owned {
                tunnel.shutdown();
            }
            Err(e)
        }
        Err(_) => {
            if owned {
                tunnel.shutdown();
            }
            let msg = if in_wifi {
                tr!("eng.wg_timeout_wifi", configured_ep)
            } else {
                tr!("eng.wg_timeout_mobile", configured_ep)
            };
            Err(msg)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn discover_over_tunnel(
    profile: WgProfile,
    existing: Option<WgTunnel>,
    keep_alive: bool,
    groups: Vec<Vec<std::net::Ipv4Addr>>,
    lan_fallback: Vec<std::net::Ipv4Addr>,
    port: u16,
    generation: u64,
    tx: mpsc::UnboundedSender<Internal>,
) -> (Result<Vec<FoundPrinter>, String>, Option<(String, WgTunnel)>) {
    let owned = existing.is_none();
    let profile_name = profile.name.clone();
    let tunnel = match existing {
        Some(t) => t,
        None => match WgTunnel::start(&profile).await {
            Ok(t) => t,
            Err(e) => return (Err(e.to_string()), None),
        },
    };
    let mut status = tunnel.status();
    let wait_timeout = if lan_fallback.is_empty() { Duration::from_secs(8) } else { Duration::from_millis(2500) };
    let wait_handshake = tokio::time::timeout(wait_timeout, async {
        loop {
            let cur = status.borrow_and_update().clone();
            if owned {
                let _ = tx.send(Internal::DiscoveryTunnel(generation, cur.clone()));
            }
            match cur.state {
                core_types::TunnelState::Up => return Ok(()),
                core_types::TunnelState::Failed(why) => return Err(tr!("eng.wg_tunnel_failed", why)),
                core_types::TunnelState::Down => return Err(tr!("eng.wg_tunnel_ended")),
                core_types::TunnelState::Handshaking => {
                    if status.changed().await.is_err() {
                        return Err(tr!("eng.wg_tunnel_ended"));
                    }
                }
            }
        }
    })
    .await;

    let handshake_ok = match wait_handshake {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(tr!("eng.wg_no_reply")),
    };
    if let Err(e) = handshake_ok {
        if owned {
            tunnel.shutdown();
            let _ = tx.send(Internal::DiscoveryTunnel(generation, TunnelStatus::default()));
        }
        // Im eigenen Heim-WLAN blockieren viele Router (z. B. UniFi) WireGuard von innen (kein Hairpin-NAT):
        // dann nahtlos direkt im lokalen WLAN suchen.
        if !lan_fallback.is_empty() {
            let found = moonraker_client::discover(Arc::new(HybridConnector::lan()), lan_fallback, port).await;
            if !found.is_empty() {
                return (Ok(found), None);
            }
            return (Err(tr!("eng.neither_wg_nor_lan", port)), None);
        }
        return (Err(e), None);
    }

    let connector: Arc<dyn Connector> = Arc::new(HybridConnector::wireguard_probe(tunnel.clone()));
    let mut found = Vec::new();
    for group in groups {
        found = moonraker_client::discover_with(connector.clone(), group, port, 64, Duration::from_millis(1300)).await;
        if !found.is_empty() {
            break;
        }
    }
    if found.is_empty() && !lan_fallback.is_empty() {
        found = moonraker_client::discover(Arc::new(HybridConnector::lan()), lan_fallback, port).await;
    }
    let kept = if owned && keep_alive {
        Some((profile_name, tunnel))
    } else {
        if owned {
            tunnel.shutdown();
            let _ = tx.send(Internal::DiscoveryTunnel(generation, TunnelStatus::default()));
        }
        None
    };
    (Ok(found), kept)
}

/// Hält eine Verbindung dauerhaft aufrecht: Tunnel aufbauen, Sitzung führen, nach Fehlern erneut versuchen.
struct Supervisor {
    generation: u64,
    config: MoonrakerConfig,
    profile: Option<WgProfile>,
    initial_tunnel: Option<WgTunnel>,
    platform: Arc<dyn Platform>,
    connector_tx: watch::Sender<Option<Arc<dyn Connector>>>,
    tunnel_tx: watch::Sender<Option<WgTunnel>>,
    internal: mpsc::UnboundedSender<Internal>,
    retry_now: Arc<tokio::sync::Notify>,
}

impl Supervisor {
    fn target_in_local_lan(&self) -> bool {
        let Ok(ip) = self.config.host.trim().parse::<std::net::Ipv4Addr>() else { return false };
        self.platform.lan_hosts().contains(&ip)
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<PrinterCommand>) {
        let mut attempt = 0u32;
        let mut connector: Option<Arc<dyn Connector>> = None;
        let mut active_tunnel: Option<WgTunnel> = None;
        // Task lebt so lange wie der Supervisor und endet mit ihm.
        let mut _tunnel_status = None;
        loop {
            if connector.is_none() {
                let reused = self.initial_tunnel.take();
                match self.build_connector(reused).await {
                    Ok((c, tun, status)) => {
                        _tunnel_status = status;
                        active_tunnel = tun;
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
            if let Some(c) = connector.clone() {
                // In der Wartezeit aufgelaufene Befehle nie nachträglich ausführen.
                while commands.try_recv().is_ok() {}
                let (event_tx, mut event_rx) = mpsc::unbounded_channel();
                let session = moonraker_client::run_session(c, self.config.clone(), &mut commands, event_tx);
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
                // Wenn WireGuard im eigenen Heim-WLAN wegen fehlendem Hairpin-NAT am Router nicht antwortet,
                // das Gerät aber direkt im selben WLAN wie der Drucker ist: nahtlos direkt im WLAN verbinden!
                let tunnel_down = active_tunnel
                    .as_ref()
                    .is_some_and(|t| t.status().borrow().state != core_types::TunnelState::Up);
                if tunnel_down && self.target_in_local_lan() {
                    if let Some(t) = active_tunnel.take() {
                        t.shutdown();
                    }
                    _tunnel_status = None;
                    self.tunnel_tx.send_replace(None);
                    let _ = self.internal.send(Internal::Tunnel(self.generation, TunnelStatus::default()));
                    let lan: Arc<dyn Connector> = Arc::new(HybridConnector::lan());
                    self.connector_tx.send_replace(Some(lan.clone()));
                    connector = Some(lan);
                    continue;
                }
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

    async fn build_connector(
        &self,
        reused: Option<WgTunnel>,
    ) -> Result<(Arc<dyn Connector>, Option<WgTunnel>, Option<AbortOnDrop>), String> {
        let Some(profile) = &self.profile else {
            if let Some(t) = reused {
                t.shutdown();
            }
            return Ok((Arc::new(HybridConnector::lan()), None, None));
        };
        let tunnel = match reused {
            Some(t) => t,
            None => {
                // Sitzt das Gerät bereits im selben lokalen WLAN wie der Drucker, versuchen wir zuerst kurz den Tunnel (2,5 s);
                // antwortet der Router von innen nicht (kein Hairpin-NAT), verbinden wir direkt im Heim-WLAN.
                let in_home_lan = self.target_in_local_lan();
                let t = WgTunnel::start(profile).await.map_err(|e| e.to_string())?;
                if in_home_lan {
                    let mut st = t.status();
                    let up = tokio::time::timeout(Duration::from_millis(2500), async {
                        loop {
                            if st.borrow_and_update().state == core_types::TunnelState::Up {
                                return true;
                            }
                            if st.changed().await.is_err() {
                                return false;
                            }
                        }
                    })
                    .await
                    .unwrap_or(false);
                    if !up {
                        t.shutdown();
                        self.tunnel_tx.send_replace(None);
                        let _ = self.internal.send(Internal::Tunnel(self.generation, TunnelStatus::default()));
                        return Ok((Arc::new(HybridConnector::lan()), None, None));
                    }
                }
                t
            }
        };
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
        Ok((Arc::new(HybridConnector::wireguard(tunnel.clone())), Some(tunnel), Some(AbortOnDrop(task))))
    }
}
