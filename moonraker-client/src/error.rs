use std::{fmt, io};

use serde_json::Value;

/// `Display` liefert eine deutsche Meldung, die direkt angezeigt werden kann.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoonrakerError {
    /// TCP-Verbindung kam nicht zustande
    Connect(String),
    /// Ergänzung zu „Zeitüberschreitung …“
    Timeout(String),
    /// Moonraker verlangt eine Anmeldung
    Unauthorized,
    Http { status: u16, message: String },
    Rpc { code: i64, message: String },
    /// Moonraker läuft, aber Klipper nimmt gerade nichts an
    KlippyNotReady(String),
    ConnectionLost(String),
    Protocol(String),
    InvalidAddress(String),
    HttpsUnsupported,
    TooManyRedirects,
    /// Unter der Adresse gibt es kein verwertbares Kamerabild
    NoVideo(String),
    /// Lokale Datei (Upload)
    File(String),
}

impl std::error::Error for MoonrakerError {}

impl fmt::Display for MoonrakerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect(m) | Self::ConnectionLost(m) | Self::NoVideo(m) | Self::File(m) => f.write_str(m),
            Self::Timeout(what) => write!(f, "Zeitüberschreitung {what}"),
            Self::Unauthorized => f.write_str(
                "Moonraker verweigert den Zugriff: API-Schlüssel in den Einstellungen prüfen oder die Adresse dieses \
                 Geräts in der moonraker.conf unter [authorization] trusted_clients eintragen",
            ),
            Self::Http { status, message } => {
                let hint = match status {
                    403 => "Der Server verweigert die Aktion",
                    404 => "Auf dem Server nicht gefunden",
                    413 => "Die Datei ist größer, als der Server erlaubt",
                    502..=504 => "Moonraker ist über den Webserver nicht erreichbar",
                    _ => "Der Server meldet einen Fehler",
                };
                write!(f, "{hint} (HTTP {status})")?;
                if message.is_empty() { Ok(()) } else { write!(f, ": {message}") }
            }
            Self::Rpc { message, .. } => f.write_str(message),
            Self::KlippyNotReady(m) if m.is_empty() => f.write_str("Klipper ist nicht bereit"),
            Self::KlippyNotReady(m) => write!(f, "Klipper ist nicht bereit: {m}"),
            Self::Protocol(m) => write!(f, "Unerwartete Antwort von Moonraker: {m}"),
            Self::InvalidAddress(m) => write!(f, "Ungültige Adresse: {m}"),
            Self::HttpsUnsupported => {
                f.write_str("https:// wird für die Kamera nicht unterstützt, bitte eine http://-Adresse eintragen")
            }
            Self::TooManyRedirects => f.write_str("Die Kamera-Adresse leitet zu oft weiter"),
        }
    }
}

impl MoonrakerError {
    pub(crate) fn connect(host: &str, port: u16, e: &io::Error) -> Self {
        let target = crate::url::authority(host, port);
        Self::Connect(match e.kind() {
            io::ErrorKind::ConnectionRefused => {
                format!("{target} verweigert die Verbindung: Läuft der Dienst dort, und stimmt der Port?")
            }
            io::ErrorKind::TimedOut => {
                format!("{target} antwortet nicht (Zeitüberschreitung): Ist der Drucker an und die Adresse richtig?")
            }
            io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => {
                format!("{target} ist aus diesem Netz nicht erreichbar")
            }
            _ => format!("Verbindung zu {target} fehlgeschlagen: {e}"),
        })
    }

    /// Fehlerobjekt einer JSON-RPC-Antwort.
    pub(crate) fn from_rpc(error: &Value) -> Self {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        let message = match error.get("message") {
            Some(Value::String(s)) => clean_message(s),
            Some(other) => clean_message(&other.to_string()),
            None => clean_message(&error.to_string()),
        };
        Self::classify(code, message).unwrap_or_else(|(code, message)| Self::Rpc { code, message })
    }

    /// Fehlerantwort eines HTTP-Endpunkts.
    pub(crate) fn from_http(status: u16, body: &[u8]) -> Self {
        let parsed: Option<Value> = serde_json::from_slice(body).ok();
        let error = parsed.as_ref().and_then(|v| v.get("error"));
        let mut message = match error {
            Some(Value::String(s)) => clean_message(s),
            Some(e) => e.get("message").and_then(Value::as_str).map(clean_message).unwrap_or_default(),
            None => String::new(),
        };
        // Neuere Tornado-Versionen ersetzen Meldungen mit Zeilenumbrüchen durch „Unknown“; der Text steht dann im Traceback.
        if message.is_empty() || message == "Unknown" {
            let trace = error.and_then(|e| e.get("traceback")).and_then(Value::as_str).unwrap_or_default();
            if let Some((_, rest)) = trace.split_once("ServerError: ") {
                message = clean_message(rest.split("\n\n").next().unwrap_or(rest));
            }
        }
        // 403 mit Meldung kommt von Moonraker selbst (z. B. „File is loaded, upload not permitted“).
        if status == 401 || (status == 403 && message.is_empty()) {
            return Self::Unauthorized;
        }
        Self::classify(i64::from(status), message).unwrap_or_else(|(_, message)| Self::Http { status, message })
    }

