//! Eine Moonraker-Sitzung: Abonnement, Ereignisse und Befehle.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{Duration, SystemTime},
};

use core_types::{
    Axis, Connector, ConsoleKind, ConsoleLine, GcodeFile, KlippyState, MacroInfo, MoonrakerConfig, MoonrakerEvent,
    PrintState, PrinterCommand, PrinterTelemetry, UploadProgress, WebcamInfo,
};
use serde_json::{json, Value};
use tokio::{
    sync::mpsc,
    task::{AbortHandle, JoinSet},
    time::{sleep_until, timeout, Instant},
};

use crate::{
    console, http, macros,
    rpc::{self, Forward, Incoming, Rpc},
    status::{self, FileMeta, StatusStore},
    upload, url, MoonrakerError, Result,
};

const RPC_LIMIT: Duration = Duration::from_secs(15);
/// `configfile` und lange Dateilisten über Mobilfunk
const LARGE_RPC_LIMIT: Duration = Duration::from_secs(60);
const STOP_LIMIT: Duration = Duration::from_secs(10);
const TELEMETRY_INTERVAL: Duration = Duration::from_millis(100);
const FILES_DEBOUNCE: Duration = Duration::from_millis(500);
/// Abfrage, solange Klipper nicht bereit ist (Benachrichtigungen können beim Neustart verloren gehen)
const KLIPPY_POLL: Duration = Duration::from_secs(2);
const CLOSE_LIMIT: Duration = Duration::from_secs(3);
const HISTORY_LINES: u32 = 100;

/// Eine Sitzung: verbindet, abonniert und bearbeitet Befehle, bis die Verbindung endet oder die Future verworfen wird.
///
/// `Ok(())` = der Befehlskanal wurde geschlossen (oder niemand hört mehr auf `events`). Das Wiederverbinden macht der
/// Aufrufer. Reihenfolge zu Beginn: Konsolenverlauf, [`MoonrakerEvent::Connected`], [`MoonrakerEvent::Telemetry`].
/// `Connected` kommt auch dann, wenn Klipper nicht bereit ist; den Grund nennt die Telemetrie.
pub async fn run_session(
    connector: Arc<dyn Connector>,
    config: MoonrakerConfig,
    commands: &mut mpsc::UnboundedReceiver<PrinterCommand>,
    events: mpsc::UnboundedSender<MoonrakerEvent>,
) -> Result<()> {
    let (socket, last_read) = rpc::connect(&*connector, &config).await?;
    let (rpc, outgoing) = Rpc::new();
    let (notes_tx, notes) = mpsc::unbounded_channel();
    let drive = rpc::drive(socket, last_read, rpc.clone(), outgoing, notes_tx);
    tokio::pin!(drive);

    let mut session = Session::new(connector, config, rpc.clone(), events);
    session.start();
    let result = tokio::select! {
        result = &mut drive => result,
        result = session.run(commands, notes) => match result {
            Ok(()) => {
                // Bereits eingereihte Befehle gehen vor dem Schließen noch hinaus.
                rpc.close();
                let _ = timeout(CLOSE_LIMIT, &mut drive).await;
                Ok(())
            }
            Err(e) => Err(e),
        },
    };
    if let Err(e) = &result {
        session.report_open_commands(e);
    }
    rpc.abandon();
    result
}

/// Not-Aus über eine eigene TCP-Verbindung, unabhängig von einer laufenden Sitzung.
pub async fn emergency_stop(connector: Arc<dyn Connector>, config: &MoonrakerConfig) -> Result<()> {
    let attempt = async {
        let first = http::post(&*connector, config, "/printer/emergency_stop").await;
        match first {
            // Ein einzelner verlorener Verbindungsaufbau darf den Not-Aus nicht verhindern.
            Err(MoonrakerError::Connect(_) | MoonrakerError::ConnectionLost(_) | MoonrakerError::Timeout(_)) => {
                http::post(&*connector, config, "/printer/emergency_stop").await
            }
            other => other,
        }
    };
    match timeout(STOP_LIMIT, attempt).await {
        Ok(result) => result.map(drop),
        Err(_) => Err(MoonrakerError::Timeout("beim Not-Aus – bitte am Drucker selbst ausschalten".to_owned())),
    }
}

struct KlippyInfo {
    state: KlippyState,
    message: String,
    hostname: Option<String>,
    software_version: Option<String>,
}

