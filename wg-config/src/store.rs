//! Dauerhafte Speicherung im privaten App-Verzeichnis.

use std::{
    fmt,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use core_types::{Settings, WgProfile};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::conf::{floor_char_boundary, sanitize_profile_name, MAX_NAME_BYTES};

#[derive(Debug)]
pub enum StoreError {
    /// Profil bzw. Datei gibt es nicht
    NotFound,
    /// Name ist nicht mit [`sanitize_profile_name`] bereinigt
    InvalidName,
    /// Datei ist vorhanden, aber unlesbar
    Damaged,
    Io(io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("Eintrag nicht gefunden"),
            Self::InvalidName => f.write_str("Ungültiger Profilname"),
            Self::Damaged => f.write_str("Gespeicherte Datei ist beschädigt"),
            Self::Io(e) => write!(f, "Speicherzugriff fehlgeschlagen: {e}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::NotFound {
            Self::NotFound
        } else {
            Self::Io(e)
        }
    }
}

/// Schreibzugriffe nacheinander, weil alle dieselbe temporäre Datei je Ziel benutzen.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

fn write_lock() -> MutexGuard<'static, ()> {
    WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Eine Datei je Profil unter `<dir>/wireguard/`. Das Verzeichnis entsteht beim ersten Speichern.
#[derive(Clone, Debug)]
pub struct ProfileStore {
    dir: PathBuf,
}

impl ProfileStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self { dir: dir.as_ref().join("wireguard") }
    }

    /// Alle lesbaren Profile, nach Namen sortiert. Beschädigte Dateien werden protokolliert und übergangen.
    pub fn list(&self) -> Vec<WgProfile> {
        let mut profiles: Vec<WgProfile> = self
            .names()
            .into_iter()
            .filter_map(|name| match self.load(&name) {
                Ok(profile) => Some(profile),
                Err(e) => {
                    log::warn!("WireGuard-Profil „{name}“ übergangen: {e}");
                    None
                }
            })
            .collect();
        profiles.sort_by_cached_key(|p| (p.name.to_lowercase(), p.name.clone()));
        profiles
    }

    pub fn load(&self, name: &str) -> Result<WgProfile, StoreError> {
        let mut profile: WgProfile = read_json(&self.path(name)?)?;
        // Der Dateiname ist maßgeblich, sonst ließe sich ein umbenanntes Profil nicht mehr laden oder löschen.
        profile.name = name.to_owned();
        Ok(profile)
    }

    /// Legt das Profil an oder ersetzt das gleichnamige.
    pub fn save(&self, profile: &WgProfile) -> Result<(), StoreError> {
        write_json(&self.path(&profile.name)?, profile)
    }

    /// Löscht auch beschädigte Profile; ein fehlendes Profil ist kein Fehler.
    pub fn delete(&self, name: &str) -> Result<(), StoreError> {
        let path = self.path(name)?;
        let _guard = write_lock();
        remove_if_exists(&temp_path(&path))?;
        remove_if_exists(&path)?;
        Ok(())
    }

    /// Bereinigt `base` und hängt bei Bedarf „ (2)“, „ (3)“ … an, bis der Name frei ist.
    /// Groß-/Kleinschreibung zählt nicht als Unterschied; auch beschädigte Profile belegen ihren Namen.
    pub fn unique_name(&self, base: &str) -> String {
        let base = sanitize_profile_name(base);
        let taken: Vec<String> = self.names().iter().map(|n| n.to_lowercase()).collect();
        let mut candidate = base.clone();
        let mut number = 2u32;
        while taken.contains(&candidate.to_lowercase()) {
            let suffix = format!(" ({number})");
            let stem = base[..floor_char_boundary(&base, MAX_NAME_BYTES - suffix.len())].trim_end();
            candidate = format!("{stem}{suffix}");
            number += 1;
        }
        candidate
    }

    fn path(&self, name: &str) -> Result<PathBuf, StoreError> {
        if name.is_empty() || sanitize_profile_name(name) != name {
            return Err(StoreError::InvalidName);
        }
        Ok(self.dir.join(format!("{}.json", encode_name(name))))
    }

    fn names(&self) -> Vec<String> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    log::warn!("Profilverzeichnis nicht lesbar: {e}");
                }
                return Vec::new();
            }
        };
        entries
            .filter_map(|entry| entry.map_err(|e| log::warn!("Profilverzeichnis nicht lesbar: {e}")).ok())
            .filter_map(|entry| decode_name(entry.file_name().to_str()?.strip_suffix(".json")?))
            .collect()
    }
}

