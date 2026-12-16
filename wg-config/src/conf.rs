//! Parser und Ausgabe für WireGuard-`.conf`.

use std::{
    fmt::{self, Write as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    str::FromStr,
};

use core_types::{IpCidr, WgKey, WgPeer, WgProfile};

/// Der Profilspeicher leitet Dateinamen ab (bis zu 3 Zeichen je Byte, Dateisystemgrenze 255).
pub(crate) const MAX_NAME_BYTES: usize = 80;
const DEFAULT_NAME: &str = "WireGuard";
/// Darunter ist kein IPv4-Betrieb vorgesehen (RFC 791).
const MIN_MTU: u16 = 576;

/// Fehler beim Lesen einer Konfiguration. Der Text enthält nie Werte aus der Datei,
/// weil ein vertauschter Eintrag sonst einen Schlüssel preisgeben könnte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfError {
    /// Zeilennummer ab 1
    pub line: Option<usize>,
    pub kind: ConfErrorKind,
    /// Harmloser Strukturhinweis (z. B. Zeichenanzahl), niemals Schlüsselinhalt
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfErrorKind {
    /// Kein `[Interface]`-Abschnitt, also etwas ganz anderes
    NotWireGuard,
    /// Zeile ohne `=`
    Syntax,
    UnknownSection,
    OutsideSection,
    InvalidKey(&'static str),
    PlaceholderKey(&'static str),
    InvalidAddress(&'static str),
    InvalidMtu,
    InvalidEndpoint,
    InvalidKeepalive,
    MissingPrivateKey,
    MissingAddress,
    MissingPeer,
    MissingPublicKey,
}

impl fmt::Display for ConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use ConfErrorKind::*;
        if let Some(line) = self.line {
            write!(f, "Zeile {line}: ")?;
        }
        match self.kind {
            NotWireGuard => f.write_str("Das ist keine WireGuard-Konfiguration (Abschnitt [Interface] fehlt)"),
            Syntax => f.write_str("Eintrag der Form „Name = Wert“ erwartet"),
            UnknownSection => f.write_str("unbekannter Abschnitt, erlaubt sind [Interface] und [Peer]"),
            OutsideSection => f.write_str("Eintrag steht vor dem ersten Abschnitt"),
            InvalidKey(entry) => {
                write!(f, "{entry} ist kein gültiger Schlüssel (32 Byte Base64)")?;
                if let Some(detail) = &self.detail {
                    write!(f, " – {detail}")?;
                }
                Ok(())
            }
            PlaceholderKey(entry) => write!(
                f,
                "{entry} enthält nur einen Platzhalter statt eines Schlüssels – bitte im Router einen neuen Zugang anlegen oder die gespeicherte .conf-Datei importieren"
            ),
            InvalidAddress(entry) => write!(f, "{entry} enthält eine ungültige IP-Adresse oder Präfixlänge"),
            InvalidMtu => write!(f, "MTU muss eine Zahl von {MIN_MTU} bis 65535 sein"),
            InvalidEndpoint => f.write_str("Endpoint muss die Form „Adresse:Port“ haben (IPv6 in eckigen Klammern)"),
            InvalidKeepalive => f.write_str("PersistentKeepalive muss eine Zahl von 0 bis 65535 oder „off“ sein"),
            MissingPrivateKey => f.write_str("PrivateKey fehlt im Abschnitt [Interface]"),
            MissingAddress => f.write_str("Address fehlt im Abschnitt [Interface]"),
            MissingPeer => f.write_str("Abschnitt [Peer] fehlt"),
            MissingPublicKey => f.write_str("PublicKey fehlt in diesem Abschnitt [Peer]"),
        }
    }
}

impl std::error::Error for ConfError {}

enum Section {
    None,
    Interface,
    Peer,
}

struct PeerDraft {
    header_line: usize,
    public_key: Option<WgKey>,
    preshared_key: Option<WgKey>,
    endpoint: Option<String>,
    allowed_ips: Vec<IpCidr>,
    keepalive: Option<u16>,
}

/// Liest eine Konfiguration. Wie bei `wg` gilt bei mehrfach angegebenen Einzelwerten der letzte,
/// Listen werden zusammengeführt. Der Profilname wird mit [`sanitize_profile_name`] bereinigt.
pub fn parse_conf(name: &str, text: &str) -> Result<WgProfile, ConfError> {
    use ConfErrorKind as K;

    // BOM und angehängte Nullbytes stammen aus Windows-Editoren bzw. manchen QR-Erzeugern.
    let text = text.trim_start_matches('\u{feff}').trim_end_matches('\0');

    let mut section = Section::None;
    let mut seen_interface = false;
    let mut first_error: Option<ConfError> = None;

    let mut private_key = None;
    let mut addresses = Vec::new();
    let mut dns = Vec::new();
    let mut mtu = None;
    let mut peers: Vec<PeerDraft> = Vec::new();

    for (index, raw) in split_lines(text).enumerate() {
        let number = index + 1;
        let line = raw.split('#').next().unwrap_or_default().trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }

        let mut handle = || -> Result<(), (K, Option<String>)> {
            if let Some(header) = line.strip_prefix('[') {
                let header = header.strip_suffix(']').map(str::trim).unwrap_or_default();
                if header.eq_ignore_ascii_case("interface") {
                    section = Section::Interface;
                    seen_interface = true;
                } else if header.eq_ignore_ascii_case("peer") {
                    section = Section::Peer;
                    peers.push(PeerDraft {
                        header_line: number,
                        public_key: None,
                        preshared_key: None,
                        endpoint: None,
                        allowed_ips: Vec::new(),
                        keepalive: None,
                    });
                } else {
                    return Err((K::UnknownSection, None));
                }
                return Ok(());
            }

            let (entry, value) = line.split_once('=').ok_or((K::Syntax, None))?;
            let (entry, value) = (entry.trim().to_ascii_lowercase(), value.trim());
            match section {
                Section::None => return Err((K::OutsideSection, None)),
                Section::Interface => match entry.as_str() {
                    "privatekey" => private_key = Some(parse_key("PrivateKey", value)?),
                    "address" => parse_cidrs("Address", value, &mut addresses).map_err(|k| (k, None))?,
                    // Suchdomänen sind hier erlaubt, für die App aber ohne Bedeutung.
                    "dns" => dns.extend(list(value).filter_map(|v| v.parse::<IpAddr>().ok())),
                    "mtu" => {
                        mtu = match value.parse::<u16>() {
                            Ok(0) => None,
                            Ok(v) if v >= MIN_MTU => Some(v),
                            _ => return Err((K::InvalidMtu, None)),
                        }
                    }
                    "listenport" | "fwmark" | "table" | "preup" | "postup" | "predown" | "postdown"
                    | "saveconfig" => {}
                    // Ohne Eintragsnamen: auch der könnte bei verrutschten Zeilen Schlüsselteile enthalten.
                    _ => log::warn!("WireGuard-Konfiguration: unbekannter Eintrag in Zeile {number} übergangen"),
                },
                Section::Peer => {
                    let Some(peer) = peers.last_mut() else { return Err((K::OutsideSection, None)) };
                    match entry.as_str() {
                        "publickey" => peer.public_key = Some(parse_key("PublicKey", value)?),
                        "presharedkey" => {
                            // Manche Generatoren schreiben die Zeile auch ohne PSK.
                            peer.preshared_key =
                                if value.is_empty() { None } else { Some(parse_key("PresharedKey", value)?) }
                        }
                        "endpoint" => peer.endpoint = Some(parse_endpoint(value).ok_or((K::InvalidEndpoint, None))?),
                        "allowedips" => parse_cidrs("AllowedIPs", value, &mut peer.allowed_ips).map_err(|k| (k, None))?,
                        "persistentkeepalive" => {
                            peer.keepalive = Some(if value.eq_ignore_ascii_case("off") {
                                0
                            } else {
                                value.parse().map_err(|_| (K::InvalidKeepalive, None))?
                            })
                        }
                        _ => log::warn!("WireGuard-Konfiguration: unbekannter Eintrag in Zeile {number} übergangen"),
                    }
                }
            }
            Ok(())
        };
        if let Err((kind, detail)) = handle() {
            first_error.get_or_insert(ConfError { line: Some(number), kind, detail });
        }
    }

    // Erst hier, damit beliebiger Text „keine WireGuard-Konfiguration“ statt eines Zeilenfehlers meldet.
    if !seen_interface {
        return Err(ConfError { line: None, kind: K::NotWireGuard, detail: None });
    }
    if let Some(error) = first_error {
        return Err(error);
    }

    let missing = |kind| ConfError { line: None, kind, detail: None };
    let private_key = private_key.ok_or(missing(K::MissingPrivateKey))?;
    if addresses.is_empty() {
        return Err(missing(K::MissingAddress));
    }
    if peers.is_empty() {
        return Err(missing(K::MissingPeer));
    }
    let peers = peers
        .into_iter()
        .map(|p| {
            Ok(WgPeer {
                public_key: p
                    .public_key
                    .ok_or(ConfError { line: Some(p.header_line), kind: K::MissingPublicKey, detail: None })?,
                preshared_key: p.preshared_key,
                endpoint: p.endpoint,
                allowed_ips: p.allowed_ips,
                persistent_keepalive: p.keepalive,
            })
        })
        .collect::<Result<_, _>>()?;

    Ok(WgProfile { name: sanitize_profile_name(name), private_key, addresses, dns, mtu, peers })
}

/// Trennt an LF, CRLF und einzelnem CR (alte Editoren, manche Zwischenablagen).
fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
}