enum Job {
    Identified(Result<()>),
    /// `epoch` verwirft Antworten, die ein neueres Ereignis überholt hat
    Klippy { epoch: u64, result: Result<KlippyInfo> },
    Subscribed { generation: u64, result: Result<(Vec<String>, Option<String>)> },
    History(Result<()>),
    Files(Result<Vec<GcodeFile>>),
    Macros { requested: bool, result: Result<Vec<MacroInfo>> },
    Webcams(Result<Vec<WebcamInfo>>),
    Metadata { filename: String, result: Result<FileMeta> },
    Command { id: u64, result: Result<()> },
    Upload,
}

struct Session {
    connector: Arc<dyn Connector>,
    config: Arc<MoonrakerConfig>,
    rpc: Rpc,
    events: mpsc::UnboundedSender<MoonrakerEvent>,
    jobs: JoinSet<Job>,

    klippy: KlippyState,
    klippy_message: String,
    hostname: String,
    software_version: String,
    epoch: u64,
    klippy_job: bool,
    subscribe_job: Option<AbortHandle>,
    /// Ein abgebrochener Auftrag kann sein Ergebnis schon abgelegt haben; die Nummer entlarvt es.
    subscribe_generation: u64,
    subscribed: bool,
    poll_at: Option<Instant>,
    objects: Vec<String>,
    part_fan: Option<String>,

    /// Beide müssen erledigt sein, bevor `Connected` gemeldet wird.
    history_done: bool,
    state_known: bool,
    connected: bool,

    store: StatusStore,
    meta: Option<FileMeta>,
    meta_file: String,
    was_active: bool,
    dirty: bool,
    sent: Option<PrinterTelemetry>,
    last_flush: Option<Instant>,

    files_at: Option<Instant>,
    files_job: bool,

    next_command: u64,
    /// Gesendete, noch unbeantwortete Befehle (für die Meldung beim Verbindungsabbruch)
    open_commands: BTreeMap<u64, String>,
    /// Davon laufen diese über HTTP und müssen beim geordneten Ende noch hinaus.
    http_commands: HashSet<u64>,
}

impl Session {
    fn new(
        connector: Arc<dyn Connector>,
        config: MoonrakerConfig,
        rpc: Rpc,
        events: mpsc::UnboundedSender<MoonrakerEvent>,
    ) -> Self {
        Self {
            connector,
            config: Arc::new(config),
            rpc,
            events,
            jobs: JoinSet::new(),
            klippy: KlippyState::Unknown,
            klippy_message: String::new(),
            hostname: String::new(),
            software_version: String::new(),
            epoch: 0,
            klippy_job: false,
            subscribe_job: None,
            subscribe_generation: 0,
            subscribed: false,
            poll_at: None,
            objects: Vec::new(),
            part_fan: None,
            history_done: false,
            state_known: false,
            connected: false,
            store: StatusStore::default(),
            meta: None,
            meta_file: String::new(),
            was_active: false,
            dirty: false,
            sent: None,
            last_flush: None,
            files_at: None,
            files_job: false,
            next_command: 0,
            open_commands: BTreeMap::new(),
            http_commands: HashSet::new(),
        }
    }

    fn emit(&self, event: MoonrakerEvent) {
        // Niemand hört mehr zu: `run` beendet die Sitzung über `events.closed()`.
        let _ = self.events.send(event);
    }

    fn failed(&self, command: impl Into<String>, error: &MoonrakerError) {
        self.emit(MoonrakerEvent::CommandFailed { command: command.into(), error: error.to_string() });
    }

    // ───────────── Ablauf ─────────────

    fn start(&mut self) {
        let identify = self.rpc.start(
            "server.connection.identify",
            json!({"client_name": "KlipTunnel", "version": env!("CARGO_PKG_VERSION"), "type": "mobile", "url": ""}),
            None,
        );
        self.jobs.spawn(async move { Job::Identified(identify.wait(Some(RPC_LIMIT)).await.map(drop)) });
    }

