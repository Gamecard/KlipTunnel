//! Ergänzt smoltcp 0.14 auf Paketebene, ohne smoltcp zu verändern. Was davon smoltcp inzwischen selbst kann, wurde
//! gegen Kernel-WireGuard gemessen (Dezember 2026); es blieb, was smoltcp nicht gleich gut macht:
//!
//! * Wiederholung: smoltcp wertet eingehende SACK-Blöcke nicht aus, wiederholt nach einem Timeout (frühestens 1 s)
//!   alles Unbestätigte und wiederholt ein verlorenes FIN nie, wenn nur noch das FIN offen ist und drei doppelte ACKs
//!   kommen. [`Flow`] übernimmt die Wiederholung selbst, wertet SACK aus und verwirft die Wiederholungen von smoltcp.
//!   Ohne sie: Upload bei 1 % Verlust 4,2 statt 7–10 Mbit/s, bei 3 % 0,8 statt 2,5–3,9 Mbit/s mit 33 % Mehraufwand.
//! * Staukontrolle: [`Flow`] hält Segmente über dem Staufenster zurück; nach einem Verlust richtet sich das Fenster
//!   nach der gemessenen Bandbreite (wie TCP Westwood), damit Funkverluste ohne Stau kaum bremsen. Reno und Cubic aus
//!   smoltcp lagen bei 1 % Verlust bei 1,2–1,3 Mbit/s. Die Features `socket-tcp-cubic`/`-reno` nicht einschalten:
//!   Cubic ist dann ab Werk aktiv und bremst zusammen mit dieser Schicht auf 1,4 Mbit/s.
//! * SACK beim Empfang: smoltcp meldet einen Block je ACK. Reine ACKs ohne Optionen bekommen hier bis zu vier Blöcke,
//!   doppelt Empfangenes wird als DSACK gemeldet (das kann smoltcp nicht). smoltcps Block zu ersetzen brachte nichts.
//! * Fensternachfrage: smoltcp fragt bei geschlossenem Fenster erst nach seinem Timeout (frühestens 1 s) nach, hier
//!   nach 250 ms. Ist beim Schließen noch etwas unterwegs, wirkt dessen Wiederholung als Nachfrage.

use std::{
    collections::{HashMap, VecDeque},
    time::Duration,
};

use smoltcp::{
    time::Instant,
    wire::{IpAddress, Ipv4Packet, TcpPacket, TcpSeqNumber},
};

/// Abstand des Timeouts zur Laufzeit, wie bei Linux: sonst käme er bei gleichmäßiger Laufzeit der SACK-Auswertung zuvor.
const MIN_RTO_MARGIN: Duration = Duration::from_millis(200);
const INITIAL_RTO: Duration = Duration::from_secs(1);
/// Niedriger als üblich, damit es nach einem Funkloch oder Netzwechsel rasch weitergeht.
const MAX_RTO: Duration = Duration::from_secs(4);
/// So viel Daten müssen nach einer Lücke angekommen sein, damit sie als Verlust gilt (drei volle Segmente).
const LOSS_EVIDENCE: u32 = 3 * 1200;
const PROBE_INTERVAL: Duration = Duration::from_millis(250);
const MSS: u32 = 1380;
const INITIAL_WINDOW: u32 = 10 * MSS;
const MAX_WINDOW: u32 = 1 << 20;
const MAX_RANGES: usize = 40;
/// Mehr passt nicht in den Empfangspuffer; alles andere ist Unsinn.
const MAX_AHEAD: u32 = 1 << 20;

/// Vergleich im umlaufenden Nummernraum: `a` liegt vor `b`
fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Die für uns wichtigen Felder eines TCP/IPv4-Pakets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub src_port: u16,
    pub dst_port: u16,
    seq: u32,
    ack: Option<u32>,
    pub syn: bool,
    fin: bool,
    rst: bool,
    offered: u16,
    payload: u32,
    tcp_at: usize,
    data_at: usize,
}

impl Segment {
    pub(crate) fn parse(p: &[u8]) -> Option<Self> {
        let first = *p.first()?;
        let tcp_at = usize::from(first & 0x0F) * 4;
        if first >> 4 != 4 || tcp_at < 20 || *p.get(9)? != 6 {
            return None;
        }
        let t = p.get(tcp_at..)?.get(..20)?;
        let word = |i: usize| u32::from_be_bytes([t[i], t[i + 1], t[i + 2], t[i + 3]]);
        let data_at = tcp_at + usize::from(t[12] >> 4) * 4;
        if data_at < tcp_at + 20 || data_at > p.len() {
            return None;
        }
        Some(Self {
            src_port: u16::from_be_bytes([t[0], t[1]]),
            dst_port: u16::from_be_bytes([t[2], t[3]]),
            seq: word(4),
            ack: (t[13] & 0x10 != 0).then_some(word(8)),
            fin: t[13] & 0x01 != 0,
            syn: t[13] & 0x02 != 0,
            rst: t[13] & 0x04 != 0,
            offered: u16::from_be_bytes([t[14], t[15]]),
            payload: (p.len() - data_at) as u32,
            tcp_at,
            data_at,
        })
    }

    /// Belegter Nummernraum; alles über null muss bestätigt werden.
    fn len(&self) -> u32 {
        self.payload + u32::from(self.syn) + u32::from(self.fin)
    }

    pub(crate) fn wants_reply(&self) -> bool {
        !self.rst && self.len() > 0
    }