fn list(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim).filter(|v| !v.is_empty())
}

fn parse_key(entry: &'static str, value: &str) -> Result<WgKey, (ConfErrorKind, Option<String>)> {
    let value = value.split(';').next().unwrap_or_default().trim();
    WgKey::from_str(value).map_err(|_| {
        if is_placeholder(value) {
            (ConfErrorKind::PlaceholderKey(entry), None)
        } else {
            let n = value.chars().count();
            let has_non_b64 = value.chars().any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')));
            let detail = if has_non_b64 {
                format!("gelesen: {n} Zeichen, enthält unzulässige Zeichen")
            } else {
                format!("gelesen: {n} Zeichen statt 44")
            };
            (ConfErrorKind::InvalidKey(entry), Some(detail))
        }
    })
}

/// Erkennt gängige Router-/Vorlagen-Platzhalter (z. B. `<INSERT_PRIVATE_KEY>`, `********`, `...`, leer).
fn is_placeholder(value: &str) -> bool {
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    v.is_empty()
        || (v.starts_with('<') && v.ends_with('>'))
        || (v.starts_with('[') && v.ends_with(']'))
        || (v.starts_with('{') && v.ends_with('}'))
        || v.chars().all(|c| matches!(c, '*' | '•' | '.' | '…' | '-' | '_'))
        || v.eq_ignore_ascii_case("redacted")
        || v.eq_ignore_ascii_case("hidden")
        || v.eq_ignore_ascii_case("replace_me")
}