    async fn run(
        &mut self,
        commands: &mut mpsc::UnboundedReceiver<PrinterCommand>,
        mut notes: mpsc::UnboundedReceiver<Incoming>,
    ) -> Result<()> {
        let events = self.events.clone();
        loop {
            let flush_at = self.flush_at();
            let (poll_at, files_at) = (self.poll_at, self.files_at);
            tokio::select! {
                // Feste Reihenfolge: Befehle zuerst, und Nachrichten vor Auftragsergebnissen, denn der volle Status
                // und der Verlauf liegen schon im Kanal, wenn der zugehörige Auftrag fertig wird.
                biased;
                command = commands.recv() => match command {
                    Some(command) => self.command(command),
                    None => break,
                },
                () = events.closed() => return Ok(()),
                () = at(flush_at) => self.flush(),
                () = at(poll_at) => {
                    self.poll_at = None;
                    self.query_klippy();
                }
                () = at(files_at) => {
                    self.files_at = None;
                    self.load_files();
                }
                Some(note) = notes.recv() => self.incoming(note),
                Some(job) = self.jobs.join_next() => match job {
                    Ok(job) => self.finished(job)?,
                    Err(e) if e.is_panic() => return Err(MoonrakerError::Protocol(format!("interner Fehler: {e}"))),
                    Err(_) => {} // absichtlich abgebrochen
                },
            }
        }
        // Befehle wie „Pause“ laufen über eigene Verbindungen und sollen trotz Trennen noch ankommen.
        let deadline = Instant::now() + CLOSE_LIMIT;
        while !self.http_commands.is_empty() {
            match tokio::time::timeout_at(deadline, self.jobs.join_next()).await {
                Ok(Some(Ok(job))) => self.finished(job)?,
                Ok(Some(Err(_))) => {}
                Ok(None) | Err(_) => break,
            }
        }
        Ok(())
    }

