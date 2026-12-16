//! Systemauswahl für Bilder und G-Code-Dateien über `robius-file-picker`.
//!
//! Aufrufbedingungen (aus dem Quelltext von robius-file-picker 0.3.1):
//! - `ndk-context` muss gesetzt sein; `android-activity` erledigt das vor `android_main`. Die Activity muss
//!   im Vordergrund sein, denn die Auswahl öffnet sich erst in deren `onResume`.
//! - Der Aufruf ist von jedem Thread erlaubt, wartet aber, bis der Java-UI-Thread die Auswahl angelegt hat.
//!   Dieser wiederum wartet bei Lifecycle-Ereignissen auf `android_main`. Damit sich beide nicht gegenseitig
//!   blockieren, läuft der Aufruf hier immer auf einem eigenen Thread; `pick_*` kehrt sofort zurück.
//! - Der Rückruf kommt auf einem Hintergrund-Thread und darf blockieren.
//! - Er kommt höchstens einmal. Beendet Android den App-Prozess während der Auswahl, kommt er nie;
//!   der Aufrufer darf also keinen Zustand davon abhängig machen, der sich sonst nicht zurücksetzen lässt.

use std::{
    fs::File,
    io::Read,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

use robius_file_picker::{Error, FileDialog, LocalFile, PickedFile, StartLocation};

pub const MAX_IMAGE_BYTES: u64 = 40 * 1024 * 1024;

/// Von Moonraker angenommene Endungen.
pub const GCODE_EXTENSIONS: [&str; 5] = ["gcode", "g", "gco", "ufp", "nc"];

/// Endungen für WireGuard-Konfigurationen; manche Oberflächen bieten sie als Textdatei an.
pub const CONF_EXTENSIONS: [&str; 2] = ["conf", "txt"];
/// Echte Konfigurationen haben wenige hundert Byte.
pub const MAX_CONF_BYTES: u64 = 64 * 1024;

/// Endungen für benutzerdefinierte Sprachdateien.
pub const LANG_EXTENSIONS: [&str; 4] = ["lang", "txt", "ini", "toml"];
pub const MAX_LANG_BYTES: u64 = 256 * 1024;

/// Gewählte WireGuard-Konfigurationsdatei
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedConf {
    /// Dateiname ohne Endung, als Vorschlag für den Profilnamen
    pub name: String,
    pub text: String,
}

/// Gewählte Sprachdatei
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedLang {
    /// Dateiname ohne Endung, als Fallback für den Sprachnamen
    pub name: String,
    pub text: String,
}

const TEMP_DIR_PREFIX: &str = "robius-file-picker-";

/// Gewählte G-Code-Datei. Auf Android ist `path` eine temporäre Kopie im Cache der App,
/// die gelöscht wird, sobald der letzte Klon dieses Werts verworfen ist.
#[derive(Clone, Debug)]
pub struct PickedGcode {
    pub path: PathBuf,
    /// Echter Dateiname laut System, ohne Pfadanteile
    pub file_name: String,
    /// Größe in Byte
    pub size: u64,
    _copy: Option<LocalFile>,
}

impl PickedGcode {
    /// Für bereits lokal vorhandene Dateien; diese werden beim Verwerfen nicht gelöscht.
    pub fn from_path(path: impl Into<PathBuf>) -> Result<Self, String> {
        let path = path.into();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Der Dateiname ist nicht lesbar")?
            .to_owned();
        check_gcode_name(&file_name)?;
        let size = file_size(&path)?;
        Ok(Self { path, file_name, size, _copy: None })
    }

    /// Verweis für Schnittstellen, die nur Pfad und Name brauchen. `self` muss so lange leben wie dessen Nutzung.
    pub fn as_picked_file(&self) -> core_types::PickedFile {
        core_types::PickedFile { path: self.path.clone(), file_name: self.file_name.clone() }
    }
}

/// Öffnet die Bildauswahl und liefert den Inhalt der gewählten Datei, `None` bei Abbruch.
pub fn pick_qr_image(cb: impl FnOnce(Result<Option<Vec<u8>>, String>) + Send + 'static) {
    launch(|dialog, done| dialog.pick_image(done), FileDialog::new(), read_image, cb);
}

/// Öffnet die Dateiauswahl für eine WireGuard-Konfigurationsdatei, `None` bei Abbruch.
pub fn pick_conf_file(cb: impl FnOnce(Result<Option<PickedConf>, String>) + Send + 'static) {
    let dialog = FileDialog::new().set_start_location(StartLocation::Downloads);
    // Wie bei G-Code: Android kennt für .conf keinen eigenen MIME-Typ, geprüft wird nach der Auswahl.
    #[cfg(not(target_os = "android"))]
    let dialog = dialog.add_filter("WireGuard", &CONF_EXTENSIONS);
    launch(|dialog, done| dialog.pick_file(done), dialog, read_conf, cb);
}

/// Öffnet die Dateiauswahl für eine benutzerdefinierte Sprachdatei, `None` bei Abbruch.
pub fn pick_lang_file(cb: impl FnOnce(Result<Option<PickedLang>, String>) + Send + 'static) {
    let dialog = FileDialog::new().set_start_location(StartLocation::Downloads);
    #[cfg(not(target_os = "android"))]
    let dialog = dialog.add_filter("Translation", &LANG_EXTENSIONS);
    launch(|dialog, done| dialog.pick_file(done), dialog, read_lang, cb);
}

/// Öffnet die Dateiauswahl für G-Code, `None` bei Abbruch.
pub fn pick_gcode_file(cb: impl FnOnce(Result<Option<PickedGcode>, String>) + Send + 'static) {
    let dialog = FileDialog::new().set_start_location(StartLocation::Downloads);
    // Android filtert nach MIME-Typ. Für G-Code gibt es keinen, jeder Filter würde die Dateien ausgrauen;
    // die Endung wird deshalb erst nach der Auswahl geprüft.
    #[cfg(not(target_os = "android"))]
    let dialog = dialog.add_filter("G-Code", &GCODE_EXTENSIONS);
    launch(|dialog, done| dialog.pick_file(done), dialog, take_gcode, cb);
}

type Done = Box<dyn FnOnce(robius_file_picker::Result<Option<PickedFile>>) + Send>;

fn launch<T: Send + 'static>(
    open: impl FnOnce(FileDialog, Done) -> robius_file_picker::Result<()> + Send + 'static,
    dialog: FileDialog,
    convert: fn(PickedFile) -> Result<T, String>,
    cb: impl FnOnce(Result<Option<T>, String>) + Send + 'static,
) {
    // Bei einem Startfehler verwirft die Bibliothek den Rückruf; das Fach erlaubt, ihn dann selbst zu rufen.
    let slot = Arc::new(Mutex::new(Some(cb)));
    let finish = {
        let slot = slot.clone();
        move |result| {
            let cb = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = cb {
                cb(result);
            }
        }
    };
    let finish_thread = finish.clone();
    let spawned = std::thread::Builder::new().name("dateiauswahl".into()).spawn(move || {
        let on_done = finish_thread.clone();
        let done: Done = Box::new(move |result| {
            let result = match result {
                Ok(None) => Ok(None),
                Ok(Some(file)) => catch_unwind(AssertUnwindSafe(|| convert(file)))
                    .unwrap_or_else(|_| Err("Die gewählte Datei konnte nicht gelesen werden".to_owned()))
                    .map(Some),
                Err(e) => Err(describe(&e)),
            };
            on_done(result);
        });
        // ndk-context bricht mit einer Panik ab, wenn es nicht gesetzt ist.
        let opened = catch_unwind(AssertUnwindSafe(|| open(dialog, done)));
        #[cfg(target_os = "android")]
        clear_java_exception();
        match opened {
            Ok(Ok(())) => {}
            Ok(Err(e)) => finish_thread(Err(describe(&e))),
            Err(_) => finish_thread(Err("Die Dateiauswahl ist nicht verfügbar".to_owned())),
        }
    });
    if let Err(e) = spawned {
        finish(Err(format!("Die Dateiauswahl konnte nicht gestartet werden: {e}")));
    }
}