    /// Ruft `f` für jede TCP-Option mit Art und Inhalt auf.
    fn options(&self, p: &[u8], mut f: impl FnMut(u8, &[u8])) {
        let mut o = &p[self.tcp_at + 20..self.data_at];
        while let Some((&kind, rest)) = o.split_first() {
            match kind {
                0 => return,
                1 => o = rest,
                _ => {
                    let Some(len) = rest.first().map(|l| usize::from(*l)).filter(|l| *l >= 2 && *l <= o.len()) else {
                        return;
                    };
                    f(kind, &o[2..len]);
                    o = &o[len..];
                }
            }
        }
    }
}

struct Sent {
    start: u32,
    end: u32,
    at: Instant,
    /// Vom Empfänger per SACK gemeldet
    arrived: bool,
    /// Mindestens einmal wiederholt
    again: bool,
    /// Neu oder verloren; geht hinaus, sobald das Staufenster Platz hat
    waiting: bool,
    packet: Vec<u8>,
}

impl Sent {
    fn len(&self) -> u32 {
        self.end.wrapping_sub(self.start)
    }

    fn in_flight(&self) -> bool {
        !self.arrived && !self.waiting
    }
}

/// Staufenster einer Verbindung
struct Window {
    size: u32,
    threshold: u32,
    /// Bytes/s, gemessen an den Bestätigungen
    bandwidth: u64,
    delivered: u32,
    measured_at: Option<Instant>,
    rtt_min: Option<Duration>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            size: INITIAL_WINDOW,
            threshold: MAX_WINDOW,
            bandwidth: 0,
            delivered: 0,
            measured_at: None,
            rtt_min: None,
        }
    }
}

impl Window {
    /// `full`: das Fenster war ausgeschöpft; nur dann sagt die Bestätigung etwas über seine Größe.
    fn delivered(&mut self, bytes: u32, full: bool, now: Instant) {
        if full {
            let step = if self.size < self.threshold {
                bytes
            } else {
                (u64::from(MSS) * u64::from(bytes) / u64::from(self.size)) as u32
            };
            self.size = (self.size + step).min(MAX_WINDOW);
        }
        self.delivered = self.delivered.saturating_add(bytes);
        let since = *self.measured_at.get_or_insert(now);
        let elapsed = Duration::from(now - since);
        if self.rtt_min.is_some_and(|rtt| elapsed >= rtt.max(Duration::from_millis(1))) {
            let rate = (u128::from(self.delivered) * 1_000_000 / elapsed.as_micros()) as u64;
            self.bandwidth = rate.max((self.bandwidth * 3 + rate) / 4);
            self.delivered = 0;
            self.measured_at = Some(now);
        }
    }

    /// So viel passt auf den Weg, ohne eine Warteschlange zu füllen.
    fn lost(&mut self) {
        let path = match self.rtt_min {
            Some(rtt) if self.bandwidth > 0 => u128::from(self.bandwidth) * rtt.as_micros() / 1_000_000,
            _ => u128::from(self.size / 2),
        };
        self.threshold = (path.min(self.size.into()) as u32).max(4 * MSS);
        self.size = self.threshold;
    }

    fn timeout(&mut self) {
        self.lost();
        self.size = 2 * MSS;
        // Nach einem Funkloch oder Netzwechsel gelten andere Laufzeiten.
        self.rtt_min = None;
    }
}

#[derive(Default)]
pub(crate) struct Flow {
    sack: bool,
    // Senderichtung
    sent: VecDeque<Sent>,
    una: u32,
    high: u32,
    started: bool,
    highest_sacked: Option<u32>,
    dup_acks: u32,
    rtt: Option<(Duration, Duration)>,
    /// Timeouts in Folge ohne Fortschritt
    timeouts: u32,
    window: Window,
    /// Verluste vor dieser Nummer gehören zum selben Stau.
    recover: Option<u32>,
    /// Die Gegenstelle nimmt nichts mehr an: Zeitpunkt der nächsten Nachfrage und bisherige Zahl
    closed: Option<(Instant, u32)>,
    /// IP- und TCP-Kopf für Nachfragen
    header: Option<(Vec<u8>, usize)>,
    /// FIN gesendet: das Fenster der Gegenstelle ist gleichgültig
    finished: bool,
    // Empfangsrichtung: angekommene Bereiche, der jüngste zuerst
    ranges: VecDeque<(u32, u32)>,
    /// Doppelt angekommen; Linux lernt daraus, dass Pakete nur vertauscht waren (DSACK, RFC 2883).
    duplicate: Option<(u32, u32)>,
    last_ack: Option<u32>,
    /// Zuletzt angebotenes Empfangsfenster, wie im Paket (skaliert)
    offered: u16,
}

impl Flow {
    fn rto(&self) -> Duration {
        let base = self.rtt.map_or(INITIAL_RTO, |(rtt, var)| rtt + (4 * var).max(MIN_RTO_MARGIN));
        (base * (1 << self.timeouts.min(5))).min(MAX_RTO)
    }

    fn sample(&mut self, t: Duration) {
        self.window.rtt_min = Some(self.window.rtt_min.map_or(t, |min| min.min(t)));
        self.rtt = Some(match self.rtt {
            None => (t, t / 2),
            Some((rtt, var)) => ((rtt * 7 + t) / 8, (var * 3 + rtt.abs_diff(t)) / 4),
        });
    }