fn parse_cidrs(entry: &'static str, value: &str, out: &mut Vec<IpCidr>) -> Result<(), ConfErrorKind> {
    for item in list(value) {
        out.push(item.parse().map_err(|_| ConfErrorKind::InvalidAddress(entry))?);
    }
    Ok(())
}

fn parse_endpoint(value: &str) -> Option<String> {
    let (host, port) = value.rsplit_once(':')?;
    let port: u16 = port.trim().parse().ok().filter(|p| *p != 0)?;
    let host = host.trim();
    let valid = if let Some(v6) = host.strip_prefix('[') {
        let v6 = v6.strip_suffix(']')?;
        // Zonenangabe wie `fe80::1%wlan0`
        let (addr, zone) = v6.split_once('%').map_or((v6, None), |(a, z)| (a, Some(z)));
        addr.parse::<Ipv6Addr>().is_ok()
            && zone.is_none_or(|z| !z.is_empty() && z.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
    } else if host.chars().all(|c| c.is_ascii_digit() || c == '.') {
        host.parse::<Ipv4Addr>().is_ok()
    } else {
        host.len() <= 253
            && host.chars().all(|c| c.is_alphanumeric() || "._-".contains(c))
            && !host.starts_with('.')
            && !host.contains("..")
    };
    valid.then(|| format!("{host}:{port}"))
}

/// Gibt das Profil als `.conf` aus (enthält die Schlüssel im Klartext).
pub fn to_conf(profile: &WgProfile) -> String {
    fn joined<T: ToString>(items: &[T]) -> String {
        items.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
    }
    fn entry(out: &mut String, name: &str, value: impl fmt::Display) {
        // Schreiben in einen String kann nicht scheitern.
        let _ = writeln!(out, "{name} = {value}");
    }

    let mut out = String::from("[Interface]\n");
    entry(&mut out, "PrivateKey", profile.private_key.to_base64());
    if !profile.addresses.is_empty() {
        entry(&mut out, "Address", joined(&profile.addresses));
    }
    if !profile.dns.is_empty() {
        entry(&mut out, "DNS", joined(&profile.dns));
    }
    if let Some(mtu) = profile.mtu {
        entry(&mut out, "MTU", mtu);
    }
    for peer in &profile.peers {
        out.push_str("\n[Peer]\n");
        entry(&mut out, "PublicKey", peer.public_key.to_base64());
        if let Some(psk) = &peer.preshared_key {
            entry(&mut out, "PresharedKey", psk.to_base64());
        }
        if let Some(endpoint) = &peer.endpoint {
            entry(&mut out, "Endpoint", endpoint);
        }
        if !peer.allowed_ips.is_empty() {
            entry(&mut out, "AllowedIPs", joined(&peer.allowed_ips));
        }
        if let Some(keepalive) = peer.persistent_keepalive {
            entry(&mut out, "PersistentKeepalive", keepalive);
        }
    }
    out
}

/// Macht aus einem Dateinamen oder einer Benutzereingabe einen brauchbaren Profilnamen:
/// ohne `.conf`, ohne Steuerzeichen und Pfadtrenner, höchstens 80 Byte, nie leer.
/// Mehrfaches Anwenden ändert nichts mehr.
pub fn sanitize_profile_name(name: &str) -> String {
    let mut name = name.to_owned();
    loop {
        let next = sanitize_once(&name);
        if next == name {
            break;
        }
        name = next;
    }
    if name.is_empty() {
        DEFAULT_NAME.to_owned()
    } else {
        name
    }
}

fn sanitize_once(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            c if c.is_control() || c == '\u{feff}' => ' ',
            c => c,
        })
        .collect();
    let mut name = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    name.truncate(floor_char_boundary(&name, MAX_NAME_BYTES));
    // Endung vor dem Kürzen der Ränder abtrennen, sonst bliebe von „.conf“ der Name „conf“ übrig.
    let stem_len = name.len().saturating_sub(".conf".len());
    if name.get(stem_len..).is_some_and(|ext| ext.eq_ignore_ascii_case(".conf")) {
        name.truncate(stem_len);
    }
    name.trim_matches(|c: char| c == '.' || c == '-' || c.is_whitespace()).to_owned()
}

