//! Adressen: Klammern für IPv6, Prozentkodierung und die Webcam-URL.

use std::net::{IpAddr, Ipv6Addr};

use crate::{MoonrakerError, Result};

/// Prozentkodierung für einen einzelnen Query-Wert (nur „unreserved“ bleibt stehen).
pub(crate) fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            push_escaped(&mut out, b);
        }
    }
    out
}

/// Kodiert nur, was in Pfad+Query nie roh stehen darf; vorhandene `%XX` bleiben unverändert.
fn encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&b) {
            out.push(char::from(b));
        } else {
            push_escaped(&mut out, b);
        }
    }
    out
}

fn push_escaped(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 15)]));
}

pub(crate) fn clean_host(host: &str) -> Result<String> {
    let host = host.trim();
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let valid = !host.is_empty()
        && (is_ipv6(host) || host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')));
    if valid { Ok(host.to_owned()) } else { Err(MoonrakerError::InvalidAddress(format!("„{host}“ ist kein Hostname"))) }
}

fn is_ipv6(host: &str) -> bool {
    host.split('%').next().is_some_and(|a| a.parse::<Ipv6Addr>().is_ok())
}

/// `host:port` für Host-Header und Meldungen; IPv6 geklammert und ohne Zonenkennung (RFC 6874).
pub(crate) fn authority(host: &str, port: u16) -> String {
    if is_ipv6(host) {
        format!("[{}]:{port}", host.split('%').next().unwrap_or(host))
    } else {
        format!("{host}:{port}")
    }
}

/// Zerlegt eine absolute oder zum Druckerhost relative Webcam-Adresse in Host, Port und Pfad+Query.
///
/// `localhost` in einer absoluten Adresse meint den Drucker selbst und wird durch `printer_host` ersetzt.
pub fn resolve_webcam_url(webcam_url: &str, printer_host: &str) -> Result<(String, u16, String)> {
    let url = webcam_url.trim();
    if url.is_empty() {
        return Err(MoonrakerError::InvalidAddress("Es ist keine Kamera-Adresse eingetragen".to_owned()));
    }
    if let Some((scheme, rest)) = url.split_once("://").filter(|(s, _)| s.chars().all(|c| c.is_ascii_alphanumeric())) {
        return match scheme.to_ascii_lowercase().as_str() {
            "http" => split_authority(rest, printer_host),
            "https" => Err(MoonrakerError::HttpsUnsupported),
            other => Err(MoonrakerError::InvalidAddress(format!("{other}:// ist kein MJPEG-Stream (erwartet: http://)"))),
        };
    }
    if let Some(rest) = url.strip_prefix("//") {
        return split_authority(rest, printer_host);
    }
    // „192.168.1.5:8080/?action=stream“ ohne Schema
    let first = url.split(['/', '?', '#']).next().unwrap_or_default();
    let looks_like_host = first.parse::<IpAddr>().is_ok()
        || first.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && clean_host(h).is_ok());
    if looks_like_host {
        return split_authority(url, printer_host);
    }
    Ok((clean_host(printer_host)?, 80, normalize_path(url)))
}

fn split_authority(rest: &str, printer_host: &str) -> Result<(String, u16, String)> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let invalid = || MoonrakerError::InvalidAddress(format!("„{authority}“ ist kein gültiger Host"));
    if authority.contains('@') {
        return Err(MoonrakerError::InvalidAddress("Zugangsdaten in der Kamera-Adresse werden nicht unterstützt".to_owned()));
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, tail) = v6.split_once(']').ok_or_else(invalid)?;
        (host, tail.strip_prefix(':').or(if tail.is_empty() { Some("") } else { None }).ok_or_else(invalid)?)
    } else if authority.parse::<Ipv6Addr>().is_ok() {
        (authority, "")
    } else {
        authority.split_once(':').unwrap_or((authority, ""))
    };
    let port = if port.is_empty() { 80 } else { port.parse().ok().filter(|p| *p != 0).ok_or_else(invalid)? };
    let mut host = clean_host(host).map_err(|_| invalid())?;
    if host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
        host = clean_host(printer_host)?;
    }
    Ok((host, port, normalize_path(path)))
}

fn normalize_path(path: &str) -> String {
    let path = encode_path(path.split('#').next().unwrap_or_default());
    if path.starts_with('/') { path } else { format!("/{path}") }
}

