//! Eine WireGuard-Gegenstelle: Noise-Sitzung, verbundener UDP-Socket und dessen Wiederaufbau bei Netzwechseln.

use std::{
    collections::VecDeque,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, Instant},
};

use boringtun::noise::{Tunn, TunnResult};
use tokio::net::UdpSocket;

use crate::{
    config::{Endpoint, PeerConfig},
    net::random_u64,
    segments::Segment,
};

/// boringtun wiederholt den Handshake alle 5 s; danach wird der Weg zur Gegenstelle erneuert.
const RECOVER_AFTER: Duration = Duration::from_millis(5200);
const RECOVER_INTERVAL: Duration = Duration::from_secs(10);
/// Ab dann gilt die Gegenstelle für die Anzeige als nicht erreichbar.
const DOWN_AFTER: Duration = Duration::from_secs(7);
const FAILED_AFTER: Duration = Duration::from_secs(12);
const REOPEN_INTERVAL: Duration = Duration::from_secs(1);
const ROUTE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
const RESOLVE_BACKOFF_MAX: Duration = Duration::from_secs(15);
/// Verschlüsselte Datagramme, die auf einen schreibbaren Socket warten dürfen.
pub(crate) const OUT_LIMIT: usize = 256;
const UDP_RECV_BUFFER: usize = 2 * 1024 * 1024;

const HANDSHAKE_INIT: u8 = 1;
const HANDSHAKE_RESPONSE: u8 = 2;
const DATA: u8 = 4;

pub(crate) enum Link {
    Up,
    Handshaking,
    Failed(String),
}

pub(crate) struct Peer {
    tunn: Tunn,
    pub endpoint: Endpoint,
    addrs: Vec<SocketAddr>,
    current: usize,
    pub socket: Option<UdpSocket>,
    pub out: VecDeque<Vec<u8>>,
    buf: Vec<u8>,

    pub resolving: bool,
    resolve_at: Option<Instant>,
    resolve_backoff: Duration,
    resolve_error: Option<String>,

    opened_at: Option<Instant>,
    open_error: Option<String>,
    /// Erster Handshake-Versuch, auf den noch nichts zurückkam
    waiting_since: Option<Instant>,
    /// Erstes TCP-Segment, das eine Antwort verlangt und noch keine bekam
    expecting_since: Option<Instant>,
    recovered_at: Option<Instant>,
    route_checked_at: Instant,
    /// Abweichende Quelladresse der vorigen Prüfung; erst die zweite gleiche zählt
    new_source: Option<IpAddr>,
}

impl Peer {
    pub(crate) fn new(private_key: [u8; 32], cfg: PeerConfig, now: Instant) -> Self {
        let tunn = Tunn::new(
            private_key.into(),
            cfg.public_key.0.into(),
            cfg.preshared_key.map(|k| k.0),
            cfg.keepalive,
            random_u64() as u32 >> 8,
            None,
        );
        Self {
            tunn,
            endpoint: cfg.endpoint,
            addrs: Vec::new(),
            current: 0,
            socket: None,
            out: VecDeque::new(),
            buf: vec![0; 2048],
            resolving: false,
            resolve_at: Some(now),
            resolve_backoff: Duration::from_secs(1),
            resolve_error: None,
            opened_at: None,
            open_error: None,
            waiting_since: None,
            expecting_since: None,
            recovered_at: None,
            route_checked_at: now,
            new_source: None,
        }
    }

    // ───────────── Status ─────────────

    pub(crate) fn has_session(&self) -> bool {
        self.handshake_age().is_some()
    }

    pub(crate) fn handshake_age(&self) -> Option<Duration> {
        self.tunn.time_since_last_handshake()
    }

    /// (empfangen, gesendet)
    pub(crate) fn traffic(&self) -> (u64, u64) {
        let (_, tx, rx, ..) = self.tunn.stats();
        (rx as u64, tx as u64)
    }

    pub(crate) fn address(&self) -> Option<SocketAddr> {
        self.addrs.get(self.current).copied()
    }

    pub(crate) fn link(&self, now: Instant) -> Link {
        let waiting = self.waiting_since.map_or(Duration::ZERO, |t| now - t);
        if let (None, Some(e)) = (&self.socket, self.resolve_error.as_ref().or(self.open_error.as_ref())) {
            Link::Failed(e.clone())
        } else if self.has_session() && waiting < DOWN_AFTER {
            Link::Up
        } else if waiting >= FAILED_AFTER {
            Link::Failed(format!(
                "keine Antwort von {} (Adresse, Port, Schlüssel und Internetverbindung prüfen)",
                self.address().map_or_else(|| self.endpoint.host.clone(), |a| a.to_string())
            ))
        } else {
            Link::Handshaking
        }
    }

