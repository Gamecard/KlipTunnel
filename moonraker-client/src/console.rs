use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core_types::{ConsoleKind, ConsoleLine};
use serde_json::Value;

/// Klipper-Antwort; `// ` und `!! ` kennzeichnen nur die Art der Zeile.
pub(crate) fn response_line(message: &str, time: SystemTime) -> ConsoleLine {
    let mut kind = ConsoleKind::Response;
    let lines: Vec<&str> = message
        .trim_end()
        .lines()
        .map(|line| {
            if let Some(rest) = line.strip_prefix("!!") {
                kind = ConsoleKind::Error;
                rest.trim_start()
            } else if let Some(rest) = line.strip_prefix("//") {
                rest.strip_prefix(' ').unwrap_or(rest)
            } else {
                line
            }
        })
        .collect();
    ConsoleLine { time, kind, text: lines.join("\n") }
}

/// Antwort von `server.gcode_store`
pub(crate) fn parse_store(result: &Value) -> Vec<ConsoleLine> {
    let entries = result.get("gcode_store").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    entries
        .iter()
        .filter_map(|e| {
            let message = e.get("message")?.as_str()?;
            let time = e
                .get("time")
                .and_then(Value::as_f64)
                .and_then(|t| Duration::try_from_secs_f64(t).ok())
                .and_then(|d| UNIX_EPOCH.checked_add(d))
                .unwrap_or_else(SystemTime::now);
            Some(if e.get("type").and_then(Value::as_str) == Some("command") {
                ConsoleLine { time, kind: ConsoleKind::Sent, text: message.trim().to_owned() }
            } else {
                response_line(message, time)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lines() {
        let l = |m: &str| {
            let l = response_line(m, UNIX_EPOCH);
            (l.kind, l.text)
        };
        assert_eq!(l("// Klipper state: Ready"), (ConsoleKind::Response, "Klipper state: Ready".into()));
        assert_eq!(l("// a\n//   b\n"), (ConsoleKind::Response, "a\n  b".into()));
        assert_eq!(l("!! Must home axis first"), (ConsoleKind::Error, "Must home axis first".into()));
        assert_eq!(l("ok B:20 / 60"), (ConsoleKind::Response, "ok B:20 / 60".into()));
    }

    #[test]
    fn store() {
        let v = json!({"gcode_store": [
            {"message": "G28", "time": 100.5, "type": "command"},
            {"message": "!! kaputt", "time": -1, "type": "response"},
            {"time": 1}
        ]});
        let lines = parse_store(&v);
        assert_eq!(lines.len(), 2);
        assert_eq!((lines[0].kind, lines[0].time), (ConsoleKind::Sent, UNIX_EPOCH + Duration::from_millis(100_500)));
        assert_eq!(lines[1].kind, ConsoleKind::Error);
        assert!(parse_store(&Value::Null).is_empty());
    }
}
