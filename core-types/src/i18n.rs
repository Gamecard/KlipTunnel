//! Mehrsprachigkeit und benutzerdefinierte Sprachdateien (`.lang` / `.txt`).
//!
//! Format einer Sprachdatei:
//! - Eine Zuordnung je Zeile: `schluessel = Übersetzter Text`
//! - Leerzeilen, Kommentare (`# …`, `; …`) und Abschnittszeilen (`[…]`) werden ignoriert.
//! - Optionale Anführungszeichen um den Wert werden entfernt; `\n` erzeugt einen Zeilenumbruch.
//! - Platzhalter `{0}`, `{1}`, … werden in einem Durchgang eingesetzt.
//! - Fehlende Einträge einer eigenen Sprachdatei fallen automatisch auf Englisch bzw. Deutsch zurück.

use std::{
    cell::RefCell,
    collections::HashMap,
    fmt,
    sync::{Arc, OnceLock, RwLock},
};

/// Versionsnummer der App aus dem Cargo-Workspace.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub const LANG_DE: &str = "de";
pub const LANG_EN: &str = "en";
pub const LANG_CUSTOM: &str = "custom";

/// Mitgelieferte deutsche Vorlage (vollständiger Kommentarkopf + alle Schlüssel).
pub const DE_TEMPLATE: &str = include_str!("../../translations/de.lang");
/// Mitgelieferte englische Vorlage (vollständiger Kommentarkopf + alle Schlüssel).
pub const EN_TEMPLATE: &str = include_str!("../../translations/en.lang");

#[derive(Clone, Debug)]
pub struct Lang {
    code: String,
    name: String,
    entries: HashMap<String, String>,
    fallback: Option<Arc<Lang>>,
}

impl PartialEq for Lang {
    fn eq(&self, other: &Self) -> bool {
        self.code == other.code && self.name == other.name && self.entries == other.entries
    }
}

impl Eq for Lang {}

impl Lang {
    /// Eingebaute deutsche Sprache.
    pub fn german() -> &'static Arc<Lang> {
        static DE: OnceLock<Arc<Lang>> = OnceLock::new();
        DE.get_or_init(|| {
            let entries = parse_entries(DE_TEMPLATE);
            let name = entries.get("meta.name").cloned().unwrap_or_else(|| "Deutsch".to_owned());
            Arc::new(Self { code: LANG_DE.to_owned(), name, entries, fallback: None })
        })
    }

    /// Eingebaute englische Sprache (mit Deutsch als Sicherheits-Fallback).
    pub fn english() -> &'static Arc<Lang> {
        static EN: OnceLock<Arc<Lang>> = OnceLock::new();
        EN.get_or_init(|| {
            let entries = parse_entries(EN_TEMPLATE);
            let name = entries.get("meta.name").cloned().unwrap_or_else(|| "English".to_owned());
            Arc::new(Self {
                code: LANG_EN.to_owned(),
                name,
                entries,
                fallback: Some(Self::german().clone()),
            })
        })
    }

    /// Wählt die passende Sprache anhand des gespeicherten Codes (`"de"`, `"en"`, `"custom"`).
    pub fn resolve(code: &str, custom: Option<&Arc<Lang>>) -> Arc<Lang> {
        match code {
            LANG_EN => Self::english().clone(),
            LANG_CUSTOM => custom.cloned().unwrap_or_else(|| Self::english().clone()),
            _ => Self::german().clone(),
        }
    }

    /// Liest eine benutzerdefinierte Sprachdatei.
    ///
    /// Liefert den fertigen Katalog und die Anzahl übersetzter Einträge (ohne `meta.*`)
    /// oder `None`, wenn keine gültigen Schlüssel-Wert-Paare enthalten sind.
    pub fn parse_custom(fallback_name: &str, text: &str) -> Option<(Arc<Lang>, usize)> {
        let entries = parse_entries(text);
        let count = entries.keys().filter(|k| !k.starts_with("meta.")).count();
        if count == 0 {
            return None;
        }
        let name = entries
            .get("meta.name")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let trimmed = fallback_name.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            })
            .unwrap_or("Custom")
            .to_owned();
        let lang = Arc::new(Self {
            code: LANG_CUSTOM.to_owned(),
            name,
            entries,
            fallback: Some(Self::english().clone()),
        });
        Some((lang, count))
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Anzahl der definierten Übersetzungsschlüssel ohne `meta.*`.
    pub fn entry_count(&self) -> usize {
        self.entries.keys().filter(|k| !k.starts_with("meta.")).count()
    }

    /// Liefert den übersetzten Text zum Schlüssel oder fällt auf die Basissprache zurück.
    pub fn get<'a>(&'a self, key: &'a str) -> &'a str {
        if let Some(v) = self.entries.get(key) {
            return v;
        }
        if let Some(fb) = &self.fallback {
            return fb.get(key);
        }
        key
    }

    /// Dezimaltrennzeichen der Sprache (`,` für Deutsch, `.` für Englisch).
    pub fn decimal_sep(&self) -> char {
        match self.get("meta.decimal_sep").chars().next() {
            Some('.') => '.',
            _ => ',',
        }
    }

    /// Ersetzt `{0}`, `{1}`, … im Text zu `key` in einem einzigen Durchgang.
    pub fn format(&self, key: &str, args: &[&dyn fmt::Display]) -> String {
        format_template(self.get(key), args)
    }
}