    // ───────────── WireGuard ─────────────

    /// Verschlüsselt ein IP-Paket. Ohne Sitzung wird nur der Verbindungsaufbau (SYN) aufgehoben, alles andere
    /// wiederholt TCP ohnehin – sonst ginge nach einer Unterbrechung zuerst ein Schwall veralteter Pakete hinaus.
    pub(crate) fn send_packet(&mut self, packet: &[u8], now: Instant) {
        let needed = (packet.len() + 32).max(148);
        if self.buf.len() < needed {
            self.buf.resize(needed, 0);
        }
        let segment = Segment::parse(packet);
        // Nur bereits aufgebaute Verbindungen (!syn) beweisen bei Schweigen einen toten Tunnel;
        // ein unbeantwortetes SYN heißt oft nur, dass die Ziel-IP im Heimnetz nicht existiert oder aus ist.
        if segment.is_some_and(|s| !s.syn && s.wants_reply()) {
            self.expecting_since.get_or_insert(now);
        }
        let result = if self.has_session() || segment.is_some_and(|s| s.syn) {
            self.tunn.encapsulate(packet, &mut self.buf)
        } else {
            self.tunn.format_handshake_initiation(&mut self.buf, false)
        };
        Self::queue(result, &mut self.out, &mut self.waiting_since, now);
    }

    fn queue(result: TunnResult<'_>, out: &mut VecDeque<Vec<u8>>, waiting: &mut Option<Instant>, now: Instant) -> bool {
        match result {
            TunnResult::WriteToNetwork(d) => {
                if d.first() == Some(&HANDSHAKE_INIT) {
                    waiting.get_or_insert(now);
                }
                out.push_back(d.to_vec());
                true
            }
            TunnResult::Err(e) => {
                log::debug!("WireGuard: {e:?}");
                false
            }
            _ => false,
        }
    }

    /// Verarbeitet ein UDP-Datagramm; ein entschlüsseltes IPv4-Paket geht mit Quelladresse an `deliver`.
    pub(crate) fn receive(&mut self, datagram: &[u8], now: Instant, mut deliver: impl FnMut(Ipv4Addr, &[u8])) {
        if self.buf.len() < datagram.len().max(148) {
            self.buf.resize(datagram.len(), 0);
        }
        let kind = datagram.first().copied().unwrap_or(0);
        let from = self.address().map(|a| a.ip());
        let result = self.tunn.decapsulate(from, datagram, &mut self.buf);
        if !matches!(result, TunnResult::Err(_)) && matches!(kind, HANDSHAKE_RESPONSE | DATA) {
            self.waiting_since = None;
            self.expecting_since = None;
        }
        match result {
            TunnResult::WriteToTunnelV4(packet, src) => deliver(src, packet),
            // Im Tunnel wird nur IPv4 gesprochen.
            TunnResult::WriteToTunnelV6(..) | TunnResult::Done => {}
            result => {
                // Nach einer Antwort ans Netz warten eventuell noch Pakete auf die neue Sitzung.
                let mut more = Self::queue(result, &mut self.out, &mut self.waiting_since, now);
                while more {
                    let next = self.tunn.decapsulate(None, &[], &mut self.buf);
                    more = Self::queue(next, &mut self.out, &mut self.waiting_since, now);
                }
            }
        }
    }

    fn handshake(&mut self, now: Instant) {
        let r = self.tunn.format_handshake_initiation(&mut self.buf, true);
        Self::queue(r, &mut self.out, &mut self.waiting_since, now);
    }

    // ───────────── Socket und Adresse ─────────────

