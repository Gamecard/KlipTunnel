//! WireGuard-Profil und Tunnelstatus.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    str::FromStr,
    time::Duration,
};

use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// MTU des Tunnels: vermeidet Fragmentierung im Mobilfunknetz.
pub const WG_DEFAULT_MTU: u16 = 1420;
/// Hält NAT-Einträge der Mobilfunkbetreiber offen.
pub const WG_DEFAULT_KEEPALIVE: u16 = 25;

/// 32-Byte-Schlüssel (privat, öffentlich oder PSK). `Debug` gibt den Inhalt nie aus.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WgKey(pub [u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidKey;

impl fmt::Display for InvalidKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("kein gültiger WireGuard-Schlüssel (32 Byte Base64)")
    }
}
impl std::error::Error for InvalidKey {}

impl WgKey {
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
}

impl fmt::Debug for WgKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("WgKey(…)")
    }
}

impl FromStr for WgKey {
    type Err = InvalidKey;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Anführungszeichen, Leerzeichen und unsichtbare Steuer-/Formatzeichen (z. B. aus QR/Zwischenablage) entfernen.
        let cleaned: String = s
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '\u{feff}' | '\u{200b}' | '\u{200c}' | '\u{200d}'))
            .collect();
        if cleaned.is_empty() {
            return Err(InvalidKey);
        }
        // Standard- und URL-safe-Base64 (jeweils mit oder ohne `=`-Padding)
        for bytes in [
            STANDARD.decode(&cleaned),
            STANDARD_NO_PAD.decode(&cleaned),
            URL_SAFE.decode(&cleaned),
            URL_SAFE_NO_PAD.decode(&cleaned),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(arr) = bytes.try_into() {
                return Ok(Self(arr));
            }
        }
        // 64 Zeichen Hex (32 Byte)
        if cleaned.len() == 64 && cleaned.is_ascii() {
            let mut arr = [0u8; 32];
            let mut ok = true;
            for (i, chunk) in cleaned.as_bytes().as_chunks::<2>().0.iter().enumerate() {
                let Some(v) = std::str::from_utf8(chunk).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) else {
                    ok = false;
                    break;
                };
                arr[i] = v;
            }
            if ok {
                return Ok(Self(arr));
            }
        }
        Err(InvalidKey)
    }
}

impl Serialize for WgKey {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_base64())
    }
}

impl<'de> Deserialize<'de> for WgKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

/// Adresse mit Präfixlänge, z. B. `10.8.0.2/32`. Hostbits bleiben erhalten.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpCidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidCidr(pub String);

impl fmt::Display for InvalidCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ungültige Adresse „{}“", self.0)
    }
}
impl std::error::Error for InvalidCidr {}

impl IpCidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix.min(32))).unwrap_or(0);
                u32::from(a) & mask == u32::from(b) & mask
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.prefix.min(128))).unwrap_or(0);
                u128::from(a) & mask == u128::from(b) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for IpCidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl FromStr for IpCidr {
    type Err = InvalidCidr;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || InvalidCidr(s.trim().to_owned());
        let (addr, prefix) = match s.trim().split_once('/') {
            Some((a, p)) => (a.trim(), Some(p.trim())),
            None => (s.trim(), None),
        };
        let addr: IpAddr = addr.parse().map_err(|_| err())?;
        let max = if addr.is_ipv4() { Ipv4Addr::BITS } else { Ipv6Addr::BITS } as u8;
        let prefix = match prefix {
            Some(p) => p.parse::<u8>().ok().filter(|p| *p <= max).ok_or_else(err)?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WgPeer {
    pub public_key: WgKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preshared_key: Option<WgKey>,
    /// `host:port`, `1.2.3.4:51820` oder `[2001:db8::1]:51820`; Namen werden beim Verbinden aufgelöst.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub allowed_ips: Vec<IpCidr>,
    /// Sekunden; `None` = nicht angegeben (Tunnel nutzt [`WG_DEFAULT_KEEPALIVE`]), `Some(0)` = aus
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_keepalive: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WgProfile {
    /// Anzeigename und Schlüssel im Profilspeicher
    pub name: String,
    pub private_key: WgKey,
    pub addresses: Vec<IpCidr>,
    #[serde(default)]
    pub dns: Vec<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u16>,
    pub peers: Vec<WgPeer>,
}

impl WgProfile {
    pub fn summary(&self) -> WgProfileSummary {
        WgProfileSummary {
            name: self.name.clone(),
            address: self.addresses.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "),
            endpoint: self.peers.iter().find_map(|p| p.endpoint.clone()).unwrap_or_default(),
        }
    }
}

/// Anzeigedaten eines Profils ohne Schlüssel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WgProfileSummary {
    pub name: String,
    pub address: String,
    pub endpoint: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TunnelState {
    #[default]
    Down,
    /// Endpoint wird aufgelöst oder der erste Handshake läuft
    Handshaking,
    Up,
    /// Tunnel läuft nicht bzw. versucht es nach einem Fehler weiter
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TunnelStatus {
    pub state: TunnelState,
    pub profile: String,
    /// Aufgelöste Gegenstelle
    pub endpoint: String,
    /// Alter des letzten abgeschlossenen Handshakes
    pub handshake_age: Option<Duration>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr() {
        let c: IpCidr = "10.8.0.2/24".parse().unwrap();
        assert!(c.contains("10.8.0.99".parse().unwrap()));
        assert!(!c.contains("10.8.1.1".parse().unwrap()));
        assert_eq!(c.to_string(), "10.8.0.2/24");
        assert_eq!("10.0.0.1".parse::<IpCidr>().unwrap().prefix, 32);
        assert!("0.0.0.0/0".parse::<IpCidr>().unwrap().contains("1.2.3.4".parse().unwrap()));
        assert!("::/0".parse::<IpCidr>().unwrap().contains("fe80::1".parse().unwrap()));
        assert!("10.0.0.1/33".parse::<IpCidr>().is_err());
        assert!("foo".parse::<IpCidr>().is_err());
    }

    #[test]
    fn key_roundtrip_and_redaction() {
        let k = WgKey([7; 32]);
        let b64 = k.to_base64();
        assert_eq!(b64.parse::<WgKey>().unwrap(), k);
        // Ohne `=`-Padding, mit Anführungszeichen, Leerzeichen, URL-safe und Hex
        assert_eq!(b64.trim_end_matches('=').parse::<WgKey>().unwrap(), k);
        assert_eq!(format!(" \"{b64}\" ").parse::<WgKey>().unwrap(), k);
        let url_safe = b64.replace('+', "-").replace('/', "_");
        assert_eq!(url_safe.parse::<WgKey>().unwrap(), k);
        assert_eq!(url_safe.trim_end_matches('=').parse::<WgKey>().unwrap(), k);
        let hex = "07".repeat(32);
        assert_eq!(hex.parse::<WgKey>().unwrap(), k);
        assert!("abcd".parse::<WgKey>().is_err());
        assert!("".parse::<WgKey>().is_err());
        assert_eq!(format!("{k:?}"), "WgKey(…)");
    }
}