/// Einstellungen unter `<dir>/config/settings.json`. Das Verzeichnis entsteht beim ersten Speichern.
#[derive(Clone, Debug)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self { path: dir.as_ref().join("config").join("settings.json") }
    }

    /// Einstellungen wurden schon einmal gespeichert.
    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// Gespeicherte Einstellungen; bei fehlender oder beschädigter Datei die Vorgaben.
    pub fn load(&self) -> Settings {
        self.try_load().unwrap_or_else(|e| {
            log::error!("Einstellungen nicht lesbar, Vorgaben werden benutzt: {e}");
            Settings::default()
        })
    }

    /// Wie [`load`](Self::load), meldet eine unlesbare Datei aber als Fehler. Fehlt sie, gelten die Vorgaben.
    pub fn try_load(&self) -> Result<Settings, StoreError> {
        match read_json(&self.path) {
            Err(StoreError::NotFound) => Ok(Settings::default()),
            other => other,
        }
    }

    pub fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        write_json(&self.path, settings)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTranslation {
    pub name: String,
    pub text: String,
}

/// Eigene Sprachdatei unter `<dir>/config/custom_lang.json`.
#[derive(Clone, Debug)]
pub struct TranslationStore {
    path: PathBuf,
}

impl TranslationStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self { path: dir.as_ref().join("config").join("custom_lang.json") }
    }

    pub fn load(&self) -> Option<StoredTranslation> {
        match read_json(&self.path) {
            Ok(v) => Some(v),
            Err(StoreError::NotFound) => None,
            Err(e) => {
                log::warn!("Eigene Sprachdatei nicht lesbar: {e}");
                None
            }
        }
    }

    pub fn save(&self, translation: &StoredTranslation) -> Result<(), StoreError> {
        write_json(&self.path, translation)
    }

    pub fn delete(&self) -> Result<(), StoreError> {
        let _guard = write_lock();
        remove_if_exists(&temp_path(&self.path))?;
        remove_if_exists(&self.path)?;
        Ok(())
    }
}

/// Umkehrbare Prozentkodierung: zwei Namen können nie auf dieselbe Datei zeigen,
/// und es bleiben nur Zeichen übrig, mit denen kein Pfad gebildet werden kann.
fn encode_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `None` bei fremden Dateien, die nicht von [`encode_name`] stammen.
fn decode_name(encoded: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut rest = encoded.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'%' {
            bytes.push(u8::from_str_radix(std::str::from_utf8(tail.get(..2)?).ok()?, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(b);
            rest = tail;
        }
    }
    let name = String::from_utf8(bytes).ok()?;
    (encode_name(&name) == encoded && sanitize_profile_name(&name) == name).then_some(name)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, StoreError> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| {
        // Ohne den serde-Text: der kann Werte und damit Schlüssel enthalten.
        log::warn!("JSON-Fehler ({:?}) in Zeile {}, Spalte {}", e.classify(), e.line(), e.column());
        StoreError::Damaged
    })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), StoreError> {
    let json = serde_json::to_vec_pretty(value).map_err(|e| StoreError::Io(e.into()))?;
    write_atomic(path, &json).map_err(StoreError::Io)
}

/// Entweder bleibt die alte Datei oder die neue ist vollständig da, auch bei Absturz oder leerem Akku.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let _guard = write_lock();
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))?;

    let temp = temp_path(path);
    // Rest eines früheren Abbruchs; create_new garantiert danach die Rechte 0600.
    remove_if_exists(&temp)?;
    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        // Erst damit übersteht auch die Umbenennung einen Stromausfall.
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        if let Err(e) = remove_if_exists(&temp) {
            log::warn!("Temporäre Datei nicht entfernt: {e}");
        }
    }
    result
}