    /// Regelmäßig (≤ 250 ms) aufzurufen.
    pub(crate) fn tick(&mut self, now: Instant) {
        // Ohne Socket liefen die Versuche ins Leere und verfälschten die Wartezeit.
        if self.socket.is_some() {
            let r = self.tunn.update_timers(&mut self.buf);
            Self::queue(r, &mut self.out, &mut self.waiting_since, now);
            if !self.has_session() {
                // Läuft schon ein Versuch, ist das wirkungslos; nach ConnectionExpired beginnt hier der nächste.
                let r = self.tunn.format_handshake_initiation(&mut self.buf, false);
                Self::queue(r, &mut self.out, &mut self.waiting_since, now);
            }
            // boringtun bemerkt einen toten Weg erst nach 15 s; unbeantwortete TCP-Segmente verraten ihn früher.
            if [self.waiting_since, self.expecting_since].iter().flatten().any(|t| now - *t >= RECOVER_AFTER)
                && self.recovered_at.is_none_or(|t| now - t >= RECOVER_INTERVAL)
            {
                self.recovered_at = Some(now);
                log::info!("WireGuard: keine Antwort von {}, baue den Weg neu auf", self.endpoint.host);
                if self.addrs.len() > 1 {
                    self.current = (self.current + 1) % self.addrs.len();
                }
                self.resolve_at = Some(now);
                self.open(now);
            }
            self.check_route(now);
        } else if !self.addrs.is_empty() && self.opened_at.is_none_or(|t| now - t >= REOPEN_INTERVAL) {
            self.open(now);
        }
    }

    /// Netzwechsel: neuer Socket sofort, neue Adresse, sobald die Auflösung fertig ist. Die Sitzung bleibt.
    pub(crate) fn rebind(&mut self, now: Instant) {
        self.waiting_since = None;
        self.expecting_since = None;
        self.resolve_backoff = Duration::from_secs(1);
        self.resolve_at = Some(now);
        if !self.addrs.is_empty() {
            self.open(now);
        }
    }

    /// Ein verbundener Socket behält seine Quelladresse; hat das System inzwischen einen anderen Weg gewählt
    /// (WLAN → Mobilfunk), wird er ersetzt, ohne erst auf Zeitüberschreitungen zu warten.
    fn check_route(&mut self, now: Instant) {
        if now - self.route_checked_at < ROUTE_CHECK_INTERVAL {
            return;
        }
        self.route_checked_at = now;
        let (Some(socket), Some(addr)) = (&self.socket, self.address()) else { return };
        let used = socket.local_addr().map(|a| a.ip());
        let wanted = connected(addr).and_then(|s| s.local_addr()).map(|a| a.ip());
        match (used, wanted) {
            (Ok(used), Ok(wanted)) if used != wanted => {
                if self.new_source.replace(wanted) == Some(wanted) {
                    log::info!("WireGuard: Netz gewechselt, erneuere UDP-Socket");
                    self.rebind(now);
                }
            }
            _ => self.new_source = None,
        }
    }

    fn open(&mut self, now: Instant) {
        self.opened_at = Some(now);
        self.new_source = None;
        self.socket = None;
        self.out.clear();
        let n = self.addrs.len();
        for i in (0..n).map(|i| (self.current + i) % n) {
            match connected(self.addrs[i]).and_then(UdpSocket::from_std) {
                Ok(socket) => {
                    self.socket = Some(socket);
                    self.current = i;
                    self.open_error = None;
                    // Beides teilt der Gegenstelle unsere neue Adresse mit: das Keepalive mit der laufenden Sitzung,
                    // der Handshake auch dann, wenn sie unsere Sitzung nicht mehr kennt.
                    if self.has_session() {
                        let r = self.tunn.encapsulate(&[], &mut self.buf);
                        Self::queue(r, &mut self.out, &mut self.waiting_since, now);
                    }
                    self.handshake(now);
                    return;
                }
                Err(e) => {
                    log::debug!("WireGuard: kein Weg zu {}: {e}", self.addrs[i]);
                    self.open_error = Some(format!("kein Netzwerkweg zu {}: {}", self.addrs[i], describe(&e)));
                }
            }
        }
    }

    fn broken(&mut self, e: &io::Error, now: Instant) {
        log::info!("WireGuard: UDP-Socket unbrauchbar ({e}), lege ihn neu an");
        self.open_error = Some(format!("Senden an {} nicht möglich: {}", self.endpoint.host, describe(e)));
        self.socket = None;
        self.out.clear();
        self.resolve_at.get_or_insert(now);
        if self.opened_at.is_none_or(|t| now - t >= REOPEN_INTERVAL) {
            self.open(now);
        }
    }

    pub(crate) fn wants_resolve(&mut self, now: Instant) -> bool {
        !self.resolving && self.resolve_at.is_some_and(|t| now >= t)
    }

    pub(crate) fn resolve_started(&mut self) {
        self.resolving = true;
        self.resolve_at = None;
    }