    fn incoming(&mut self, s: &Segment, packet: &[u8], now: Instant) {
        if s.rst {
            self.sent.clear();
            return;
        }
        if s.syn {
            let mut sack = false;
            s.options(packet, |kind, _| sack |= kind == 4);
            self.sack = sack;
        }
        if let Some(ack) = s.ack.filter(|a| self.started && !before(*a, self.una) && !before(self.high, *a)) {
            if s.offered > 0 || s.syn {
                self.closed = None;
            } else {
                self.closed.get_or_insert((now + PROBE_INTERVAL.into(), 0));
            }
            let full = self.in_flight() + MSS >= self.window.size;
            let mut delivered = self.acknowledged(ack, s.len() == 0, now);
            let (una, high) = (self.una, self.high);
            s.options(packet, |kind, data| {
                if kind != 5 {
                    return;
                }
                for b in data.as_chunks::<8>().0 {
                    let word = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                    let (l, r) = (word(0), word(4));
                    // Blöcke vor der Bestätigung melden nur doppelt Angekommenes (DSACK).
                    if !before(una, l) || !before(l, r) || before(high, r) {
                        continue;
                    }
                    for e in &mut self.sent {
                        if !e.arrived && !before(e.start, l) && !before(r, e.end) {
                            e.arrived = true;
                            delivered += e.len();
                        }
                    }
                    if self.highest_sacked.is_none_or(|h| before(h, r)) {
                        self.highest_sacked = Some(r);
                    }
                }
            });
            if delivered > 0 {
                self.window.delivered(delivered, full, now);
            }
        }
        if s.payload > 0 && !s.syn {
            self.received(s.seq, s.seq.wrapping_add(s.payload));
        }
    }

    /// Liefert, wie viel davon noch nicht als angekommen bekannt war.
    fn acknowledged(&mut self, ack: u32, empty: bool, now: Instant) -> u32 {
        if ack == self.una {
            if empty && !self.sent.is_empty() {
                self.dup_acks += 1;
            }
            return 0;
        }
        self.una = ack;
        self.dup_acks = 0;
        self.timeouts = 0;
        let mut sample = None;
        let mut delivered = 0;
        while let Some(e) = self.sent.front_mut() {
            if before(ack, e.end) {
                if before(e.start, ack) {
                    delivered += ack.wrapping_sub(e.start);
                    // Manche Empfänger nehmen Daten an, das FIN desselben Segments aber erst einzeln.
                    if let Some(s) = Segment::parse(&e.packet) {
                        cut_front(&mut e.packet, &s, ack.wrapping_sub(e.start));
                    }
                    e.start = ack;
                }
                break;
            }
            // Per SACK früher bestätigte oder wiederholte Segmente verfälschen die Laufzeit.
            if !e.again && !e.arrived {
                sample = Some(e.at);
            }
            if !e.arrived {
                delivered += e.len();
            }
            self.sent.pop_front();
        }
        if let Some(at) = sample {
            self.sample((now - at).into());
        }
        if self.highest_sacked.is_some_and(|h| !before(ack, h)) {
            self.highest_sacked = None;
        }
        if self.recover.is_some_and(|r| !before(ack, r)) {
            self.recover = None;
        }
        delivered
    }

    fn in_flight(&self) -> u32 {
        self.sent.iter().filter(|e| e.in_flight()).map(Sent::len).sum()
    }

    fn received(&mut self, mut l: u32, mut r: u32) {
        if self.last_ack.is_some_and(|a| !before(a, r)) || self.ranges.iter().any(|&(a, b)| !before(l, a) && !before(b, r)) {
            self.duplicate = Some((l, r));
        }
        self.ranges.retain(|&(a, b)| {
            let touches = !before(b, l) && !before(r, a);
            if touches {
                l = if before(a, l) { a } else { l };
                r = if before(r, b) { b } else { r };
            }
            !touches
        });
        self.ranges.push_front((l, r));
        self.ranges.truncate(MAX_RANGES);
    }

    /// `false`: Paket nicht senden.
    fn outgoing(&mut self, s: &Segment, packet: &mut Vec<u8>, now: Instant) -> bool {
        if s.rst {
            self.sent.clear();
            return true;
        }
        let mut s = *s;
        // Auch ein geändertes Fenster muss hinaus: smoltcp hält es für gesendet.
        let news = s.offered != self.offered || s.ack.is_some_and(|a| self.last_ack.is_none_or(|l| before(l, a)));
        self.last_ack = s.ack.or(self.last_ack);
        if !s.syn {
            self.offered = s.offered;
        }
        if !s.syn {
            self.finished |= s.fin;
            if self.header.is_none() {
                self.header = Some((packet[..s.tcp_at + 20].to_vec(), s.tcp_at));
            }
        }
        if s.len() > 0 {
            if self.send_data(&s, packet, now) {
                return true;
            }
            if !news || s.syn {
                return false;
            }
            packet.truncate(s.data_at);
            finish(packet, s.tcp_at, |tcp, _| {
                tcp.set_fin(false);
                tcp.set_psh(false);
            });
            (s.payload, s.fin) = (0, false);
        }
        if let (Some(ack), true) = (s.ack, self.sack) {
            self.ranges.retain(|&(l, r)| before(ack, r) && l.wrapping_sub(ack) as i32 <= MAX_AHEAD as i32);
            if s.data_at == s.tcp_at + 20 {
                // Ein Bereich, der an der Bestätigung anschließt, ist keiner hinter einer Lücke.
                let gaps = self.ranges.iter().filter(|(l, _)| before(ack, *l)).copied();
                let blocks: Vec<_> = self.duplicate.take().into_iter().chain(gaps).take(4).collect();
                append_sack(packet, s.tcp_at, &blocks);
            }
        }
        true
    }

