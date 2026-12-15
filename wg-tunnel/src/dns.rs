//! Minimaler A-Record-Resolver (RFC 1035) für DNS über TCP. Nur Kodierung/Auswertung, kein Netzzugriff.

use std::{io, net::Ipv4Addr};

const TYPE_A: u16 = 1;
const TYPE_CNAME: u16 = 5;
const CLASS_IN: u16 = 1;
const MAX_NAME: usize = 255;
/// Begrenzt CNAME-Ketten und schützt vor Schleifen.
pub(crate) const MAX_CNAMES: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Found { ip: Ipv4Addr, ttl: u32 },
    /// Der Server liefert nur die Weiterleitung, nicht deren Ziel
    Alias(String),
    NoAddress,
    NoSuchName,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("ungültige DNS-Antwort: {what}"))
}

/// Anfrage einschließlich des Längenfelds für TCP.
pub(crate) fn query(id: u16, name: &str) -> io::Result<Vec<u8>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, format!("ungültiger Hostname „{name}“"));
    let mut q = vec![0, 0];
    q.extend(id.to_be_bytes());
    q.extend([0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    let start = q.len();
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 || !label.is_ascii() {
            return Err(invalid());
        }
        q.push(label.len() as u8);
        q.extend(label.as_bytes());
    }
    q.push(0);
    if q.len() - start > MAX_NAME {
        return Err(invalid());
    }
    q.extend(TYPE_A.to_be_bytes());
    q.extend(CLASS_IN.to_be_bytes());
    let len = (q.len() - 2) as u16;
    q[..2].copy_from_slice(&len.to_be_bytes());
    Ok(q)
}

struct Reader<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.msg.len()).ok_or_else(|| bad("abgeschnitten"))?;
        let s = &self.msg[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u16(&mut self) -> io::Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from(self.u16()?) << 16 | u32::from(self.u16()?))
    }

    /// Liest einen (eventuell komprimierten) Namen, klein geschrieben und ohne Punkt am Ende.
    fn name(&mut self) -> io::Result<String> {
        let mut out = String::new();
        let mut pos = self.pos;
        let mut after = None;
        loop {
            let len = *self.msg.get(pos).ok_or_else(|| bad("Name abgeschnitten"))? as usize;
            match len {
                0 => {
                    self.pos = after.unwrap_or(pos + 1);
                    return Ok(out);
                }
                1..=63 => {
                    let label = self.msg.get(pos + 1..pos + 1 + len).ok_or_else(|| bad("Name abgeschnitten"))?;
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.extend(label.iter().map(|b| b.to_ascii_lowercase() as char));
                    if out.len() > MAX_NAME * 2 {
                        return Err(bad("Name zu lang"));
                    }
                    pos += 1 + len;
                }
                0xC0.. => {
                    let low = *self.msg.get(pos + 1).ok_or_else(|| bad("Zeiger abgeschnitten"))? as usize;
                    let target = (len & 0x3F) << 8 | low;
                    after.get_or_insert(pos + 2);
                    // Nur rückwärts: damit ist eine Endlosschleife ausgeschlossen.
                    if target >= pos {
                        return Err(bad("Zeiger zeigt nicht zurück"));
                    }
                    pos = target;
                }
                _ => return Err(bad("unbekannter Namenstyp")),
            }
        }
    }
}

