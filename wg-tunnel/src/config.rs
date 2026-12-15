//! Prüfung des Profils und Auswahl des Peers je Zieladresse.

use std::net::{IpAddr, Ipv4Addr};

use core_types::{IpCidr, WgKey, WgPeer, WgProfile, WG_DEFAULT_KEEPALIVE, WG_DEFAULT_MTU};

use crate::WgError;

/// Kleinste MTU, die IPv4-Stapel sicher unterstützen müssen.
const MIN_MTU: u16 = 576;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        let (host, port) = s.trim().rsplit_once(':')?;
        let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
        let host = match host.strip_prefix('[') {
            Some(rest) => {
                let inner = rest.strip_suffix(']')?;
                inner.split('%').next()?.parse::<std::net::Ipv6Addr>().ok()?;
                inner
            }
            // Ohne Klammern wäre „2001:db8::1:51820“ mehrdeutig.
            None if host.contains(':') => return None,
            None => host,
        };
        if host.is_empty() || host.contains(char::is_whitespace) {
            return None;
        }
        Some(Self { host: host.to_owned(), port })
    }
}

pub(crate) struct PeerConfig {
    pub public_key: WgKey,
    pub preshared_key: Option<WgKey>,
    pub endpoint: Endpoint,
    pub keepalive: Option<u16>,
}

/// AllowedIPs aller Peers; der längste passende Präfix gewinnt (bei Gleichstand der spätere Peer, wie bei `wg`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Routes(Vec<(IpCidr, usize)>);

impl Routes {
    pub(crate) fn lookup(&self, ip: IpAddr) -> Option<usize> {
        self.0.iter().filter(|(net, _)| net.contains(ip)).max_by_key(|(net, _)| net.prefix).map(|(_, peer)| *peer)
    }
}

pub(crate) struct Config {
    pub name: String,
    pub private_key: WgKey,
    pub addresses: Vec<(Ipv4Addr, u8)>,
    pub dns: Vec<Ipv4Addr>,
    pub mtu: u16,
    pub peers: Vec<PeerConfig>,
    pub routes: Routes,
}