    /// `true`: sofort senden. Sonst ist das Segment schon unterwegs oder wartet auf Platz im Staufenster.
    fn send_data(&mut self, s: &Segment, packet: &mut Vec<u8>, now: Instant) -> bool {
        let (mut start, end) = (s.seq, s.seq.wrapping_add(s.len()));
        if !self.started {
            (self.started, self.una, self.high) = (true, start, start);
        }
        if before(self.high, end) {
            if before(start, self.high) {
                // Teils wiederholt, teils neu: nur den neuen Teil senden.
                cut_front(packet, s, self.high.wrapping_sub(start));
                start = self.high;
            }
            // Wartet schon etwas, darf Neues nicht überholen.
            let waiting = self.sent.iter().any(|e| e.waiting) || self.in_flight() >= self.window.size || self.timeouts > 0;
            let packet = packet.clone();
            self.sent.push_back(Sent { start, end, at: now, arrived: false, again: false, waiting, packet });
            self.high = end;
            return !waiting;
        }
        // Was hier verfolgt wird, wiederholt `resend`. Alles andere (z. B. das TCP-Keepalive, ein Byte vor dem
        // Fenster) geht durch.
        !self.sent.iter().any(|e| before(e.start, end) && before(start, e.end))
    }

    /// Ab wann dieses Stück als verloren gilt; `None`, solange nichts dafür spricht.
    fn lost_at(&self, index: usize, e: &Sent) -> Option<Instant> {
        if !e.in_flight() {
            return None;
        }
        let overtaken = if self.sack {
            self.highest_sacked.is_some_and(|h| h.wrapping_sub(e.end) as i32 >= LOSS_EVIDENCE as i32)
        } else {
            index == 0 && self.dup_acks >= 3
        };
        // Etwas mehr als eine Laufzeit abwarten: überholte Pakete sind oft nur vertauscht (wie RACK, RFC 8985).
        let wait = match self.rtt {
            Some((rtt, var)) if e.again => rtt * 5 / 4 + 4 * var,
            Some((rtt, _)) => rtt * 5 / 4,
            None => MIN_RTO_MARGIN,
        };
        overtaken.then(|| e.at + wait.into())
    }

    /// Sendet, was verloren ist oder auf Platz im Staufenster wartet.
    fn resend(&mut self, now: Instant, out: &mut VecDeque<Vec<u8>>) {
        let mut first_loss = false;
        for i in 0..self.sent.len() {
            if self.lost_at(i, &self.sent[i]).is_some_and(|at| at <= now) {
                let e = &mut self.sent[i];
                (e.waiting, e.again) = (true, true);
                first_loss |= self.recover.is_none();
                self.recover.get_or_insert(self.high);
            }
        }
        if first_loss {
            self.window.lost();
        }
        if self.timeout_at().is_some_and(|at| at <= now) {
            if self.timeouts == 0 {
                self.window.timeout();
                self.recover = Some(self.high);
            }
            self.timeouts += 1;
            // SACK-Meldungen darf der Empfänger zurücknehmen (RFC 2018); steht er trotzdem still, gelten sie nicht mehr.
            if self.timeouts > 1 || self.sent[0].arrived {
                self.sent.iter_mut().for_each(|e| e.arrived = false);
                self.highest_sacked = None;
            }
            for e in self.sent.iter_mut().filter(|e| e.in_flight()) {
                (e.waiting, e.again) = (true, true);
            }
        }
        // Nach einem Timeout sondiert das erste Stück den Weg; der Rest folgt, sobald eine Bestätigung kommt.
        // Nach einem ersten Verlust geht die Wiederholung sofort hinaus, auch wenn das Fenster noch voll ist.
        let mut in_flight = self.in_flight();
        let mut free = first_loss;
        for e in self.sent.iter_mut().filter(|e| e.waiting) {
            let fits = if self.timeouts > 0 { in_flight == 0 } else { in_flight < self.window.size };
            if !fits && !free {
                break;
            }
            free = false;
            in_flight += e.len();
            e.send(now, self.last_ack, self.offered, out);
        }
    }

    /// Fragt nach dem Empfangsfenster der Gegenstelle. Solange Daten unterwegs sind, leistet das deren Wiederholung.
    fn probe(&mut self, now: Instant, out: &mut VecDeque<Vec<u8>>) {
        let (Some((at, count)), Some((header, tcp_at)), Some(ack)) = (self.closed, &self.header, self.last_ack) else {
            return;
        };
        if at > now || self.finished || !self.sent.is_empty() {
            return;
        }
        // Ein Byte vor dem Fenster: der Empfänger verwirft es und antwortet mit seinem aktuellen Stand.
        let mut packet = header.clone();
        packet.push(0);
        finish(&mut packet, *tcp_at, |tcp, _| {
            tcp.set_header_len(20);
            tcp.set_psh(false);
            tcp.set_seq_number(TcpSeqNumber(self.una.wrapping_sub(1) as i32));
            tcp.set_ack_number(TcpSeqNumber(ack as i32));
            tcp.set_window_len(self.offered);
        });
        out.push_back(packet);
        self.closed = Some((now + (PROBE_INTERVAL * (2 << count.min(2))).into(), count + 1));
    }

    fn probe_at(&self) -> Option<Instant> {
        self.closed.filter(|_| self.sent.is_empty() && !self.finished && self.header.is_some()).map(|(at, _)| at)
    }