/// Die Bibliothek lässt eine Java-Ausnahme am Thread stehen. Endet er damit, beendet Android die ganze App.
#[cfg(target_os = "android")]
fn clear_java_exception() {
    let Ok(context) = catch_unwind(ndk_context::android_context) else { return };
    // SAFETY: ndk-context hält die JavaVM des Prozesses; sie lebt bis zum Prozessende.
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) };
    // Schlägt fehl, wenn der Thread nicht mit der VM verbunden ist; dann kann auch keine Ausnahme anstehen.
    // Bewusst ohne neuen Rahmen: bei anstehender Ausnahme sind nur wenige JNI-Aufrufe erlaubt.
    let _ = vm.with_top_local_frame(|env| -> jni::errors::Result<()> {
        if env.exception_check() {
            env.exception_describe();
            env.exception_clear();
        }
        Ok(())
    });
}

fn describe(e: &Error) -> String {
    log::warn!("Dateiauswahl: {e}");
    match e {
        // Dieselbe Meldung liefert die Bibliothek, wenn die Activity gerade beendet wird.
        Error::AlreadyOpen => "Es ist bereits eine Dateiauswahl geöffnet".to_owned(),
        Error::Unsupported => "Auf diesem Gerät gibt es keine passende Dateiauswahl".to_owned(),
        Error::Io(e) => format!("Die gewählte Datei konnte nicht gelesen werden: {e}"),
        Error::InvalidFileName => "Der Dateiname ist ungültig".to_owned(),
        _ => "Die Dateiauswahl ist fehlgeschlagen".to_owned(),
    }
}