    fn classify(code: i64, message: String) -> std::result::Result<Self, (i64, String)> {
        // Moonraker bildet 401 bei JSON-RPC auf -32602 ab.
        if code == 401 || message == "Unauthorized" {
            return Ok(Self::Unauthorized);
        }
        if message.contains("Klippy Host not connected") || message.contains("Klippy Disconnected") {
            return Ok(Self::KlippyNotReady("Moonraker hat keine Verbindung zu Klipper".to_owned()));
        }
        // Klipper-Befehle scheitern mit 400; dann zählt nur der Klartext.
        if code == 400 && !message.is_empty() {
            return Ok(Self::Rpc { code, message });
        }
        Err((code, message))
    }

    pub(crate) fn is_method_missing(&self) -> bool {
        matches!(self, Self::Rpc { code: -32601, .. } | Self::Http { status: 404, .. })
    }
}

/// Holt den Klartext aus Meldungen, die (je nach Version) als JSON oder Python-`dict`-Text verschachtelt sind.
pub(crate) fn clean_message(raw: &str) -> String {
    let mut text = raw.trim().to_owned();
    for _ in 0..4 {
        let inner = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| json_message(&v))
            .or_else(|| python_dict_message(&text));
        match inner {
            Some(next) if next.trim() != text => text = next.trim().to_owned(),
            _ => break,
        }
    }
    text
}

fn json_message(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(o) => o
            .get("message")
            .or_else(|| o.get("error"))
            .and_then(|m| if m.is_null() { None } else { json_message(m) }),
        _ => None,
    }
}

/// `{'error': 'WebRequestError', 'message': "Must home axis first"}`
fn python_dict_message(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let start = ["'message':", "\"message\":", "'error':", "\"error\":"]
        .iter()
        .find_map(|key| text.find(key).map(|at| at + key.len()))?;
    let rest = text[start..].trim_start();
    if rest.starts_with('{') {
        return Some(rest.to_owned());
    }
    let mut chars = rest.chars();
    let quote = chars.next().filter(|c| matches!(c, '\'' | '"'))?;
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => {}
                other => out.push(other),
            },
            c if c == quote => return Some(out),
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nested_messages() {
        let plain = "Must home axis first: 10.000 0.000 0.000 [0.000]";
        assert_eq!(clean_message(plain), plain);
        assert_eq!(clean_message(&format!("{{'error': 'WebRequestError', 'message': '{plain}'}}")), plain);
        assert_eq!(clean_message(&json!({"error": "WebRequestError", "message": plain}).to_string()), plain);
        assert_eq!(clean_message(&json!({"error": {"code": 400, "message": format!("{{'message': '{plain}'}}")}}).to_string()), plain);
        assert_eq!(
            clean_message(r#"{'error': 'WebRequestError', 'message': "Extrude below minimum temp\nSee the 'min_extrude_temp' option"}"#),
            "Extrude below minimum temp\nSee the 'min_extrude_temp' option"
        );
        assert_eq!(clean_message("{kaputt"), "{kaputt");
        assert_eq!(clean_message("{'message': 'offen"), "{'message': 'offen");
    }

    #[test]
    fn classification() {
        assert_eq!(MoonrakerError::from_rpc(&json!({"code": -32602, "message": "Unauthorized"})), MoonrakerError::Unauthorized);
        assert_eq!(MoonrakerError::from_http(401, b""), MoonrakerError::Unauthorized);
        assert_eq!(MoonrakerError::from_http(403, b"<html>"), MoonrakerError::Unauthorized);
        let loaded = MoonrakerError::from_http(403, br#"{"error":{"code":403,"message":"File is loaded, upload not permitted"}}"#);
        assert!(loaded.to_string().contains("File is loaded"), "{loaded}");
        assert!(matches!(
            MoonrakerError::from_rpc(&json!({"code": 503, "message": "Klippy Host not connected"})),
            MoonrakerError::KlippyNotReady(_)
        ));
        let hidden = json!({"error": {"code": 400, "message": "Unknown",
            "traceback": "Traceback…\nmoonraker.utils.ServerError: Extrude below minimum temp\nSee option\n\nThe above exception…"}});
        assert_eq!(
            MoonrakerError::from_http(400, hidden.to_string().as_bytes()).to_string(),
            "Extrude below minimum temp\nSee option"
        );
        assert!(MoonrakerError::from_http(413, b"<html>").to_string().contains("größer"));
        assert!(MoonrakerError::Unauthorized.to_string().contains("trusted_clients"));
    }
}