pub(crate) fn floor_char_boundary(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    (0..=max).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIV: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const PUB: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";
    const PSK: &str = "/UwcSPg38hW/D9Y3tcS1FOV0K1wuURMbS0sesJEP5ak=";

    fn minimal(extra_if: &str, extra_peer: &str) -> String {
        format!("[Interface]\nPrivateKey = {PRIV}\nAddress = 10.8.0.2/32\n{extra_if}\n[Peer]\nPublicKey = {PUB}\n{extra_peer}\n")
    }

    #[test]
    fn full_config_with_quirks() {
        let text = format!(
            "\u{feff}# Kopf\r\n[interface] # Kommentar\r\nprivatekey={PRIV}#x\r\n\r\n ADDRESS = 10.8.0.2/24 , fd00::2/64\r\n\
             Address=192.168.9.1\r\nDNS = 1.1.1.1, fritz.box, 2606:4700:4700::1111\r\nDns = 9.9.9.9\r\nMTU = 1380\r\n\
             ListenPort = 51820\r\nTable = off\r\nPreUp = echo a=b\r\nPostDown = x\r\nJc = 4\r\n\
             [Peer]\r\nPublicKey = {PUB}\r\nPresharedKey = {PSK}\r\nEndpoint = vpn.example.org:51820 # daheim\r\n\
             AllowedIPs = 0.0.0.0/0,::/0\r\nallowedips = 10.0.0.0/8\r\nPersistentKeepalive = 25\r\n\
             [PEER]\r\nPublicKey = {PSK}\r\nEndpoint = [2001:db8::1]:443\r\nAllowedIPs =\r\nPersistentKeepalive = OFF"
        );
        let p = parse_conf("Büro.conf", &text).unwrap();
        assert_eq!(p.name, "Büro");
        assert_eq!(p.private_key.to_base64(), PRIV);
        assert_eq!(p.addresses.iter().map(ToString::to_string).collect::<Vec<_>>(), [
            "10.8.0.2/24",
            "fd00::2/64",
            "192.168.9.1/32"
        ]);
        assert_eq!(p.dns.len(), 3);
        assert_eq!(p.mtu, Some(1380));
        assert_eq!(p.peers.len(), 2);
        assert_eq!(p.peers[0].preshared_key.unwrap().to_base64(), PSK);
        assert_eq!(p.peers[0].endpoint.as_deref(), Some("vpn.example.org:51820"));
        assert_eq!(p.peers[0].allowed_ips.len(), 3);
        assert_eq!(p.peers[0].persistent_keepalive, Some(25));
        assert_eq!(p.peers[1].endpoint.as_deref(), Some("[2001:db8::1]:443"));
        assert_eq!(p.peers[1].persistent_keepalive, Some(0));

        let again = parse_conf(&p.name, &to_conf(&p)).unwrap();
        assert_eq!(again, p);
    }

    #[test]
    fn minimal_roundtrip() {
        let p = parse_conf("x", &minimal("", "")).unwrap();
        assert_eq!((p.mtu, p.peers[0].persistent_keepalive, &p.peers[0].endpoint), (None, None, &None));
        assert_eq!(parse_conf("x", &to_conf(&p)).unwrap(), p);
        assert_eq!(parse_conf("x", &minimal("", "").replace('\n', "\r")).unwrap(), p);
    }

    #[test]
    fn errors_have_line_and_no_secrets() {
        use ConfErrorKind as K;
        let half = &PRIV[..20];
        let cases: Vec<(String, Option<usize>, K)> = vec![
            (String::new(), None, K::NotWireGuard),
            ("https://example.org/?a=b".into(), None, K::NotWireGuard),
            (minimal("MTU = 100", ""), Some(4), K::InvalidMtu),
            (minimal("MTU = 99999", ""), Some(4), K::InvalidMtu),
            (minimal("Address = 10.0.0.1/33", ""), Some(4), K::InvalidAddress("Address")),
            (minimal(&format!("Address = {PRIV}"), ""), Some(4), K::InvalidAddress("Address")),
            (minimal(&format!("PrivateKey = {half}"), ""), Some(4), K::InvalidKey("PrivateKey")),
            (minimal(&format!("PrivateKey {}", PRIV.trim_end_matches('=')), ""), Some(4), K::Syntax),
            (minimal(&format!("[{PRIV}]"), ""), Some(4), K::UnknownSection),
            (minimal("", &format!("PresharedKey = {half}==")), Some(7), K::InvalidKey("PresharedKey")),
            (minimal("", &format!("Endpoint = {PRIV}")), Some(7), K::InvalidEndpoint),
            (minimal("", "PersistentKeepalive = 70000"), Some(7), K::InvalidKeepalive),
            (minimal("", "AllowedIPs = 1.2.3"), Some(7), K::InvalidAddress("AllowedIPs")),
            (minimal("", "[Peer]\nEndpoint = a:1"), Some(7), K::MissingPublicKey),
            (format!("Address = 1.1.1.1\n{}", minimal("", "")), Some(1), K::OutsideSection),
            (format!("[Interface]\nPrivateKey={PRIV}\nAddress=10.0.0.1"), None, K::MissingPeer),
            (format!("[Interface]\nPrivateKey={PRIV}\n[Peer]\nPublicKey={PUB}"), None, K::MissingAddress),
            (format!("[Interface]\nAddress=10.0.0.1\n[Peer]\nPublicKey={PUB}"), None, K::MissingPrivateKey),
        ];
        for (text, line, kind) in cases {
            let e = parse_conf("x", &text).unwrap_err();
            assert_eq!((e.line, e.kind), (line, kind), "{text}");
            let shown = format!("{e} {e:?}");
            assert!(!shown.contains(&PRIV[..8]), "{shown}");
        }
    }

    #[test]
    fn endpoints() {
        for ok in ["1.2.3.4:1", "a.b-c.example:65535", "[::1]:51820", "[fe80::1%wlan0]:5", "my_host:7", "xn--bcher-kva.de:9"] {
            assert_eq!(parse_endpoint(ok).as_deref(), Some(ok));
        }
        for bad in ["1.2.3.4", "1.2.3.4:0", "300.1.1.1:5", "2001:db8::1:51820", "[::1]", "[zz]:1", ":5", "http://a:5", "a b:5", "a:99999", "[fe80::1%]:5"] {
            assert_eq!(parse_endpoint(bad), None, "{bad}");
        }
    }

    #[test]
    fn names() {
        let long = "ä".repeat(200);
        let tricky = format!("{}.conf.conf", "x".repeat(75));
        for (input, want) in [
            ("wg0.conf", "wg0"),
            ("wg0.CONF.conf", "wg0"),
            ("", "WireGuard"),
            (" .. ", "WireGuard"),
            (".conf", "WireGuard"),
            ("../../etc/passwd", "etc-passwd"),
            ("Zu\nHause\t🏠", "Zu Hause 🏠"),
            (long.as_str(), &long[..80]),
            (tricky.as_str(), &tricky[..75]),
        ] {
            let got = sanitize_profile_name(input);
            assert_eq!(got, want);
            assert_eq!(sanitize_profile_name(&got), got);
        }
    }
}