fn temp_path(path: &Path) -> PathBuf {
    path.with_extension("tmp")
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_types::{WgKey, WgPeer};

    fn profile(name: &str) -> WgProfile {
        WgProfile {
            name: name.into(),
            private_key: WgKey([1; 32]),
            addresses: vec!["10.0.0.2/32".parse().unwrap()],
            dns: vec![],
            mtu: None,
            peers: vec![WgPeer {
                public_key: WgKey([2; 32]),
                preshared_key: Some(WgKey([3; 32])),
                endpoint: Some("[::1]:5".into()),
                allowed_ips: vec!["0.0.0.0/0".parse().unwrap()],
                persistent_keepalive: None,
            }],
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn profiles_roundtrip_permissions_and_damage() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(tmp.path().join("gibt/es/noch/nicht"));
        assert!(store.list().is_empty());
        assert!(!tmp.path().join("gibt").exists());
        assert!(matches!(store.load("x"), Err(StoreError::NotFound)));

        // Verschiedene Namen, die eine naive Ersetzung zusammenwerfen würde
        let names = ["Büro", "B_ro", "B%C3%BCro", "Haus 🏠", "a-b", "A-B", "a b", "wg.0", "CON"];
        for n in names {
            store.save(&profile(n)).unwrap();
        }
        let listed = store.list();
        assert_eq!(listed.len(), names.len());
        for n in names {
            assert_eq!(store.load(n).unwrap(), profile(n));
            assert!(listed.contains(&profile(n)));
        }
        assert_eq!(mode(&store.dir), 0o700);
        for entry in fs::read_dir(&store.dir).unwrap() {
            let path = entry.unwrap().path();
            assert_eq!(mode(&path), 0o600);
            assert_eq!(path.extension().unwrap(), "json");
        }

        fs::write(store.path("CON").unwrap(), b"{\"name\": \"CON\", \"private_key\":").unwrap();
        fs::write(store.dir.join("fremd.datei.json"), b"{}").unwrap();
        fs::write(store.dir.join("%zz.json"), b"{}").unwrap();
        assert_eq!(store.list().len(), names.len() - 1);
        assert!(matches!(store.load("CON"), Err(StoreError::Damaged)));
        assert_eq!(store.unique_name("con"), "con (2)");
        store.save(&profile("CON")).unwrap();
        assert_eq!(store.list().len(), names.len());

        store.delete("CON").unwrap();
        store.delete("CON").unwrap();
        assert!(matches!(store.load("CON"), Err(StoreError::NotFound)));
    }

    #[test]
    fn no_path_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(tmp.path());
        for bad in ["", "../x", "a/b", "/etc/passwd", "..", "a\0b", " x", &"n".repeat(81)] {
            assert!(matches!(store.save(&profile(bad)), Err(StoreError::InvalidName)), "{bad:?}");
            assert!(matches!(store.delete(bad), Err(StoreError::InvalidName)));
        }
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn unique_names_also_at_maximum_length() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(tmp.path());
        for base in ["wg0.conf".to_owned(), "🏠".repeat(40)] {
            for _ in 0..12 {
                let name = store.unique_name(&base);
                assert!(store.load(&name).is_err());
                store.save(&profile(&name)).unwrap();
            }
        }
        assert_eq!(store.list().len(), 24);
        assert!(store.load("wg0 (12)").is_ok());
    }

    #[test]
    fn interrupted_write_leaves_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(tmp.path());
        store.save(&profile("a")).unwrap();
        let temp = temp_path(&store.path("a").unwrap());
        fs::write(&temp, b"halb").unwrap();
        assert_eq!(store.list(), [profile("a")]);
        store.save(&profile("a")).unwrap();
        assert!(!temp.exists());
        assert_eq!(mode(&store.path("a").unwrap()), 0o600);
    }

    #[test]
    fn settings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(tmp.path());
        assert!(!store.exists());
        assert_eq!(store.load(), Settings::default());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);

        let s = Settings { host: "drucker.local".into(), api_key: "geheim".into(), port: 80, ..Settings::default() };
        store.save(&s).unwrap();
        assert!(store.exists());
        assert_eq!(store.load(), s);
        assert_eq!(mode(&store.path), 0o600);

        // Ältere Datei ohne neue Felder
        fs::write(&store.path, br#"{"host":"x"}"#).unwrap();
        assert_eq!(store.load(), Settings { host: "x".into(), ..Settings::default() });

        fs::write(&store.path, b"kaputt").unwrap();
        assert!(matches!(store.try_load(), Err(StoreError::Damaged)));
        assert_eq!(store.load(), Settings::default());

        let tstore = TranslationStore::new(tmp.path());
        assert_eq!(tstore.load(), None);
        let tr = StoredTranslation { name: "Français".into(), text: "tab.files = Fichiers\n".into() };
        tstore.save(&tr).unwrap();
        assert_eq!(tstore.load(), Some(tr));
        tstore.delete().unwrap();
        assert_eq!(tstore.load(), None);
    }
}