    /// Gilt dem ältesten Stück unterwegs, nicht dem vordersten: das kann hinter einem Fenster voller ebenfalls verlorener
    /// Stücke warten. Ist alles angekommen, aber nicht bestätigt, hat der Empfänger seine SACK-Meldung zurückgenommen.
    fn timeout_at(&self) -> Option<Instant> {
        let oldest = self.sent.iter().filter(|e| e.in_flight()).map(|e| e.at).min();
        let sent = oldest.or_else(|| self.sent.front().filter(|e| e.arrived).map(|e| e.at))?;
        Some(sent + self.rto().into())
    }

    /// Wann `resend` spätestens wieder etwas zu tun hat
    fn deadline(&self) -> Option<Instant> {
        let lost = self.sent.iter().enumerate().filter_map(|(i, e)| self.lost_at(i, e));
        lost.chain(self.timeout_at()).chain(self.probe_at()).min()
    }
}

impl Sent {
    fn send(&mut self, now: Instant, ack: Option<u32>, offered: u16, out: &mut VecDeque<Vec<u8>>) {
        self.at = now;
        self.waiting = false;
        // Linux verwirft Segmente mit zu alter Bestätigung (RFC 5961).
        if let (Some(s), Some(ack)) = (Segment::parse(&self.packet).filter(|s| !s.syn), ack) {
            finish(&mut self.packet, s.tcp_at, |tcp, _| {
                tcp.set_ack_number(TcpSeqNumber(ack as i32));
                tcp.set_window_len(offered);
            });
        }
        out.push_back(self.packet.clone());
    }
}

/// Hängt SACK-Blöcke an ein ACK ohne Daten und ohne Optionen.
fn append_sack(packet: &mut Vec<u8>, tcp_at: usize, blocks: &[(u32, u32)]) {
    if blocks.is_empty() {
        return;
    }
    packet.extend([1, 1, 5, 2 + 8 * blocks.len() as u8]);
    for (l, r) in blocks {
        packet.extend(l.to_be_bytes());
        packet.extend(r.to_be_bytes());
    }
    finish(packet, tcp_at, |tcp, len| tcp.set_header_len(len as u8));
}

/// Entfernt die ersten `n` Nummern eines Segments (ohne SYN) aus dem Paket.
fn cut_front(packet: &mut Vec<u8>, s: &Segment, n: u32) {
    packet.drain(s.data_at..s.data_at + n.min(s.payload) as usize);
    finish(packet, s.tcp_at, |tcp, _| tcp.set_seq_number(TcpSeqNumber(s.seq.wrapping_add(n) as i32)));
}

/// Passt Längen und Prüfsummen an; `change` bekommt die Länge des TCP-Teils.
fn finish(packet: &mut [u8], tcp_at: usize, change: impl FnOnce(&mut TcpPacket<&mut [u8]>, usize)) {
    let total = packet.len();
    let mut ip = Ipv4Packet::new_unchecked(&mut *packet);
    ip.set_total_len(total as u16);
    ip.fill_checksum();
    let (src, dst) = (IpAddress::Ipv4(ip.src_addr()), IpAddress::Ipv4(ip.dst_addr()));
    let mut tcp = TcpPacket::new_unchecked(&mut packet[tcp_at..]);
    change(&mut tcp, total - tcp_at);
    tcp.fill_checksum(&src, &dst);
}

/// Alle Verbindungen, nach lokalem Port.
#[derive(Default)]
pub(crate) struct Flows(HashMap<u16, Flow>);

impl Flows {
    pub(crate) fn open(&mut self, port: u16) {
        self.0.insert(port, Flow::default());
    }

    pub(crate) fn close(&mut self, port: u16) {
        self.0.remove(&port);
    }

    pub(crate) fn incoming(&mut self, packet: &[u8], now: Instant) {
        if let Some(s) = Segment::parse(packet) {
            if let Some(flow) = self.0.get_mut(&s.dst_port) {
                flow.incoming(&s, packet, now);
            }
        }
    }

    pub(crate) fn outgoing(&mut self, packet: &mut Vec<u8>, now: Instant) -> bool {
        match Segment::parse(packet) {
            Some(s) => self.0.get_mut(&s.src_port).is_none_or(|flow| flow.outgoing(&s, packet, now)),
            None => true,
        }
    }