fn parse_entries(text: &str) -> HashMap<String, String> {
    let text = text.trim_start_matches('\u{feff}').trim_end_matches('\0');
    let mut map = HashMap::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            continue;
        }
        let val = unquote_and_unescape(val.trim());
        if !val.is_empty() {
            map.insert(key.to_owned(), val);
        }
    }
    map
}

fn unquote_and_unescape(s: &str) -> String {
    let inner = if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => {}
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn format_template(template: &str, args: &[&dyn fmt::Display]) -> String {
    let mut out = String::with_capacity(template.len() + args.len() * 8);
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel_end) = template[i + 1..].find('}') {
                let end = i + 1 + rel_end;
                let inside = &template[i + 1..end];
                if !inside.is_empty() && inside.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(idx) = inside.parse::<usize>() {
                        if let Some(arg) = args.get(idx) {
                            use fmt::Write as _;
                            let _ = write!(out, "{arg}");
                            i = end + 1;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = template[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

thread_local! {
    static THREAD_LANG: RefCell<Option<Arc<Lang>>> = const { RefCell::new(None) };
}

static GLOBAL_LANG: RwLock<Option<Arc<Lang>>> = RwLock::new(None);

/// Aktive Sprache (Thread-Scope der Oberfläche hat Vorrang vor der globalen Engine-Sprache; Vorgabe: Deutsch).
pub fn current() -> Arc<Lang> {
    if let Some(l) = THREAD_LANG.with(|cell| cell.borrow().clone()) {
        return l;
    }
    if let Some(l) = GLOBAL_LANG.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return l;
    }
    Lang::german().clone()
}

/// Setzt die globale Sprache für Hintergrund-Tasks der Engine.
pub fn set_global(lang: Arc<Lang>) {
    *GLOBAL_LANG.write().unwrap_or_else(|e| e.into_inner()) = Some(lang);
}

/// Führt `f` mit einer festen Sprache auf dem aktuellen Thread aus (100 % isoliert für parallele Tests und UI-Frames).
pub fn scope<R>(lang: &Arc<Lang>, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<Arc<Lang>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD_LANG.with(|cell| *cell.borrow_mut() = prev);
        }
    }
    let prev = THREAD_LANG.with(|cell| cell.borrow_mut().replace(lang.clone()));
    let _guard = Guard(prev);
    f()
}

/// Übersetzt einen Schlüssel ohne Platzhalter in einen `String`.
pub fn tr(key: &str) -> String {
    current().get(key).to_owned()
}

/// Übersetzt einen Schlüssel mit positionalen Platzhaltern `{0}`, `{1}`, …
pub fn tr_args(key: &str, args: &[&dyn fmt::Display]) -> String {
    current().format(key, args)
}

/// Kurzform für [`tr`] und [`tr_args`]: `tr!("schluessel")` oder `tr!("schluessel", wert1, wert2)`.
#[macro_export]
macro_rules! tr {
    ($key:expr) => {
        $crate::i18n::tr($key)
    };
    ($key:expr, $($arg:expr),+ $(,)?) => {
        $crate::i18n::tr_args($key, &[$(&$arg),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<usize> {
        let mut set = BTreeSet::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            rest = &rest[open + 1..];
            if let Some(close) = rest.find('}') {
                let token = &rest[..close];
                if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(n) = token.parse::<usize>() {
                        set.insert(n);
                    }
                }
                rest = &rest[close + 1..];
            } else {
                break;
            }
        }
        set
    }

    #[test]
    fn de_and_en_have_identical_keys_and_placeholders() {
        let de = Lang::german();
        let en = Lang::english();
        let de_keys: BTreeSet<&String> = de.entries.keys().collect();
        let en_keys: BTreeSet<&String> = en.entries.keys().collect();
        let only_de: Vec<_> = de_keys.difference(&en_keys).collect();
        let only_en: Vec<_> = en_keys.difference(&de_keys).collect();
        assert!(only_de.is_empty(), "Fehlt in en.lang: {only_de:?}");
        assert!(only_en.is_empty(), "Fehlt in de.lang: {only_en:?}");
        assert!(de.entry_count() > 200);

        for (key, de_val) in &de.entries {
            let en_val = &en.entries[key];
            assert!(!de_val.is_empty() && !en_val.is_empty(), "Leerer Wert bei {key}");
            assert_eq!(
                placeholders(de_val),
                placeholders(en_val),
                "Abweichende Platzhalter bei {key}: DE={de_val:?} vs EN={en_val:?}"
            );
        }
    }

    #[test]
    fn custom_language_parsing_and_fallback() {
        assert!(Lang::parse_custom("leer", "# nur Kommentar\n\n[Section]\n").is_none());
        let src = "\u{feff}# Eigene Übersetzung\n[UI]\nmeta.name = \"Français\"\ntab.files = Fichiers\njob.start_body = \"{0}\\n\\nLit libre ?\"\n";
        let (custom, count) = Lang::parse_custom("fr", src).unwrap();
        assert_eq!(count, 2);
        assert_eq!(custom.name(), "Français");
        assert_eq!(custom.get("tab.files"), "Fichiers");
        assert_eq!(custom.format("job.start_body", &[&"a.gcode"]), "a.gcode\n\nLit libre ?");
        // Fehlende Schlüssel fallen auf Englisch zurück
        assert_eq!(custom.get("tab.connection"), "Connection");
    }

    #[test]
    fn single_pass_formatting_does_not_reexpand_arguments() {
        let en = Lang::english();
        scope(en, || {
            let evil_file = "part_{1}_test.gcode";
            let out = crate::tr!("eng.upload_failed", evil_file, "timeout");
            assert_eq!(out, "\"part_{1}_test.gcode\" failed: timeout".replace("\"part_", "Upload of \"part_"));
        });
    }

    #[test]
    fn thread_scope_isolation() {
        assert_eq!(tr("tab.files"), "Dateien");
        scope(Lang::english(), || {
            assert_eq!(tr("tab.files"), "Files");
            assert_eq!(current().decimal_sep(), '.');
        });
        assert_eq!(tr("tab.files"), "Dateien");
        assert_eq!(current().decimal_sep(), ',');
    }
}