impl Config {
    pub(crate) fn from_profile(p: &WgProfile) -> Result<Self, WgError> {
        let invalid = |s: String| WgError::InvalidProfile(s);
        if p.private_key.0 == [0; 32] {
            return Err(invalid("der private Schlüssel ist leer".into()));
        }
        let addresses: Vec<_> = p
            .addresses
            .iter()
            .filter_map(|c| match c.addr {
                IpAddr::V4(a) if !a.is_unspecified() && c.prefix <= 32 => Some((a, c.prefix)),
                _ => None,
            })
            .collect();
        if addresses.is_empty() {
            return Err(invalid("keine IPv4-Adresse (Address) angegeben; der Tunnel arbeitet nur mit IPv4".into()));
        }
        if p.peers.is_empty() {
            return Err(invalid("keine Gegenstelle (Peer) angegeben".into()));
        }

        let own_public = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(p.private_key.0));
        let mut peers = Vec::new();
        let mut routes = Vec::new();
        for (n, peer) in p.peers.iter().enumerate() {
            let WgPeer { public_key, preshared_key, endpoint, allowed_ips, persistent_keepalive } = peer;
            let n = n + 1;
            if public_key.0 == [0; 32] {
                return Err(invalid(format!("der öffentliche Schlüssel von Peer {n} ist leer")));
            }
            if public_key.0 == *own_public.as_bytes() {
                return Err(invalid(format!("Peer {n} hat denselben Schlüssel wie dieses Gerät")));
            }
            let Some(endpoint) = endpoint else {
                // Ohne Endpoint könnte nur die Gegenstelle die Verbindung eröffnen; hinter Mobilfunk-NAT unmöglich.
                log::warn!("WireGuard „{}“: Peer {n} hat keinen Endpoint und wird ignoriert", p.name);
                continue;
            };
            let endpoint = Endpoint::parse(endpoint)
                .ok_or_else(|| invalid(format!("ungültiger Endpoint „{endpoint}“ (erwartet: host:port)")))?;
            routes.extend(allowed_ips.iter().map(|net| (*net, peers.len())));
            peers.push(PeerConfig {
                public_key: *public_key,
                preshared_key: *preshared_key,
                endpoint,
                keepalive: Some(persistent_keepalive.unwrap_or(WG_DEFAULT_KEEPALIVE)).filter(|s| *s != 0),
            });
        }
        if peers.is_empty() {
            return Err(invalid("keine Gegenstelle hat einen Endpoint".into()));
        }
        if !routes.iter().any(|(net, _)| net.addr.is_ipv4()) {
            return Err(invalid("AllowedIPs enthalten keinen IPv4-Bereich".into()));
        }
        Ok(Self {
            name: p.name.clone(),
            private_key: p.private_key,
            addresses,
            dns: p.dns.iter().filter_map(|ip| if let IpAddr::V4(a) = ip { Some(*a) } else { None }).collect(),
            mtu: p.mtu.filter(|m| *m != 0).unwrap_or(WG_DEFAULT_MTU).clamp(MIN_MTU, WG_DEFAULT_MTU),
            peers,
            routes: Routes(routes),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> WgProfile {
        WgProfile {
            name: "t".into(),
            private_key: WgKey([1; 32]),
            addresses: vec!["10.0.0.2/32".parse().unwrap()],
            dns: vec![],
            mtu: None,
            peers: vec![peer("a.example:51820", &["10.0.0.0/24"])],
        }
    }

    fn peer(endpoint: &str, nets: &[&str]) -> WgPeer {
        WgPeer {
            public_key: WgKey([9; 32]),
            preshared_key: None,
            endpoint: Some(endpoint.into()),
            allowed_ips: nets.iter().map(|n| n.parse().unwrap()).collect(),
            persistent_keepalive: None,
        }
    }

    #[test]
    fn endpoints() {
        let ok = |s: &str| Endpoint::parse(s).map(|e| (e.host, e.port));
        assert_eq!(ok("vpn.example.org:51820"), Some(("vpn.example.org".into(), 51820)));
        assert_eq!(ok(" 1.2.3.4:1 "), Some(("1.2.3.4".into(), 1)));
        assert_eq!(ok("[2001:db8::1]:51820"), Some(("2001:db8::1".into(), 51820)));
        for bad in ["", "host", "host:", "host:0", "host:70000", ":51820", "2001:db8::1:51820", "[::1:5", "[foo]:5", "a b:5"] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn longest_prefix_wins() {
        let mut p = profile();
        p.peers = vec![peer("a:1", &["0.0.0.0/0"]), peer("b:1", &["192.168.1.0/24", "10.0.0.0/8"]), peer("c:1", &["192.168.1.7/32"])];
        let r = Config::from_profile(&p).unwrap().routes;
        let at = |s: &str| r.lookup(s.parse().unwrap());
        assert_eq!(at("8.8.8.8"), Some(0));
        assert_eq!(at("192.168.1.50"), Some(1));
        assert_eq!(at("192.168.1.7"), Some(2));
        assert_eq!(at("::1"), None);
    }

    #[test]
    fn mtu_and_keepalive() {
        let mut p = profile();
        let c = Config::from_profile(&p).unwrap();
        assert_eq!((c.mtu, c.peers[0].keepalive), (1420, Some(25)));
        p.peers[0].persistent_keepalive = Some(0);
        for (given, used) in [(1500, 1420), (1280, 1280), (0, 1420), (10, 576)] {
            p.mtu = Some(given);
            let c = Config::from_profile(&p).unwrap();
            assert_eq!((c.mtu, c.peers[0].keepalive), (used, None));
        }
    }

    #[test]
    fn rejects_bad_profiles() {
        let check = |f: &dyn Fn(&mut WgProfile)| {
            let mut p = profile();
            f(&mut p);
            assert!(matches!(Config::from_profile(&p), Err(WgError::InvalidProfile(_))));
        };
        check(&|p| p.private_key = WgKey([0; 32]));
        check(&|p| p.addresses = vec!["fd00::2/64".parse().unwrap()]);
        check(&|p| p.peers.clear());
        check(&|p| p.peers[0].endpoint = None);
        check(&|p| p.peers[0].endpoint = Some("ohne-port".into()));
        check(&|p| p.peers[0].allowed_ips = vec!["::/0".parse().unwrap()]);
        check(&|p| p.peers[0].public_key = WgKey([0; 32]));
        check(&|p| {
            let own = x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(p.private_key.0));
            p.peers[0].public_key = WgKey(*own.as_bytes());
        });
    }
}