/// Wertet eine Antwort (ohne TCP-Längenfeld) auf `query(id, name)` aus.
pub(crate) fn parse(msg: &[u8], id: u16, name: &str) -> io::Result<Answer> {
    let mut r = Reader { msg, pos: 0 };
    if r.u16()? != id {
        return Err(bad("falsche Kennung"));
    }
    let flags = r.u16()?;
    if flags & 0x8000 == 0 {
        return Err(bad("keine Antwort"));
    }
    match flags & 0x000F {
        0 => {}
        3 => return Ok(Answer::NoSuchName),
        code => return Err(io::Error::other(format!("DNS-Server meldet Fehler {code}"))),
    }
    let (questions, answers) = (r.u16()?, r.u16()?);
    r.take(4)?;
    let mut wanted = name.trim_end_matches('.').to_ascii_lowercase();
    if questions != 1 {
        return Err(bad("Frage fehlt"));
    }
    if r.name()? != wanted || r.u16()? != TYPE_A || r.u16()? != CLASS_IN {
        return Err(bad("andere Frage"));
    }

    let mut addrs = Vec::new();
    let mut aliases = Vec::new();
    for _ in 0..answers {
        let owner = r.name()?;
        let (kind, class, ttl, len) = (r.u16()?, r.u16()?, r.u32()?, r.u16()? as usize);
        let start = r.pos;
        let data = r.take(len)?;
        if class != CLASS_IN {
            continue;
        }
        match kind {
            TYPE_A => {
                let ip: [u8; 4] = data.try_into().map_err(|_| bad("A-Eintrag mit falscher Länge"))?;
                addrs.push((owner, Ipv4Addr::from(ip), ttl));
            }
            TYPE_CNAME => {
                let mut inner = Reader { msg, pos: start };
                let target = inner.name()?;
                if inner.pos != start + len {
                    return Err(bad("CNAME mit falscher Länge"));
                }
                aliases.push((owner, target, ttl));
            }
            _ => {}
        }
    }

    let mut min_ttl = u32::MAX;
    for _ in 0..=MAX_CNAMES {
        if let Some((_, ip, ttl)) = addrs.iter().find(|(owner, ..)| *owner == wanted) {
            return Ok(Answer::Found { ip: *ip, ttl: min_ttl.min(*ttl) });
        }
        match aliases.iter().find(|(owner, ..)| *owner == wanted) {
            Some((_, target, ttl)) => {
                min_ttl = min_ttl.min(*ttl);
                wanted.clone_from(target);
            }
            None if min_ttl != u32::MAX => return Ok(Answer::Alias(wanted)),
            None => return Ok(Answer::NoAddress),
        }
    }
    Err(bad("CNAME-Schleife"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(id: u16, name: &str, flags: u16, records: &[(&[u8], u16, &[u8])]) -> Vec<u8> {
        let mut m = query(id, name).unwrap()[2..].to_vec();
        m[2..4].copy_from_slice(&flags.to_be_bytes());
        m[6..8].copy_from_slice(&(records.len() as u16).to_be_bytes());
        for (owner, kind, data) in records {
            m.extend(*owner);
            m.extend(kind.to_be_bytes());
            m.extend(CLASS_IN.to_be_bytes());
            m.extend(120u32.to_be_bytes());
            m.extend((data.len() as u16).to_be_bytes());
            m.extend(*data);
        }
        m
    }

    const Q: &[u8] = &[0xC0, 12];

    #[test]
    fn direct_and_chained() {
        let m = response(7, "Drucker.lan", 0x8180, &[(Q, 1, &[10, 0, 0, 5])]);
        assert_eq!(parse(&m, 7, "drucker.LAN.").unwrap(), Answer::Found { ip: Ipv4Addr::new(10, 0, 0, 5), ttl: 120 });
        let m = response(7, "a.b", 0x8180, &[(Q, 5, b"\x01x\xC0\x0E"), (b"\x01x\x01b\0", 1, &[1, 2, 3, 4])]);
        assert_eq!(parse(&m, 7, "a.b").unwrap(), Answer::Found { ip: Ipv4Addr::new(1, 2, 3, 4), ttl: 120 });
        let m = response(7, "a.b", 0x8180, &[(Q, 5, b"\x01x\xC0\x0E")]);
        assert_eq!(parse(&m, 7, "a.b").unwrap(), Answer::Alias("x.b".into()));
        // Adresse für einen nicht angefragten Namen zählt nicht.
        let m = response(7, "a.b", 0x8180, &[(b"\x01z\0", 1, &[1, 2, 3, 4])]);
        assert_eq!(parse(&m, 7, "a.b").unwrap(), Answer::NoAddress);
        assert_eq!(parse(&response(7, "a.b", 0x8183, &[]), 7, "a.b").unwrap(), Answer::NoSuchName);
    }

    #[test]
    fn malformed_is_rejected_without_panic() {
        let good = response(7, "a.b", 0x8180, &[(Q, 5, b"\x01x\xC0\x0E"), (b"\x01x\x01b\0", 1, &[1, 2, 3, 4])]);
        for cut in 0..good.len() {
            assert!(parse(&good[..cut], 7, "a.b").is_err(), "{cut}");
        }
        for i in 0..good.len() {
            for v in [0, 1, 0x3F, 0x40, 0xC0, 0xFF] {
                let mut m = good.clone();
                m[i] = v;
                let _ = parse(&m, 7, "a.b");
            }
        }
        assert!(parse(&good, 8, "a.b").is_err());
        assert!(parse(&good, 7, "a.c").is_err());
        assert!(parse(&response(7, "a.b", 0x0100, &[]), 7, "a.b").is_err());
        assert!(parse(&response(7, "a.b", 0x8182, &[]), 7, "a.b").is_err());
        assert!(parse(&response(7, "a.b", 0x8180, &[(Q, 1, &[1, 2, 3])]), 7, "a.b").is_err());
        // CNAME auf sich selbst und Zeiger auf sich selbst
        assert!(parse(&response(7, "a.b", 0x8180, &[(Q, 5, Q)]), 7, "a.b").is_err());
        let own = response(7, "a.b", 0x8180, &[]).len() as u8;
        assert!(parse(&response(7, "a.b", 0x8180, &[(&[0xC0, own], 1, &[1, 2, 3, 4])]), 7, "a.b").is_err());
    }

    #[test]
    fn bad_names() {
        for n in ["", ".", "a..b", "ä.de", &"x".repeat(64), &["abcdefgh"; 40].join(".")] {
            assert!(query(1, n).is_err(), "{n}");
        }
        assert_eq!(query(0x0102, "ab.c").unwrap(), b"\0\x16\x01\x02\x01\0\0\x01\0\0\0\0\0\0\x02ab\x01c\0\0\x01\0\x01");
    }
}