/// Ziel einer Weiterleitung, bezogen auf die bisherige Adresse.
pub(crate) fn resolve_redirect(location: &str, host: &str, port: u16, path: &str) -> Result<(String, u16, String)> {
    let location = location.trim();
    if location.contains("://") || location.starts_with("//") {
        return resolve_webcam_url(location, host);
    }
    let target = if location.starts_with('/') {
        location.to_owned()
    } else if location.starts_with('?') {
        format!("{}{location}", path.split('?').next().unwrap_or("/"))
    } else {
        let dir = path.split('?').next().unwrap_or("/");
        format!("{}{location}", &dir[..=dir.rfind('/').unwrap_or(0)])
    };
    Ok((host.to_owned(), port, normalize_path(&target)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(url: &str) -> (String, u16, String) {
        resolve_webcam_url(url, "10.0.0.9").unwrap_or_else(|e| panic!("{url}: {e}"))
    }
    fn parts(h: &str, p: u16, path: &str) -> (String, u16, String) {
        (h.to_owned(), p, path.to_owned())
    }

    #[test]
    fn webcam_urls() {
        assert_eq!(ok("/webcam/?action=stream"), parts("10.0.0.9", 80, "/webcam/?action=stream"));
        assert_eq!(ok("webcam/?action=stream"), parts("10.0.0.9", 80, "/webcam/?action=stream"));
        assert_eq!(ok("http://cam.local:8080/stream"), parts("cam.local", 8080, "/stream"));
        assert_eq!(ok("HTTP://cam.local?action=stream#x"), parts("cam.local", 80, "/?action=stream"));
        assert_eq!(ok("http://[fd00::5]:8080/a"), parts("fd00::5", 8080, "/a"));
        assert_eq!(ok("http://[fd00::5]/a"), parts("fd00::5", 80, "/a"));
        assert_eq!(ok("192.168.1.5:8080/?action=stream"), parts("192.168.1.5", 8080, "/?action=stream"));
        assert_eq!(ok("192.168.1.5"), parts("192.168.1.5", 80, "/"));
        assert_eq!(ok("//cam/x"), parts("cam", 80, "/x"));
        assert_eq!(ok("http://localhost:8080/s"), parts("10.0.0.9", 8080, "/s"));
        assert_eq!(ok("http://127.0.0.1/s"), parts("10.0.0.9", 80, "/s"));
        assert_eq!(ok("/käm era/%20x"), parts("10.0.0.9", 80, "/k%C3%A4m%20era/%20x"));
        // Eine URL in der Query macht die Adresse nicht absolut.
        assert_eq!(ok("/proxy?u=http://x/"), parts("10.0.0.9", 80, "/proxy?u=http://x/"));
        assert_eq!(resolve_webcam_url("/w", "[fe80::1%wlan0]").unwrap().0, "fe80::1%wlan0");
        assert_eq!(resolve_webcam_url("https://x/", "h"), Err(MoonrakerError::HttpsUnsupported));
        for bad in ["", "  ", "rtsp://x/", "http://", "http://x:99999/", "http://x:0/", "http://[::1/", "http://a b/", "http://u:p@x/"] {
            assert!(resolve_webcam_url(bad, "h").is_err(), "{bad}");
        }
    }

    #[test]
    fn redirects() {
        let r = |l: &str| resolve_redirect(l, "cam", 81, "/a/b?x=1").unwrap();
        assert_eq!(r("/neu"), parts("cam", 81, "/neu"));
        assert_eq!(r("neu?y=2"), parts("cam", 81, "/a/neu?y=2"));
        assert_eq!(r("?y=2"), parts("cam", 81, "/a/b?y=2"));
        assert_eq!(r("http://zwei:82/z"), parts("zwei", 82, "/z"));
        assert_eq!(resolve_redirect("https://cam/z", "cam", 81, "/"), Err(MoonrakerError::HttpsUnsupported));
    }

    #[test]
    fn encoding_and_hosts() {
        assert_eq!(encode_component("Ordner/Würfel #1 +&.gcode"), "Ordner%2FW%C3%BCrfel%20%231%20%2B%26.gcode");
        assert_eq!(authority("fe80::1%wlan0", 7125), "[fe80::1]:7125");
        assert_eq!(authority("drucker.local", 80), "drucker.local:80");
        assert_eq!(clean_host(" [fd00::1] ").unwrap(), "fd00::1");
        assert!(clean_host("a b").is_err() && clean_host("").is_err() && clean_host("x/y").is_err() && clean_host("x\r\n").is_ok());
    }
}