fn read_image(file: PickedFile) -> Result<Vec<u8>, String> {
    let too_large = || format!("Das Bild ist größer als {} MB", MAX_IMAGE_BYTES / 1024 / 1024);
    if file.size().is_some_and(|s| s > MAX_IMAGE_BYTES) {
        return Err(too_large());
    }
    let local = to_local(file)?;
    let error = |e| format!("Das Bild konnte nicht gelesen werden: {e}");
    let mut bytes = Vec::new();
    // Die Größenangabe des Anbieters ist nicht verlässlich.
    File::open(local.path())
        .and_then(|f| f.take(MAX_IMAGE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(error)?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn read_conf(file: PickedFile) -> Result<PickedConf, String> {
    let file_name = shown_name(&file);
    let too_large = || format!("„{file_name}“ ist zu groß für eine WireGuard-Konfiguration");
    // Vor dem Kopieren prüfen, wie bei G-Code.
    let ext = Path::new(&file_name).extension().and_then(|e| e.to_str()).unwrap_or_default();
    if !is_plain_file_name(&file_name) || !CONF_EXTENSIONS.iter().any(|c| c.eq_ignore_ascii_case(ext)) {
        return Err(format!("„{file_name}“ ist keine WireGuard-Konfigurationsdatei (.conf)"));
    }
    if file.size().is_some_and(|s| s > MAX_CONF_BYTES) {
        return Err(too_large());
    }
    let local = to_local(file)?;
    let mut bytes = Vec::new();
    // Die Größenangabe des Anbieters ist nicht verlässlich.
    File::open(local.path())
        .and_then(|f| f.take(MAX_CONF_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Die Datei konnte nicht gelesen werden: {e}"))?;
    if bytes.len() as u64 > MAX_CONF_BYTES {
        return Err(too_large());
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("„{file_name}“ ist keine Textdatei"))?;
    let name = Path::new(&file_name).file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
    Ok(PickedConf { name, text: text.trim_start_matches('\u{feff}').to_owned() })
}

fn read_lang(file: PickedFile) -> Result<PickedLang, String> {
    let file_name = shown_name(&file);
    let too_large = || format!("„{file_name}“ ist zu groß für eine Sprachdatei");
    let ext = Path::new(&file_name).extension().and_then(|e| e.to_str()).unwrap_or_default();
    if !is_plain_file_name(&file_name) || !LANG_EXTENSIONS.iter().any(|c| c.eq_ignore_ascii_case(ext)) {
        return Err(format!("„{file_name}“ ist keine Sprachdatei (.lang, .txt, .ini, .toml)"));
    }
    if file.size().is_some_and(|s| s > MAX_LANG_BYTES) {
        return Err(too_large());
    }
    let local = to_local(file)?;
    let mut bytes = Vec::new();
    File::open(local.path())
        .and_then(|f| f.take(MAX_LANG_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Die Datei konnte nicht gelesen werden: {e}"))?;
    if bytes.len() as u64 > MAX_LANG_BYTES {
        return Err(too_large());
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("„{file_name}“ ist keine UTF-8-Textdatei"))?;
    let name = Path::new(&file_name).file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_owned();
    Ok(PickedLang { name, text: text.trim_start_matches('\u{feff}').to_owned() })
}

/// Dateiname, wie ihn das System anzeigt, ohne Pfadanteile.
fn shown_name(file: &PickedFile) -> String {
    match file.display_name() {
        Some(name) => name.to_owned(),
        // Letzter Teil einer content://-URI, z. B. `primary%3ADownload%2Fteil.gcode`
        None => {
            let raw = percent_decode(file.file_name().unwrap_or_default());
            raw.rsplit(['/', ':']).next().unwrap_or_default().to_owned()
        }
    }
}

fn take_gcode(file: PickedFile) -> Result<PickedGcode, String> {
    let file_name = shown_name(&file);
    // Vor dem Kopieren prüfen: die falsche Datei könnte mehrere Gigabyte groß sein.
    check_gcode_name(&file_name)?;
    let local = to_local(file)?;
    let path = local.path().to_owned();
    let size = file_size(&path)?;
    Ok(PickedGcode { path, file_name, size, _copy: Some(local) })
}

fn check_gcode_name(name: &str) -> Result<(), String> {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default();
    if !is_plain_file_name(name) || !GCODE_EXTENSIONS.iter().any(|g| g.eq_ignore_ascii_case(ext)) {
        return Err(format!("„{name}“ ist keine G-Code-Datei (.gcode, .g, .gco, .ufp, .nc)"));
    }
    Ok(())
}

fn is_plain_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None))
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

fn file_size(path: &Path) -> Result<u64, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Die Datei konnte nicht gelesen werden: {e}"))?;
    if !meta.is_file() {
        return Err("Das ist keine Datei".to_owned());
    }
    Ok(meta.len())
}

fn to_local(file: PickedFile) -> Result<LocalFile, String> {
    // Die Bibliothek hängt den gemeldeten Namen ungeprüft an das Cache-Verzeichnis an. Ein fremder
    // Dateianbieter könnte mit `../` sonst beliebige Dateien der App überschreiben.
    if file.uri().is_some() && !file.file_name().is_some_and(is_plain_file_name) {
        return Err("Der Dateiname ist ungültig".to_owned());
    }
    let local = file.into_local_file().map_err(|e| describe(&e))?;
    if local.is_temporary() {
        remove_stale_copies(local.path());
    }
    Ok(local)
}

/// Entfernt Kopien früherer App-Prozesse. Wird die App während eines Uploads beendet,
/// bliebe sonst eine möglicherweise sehr große Datei liegen.
fn remove_stale_copies(current: &Path) {
    let own = format!("{TEMP_DIR_PREFIX}{}-", std::process::id());
    let Some(cache) = current.parent().and_then(Path::parent) else { return };
    let Ok(entries) = std::fs::read_dir(cache) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(TEMP_DIR_PREFIX) && !name.starts_with(&own) {
            if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                log::warn!("Alte temporäre Kopie nicht entfernt: {e}");
            }
        }
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn gcode_names() {
        for ok in ["a.gcode", "Teil Ä (1).GCODE", "x.g", "x.GCO", "x.ufp", "a.b.nc"] {
            assert!(check_gcode_name(ok).is_ok(), "{ok}");
        }
        for bad in ["a.gcode.txt", "gcode", ".gcode", "a.stl", "../a.gcode", "/a.gcode", "a/b.gcode", "a\\b.gcode", "", "a\0.gcode"] {
            assert!(check_gcode_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(percent_decode("primary%3ADownload%2F%C3%84.gcode%"), "primary:Download/Ä.gcode%");
    }

    #[test]
    fn existing_file_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("teil.gcode");
        std::fs::write(&path, b"G28\n").unwrap();
        let picked = PickedGcode::from_path(&path).unwrap();
        assert_eq!((picked.size, picked.file_name.as_str()), (4, "teil.gcode"));
        assert_eq!(picked.as_picked_file().path, path);
        drop(picked);
        assert!(path.exists());
        assert!(PickedGcode::from_path(dir.path().join("fehlt.gcode")).is_err());
    }

    #[test]
    fn stale_copies() {
        let cache = tempfile::tempdir().unwrap();
        let make = |name: String| {
            let dir = cache.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("a.gcode"), b"x").unwrap();
            dir
        };
        let own = make(format!("{TEMP_DIR_PREFIX}{}-1", std::process::id()));
        let running = make(format!("{TEMP_DIR_PREFIX}{}-2", std::process::id()));
        let old = make(format!("{TEMP_DIR_PREFIX}{}-3", std::process::id() + 1));
        let foreign = make("etwas-anderes".into());
        remove_stale_copies(&own.join("a.gcode"));
        assert!(own.exists() && running.exists() && foreign.exists() && !old.exists());
    }

    fn run(open: impl FnOnce(FileDialog, Done) -> robius_file_picker::Result<()> + Send + 'static) -> Result<Option<u8>, String> {
        let (tx, rx) = mpsc::channel();
        launch(open, FileDialog::new(), |_| Ok(1), move |r| tx.send(r).unwrap());
        let result = rx.recv().unwrap();
        // Genau ein Rückruf: danach ist der Sender weg.
        assert!(rx.recv().is_err());
        result
    }

    #[test]
    fn callback_in_every_outcome() {
        assert_eq!(run(|_, done| { done(Ok(None)); Ok(()) }), Ok(None));
        assert!(run(|_, done| { done(Err(Error::Unknown)); Ok(()) }).is_err());
        assert!(run(|_, _| Err(Error::AlreadyOpen)).unwrap_err().contains("bereits"));
        assert!(run(|_, _| panic!("kein Kontext (erwartete Panik)")).is_err());
    }
}
