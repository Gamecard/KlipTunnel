//! Zahlen, Zeiten und Adressen: deutsche Anzeige, tolerante Eingabe.

use std::net::{IpAddr, Ipv6Addr};
use std::time::SystemTime;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeDelta, Weekday};
use core_types::DEFAULT_MOONRAKER_PORT;

/// Feste Nachkommastellen mit Dezimalkomma.
pub fn num(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return "–".to_owned();
    }
    let s = format!("{value:.decimals$}").replace('.', ",");
    // „-0,0“ entsteht beim Runden kleiner negativer Werte.
    match s.strip_prefix('-') {
        Some(rest) if rest.chars().all(|c| c == '0' || c == ',') => rest.to_owned(),
        _ => s,
    }
}

/// So kurz wie möglich, höchstens `max_decimals` Nachkommastellen.
pub fn num_short(value: f64, max_decimals: usize) -> String {
    let s = num(value, max_decimals);
    if s.contains(',') {
        s.trim_end_matches('0').trim_end_matches(',').to_owned()
    } else {
        s
    }
}

/// Akzeptiert Komma und Punkt als Dezimaltrenner.
pub fn parse_num(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')) {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 999.5 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    let decimals = if unit == 0 || v >= 99.95 { 0 } else { 1 };
    format!("{} {}", num(v, decimals), UNITS[unit])
}

pub fn duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "–".to_owned();
    }
    let s = secs.round() as u64;
    let (d, h, m) = (s / 86_400, s / 3600 % 24, s / 60 % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{s} s")
    }
}

/// Alter eines Ereignisses, z. B. „vor 12 s“.
pub fn ago(secs: f64) -> String {
    format!("vor {}", duration(secs))
}

fn weekday(d: Weekday) -> &'static str {
    ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"][d.num_days_from_monday() as usize]
}

/// Voraussichtliches Ende in Ortszeit, mit Tagesangabe, wenn es nicht heute ist.
pub fn eta(remaining_secs: f64) -> String {
    eta_from(Local::now(), remaining_secs)
}

fn eta_from(now: DateTime<Local>, remaining_secs: f64) -> String {
    let Some(end) = TimeDelta::try_seconds(remaining_secs.clamp(0.0, 1e9).round() as i64)
        .and_then(|d| now.checked_add_signed(d))
    else {
        return "–".to_owned();
    };
    let time = end.format("%H:%M");
    match (end.date_naive() - now.date_naive()).num_days() {
        0 => time.to_string(),
        1 => format!("morgen {time}"),
        2..=6 => format!("{} {time}", weekday(end.weekday())),
        _ => end.format("%d.%m. %H:%M").to_string(),
    }
}

/// Unix-Sekunden als Datum mit Uhrzeit.
pub fn date(unix: f64) -> String {
    let at = if unix.is_finite() && unix > 0.0 { DateTime::from_timestamp(unix as i64, 0) } else { None };
    match at.map(|t| t.with_timezone(&Local)) {
        Some(t) => {
            let today: NaiveDate = Local::now().date_naive();
            if t.date_naive() == today {
                format!("heute {}", t.format("%H:%M"))
            } else {
                t.format("%d.%m.%Y %H:%M").to_string()
            }
        }
        None => "Datum unbekannt".to_owned(),
    }
}

/// Klipper bricht seine Meldungen fest bei etwa 60 Zeichen um; auf schmalen Bildschirmen entstehen so Stummelzeilen.
pub fn reflow(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = 0;
    for line in text.trim().lines() {
        let line = line.trim_end();
        if !out.is_empty() {
            out.push(if previous >= 45 && !line.is_empty() { ' ' } else { '\n' });
        }
        out.push_str(line);
        previous = line.chars().count();
    }
    out
}

pub fn clock(t: SystemTime) -> String {
    DateTime::<Local>::from(t).format("%H:%M:%S").to_string()
}

/// Trennt `host`, `host:port`, `[v6]:port`, `http://host:port/` in Host und Port.
pub fn parse_host_port(input: &str) -> Result<(String, Option<u16>), String> {
    let t = input.trim();
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Err("https wird nicht unterstützt. Bitte nur die Adresse eingeben, z. B. 192.168.1.50".to_owned());
    }
    let t = if lower.starts_with("http://") { &t["http://".len()..] } else { t };
    let t = t.split('/').next().unwrap_or_default();
    if t.is_empty() {
        return Err("Bitte die IP-Adresse oder den Namen des Druckers eingeben.".to_owned());
    }
    let port_of = |p: &str| {
        parse_port(p).ok_or_else(|| format!("„{p}“ ist kein gültiger Port (1 bis 65535)."))
    };

    if let Some(rest) = t.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("Schließende Klammer „]“ der IPv6-Adresse fehlt.")?;
        host.parse::<Ipv6Addr>().map_err(|_| format!("„{host}“ ist keine gültige IPv6-Adresse."))?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(port_of(p)?),
            None if after.is_empty() => None,
            None => return Err("Nach „]“ darf nur noch „:Port“ folgen.".to_owned()),
        };
        return Ok((host.to_owned(), port));
    }

    let (host, port) = match t.matches(':').count() {
        0 => (t, None),
        1 => {
            let (h, p) = t.split_once(':').unwrap_or((t, ""));
            (h, Some(port_of(p)?))
        }
        _ => {
            t.parse::<Ipv6Addr>().map_err(|_| format!("„{t}“ ist keine gültige Adresse."))?;
            return Ok((t.to_owned(), None));
        }
    };
    validate_host(host)?;
    Ok((host.to_owned(), port))
}

