//! Engine gegen den simulierten Drucker, mit nachgestellter Plattform.

#[path = "../../moonraker-client/examples/mock/mod.rs"]
mod mock;

use std::{
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};

use core_types::*;
use mock::{Mock, Options};
use wg_config::{PickedConf, PickedGcode};

use crate::{
    engine::{self, EngineParts},
    platform::{Camera, CameraFrame, PickResult, Platform},
};

const CONF: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\nAddress = 10.8.0.2/32\n\
[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\nAllowedIPs = 10.8.0.0/24\nEndpoint = 127.0.0.1:9\n";

struct Fake {
    foreground: AtomicBool,
    network: AtomicI64,
    permission: AtomicBool,
    /// Wird bei einer Freigabeanfrage übernommen
    grants: AtomicBool,
    cameras: Arc<AtomicUsize>,
    qr: Mutex<String>,
    file: Mutex<Option<std::path::PathBuf>>,
    lan_hosts: Mutex<Vec<std::net::Ipv4Addr>>,
}

struct CameraGuard(Arc<AtomicUsize>, Arc<AtomicBool>);
impl Drop for CameraGuard {
    fn drop(&mut self) {
        self.1.store(true, SeqCst);
        self.0.fetch_sub(1, SeqCst);
    }
}

impl Platform for Fake {
    fn is_foreground(&self) -> bool {
        self.foreground.load(SeqCst)
    }
    fn has_focus(&self) -> bool {
        true
    }
    fn network_id(&self) -> Option<i64> {
        Some(self.network.load(SeqCst))
    }
    fn has_camera_permission(&self) -> bool {
        self.permission.load(SeqCst)
    }
    fn request_camera_permission(&self) {
        self.permission.store(self.grants.load(SeqCst), SeqCst);
    }
    fn start_camera(
        &self,
        mut on_frame: Box<dyn FnMut(CameraFrame) + Send>,
        _on_error: Box<dyn FnOnce(String) + Send>,
    ) -> Result<Camera, String> {
        let stop = Arc::new(AtomicBool::new(false));
        self.cameras.fetch_add(1, SeqCst);
        let code = qrcode::QrCode::new(self.qr.lock().unwrap().as_bytes()).unwrap();
        let (n, scale, quiet) = (code.width(), 5, 4);
        let size = (n + 2 * quiet) * scale;
        let colors = code.to_colors();
        let mut data = vec![255u8; size * size];
        for y in 0..n * scale {
            for x in 0..n * scale {
                if colors[y / scale * n + x / scale] == qrcode::Color::Dark {
                    data[(y + quiet * scale) * size + x + quiet * scale] = 0;
                }
            }
        }
        let thread_stop = stop.clone();
        std::thread::spawn(move || {
            while !thread_stop.load(SeqCst) {
                on_frame(CameraFrame { width: size, height: size, data: data.clone(), rotation_degrees: 90 });
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        Ok(Box::new(CameraGuard(self.cameras.clone(), stop)))
    }
    fn pick_image(&self, done: Box<dyn FnOnce(PickResult<Vec<u8>>) + Send>) {
        std::thread::spawn(move || done(Ok(Some(b"kein Bild".to_vec()))));
    }
    fn lan_hosts(&self) -> Vec<std::net::Ipv4Addr> {
        self.lan_hosts.lock().unwrap().clone()
    }
    fn pick_conf(&self, done: Box<dyn FnOnce(PickResult<PickedConf>) + Send>) {
        let conf = PickedConf { name: "WireGuard-Server-1-test-".into(), text: format!("\r\n{}", CONF.replace('\n', "\r\n")) };
        std::thread::spawn(move || done(Ok(Some(conf))));
    }
    fn pick_gcode(&self, done: Box<dyn FnOnce(PickResult<PickedGcode>) + Send>) {
        let path = self.file.lock().unwrap().clone();
        std::thread::spawn(move || done(path.map(PickedGcode::from_path).transpose()));
    }
}

struct App {
    parts: EngineParts,
    fake: Arc<Fake>,
    dir: tempfile::TempDir,
}

impl App {
    fn start_in(dir: tempfile::TempDir) -> Self {
        let fake = Arc::new(Fake {
            foreground: true.into(),
            network: 1.into(),
            permission: false.into(),
            grants: true.into(),
            cameras: Arc::default(),
            qr: Mutex::new(CONF.to_owned()),
            file: Mutex::default(),
            lan_hosts: Mutex::default(),
        });
        let parts = engine::spawn(dir.path().to_owned(), fake.clone(), Arc::new(|| ()));
        Self { parts, fake, dir }
    }

    async fn connected(mock: &Mock) -> Self {
        let mut app = Self::start_in(tempfile::tempdir().unwrap());
        app.send(AppCommand::SaveSettings(settings(mock)));
        app.send(AppCommand::Connect);
        app.until("verbunden", |s| s.link == LinkState::Connected && s.telemetry.klippy == KlippyState::Ready).await;
        app
    }

    fn send(&self, command: AppCommand) {
        self.parts.commands.send(command).unwrap();
    }

    async fn until(&mut self, what: &str, check: impl Fn(&AppSnapshot) -> bool) -> AppSnapshot {
        let wait = async { self.parts.snapshot.wait_for(|s| check(s)).await.unwrap().clone() };
        let result = tokio::time::timeout(Duration::from_secs(20), wait).await;
        result.unwrap_or_else(|_| panic!("nicht eingetreten: {what}; Stand: {:?}", self.parts.snapshot.borrow()))
    }

    async fn notice(&mut self, text: &str) {
        self.until(text, |s| s.notices.iter().any(|n| n.text.contains(text))).await;
    }
}

fn settings(mock: &Mock) -> Settings {
    Settings {
        host: mock.addr.ip().to_string(),
        port: mock.addr.port(),
        webcam_url: format!("http://{}/?action=stream", mock.webcam_addr),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_and_autoconnect() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::connected(&mock).await;
    app.send(AppCommand::Printer(PrinterCommand::SetExtruderTemp(210.0)));
    app.until("Solltemperatur", |s| s.telemetry.extruder.is_some_and(|h| h.target == 210.0)).await;
    app.until("Makros und Dateien", |s| !s.macros.is_empty() && !s.files.is_empty()).await;
    app.until("Konsole", |s| s.console.iter().any(|l| l.kind == ConsoleKind::Sent && l.text.contains("M104 S210"))).await;

    app.send(AppCommand::Disconnect);
    app.until("getrennt", |s| s.link == LinkState::Disconnected).await;
    app.send(AppCommand::Printer(PrinterCommand::HomeAll));
    app.notice("Nicht mit dem Drucker verbunden").await;

    // Nach dem ersten Einrichten verbindet die App beim Start von selbst.
    let App { dir, parts, .. } = app;
    drop(parts);
    let mut app = App::start_in(dir);
    app.until("Autoconnect", |s| s.link == LinkState::Connected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn emergency_stop_passes_long_gcode_and_works_while_disconnected() {
    let mock = Mock::local(Options { home_seconds: 30.0, ..Options::default() }).await;
    let mut app = App::connected(&mock).await;
    app.send(AppCommand::Printer(PrinterCommand::HomeAll));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let start = std::time::Instant::now();
    app.send(AppCommand::Printer(PrinterCommand::EmergencyStop));
    app.until("Shutdown", |s| s.telemetry.klippy == KlippyState::Shutdown).await;
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    app.notice("NOT-AUS ausgelöst").await;

    let mock = Mock::local(Options::default()).await;
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    app.send(AppCommand::SaveSettings(settings(&mock)));
    app.send(AppCommand::Printer(PrinterCommand::EmergencyStop));
    app.notice("NOT-AUS ausgelöst").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn emergency_stop_failure_is_reported() {
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    app.send(AppCommand::SaveSettings(Settings { host: "127.0.0.1".into(), port: 1, ..Default::default() }));
    app.send(AppCommand::Printer(PrinterCommand::EmergencyStop));
    app.notice("NOT-AUS FEHLGESCHLAGEN").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retries_until_printer_appears_and_drops_queued_commands() {
    let mock = Mock::local(Options::default()).await;
    let good = settings(&mock);
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    app.send(AppCommand::SaveSettings(Settings { port: 1, ..good.clone() }));
    app.send(AppCommand::Connect);
    app.until("zweiter Versuch", |s| matches!(s.link, LinkState::Retrying { attempt: 2.., .. })).await;
    app.send(AppCommand::Printer(PrinterCommand::SetBedTemp(90.0)));
    app.notice("Nicht mit dem Drucker verbunden").await;
    app.send(AppCommand::SaveSettings(good));
    app.until("verbunden", |s| s.link == LinkState::Connected && s.telemetry.klippy == KlippyState::Ready).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Ein im getrennten Zustand getippter Befehl darf nicht später heimlich ausgeführt werden.
    assert_eq!(app.parts.snapshot.borrow().telemetry.heater_bed.unwrap().target, 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn network_change_reconnects_lan_without_duplicating_console() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::connected(&mock).await;
    app.send(AppCommand::Printer(PrinterCommand::Gcode("M117 einmalig".into())));
    let count = |s: &AppSnapshot| s.console.iter().filter(|l| l.kind == ConsoleKind::Sent && l.text.contains("einmalig")).count();
    app.until("Konsolenzeile", |s| count(s) == 1).await;
    app.fake.network.store(2, SeqCst);
    app.until("neu verbinden", |s| s.link != LinkState::Connected).await;
    let snap = app.until("wieder da", |s| s.link == LinkState::Connected).await;
    assert_eq!(count(&snap), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn webcam_runs_only_while_visible() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::connected(&mock).await;
    let mut webcam = app.parts.webcam.clone();
    let limit = Duration::from_secs(10);
    app.send(AppCommand::WebcamActive(true));
    tokio::time::timeout(limit, webcam.wait_for(|f| f.as_ref().is_some_and(|f| f.seq > 3))).await.expect("Bilder").unwrap();
    app.fake.foreground.store(false, SeqCst);
    tokio::time::timeout(limit, webcam.wait_for(Option::is_none)).await.expect("im Hintergrund aus").unwrap();
    app.fake.foreground.store(true, SeqCst);
    tokio::time::timeout(limit, webcam.wait_for(Option::is_some)).await.expect("wieder an").unwrap();
    app.send(AppCommand::WebcamActive(false));
    tokio::time::timeout(limit, webcam.wait_for(Option::is_none)).await.expect("Reiter verlassen").unwrap();

    app.send(AppCommand::SaveSettings(Settings { webcam_url: "http://127.0.0.1:1/".into(), ..settings(&mock) }));
    app.send(AppCommand::WebcamActive(true));
    app.until("Webcam-Fehler", |s| s.webcam_error.is_some()).await;
    app.send(AppCommand::SaveSettings(settings(&mock)));
    app.until("Fehler weg", |s| s.webcam_error.is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_from_picker() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::connected(&mock).await;
    let path = app.dir.path().join("Würfel 20 mm.gcode");
    std::fs::write(&path, "G28\n".repeat(50_000)).unwrap();
    *app.fake.file.lock().unwrap() = Some(path);
    app.send(AppCommand::PickGcodeUpload { start_print: false });
    app.notice("wurde hochgeladen").await;
    app.until("in der Liste", |s| s.upload.is_none() && s.files.iter().any(|f| f.path == "Würfel 20 mm.gcode" && f.size == 200_000)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn camera_scan_imports_profile_and_closes_camera() {
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    app.send(AppCommand::StartCameraScan);
    let snap = app.until("importiert", |s| !s.profiles.is_empty()).await;
    assert_eq!(snap.scan, ScanState::Idle);
    assert_eq!(snap.settings.wg_profile, snap.profiles[0].name);
    for _ in 0..100 {
        if app.fake.cameras.load(SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(app.fake.cameras.load(SeqCst), 0, "Kamera muss geschlossen sein");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(app.parts.snapshot.borrow().profiles.len(), 1, "nur ein Import je Scan");
    assert!(app.parts.scan_preview.borrow().is_none());

    let name = snap.profiles[0].name.clone();
    app.send(AppCommand::DeleteProfile(name));
    app.until("gelöscht", |s| s.profiles.is_empty() && s.settings.wg_profile.is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn foreign_qr_keeps_scanning_and_denied_permission_fails() {
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    *app.fake.qr.lock().unwrap() = "https://example.org".into();
    app.send(AppCommand::StartCameraScan);
    app.notice("Keine gültige WireGuard-Konfiguration").await;
    assert_eq!(app.parts.snapshot.borrow().scan, ScanState::Scanning);
    app.send(AppCommand::StopCameraScan);
    app.until("beendet", |s| s.scan == ScanState::Idle).await;

    app.fake.permission.store(false, SeqCst);
    app.fake.grants.store(false, SeqCst);
    app.send(AppCommand::StartCameraScan);
    app.until("abgelehnt", |s| matches!(s.scan, ScanState::Failed(_))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wireguard_without_profile_and_bad_image() {
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    app.send(AppCommand::SaveSettings(Settings { mode: ConnectionMode::WireGuard, host: "10.0.0.5".into(), ..Default::default() }));
    app.send(AppCommand::Connect);
    app.notice("zuerst ein Profil").await;
    app.send(AppCommand::PickWgImage);
    app.until("Bildfehler", |s| s.notices.len() >= 2).await;
    app.send(AppCommand::ImportWgText { name: "Zuhause".into(), text: CONF.into() });
    let snap = app.until("importiert", |s| s.profiles.len() == 1).await;
    assert_eq!(snap.profiles[0].endpoint, "127.0.0.1:9");
    app.send(AppCommand::Connect);
    app.until("Tunnel startet", |s| s.tunnel.state != TunnelState::Down).await;

    // Datei aus der Systemauswahl: Name aus dem Dateinamen, Windows-Zeilenenden
    app.send(AppCommand::PickWgFile);
    let snap = app.until("Datei importiert", |s| s.profiles.len() == 2).await;
    assert!(snap.profiles.iter().any(|p| p.name == "WireGuard-Server-1-test"), "{:?}", snap.profiles);
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_printers_in_the_lan() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    // Ohne WLAN: verständliche Meldung statt endloser Suche
    app.send(AppCommand::FindPrinters);
    app.until("kein WLAN", |s| matches!(s.discovery, Discovery::Failed(_))).await;

    *app.fake.lan_hosts.lock().unwrap() = (1..=30).map(|n| std::net::Ipv4Addr::new(127, 0, 0, n)).collect();
    app.send(AppCommand::SaveSettings(Settings { port: mock.addr.port(), ..Default::default() }));
    app.send(AppCommand::FindPrinters);
    let snap = app.until("gefunden", |s| matches!(s.discovery, Discovery::Finished(_))).await;
    let Discovery::Finished(found) = snap.discovery else { unreachable!() };
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].host.as_str(), found[0].name.as_str()), ("127.0.0.1", "simulator"));

    app.send(AppCommand::ClearDiscovery);
    app.until("verworfen", |s| s.discovery == Discovery::Idle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn autoconnect_wireguard_falls_back_to_home_lan_and_switches_mode_on_import() {
    let mock = Mock::local(Options::default()).await;
    let mut app = App::start_in(tempfile::tempdir().unwrap());
    *app.fake.lan_hosts.lock().unwrap() = (1..=10).map(|n| std::net::Ipv4Addr::new(127, 0, 0, n)).collect();
    app.send(AppCommand::SaveSettings(Settings { port: mock.addr.port(), ..Default::default() }));

    // Import eines WG-Profils ohne konfigurierten Drucker schaltet automatisch auf WireGuard-Modus
    app.send(AppCommand::ImportWgText { name: "UniFi".into(), text: CONF.into() });
    let snap = app.until("WG aktiv gewählt", |s| !s.profiles.is_empty()).await;
    assert_eq!(snap.settings.mode, ConnectionMode::WireGuard);

    // WG-Endpoint 127.0.0.1:9 antwortet nicht (wie Router ohne Hairpin-NAT im eigenen WLAN):
    // AutoConnect muss nahtlos den Drucker im lokalen WLAN finden, speichern und verbinden.
    app.send(AppCommand::AutoConnect(ConnectionMode::WireGuard));
    let snap = app.until("über Heim-WLAN verbunden", |s| s.link == LinkState::Connected).await;
    assert_eq!(snap.settings.host, "127.0.0.1");
    assert_eq!(snap.settings.mode, ConnectionMode::WireGuard);
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_language_import_and_persistence() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut app = App::start_in(tempfile::tempdir().unwrap());
        // Leere Datei wird mit Fehlermeldung abgewiesen
        app.send(AppCommand::ImportLanguageText { name: "leer".into(), text: "# nichts\n".into() });
        app.until("Fehler gemeldet", |s| !s.notices.is_empty() && s.custom_lang.is_none()).await;
    }

    let path = dir.path().to_path_buf();
    let mut app = App::start_in(dir);
    app.send(AppCommand::ImportLanguageText {
        name: "es".into(),
        text: "meta.name = Español\nheader.estop = PARADA\ntab.files = Archivos\n".into(),
    });
    let snap = app
        .until("Sprache geladen", |s| s.settings.language == LANG_CUSTOM && s.custom_lang.is_some())
        .await;
    assert_eq!(snap.custom_lang.as_ref().unwrap().name(), "Español");
    assert_eq!(snap.custom_lang.as_ref().unwrap().get("header.estop"), "PARADA");

    // Gespeicherte Dateien direkt über SettingsStore + TranslationStore prüfen
    assert_eq!(wg_config::SettingsStore::new(&path).load().language, LANG_CUSTOM);
    assert_eq!(wg_config::TranslationStore::new(&path).load().unwrap().name, "Español");

    // Entfernen setzt Sprache sauber zurück
    app.send(AppCommand::RemoveCustomLanguage);
    let snap = app.until("Sprache entfernt", |s| s.custom_lang.is_none() && s.settings.language == LANG_DE).await;
    assert_eq!(snap.settings.language, LANG_DE);
    assert!(wg_config::TranslationStore::new(&path).load().is_none());
    // Globale Sprache für nachfolgende/parallele Tests auf Deutsch belassen
    i18n::set_global(i18n::Lang::german().clone());
}