    fn finished(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Identified(result) => {
                match result {
                    Ok(()) => {}
                    // Ältere Moonraker-Versionen kennen den Aufruf nicht; nötig ist er nicht.
                    Err(e @ (MoonrakerError::Rpc { .. } | MoonrakerError::Http { .. })) => log::warn!("Anmeldung bei Moonraker: {e}"),
                    Err(e) => return Err(e),
                }
                let history = self.rpc.start("server.gcode_store", json!({"count": HISTORY_LINES}), Some(Forward::GcodeStore));
                self.jobs.spawn(async move { Job::History(history.wait(Some(LARGE_RPC_LIMIT)).await.map(drop)) });
                self.query_klippy();
                self.load_files();
                self.load_webcams();
            }
            Job::Klippy { epoch, result } => {
                self.klippy_job = false;
                if epoch != self.epoch {
                    self.query_klippy();
                    return Ok(());
                }
                match result {
                    Ok(info) => self.klippy_info(info),
                    Err(e @ (MoonrakerError::Unauthorized | MoonrakerError::ConnectionLost(_))) => return Err(e),
                    // Ohne die erste Auskunft ist die Verbindung wertlos, später hilft der nächste Versuch.
                    Err(e) if !self.state_known => return Err(e),
                    Err(e) => {
                        log::warn!("Klipper-Zustand: {e}");
                        self.poll_at = Some(Instant::now() + KLIPPY_POLL);
                    }
                }
            }
            Job::Subscribed { generation, result } => {
                if generation != self.subscribe_generation {
                    return Ok(());
                }
                self.subscribe_job = None;
                match result {
                    Ok((objects, part_fan)) => {
                        self.subscribed = true;
                        self.objects = objects;
                        self.part_fan = part_fan;
                        self.dirty = true;
                        self.load_macros(false);
                        if self.klippy == KlippyState::Ready {
                            self.poll_at = None;
                        }
                    }
                    Err(e) => {
                        log::warn!("Abonnement fehlgeschlagen: {e}");
                        self.poll_at = Some(Instant::now() + KLIPPY_POLL);
                    }
                }
                self.state_known = true;
                self.announce();
            }
            Job::History(result) => {
                if let Err(e) = result {
                    log::warn!("Konsolenverlauf nicht verfügbar: {e}");
                }
                self.history_done = true;
                self.announce();
            }
            Job::Files(result) => {
                self.files_job = false;
                match result {
                    Ok(files) => self.emit(MoonrakerEvent::Files(files)),
                    Err(e) => self.failed("Dateiliste laden", &e),
                }
            }
            Job::Macros { requested, result } => match result {
                Ok(macros) => self.emit(MoonrakerEvent::Macros(macros)),
                // Klipper startet gerade neu; danach wird ohnehin neu geladen.
                Err(MoonrakerError::KlippyNotReady(_)) if !requested => {}
                Err(e) => self.failed("Makros laden", &e),
            },
            Job::Webcams(result) => match result {
                Ok(webcams) => self.emit(MoonrakerEvent::Webcams(webcams)),
                // Moonraker ohne [webcam]-Unterstützung
                Err(e) if e.is_method_missing() => self.emit(MoonrakerEvent::Webcams(Vec::new())),
                Err(e) => self.failed("Kameraliste laden", &e),
            },
            Job::Metadata { filename, result } => {
                if filename == self.meta_file {
                    match result {
                        Ok(meta) => self.meta = Some(meta),
                        // Datei gelöscht oder noch nicht ausgewertet; es bleibt bei der Anzeige nach Klipper-Angaben.
                        Err(e) => log::info!("Keine Metadaten zu {filename}: {e}"),
                    }
                    self.dirty = true;
                }
            }
            Job::Command { id, result } => {
                self.http_commands.remove(&id);
                if let (Some(label), Err(e)) = (self.open_commands.remove(&id), &result) {
                    self.failed(label, e);
                }
            }
            Job::Upload => {}
        }
        Ok(())
    }

    /// Meldet `Connected`, sobald Verlauf und Klipper-Zustand vorliegen.
    fn announce(&mut self) {
        if !self.connected && self.history_done && self.state_known {
            self.connected = true;
            self.emit(MoonrakerEvent::Connected);
            self.dirty = true;
            self.last_flush = None;
            self.flush();
        }
    }

    pub fn report_open_commands(&mut self, reason: &MoonrakerError) {
        for (_, label) in std::mem::take(&mut self.open_commands) {
            self.emit(MoonrakerEvent::CommandFailed {
                command: label,
                error: format!("Verbindung getrennt, bevor der Drucker den Abschluss gemeldet hat ({reason})"),
            });
        }
    }

    // ───────────── Klipper-Zustand ─────────────

    fn query_klippy(&mut self) {
        if std::mem::replace(&mut self.klippy_job, true) {
            return;
        }
        let (rpc, epoch) = (self.rpc.clone(), self.epoch);
        self.jobs.spawn(async move { Job::Klippy { epoch, result: klippy_info(&rpc).await } });
    }

    fn klippy_info(&mut self, info: KlippyInfo) {
        if let Some(h) = info.hostname {
            self.hostname = h;
        }
        if let Some(v) = info.software_version {
            self.software_version = v;
        }
        self.set_klippy(info.state, Some(info.message));
        // Auch im Shutdown liefert Klipper noch Temperaturen und Makros.
        if matches!(self.klippy, KlippyState::Ready | KlippyState::Shutdown) {
            if !self.subscribed && self.subscribe_job.is_none() {
                self.subscribe();
            }
        } else {
            self.state_known = true;
            self.announce();
        }
        if self.klippy != KlippyState::Ready {
            self.poll_at = Some(Instant::now() + KLIPPY_POLL);
        }
    }

    fn set_klippy(&mut self, state: KlippyState, message: Option<String>) {
        let changed = state != self.klippy;
        self.klippy = state;
        match message {
            _ if state == KlippyState::Ready => self.klippy_message.clear(),
            Some(m) if !m.is_empty() => self.klippy_message = m,
            _ if changed => self.klippy_message.clear(),
            _ => {}
        }
        if matches!(state, KlippyState::Disconnected | KlippyState::Startup | KlippyState::Error) {
            // Das Abonnement ist mit dem Klipper-Prozess gestorben, die letzten Werte sind überholt.
            self.cancel_subscription();
            self.store.clear();
        }
        if changed {
            // Zustandswechsel sofort zeigen, nicht erst nach der Drosselzeit.
            self.last_flush = None;
        }
        self.dirty = true;
    }

    /// Zustandswechsel aus einer Benachrichtigung; Einzelheiten holt die anschließende Abfrage.
    fn klippy_event(&mut self, state: KlippyState) {
        self.epoch += 1;
        if state == KlippyState::Ready || !self.subscribed {
            self.cancel_subscription();
        }
        let message = (state == KlippyState::Disconnected).then(|| DISCONNECTED.to_owned());
        self.set_klippy(state, message);
        self.poll_at = (state != KlippyState::Ready).then(|| Instant::now() + KLIPPY_POLL);
        self.query_klippy();
    }

    fn subscribe(&mut self) {
        let (rpc, generation) = (self.rpc.clone(), self.subscribe_generation);
        self.subscribe_job = Some(self.jobs.spawn(async move { Job::Subscribed { generation, result: subscribe(&rpc).await } }));
    }

    fn cancel_subscription(&mut self) {
        self.subscribed = false;
        self.subscribe_generation += 1;
        if let Some(job) = self.subscribe_job.take() {
            job.abort();
        }
    }

    // ───────────── Eingehende Nachrichten ─────────────

    fn incoming(&mut self, note: Incoming) {
        match note {
            Incoming::FullStatus(result) => {
                self.store.clear();
                self.apply_status(result.get("status").unwrap_or(&Value::Null));
            }
            Incoming::GcodeStore(result) => {
                for line in console::parse_store(&result) {
                    self.emit(MoonrakerEvent::Console(line));
                }
                self.history_done = true;
                self.announce();
            }
            Incoming::Notify { method, params } => self.notification(&method, &params),
        }
    }

    fn notification(&mut self, method: &str, params: &Value) {
        let first = params.get(0).unwrap_or(&Value::Null);
        match method {
            "notify_status_update" => self.apply_status(first),
            // Zeilen vor dem Verlauf stehen auch im Verlauf.
            "notify_gcode_response" if self.history_done => {
                if let Some(text) = first.as_str() {
                    self.emit(MoonrakerEvent::Console(console::response_line(text, SystemTime::now())));
                }
            }
            "notify_klippy_ready" => self.klippy_event(KlippyState::Ready),
            "notify_klippy_shutdown" => self.klippy_event(KlippyState::Shutdown),
            "notify_klippy_disconnected" => self.klippy_event(KlippyState::Disconnected),
            "notify_filelist_changed" => {
                let root = |key: &str| first.get(key).and_then(|i| i.get("root")).and_then(Value::as_str);
                if root("item") == Some("gcodes") || root("source_item") == Some("gcodes") {
                    self.files_at.get_or_insert_with(|| Instant::now() + FILES_DEBOUNCE);
                }
            }
            "notify_webcams_changed" => self.load_webcams(),
            _ => {}
        }
    }

    fn apply_status(&mut self, update: &Value) {
        self.store.merge(update);
        if let Some(webhooks) = update.get("webhooks") {
            let state = match webhooks.get("state").and_then(Value::as_str) {
                Some("shutdown") => Some(KlippyState::Shutdown),
                Some("error") => Some(KlippyState::Error),
                _ => None,
            };
            if let Some(state) = state.filter(|s| *s != self.klippy) {
                let message = self.store.text("webhooks", "state_message").to_owned();
                self.epoch += 1;
                self.set_klippy(state, Some(message));
                self.poll_at = Some(Instant::now() + KLIPPY_POLL);
            }
        }
        self.track_job();
        self.dirty = true;
    }

    /// Lädt die Metadaten bei jedem Dateiwechsel und Druckstart neu (gleicher Name kann neuer Inhalt sein).
    fn track_job(&mut self) {
        let filename = self.store.text("print_stats", "filename");
        let active = PrintState::parse(self.store.text("print_stats", "state")).is_active();
        let started = active && !self.was_active;
        self.was_active = active;
        if filename == self.meta_file && !started {
            return;
        }
        if filename != self.meta_file {
            self.meta = None;
            self.meta_file = filename.to_owned();
        }
        self.load_metadata();
    }

    fn load_metadata(&mut self) {
        if self.meta_file.is_empty() {
            return;
        }
        let (rpc, filename) = (self.rpc.clone(), self.meta_file.clone());
        self.jobs.spawn(async move {
            let result = rpc.call("server.files.metadata", json!({ "filename": filename }), RPC_LIMIT).await;
            Job::Metadata { filename, result: result.map(|v| FileMeta::parse(&v)) }
        });
    }

    // ───────────── Telemetrie ─────────────

    fn flush_at(&self) -> Option<Instant> {
        (self.connected && self.dirty).then(|| self.last_flush.map_or_else(Instant::now, |t| t + TELEMETRY_INTERVAL))
    }

    fn flush(&mut self) {
        if !self.connected || !std::mem::take(&mut self.dirty) {
            return;
        }
        let telemetry = status::telemetry(
            &self.store,
            &status::Context {
                klippy: self.klippy,
                klippy_message: &self.klippy_message,
                hostname: &self.hostname,
                software_version: &self.software_version,
                part_fan: self.part_fan.as_deref(),
                meta: self.meta.as_ref(),
            },
        );
        if self.sent.as_ref() != Some(&telemetry) {
            self.last_flush = Some(Instant::now());
            self.sent = Some(telemetry.clone());
            self.emit(MoonrakerEvent::Telemetry(telemetry));
        }
    }

    // ───────────── Listen ─────────────

    fn load_files(&mut self) {
        if std::mem::replace(&mut self.files_job, true) {
            // Es läuft schon eine Abfrage, die den neuen Stand verpasst haben kann.
            self.files_at = Some(Instant::now() + FILES_DEBOUNCE);
            return;
        }
        let rpc = self.rpc.clone();
        self.jobs.spawn(async move {
            Job::Files(rpc.call("server.files.list", json!({"root": "gcodes"}), LARGE_RPC_LIMIT).await.map(|v| parse_files(&v)))
        });
        // Die Metadaten entstehen erst nach dem Hochladen.
        if self.meta.is_none() {
            self.load_metadata();
        }
    }

    fn load_macros(&mut self, requested: bool) {
        let rpc = self.rpc.clone();
        self.jobs.spawn(async move { Job::Macros { requested, result: load_macros(&rpc).await } });
    }

    fn load_webcams(&mut self) {
        let rpc = self.rpc.clone();
        self.jobs.spawn(async move {
            Job::Webcams(rpc.call("server.webcams.list", Value::Null, RPC_LIMIT).await.map(|v| parse_webcams(&v)))
        });
    }

    // ───────────── Befehle ─────────────

    fn command(&mut self, command: PrinterCommand) {
        if let Some(script) = command.to_gcode() {
            if !script.is_empty() {
                self.gcode(&command, script);
            }
            return;
        }
        match command {
            PrinterCommand::EmergencyStop => self.stop(),
            PrinterCommand::PrintStart(file) => {
                let path = format!("/printer/print/start?filename={}", url::encode_component(&file));
                self.post(format!("Druck starten: {file}"), path);
            }
            PrinterCommand::PrintPause => self.post("Druck pausieren", "/printer/print/pause"),
            PrinterCommand::PrintResume => self.post("Druck fortsetzen", "/printer/print/resume"),
            PrinterCommand::PrintCancel => self.post("Druck abbrechen", "/printer/print/cancel"),
            PrinterCommand::FirmwareRestart => self.post("Firmware neu starten", "/printer/firmware_restart"),
            PrinterCommand::KlipperRestart => self.post("Klipper neu starten", "/printer/restart"),
            PrinterCommand::RefreshFiles => self.load_files(),
            PrinterCommand::RefreshMacros => self.load_macros(true),
            PrinterCommand::Upload { path, file_name, start_print } => self.upload(path, file_name, start_print),
            other => {
                // Nur erreichbar, wenn core-types einen neuen Befehl ohne G-Code bekommt.
                self.emit(MoonrakerEvent::CommandFailed { command: format!("{other:?}"), error: "Befehl wird nicht unterstützt".to_owned() });
            }
        }
    }

    fn open_command(&mut self, label: String) -> u64 {
        self.next_command += 1;
        self.open_commands.insert(self.next_command, label);
        self.next_command
    }

    fn gcode(&mut self, command: &PrinterCommand, script: String) {
        self.emit(MoonrakerEvent::Console(ConsoleLine { time: SystemTime::now(), kind: ConsoleKind::Sent, text: script.clone() }));
        let id = self.open_command(label(command, &script));
        let restart = matches!(script.to_ascii_uppercase().as_str(), "RESTART" | "FIRMWARE_RESTART");
        let call = self.rpc.start("printer.gcode.script", json!({ "script": script }), None);
        self.jobs.spawn(async move {
            let result = match call.wait(None).await {
                // Ein Neustart trennt Klipper von Moonraker, bevor er antworten kann.
                Err(MoonrakerError::KlippyNotReady(_)) if restart => Ok(()),
                other => other.map(drop),
            };
            Job::Command { id, result }
        });
    }

    /// Ohne Zeitlimit: PAUSE, RESUME & Co. sind Makros, die minutenlang heizen oder fahren dürfen.
    fn post(&mut self, label: impl Into<String>, path: impl Into<String>) {
        let id = self.open_command(label.into());
        self.http_commands.insert(id);
        let (connector, config, path) = (self.connector.clone(), self.config.clone(), path.into());
        self.jobs.spawn(async move { Job::Command { id, result: http::post(&*connector, &config, &path).await.map(drop) } });
    }

    /// Läuft losgelöst von der Sitzung, damit auch ein gleichzeitiges Trennen den Not-Aus nicht aufhält.
    fn stop(&self) {
        // Der WebSocket steht schon und ist meist schneller, die eigene Verbindung hilft, wenn er hängt.
        let socket = self.rpc.start("printer.emergency_stop", Value::Null, None);
        let (connector, config, events) = (self.connector.clone(), self.config.clone(), self.events.clone());
        tokio::spawn(async move {
            let (a, b) = tokio::join!(socket.wait(Some(STOP_LIMIT)), emergency_stop(connector, &config));
            if let (Err(_), Err(e)) = (a, b) {
                let _ = events.send(MoonrakerEvent::CommandFailed { command: "NOT-AUS".to_owned(), error: e.to_string() });
            }
        });
    }

    fn upload(&mut self, path: std::path::PathBuf, file_name: String, start_print: bool) {
        let (connector, config) = (self.connector.clone(), self.config.clone());
        let mut report = UploadReport { events: self.events.clone(), file_name: file_name.clone(), done: false };
        self.jobs.spawn(async move {
            let events = report.events.clone();
            let progress = |sent, total| {
                let _ = events.send(MoonrakerEvent::Upload(UploadProgress { file_name: file_name.clone(), sent, total }));
            };
            let result = upload::upload(&*connector, &config, &path, &file_name, start_print, progress).await;
            let flag = |key: &str| matches!(&result, Ok(v) if v.get(key).and_then(Value::as_bool) == Some(true));
            let not_started = start_print && result.is_ok() && !flag("print_started") && !flag("print_queued");
            report.finish(result.map(drop).map_err(|e| e.to_string()));
            if not_started {
                let _ = events.send(MoonrakerEvent::CommandFailed {
                    command: format!("Druck starten: {file_name}"),
                    error: "Die Datei ist hochgeladen, aber Moonraker hat den Druck nicht gestartet (Drucker nicht bereit oder beschäftigt)".to_owned(),
                });
            }
            Job::Upload
        });
    }
}