fn validate_host(host: &str) -> Result<(), String> {
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    if host.is_empty() {
        return Err("Vor dem Doppelpunkt fehlt die Adresse.".to_owned());
    }
    if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(format!("„{host}“ ist keine gültige IP-Adresse."));
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    };
    if host.len() <= 253 && host.trim_end_matches('.').split('.').all(label_ok) {
        Ok(())
    } else {
        Err(format!("„{host}“ ist kein gültiger Hostname."))
    }
}

pub fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|p| *p != 0)
}

/// Adresse für die Anzeige; der Standardport wird weggelassen.
pub fn host_label(host: &str, port: u16) -> String {
    match (port == DEFAULT_MOONRAKER_PORT, host.contains(':')) {
        (true, _) => host.to_owned(),
        (false, true) => format!("[{host}]:{port}"),
        (false, false) => format!("{host}:{port}"),
    }
}

pub fn validate_webcam_url(text: &str) -> Result<String, String> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    if t.is_empty() || t.starts_with('/') {
        return if t.contains(char::is_whitespace) {
            Err("Die Webcam-URL darf keine Leerzeichen enthalten.".to_owned())
        } else {
            Ok(t.to_owned())
        };
    }
    if lower.starts_with("https://") {
        return Err("https wird für die Webcam nicht unterstützt.".to_owned());
    }
    if !lower.starts_with("http://") || t.len() == "http://".len() || t.contains(char::is_whitespace) {
        return Err("Die Webcam-URL muss mit „/“ oder „http://“ beginnen.".to_owned());
    }
    Ok(t.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn numbers() {
        assert_eq!(num(214.84, 1), "214,8");
        assert_eq!(num(-0.04, 1), "0,0");
        assert_eq!(num(-1.5, 1), "-1,5");
        assert_eq!(num(f64::NAN, 1), "–");
        assert_eq!(num_short(0.1, 2), "0,1");
        assert_eq!(num_short(100.0, 1), "100");
        assert_eq!(num_short(100.0, 0), "100");
        assert_eq!(parse_num(" 60,5 "), Some(60.5));
        assert_eq!(parse_num("60.5"), Some(60.5));
        assert_eq!(parse_num("1.000,5"), None);
        for bad in ["", "abc", "inf", "nan", "1e9", "-"] {
            assert_eq!(parse_num(bad), None, "{bad}");
        }
    }

    #[test]
    fn sizes_and_durations() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(12_400_000), "12,4 MB");
        assert_eq!(bytes(999_960), "1,0 MB");
        assert_eq!(bytes(148_000), "148 kB");
        assert_eq!(duration(42.0), "42 s");
        assert_eq!(duration(4320.0), "1 h 12 min");
        assert_eq!(duration(90_000.0), "1 d 1 h");
        assert_eq!(duration(f64::INFINITY), "–");
        assert_eq!(ago(12.0), "vor 12 s");
    }

    #[test]
    fn eta_shows_day_when_needed() {
        let now = Local.with_ymd_and_hms(2026, 12, 15, 22, 0, 0).unwrap();
        assert_eq!(eta_from(now, 3600.0), "23:00");
        assert_eq!(eta_from(now, 3.0 * 3600.0), "morgen 01:00");
        assert_eq!(eta_from(now, 2.0 * 86_400.0), "Do 22:00");
        assert!(!eta_from(now, f64::MAX).is_empty());
        assert_eq!(date(0.0), "Datum unbekannt");
        assert_eq!(date(f64::NAN), "Datum unbekannt");
    }

    #[test]
    fn host_and_port() {
        let ok = |s: &str| parse_host_port(s).unwrap();
        assert_eq!(ok("192.168.1.50:7125"), ("192.168.1.50".into(), Some(7125)));
        assert_eq!(ok(" 192.168.1.50 "), ("192.168.1.50".into(), None));
        assert_eq!(ok("http://drucker.local:80/"), ("drucker.local".into(), Some(80)));
        assert_eq!(ok("[fe80::1]:7125"), ("fe80::1".into(), Some(7125)));
        assert_eq!(ok("[fe80::1]"), ("fe80::1".into(), None));
        assert_eq!(ok("2001:db8::5"), ("2001:db8::5".into(), None));
        assert_eq!(ok("Drucker-01"), ("Drucker-01".into(), None));
        for bad in [
            "", "   ", ":7125", "1.2.3", "300.1.1.1", "1.2.3.4:0", "1.2.3.4:99999", "1.2.3.4:", "[fe80::1", "[zz]",
            "[fe80::1]x", "a b", "https://x", "-a", "a..b", "a:b:c",
        ] {
            assert!(parse_host_port(bad).is_err(), "{bad}");
        }
        assert_eq!(host_label("fe80::1", 80), "[fe80::1]:80");
        assert_eq!(host_label("1.2.3.4", 7125), "1.2.3.4");
    }

    #[test]
    fn klipper_text_reflow() {
        let long = "x".repeat(50);
        assert_eq!(reflow(&format!("kurz\n{long}\nweiter\n\nEnde\n")), format!("kurz\n{long} weiter\n\nEnde"));
        assert_eq!(reflow(""), "");
    }

    #[test]
    fn webcam_urls() {
        assert!(validate_webcam_url("/webcam/?action=stream").is_ok());
        assert!(validate_webcam_url("http://1.2.3.4:8080/?x").is_ok());
        assert!(validate_webcam_url("").is_ok());
        for bad in ["webcam", "https://x/", "http://", "/a b"] {
            assert!(validate_webcam_url(bad).is_err(), "{bad}");
        }
    }
}