    /// Nach jeder Verarbeitung aufzurufen. Liefert den Zeitpunkt, zu dem spätestens der nächste Aufruf nötig ist.
    pub(crate) fn resend(&mut self, now: Instant, out: &mut VecDeque<Vec<u8>>) -> Option<Instant> {
        let deadlines = self.0.values_mut().filter_map(|flow| {
            flow.resend(now, out);
            flow.probe(now, out);
            flow.deadline()
        });
        deadlines.min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYN: u8 = 2;
    const ACK: u8 = 0x10;

    fn packet(flags: u8, seq: u32, ack: u32, options: &[u8], payload: usize) -> Vec<u8> {
        let mut p = vec![0u8; 40];
        (p[0], p[9]) = (0x45, 6);
        p[12..20].copy_from_slice(&[10, 0, 0, 2, 10, 0, 0, 1]);
        p[20..24].copy_from_slice(&[0, 1, 0, 1]);
        p[24..28].copy_from_slice(&seq.to_be_bytes());
        p[28..32].copy_from_slice(&ack.to_be_bytes());
        p[32] = ((5 + options.len() / 4) << 4) as u8;
        (p[33], p[34]) = (flags, 1);
        p.extend(options);
        p.resize(p.len() + payload, 0);
        p
    }

    struct Pair(Flows);
    impl Pair {
        /// Verbindung mit 100 ms Laufzeit, eigene Daten ab 1001, fremde ab 501
        fn new(sack: bool) -> Self {
            let mut p = Self(Flows::default());
            p.0.open(1);
            assert!(p.send(0, SYN, 1000, 0, 0).is_some());
            p.recv(100, &packet(SYN | ACK, 500, 1001, if sack { &[1, 1, 4, 2] } else { &[] }, 0));
            p
        }
        fn send(&mut self, ms: i64, flags: u8, seq: u32, ack: u32, payload: usize) -> Option<Vec<u8>> {
            let mut p = packet(flags, seq, ack, &[], payload);
            self.0.outgoing(&mut p, Instant::from_millis(ms)).then_some(p)
        }
        fn recv(&mut self, ms: i64, p: &[u8]) {
            self.0.incoming(p, Instant::from_millis(ms));
        }
    }

    fn sack(blocks: &[(u32, u32)]) -> Vec<u8> {
        let mut o = vec![1, 1, 5, 2 + 8 * blocks.len() as u8];
        for (l, r) in blocks {
            o.extend(l.to_be_bytes());
            o.extend(r.to_be_bytes());
        }
        o
    }

    #[test]
    fn parse_segments() {
        let p = packet(ACK, 1, 2, &[], 5);
        let s = Segment::parse(&p).unwrap();
        assert_eq!((s.seq, s.ack, s.payload, s.wants_reply()), (1, Some(2), 5, true));
        assert!(!Segment::parse(&packet(ACK, 1, 2, &[], 0)).unwrap().wants_reply());
        assert!(Segment::parse(&packet(ACK | 1, 1, 2, &[], 0)).unwrap().wants_reply());
        assert!(!Segment::parse(&packet(4, 1, 2, &[], 0)).unwrap().wants_reply());
        for n in 0..40 {
            assert_eq!(Segment::parse(&p[..n]), None);
        }
        // Kaputte Optionen dürfen nicht zu Panik führen.
        for o in [[5, 0, 0, 0], [5, 1, 0, 0], [5, 99, 0, 0], [1, 1, 1, 5], [5, 4, 0, 0]] {
            let p = packet(ACK, 1, 2, &o, 0);
            Segment::parse(&p).unwrap().options(&p, |k, d| assert_eq!((k, d.len()), (5, 2)));
        }
    }

    #[test]
    fn adds_sack_blocks() {
        let mut p = Pair::new(true);
        p.recv(110, &packet(ACK, 1501, 1001, &[], 1000));
        p.recv(111, &packet(ACK, 3501, 1001, &[], 1000));
        p.recv(112, &packet(ACK, 4501, 1001, &[], 500));
        let a = p.send(113, ACK, 1001, 501, 0).unwrap();
        assert_eq!(a[40..], sack(&[(3501, 5001), (1501, 2501)]));
        let ip = Ipv4Packet::new_checked(&a[..]).unwrap();
        assert!(ip.verify_checksum());
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        assert!(tcp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
        assert!(tcp.payload().is_empty());
        // Lücke gefüllt: nur noch der hintere Block, danach keiner mehr
        p.recv(114, &packet(ACK, 501, 1001, &[], 1000));
        assert_eq!(p.send(115, ACK, 1001, 2501, 0).unwrap()[40..], sack(&[(3501, 5001)]));
        p.recv(116, &packet(ACK, 2501, 1001, &[], 1000));
        assert_eq!(p.send(117, ACK, 1001, 5001, 0).unwrap().len(), 40);
        // Ohne SACK der Gegenseite bleibt das ACK unverändert.
        let mut p = Pair::new(false);
        p.recv(110, &packet(ACK, 1501, 1001, &[], 1000));
        assert_eq!(p.send(113, ACK, 1001, 501, 0).unwrap().len(), 40);
    }

    impl Pair {
        /// Nummern der wiederholten Segmente
        fn resend(&mut self, ms: i64) -> Vec<u32> {
            let mut out = VecDeque::new();
            self.0.resend(Instant::from_millis(ms), &mut out);
            out.iter().map(|p| Segment::parse(p).unwrap().seq).collect()
        }
    }

    #[test]
    fn repeats_only_what_is_lost() {
        let mut p = Pair::new(true);
        let seg = |i: u32| 1001 + i * 1380;
        for i in 0..8 {
            assert!(p.send(200, ACK, seg(i), 501, 1380).is_some());
        }
        // smoltcp fängt vorne an, obwohl alles unterwegs ist
        for i in 0..8 {
            assert!(p.send(230, ACK, seg(i), 501, 1380).is_none());
        }
        // Keepalive und neue Daten gehen immer durch, ebenso ein fälliges ACK
        assert!(p.send(230, ACK, 1000, 501, 1).is_some());
        assert!(p.send(230, ACK, seg(8), 501, 1380).is_some());
        let ack = p.send(230, ACK, seg(0), 999, 1380).unwrap();
        assert_eq!((ack.len(), Segment::parse(&ack).unwrap().ack), (40, Some(999)));
        assert_eq!(p.resend(231), []);
        // Segment 0 ist angekommen, 1 und 3 fehlen; 7 und 8 sind noch nicht als verloren erkennbar
        p.recv(300, &packet(ACK, 501, seg(1), &sack(&[(seg(4), seg(7)), (seg(2), seg(3))]), 0));
        assert_eq!(p.resend(301), []);
        assert_eq!(p.0.resend(Instant::from_millis(301), &mut VecDeque::new()), Some(Instant::from_millis(325)));
        assert_eq!(p.resend(325), [seg(1), seg(3)]);
        assert_eq!(p.resend(330), []);
        // Wiederholung von 1 kam an, die von 3 nicht; 7 und 8 sind auch da
        p.recv(400, &packet(ACK, 501, seg(3), &sack(&[(seg(4), seg(9))]), 0));
        assert_eq!(p.resend(401), []);
        assert_eq!(p.resend(700), [seg(3)]);
        p.recv(800, &packet(ACK, 501, seg(9), &[], 0));
        assert_eq!(p.resend(5000), []);
        assert!(p.0 .0[&1].sent.is_empty());
    }

    #[test]
    fn partly_new_segment_is_cut() {
        let mut p = Pair::new(true);
        p.send(200, ACK, 1001, 501, 1000).unwrap();
        // smoltcp hängt das FIN an die Wiederholung der letzten Daten.
        let fin = p.send(210, ACK | 1, 1001, 501, 1000).unwrap();
        let s = Segment::parse(&fin).unwrap();
        assert_eq!((s.seq, s.payload, s.fin), (2001, 0, true));
        let ip = Ipv4Packet::new_checked(&fin[..]).unwrap();
        assert!(ip.verify_checksum() && ip.total_len() == 40);
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        assert!(tcp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
        let mixed = p.send(220, ACK | 1, 1501, 501, 1500).unwrap();
        let s = Segment::parse(&mixed).unwrap();
        assert_eq!((s.seq, s.payload), (2002, 999));
    }

    #[test]
    fn partly_acknowledged_segment_is_cut_and_refreshed() {
        let mut p = Pair::new(true);
        p.send(200, ACK | 1, 1001, 501, 800).unwrap();
        p.recv(300, &packet(ACK, 501, 1801, &[], 0));
        p.send(310, ACK, 1802, 9999, 0).unwrap();
        let mut out = VecDeque::new();
        p.0.resend(Instant::from_millis(3000), &mut out);
        let s = Segment::parse(&out[0]).unwrap();
        assert_eq!((out.len(), s.seq, s.payload, s.fin, s.ack), (1, 1801, 0, true, Some(9999)));
        let ip = Ipv4Packet::new_checked(&out[0][..]).unwrap();
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        assert!(ip.verify_checksum() && tcp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
        p.recv(3100, &packet(ACK, 501, 1802, &[], 0));
        assert!(p.0 .0[&1].sent.is_empty());
    }

    #[test]
    fn withdrawn_sack_is_repeated_after_timeout() {
        let mut p = Pair::new(true);
        for i in 0..3 {
            p.send(200, ACK, 1001 + i * 1000, 501, 1000).unwrap();
        }
        p.recv(300, &packet(ACK, 501, 1001, &sack(&[(2001, 4001)]), 0));
        p.recv(310, &packet(ACK, 501, 2001, &[], 0));
        assert_eq!(p.resend(400), []);
        assert_eq!(p.resend(1500), [2001]);
        p.recv(1600, &packet(ACK, 501, 3001, &[], 0));
        assert_eq!(p.resend(1601), [3001]);
    }

    #[test]
    fn timeout_probes_then_continues() {
        let mut p = Pair::new(true);
        for i in 0..4 {
            p.send(200, ACK, 1001 + i * 1000, 501, 1000).unwrap();
        }
        // Funkloch: immer nur das erste Stück, in wachsenden Abständen
        let times: Vec<_> = (200..12_000).step_by(10).filter(|ms| p.resend(*ms) == [1001]).collect();
        assert_eq!(times.iter().zip(&times[1..]).map(|(a, b)| b - a).collect::<Vec<_>>(), [600, 1200, 2400, 4000]);
        // Weg wieder offen: der Rest folgt sofort
        p.recv(12_000, &packet(ACK, 501, 2001, &[], 0));
        assert_eq!(p.resend(12_001), [2001, 3001, 4001]);
        assert_eq!(p.resend(12_010), []);
        // Nach RST wird nichts mehr wiederholt.
        p.recv(12_020, &packet(4, 501, 0, &[], 0));
        assert_eq!(p.resend(60_000), []);
    }

    #[test]
    fn syn_loss_wraparound_and_no_sack() {
        let mut p = Pair(Flows::default());
        p.0.open(1);
        let iss = u32::MAX - 700;
        p.send(0, SYN, iss, 0, 0).unwrap();
        assert!(p.send(700, SYN, iss, 0, 0).is_none());
        assert_eq!(p.resend(999), []);
        assert_eq!(p.resend(1000), [iss]);
        p.recv(1100, &packet(SYN | ACK, 500, iss.wrapping_add(1), &[], 0));
        let (a, b) = (iss.wrapping_add(1), iss.wrapping_add(1001));
        assert!(p.send(1100, ACK, a, 501, 1000).is_some());
        assert!(p.send(1100, ACK, b, 501, 1000).is_some());
        // Ohne SACK zählen drei doppelte ACKs, und nur für das erste Segment.
        p.recv(1200, &packet(ACK, 501, a, &[], 0));
        p.recv(1200, &packet(ACK, 501, a, &[], 0));
        assert_eq!(p.resend(1201), []);
        p.recv(1202, &packet(ACK, 501, a, &[], 0));
        assert_eq!(p.resend(1300), [a]);
        p.recv(1300, &packet(ACK, 501, b, &[], 0));
        assert_eq!(p.0 .0[&1].sent.len(), 1);
    }

    /// Verliert zufällig in beiden Richtungen; jede Übertragung muss fertig werden, egal was verloren geht.
    #[test]
    fn never_stalls() {
        for seed in 0..400u64 {
            let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut lose = |percent: u64| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                random % 100 < percent
            };
            let loss = 1 + seed % 50;
            let mut p = Pair::new(seed % 4 != 0);
            let total = 120u32;
            let mut got = vec![false; total as usize];
            let mut out: VecDeque<_> = (0..total).filter_map(|i| p.send(200, ACK, 1001 + i * 1380, 501, 1380)).collect();
            let mut ms = 200;
            let mut next = None;
            while got.contains(&false) || !p.0 .0[&1].sent.is_empty() {
                // Ohne Antwort geht es genau zum gemeldeten Zeitpunkt weiter.
                assert!(!out.is_empty() || next.is_some(), "Startwert {seed}: nichts unterwegs und kein Termin");
                ms = if out.is_empty() { next.unwrap_or(ms).max(ms + 1) } else { ms + 20 };
                assert!(ms < 3_000_000, "Startwert {seed}: steht");
                for sent in std::mem::take(&mut out) {
                    if lose(loss) {
                        continue;
                    }
                    let first = (Segment::parse(&sent).unwrap().seq - 1001) / 1380;
                    got[first as usize] = true;
                    let ack = got.iter().position(|g| !g).unwrap_or(total as usize) as u32;
                    let mut end = first + 1;
                    while end < total && got[end as usize] {
                        end += 1;
                    }
                    let block = sack(&[(1001 + first * 1380, 1001 + end * 1380)]);
                    let options: &[u8] = if first > ack && seed % 4 != 0 { &block } else { &[] };
                    if !lose(loss) {
                        p.recv(ms, &packet(ACK, 501, 1001 + ack * 1380, options, 0));
                    }
                }
                next = p.0.resend(Instant::from_millis(ms), &mut out).map(|at| at.total_millis());
            }
        }
    }

    #[test]
    fn asks_for_closed_window() {
        let mut p = Pair::new(true);
        p.send(200, ACK, 1001, 501, 1000).unwrap();
        let open = packet(ACK, 501, 2001, &[], 0);
        let mut closed = open.clone();
        closed[34] = 0;
        p.recv(300, &closed);
        let times: Vec<_> = (300..6_000).step_by(10).filter(|ms| p.resend(*ms) == [2000]).collect();
        assert_eq!(times, [550, 1050, 2050, 4050]);
        assert_eq!(p.0.resend(Instant::from_millis(6_000), &mut VecDeque::new()), Some(Instant::from_millis(6_050)));
        let mut out = VecDeque::new();
        p.0.resend(Instant::from_millis(6_050), &mut out);
        let ip = Ipv4Packet::new_checked(&out[0][..]).unwrap();
        let tcp = TcpPacket::new_checked(ip.payload()).unwrap();
        assert!(ip.verify_checksum() && tcp.verify_checksum(&ip.src_addr().into(), &ip.dst_addr().into()));
        assert_eq!((tcp.payload().len(), tcp.ack_number().0), (1, 501));
        p.recv(6_100, &open);
        assert_eq!(p.0.resend(Instant::from_millis(60_000), &mut VecDeque::new()), None);
        // Nach dem eigenen FIN ist das Fenster gleichgültig.
        p.send(60_000, ACK | 1, 2001, 501, 0).unwrap();
        p.send(60_050, ACK, 2002, 501, 0).unwrap();
        closed[31] += 1;
        p.recv(60_100, &closed);
        assert_eq!(p.0.resend(Instant::from_millis(90_000), &mut VecDeque::new()), None);
    }

    #[test]
    fn reports_duplicates() {
        let mut p = Pair::new(true);
        p.recv(110, &packet(ACK, 501, 1001, &[], 1000));
        p.recv(110, &packet(ACK, 2501, 1001, &[], 1000));
        p.send(111, ACK, 1001, 1501, 0).unwrap();
        p.recv(112, &packet(ACK, 501, 1001, &[], 1000));
        assert_eq!(p.send(113, ACK, 1001, 1501, 0).unwrap()[40..], sack(&[(501, 1501), (2501, 3501)]));
        assert_eq!(p.send(114, ACK, 1001, 1501, 0).unwrap()[40..], sack(&[(2501, 3501)]));
    }

    #[test]
    fn congestion_window_holds_back_and_grows() {
        let mut p = Pair::new(true);
        let seg = |i: u32| 1001 + i * 1380;
        let sent = (0..40).filter(|i| p.send(200, ACK, seg(*i), 501, 1380).is_some()).count();
        assert_eq!(sent, 10);
        assert_eq!(p.resend(201), []);
        // Jede Bestätigung macht Platz und vergrößert das Fenster (Slow Start).
        p.recv(300, &packet(ACK, 501, seg(2), &[], 0));
        assert_eq!(p.resend(300), (10..14).map(seg).collect::<Vec<_>>());
        p.recv(301, &packet(ACK, 501, seg(10), &[], 0));
        assert_eq!(p.resend(301).len(), 16);
        // Ein Verlust verkleinert es, und zwar nur einmal je Stau.
        let before = p.0 .0[&1].window.size;
        p.recv(400, &packet(ACK, 501, seg(10), &sack(&[(seg(11), seg(20))]), 0));
        p.recv(426, &packet(ACK, 501, seg(10), &sack(&[(seg(11), seg(20))]), 0));
        assert_eq!(p.resend(426)[0], seg(10));
        let after = p.0 .0[&1].window.size;
        assert!(after < before && after >= 4 * MSS, "{before} {after}");
        p.recv(430, &packet(ACK, 501, seg(10), &sack(&[(seg(11), seg(13)), (seg(16), seg(25))]), 0));
        p.resend(431);
        assert!(p.0 .0[&1].window.size >= after);
    }
}