    pub(crate) fn resolved(&mut self, result: io::Result<Vec<SocketAddr>>, now: Instant) {
        self.resolving = false;
        let result = match result {
            Ok(addrs) if addrs.is_empty() => Err(io::Error::new(io::ErrorKind::NotFound, "keine Adresse gefunden")),
            r => r,
        };
        match result {
            Ok(addrs) => {
                self.resolve_error = None;
                self.resolve_backoff = Duration::from_secs(1);
                let kept = self.address().and_then(|a| addrs.iter().position(|b| *b == a));
                self.addrs = addrs;
                self.current = kept.unwrap_or(0);
                if kept.is_none() || self.socket.is_none() {
                    self.open(now);
                }
            }
            Err(e) => {
                log::info!("WireGuard: {} nicht auflösbar: {e}", self.endpoint.host);
                self.resolve_error = Some(format!("{} ist nicht auflösbar: {}", self.endpoint.host, describe(&e)));
                self.resolve_at = Some(now + self.resolve_backoff);
                self.resolve_backoff = (self.resolve_backoff * 2).min(RESOLVE_BACKOFF_MAX);
            }
        }
    }

    // ───────────── UDP ─────────────

    /// Liest höchstens `limit` Datagramme; `true`, wenn vermutlich noch mehr anliegen.
    pub(crate) fn read_datagrams(&mut self, buf: &mut [u8], limit: usize, now: Instant, mut deliver: impl FnMut(Ipv4Addr, &[u8])) -> bool {
        for _ in 0..limit {
            let Some(socket) = &self.socket else { return false };
            match socket.try_recv(buf) {
                Ok(n) => self.receive(&buf[..n], now, &mut deliver),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return false,
                // ICMP „Port unreachable“: die Gegenstelle ist gerade nicht da, kommt aber vielleicht wieder.
                Err(e) if is_transient(&e) => {}
                Err(e) => {
                    self.broken(&e, now);
                    return false;
                }
            }
        }
        true
    }

    pub(crate) fn flush(&mut self, now: Instant) {
        let mut refused = 0;
        while let Some(datagram) = self.out.front() {
            let Some(socket) = &self.socket else {
                self.out.clear();
                return;
            };
            match socket.try_send(datagram) {
                Ok(_) => {
                    self.out.pop_front();
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                // Meldet ein früheres Paket; dieses hier wurde nicht gesendet und wird deshalb wiederholt.
                Err(e) if is_transient(&e) && refused < 3 => refused += 1,
                Err(e) if is_transient(&e) || is_too_big(&e) => {
                    self.out.pop_front();
                }
                Err(e) => {
                    self.broken(&e, now);
                    // Höchstens ein neuer Versuch, weil `broken` den Neuaufbau zeitlich begrenzt.
                }
            }
        }
    }
}

fn is_transient(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::Interrupted | io::ErrorKind::OutOfMemory)
}

/// EMSGSIZE hat keine stabile `ErrorKind`.
fn is_too_big(e: &io::Error) -> bool {
    const EMSGSIZE: i32 = 90;
    e.raw_os_error() == Some(EMSGSIZE)
}

/// Neuer, mit `addr` verbundener Socket. `connect` sendet bei UDP nichts, wählt aber Weg und Quelladresse.
fn connected(addr: SocketAddr) -> io::Result<std::net::UdpSocket> {
    let any: SocketAddr = if addr.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
    let socket = std::net::UdpSocket::bind(any)?;
    // Nur eine Bitte: mit dem Vorgabewert gehen bei schnellen Schüben Pakete verloren, bevor der Task sie abholt.
    if let Err(e) = socket2::SockRef::from(&socket).set_recv_buffer_size(UDP_RECV_BUFFER) {
        log::debug!("WireGuard: UDP-Empfangspuffer: {e}");
    }
    socket.set_nonblocking(true)?;
    socket.connect(addr)?;
    Ok(socket)
}

pub(crate) fn describe(e: &io::Error) -> String {
    use io::ErrorKind::*;
    match e.kind() {
        NetworkUnreachable | NetworkDown => "kein Netzwerk".to_owned(),
        HostUnreachable => "Gerät nicht erreichbar".to_owned(),
        ConnectionRefused => "Verbindung abgelehnt".to_owned(),
        ConnectionReset => "Verbindung zurückgesetzt".to_owned(),
        TimedOut => "Zeitüberschreitung".to_owned(),
        PermissionDenied => "vom System nicht erlaubt".to_owned(),
        _ => {
            let s = e.to_string();
            // Text der Systemauflösung (getaddrinfo)
            match s.strip_prefix("failed to lookup address information: ") {
                Some(_) => "Name nicht gefunden oder keine Internetverbindung".to_owned(),
                None => s,
            }
        }
    }
}