const DISCONNECTED: &str = "Moonraker läuft, hat aber keine Verbindung zu Klipper";

/// Meldet das Ende des Uploads genau einmal, auch wenn die Sitzung mittendrin verworfen wird.
struct UploadReport {
    events: mpsc::UnboundedSender<MoonrakerEvent>,
    file_name: String,
    done: bool,
}

impl UploadReport {
    fn finish(&mut self, result: std::result::Result<(), String>) {
        if !std::mem::replace(&mut self.done, true) {
            let _ = self.events.send(MoonrakerEvent::UploadFinished { file_name: self.file_name.clone(), result });
        }
    }
}

impl Drop for UploadReport {
    fn drop(&mut self) {
        self.finish(Err("Abgebrochen, weil die Verbindung zum Drucker getrennt wurde".to_owned()));
    }
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

/// Bezeichnung für Fehlermeldungen; eigene Eingaben bleiben wörtlich.
fn label(command: &PrinterCommand, script: &str) -> String {
    let axis = |a: &Axis| a.letter();
    match command {
        PrinterCommand::Jog { axis: a, distance } => format!("{} um {distance:+} mm bewegen", axis(a)),
        PrinterCommand::HomeAll => "Alle Achsen referenzieren".to_owned(),
        PrinterCommand::Home(a) => format!("{} referenzieren", axis(a)),
        PrinterCommand::Cooldown => "Abkühlen".to_owned(),
        PrinterCommand::ApplyPreset(p) => format!("Vorwärmen {}", p.name),
        _ => script.to_owned(),
    }
}

async fn klippy_info(rpc: &Rpc) -> Result<KlippyInfo> {
    let server = rpc.call("server.info", Value::Null, RPC_LIMIT).await?;
    let connected = server.get("klippy_connected").and_then(Value::as_bool).unwrap_or(true);
    let mut state = if connected { parse_klippy(server.get("klippy_state")) } else { KlippyState::Disconnected };
    let mut info = KlippyInfo { state, message: String::new(), hostname: None, software_version: None };
    if connected {
        match rpc.call("printer.info", Value::Null, RPC_LIMIT).await {
            Ok(printer) => {
                let text = |key: &str| printer.get(key).and_then(Value::as_str).map(|s| s.trim().to_owned());
                info.message = text("state_message").unwrap_or_default();
                info.hostname = text("hostname");
                info.software_version = text("software_version");
                // Klipper weiß von seinem Ausfall früher als Moonraker; „ready“ gilt erst, wenn Moonraker es auch sagt.
                let own = parse_klippy(printer.get("state"));
                if matches!(own, KlippyState::Shutdown | KlippyState::Error) || state == KlippyState::Unknown {
                    state = own;
                }
            }
            Err(MoonrakerError::KlippyNotReady(_)) => state = KlippyState::Disconnected,
            Err(e @ (MoonrakerError::ConnectionLost(_) | MoonrakerError::Unauthorized)) => return Err(e),
            Err(e) => info.message = e.to_string(),
        }
    }
    if state == KlippyState::Disconnected {
        info.message = DISCONNECTED.to_owned();
    }
    info.state = state;
    Ok(info)
}

fn parse_klippy(state: Option<&Value>) -> KlippyState {
    match state.and_then(Value::as_str) {
        Some("ready") => KlippyState::Ready,
        Some("startup" | "initializing") => KlippyState::Startup,
        Some("shutdown") => KlippyState::Shutdown,
        Some("error") => KlippyState::Error,
        Some("disconnected") => KlippyState::Disconnected,
        _ => KlippyState::Unknown,
    }
}

async fn object_list(rpc: &Rpc) -> Result<Vec<String>> {
    let list = rpc.call("printer.objects.list", Value::Null, RPC_LIMIT).await?;
    let objects = list.get("objects").and_then(Value::as_array);
    let objects = objects.ok_or_else(|| MoonrakerError::Protocol("Objektliste fehlt".to_owned()))?;
    Ok(objects.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

async fn subscribe(rpc: &Rpc) -> Result<(Vec<String>, Option<String>)> {
    let objects = object_list(rpc).await?;
    let part_fan = status::find_part_fan(&objects);
    let params = status::subscription(&objects, part_fan.as_deref());
    rpc.start("printer.objects.subscribe", params, Some(Forward::FullStatus)).wait(Some(RPC_LIMIT)).await?;
    Ok((objects, part_fan))
}

async fn load_macros(rpc: &Rpc) -> Result<Vec<MacroInfo>> {
    let objects = object_list(rpc).await?;
    let reply = rpc.call("printer.objects.query", json!({"objects": {"configfile": ["config"]}}), LARGE_RPC_LIMIT).await?;
    let config = reply.pointer("/status/configfile/config").unwrap_or(&Value::Null);
    Ok(macros::collect(&objects, config))
}

fn parse_files(result: &Value) -> Vec<GcodeFile> {
    let entries = result.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut files: Vec<GcodeFile> = entries
        .iter()
        .filter_map(|e| {
            Some(GcodeFile {
                path: e.get("path").or_else(|| e.get("filename"))?.as_str()?.to_owned(),
                size: e.get("size").and_then(Value::as_f64).map_or(0, |s| s as u64),
                modified: e.get("modified").and_then(Value::as_f64).unwrap_or(0.0),
            })
        })
        .collect();
    files.sort_by(|a, b| b.modified.total_cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    files
}

fn parse_webcams(result: &Value) -> Vec<WebcamInfo> {
    const MJPEG: [&str; 3] = ["mjpegstreamer", "mjpegstreamer-adaptive", "uv4l-mjpeg"];
    let entries = result.get("webcams").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    entries
        .iter()
        .filter(|w| w.get("enabled").and_then(Value::as_bool).unwrap_or(true))
        .filter(|w| w.get("service").and_then(Value::as_str).is_none_or(|s| MJPEG.contains(&s)))
        .filter_map(|w| {
            let text = |key: &str| w.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
            let flag = |key: &str| w.get(key).and_then(Value::as_bool).unwrap_or(false);
            let stream = text("stream_url");
            let snapshot = text("snapshot_url");
            Some(WebcamInfo {
                name: text("name").unwrap_or("Kamera").to_owned(),
                stream_url: stream.or(snapshot)?.to_owned(),
                snapshot_url: snapshot.unwrap_or_default().to_owned(),
                flip_h: flag("flip_horizontal"),
                flip_v: flag("flip_vertical"),
            })
        })
        .collect()
}
