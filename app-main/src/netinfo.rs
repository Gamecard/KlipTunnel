//! Adressen des lokalen Netzes für die Druckersuche.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};

use core_types::WgProfile;

/// Mehr Adressen werden nicht abgesucht; größere Netze werden auf die Umgebung der eigenen Adresse begrenzt.
const MAX_PREFIX_HOSTS: u32 = 1024;

/// IPv4-Adresse einer Netzwerkschnittstelle mit Netzmaske.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
}

/// Alle aktiven IPv4-Schnittstellen des Geräts.
pub fn interfaces() -> Vec<Interface> {
    let mut list = std::ptr::null_mut();
    // SAFETY: getifaddrs füllt `list` mit einer verketteten Liste, die bis freeifaddrs gültig bleibt.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut entry = list;
    while !entry.is_null() {
        // SAFETY: `entry` stammt aus der Liste und ist nicht null.
        let ifa = unsafe { &*entry };
        entry = ifa.ifa_next;
        let up = ifa.ifa_flags & libc::IFF_UP as libc::c_uint != 0 && ifa.ifa_flags & libc::IFF_LOOPBACK as libc::c_uint == 0;
        let ipv4 = |sa: *const libc::sockaddr| {
            // SAFETY: bei AF_INET zeigt der Zeiger laut getifaddrs(3) auf ein sockaddr_in.
            (!sa.is_null() && i32::from(unsafe { (*sa).sa_family }) == libc::AF_INET)
                .then(|| Ipv4Addr::from(u32::from_be(unsafe { (*sa.cast::<libc::sockaddr_in>()).sin_addr.s_addr })))
        };
        if let (true, Some(address), Some(netmask)) = (up, ipv4(ifa.ifa_addr), ipv4(ifa.ifa_netmask)) {
            // SAFETY: ifa_name ist eine nullterminierte Zeichenkette.
            let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
            found.push(Interface { name, address, netmask });
        }
    }
    // SAFETY: `list` stammt aus getifaddrs und wird genau einmal freigegeben.
    unsafe { libc::freeifaddrs(list) };
    found
}

/// Adressen, an denen ein Drucker stehen kann: die Nachbarn in WLAN und Kabelnetz, ohne die eigene Adresse.
/// Mobilfunk und VPN bleiben außen vor, dort gibt es keine Nachbarn.
pub fn lan_hosts(interfaces: &[Interface]) -> Vec<Ipv4Addr> {
    let mut hosts = Vec::new();
    for interface in interfaces {
        let local = ["wlan", "swlan", "eth", "en", "wl", "ap", "usb"].iter().any(|p| interface.name.starts_with(p));
        if !local || !interface.address.is_private() {
            continue;
        }
        let address = u32::from(interface.address);
        let mut mask = u32::from(interface.netmask);
        if mask == 0 || (!mask).saturating_add(1) > MAX_PREFIX_HOSTS {
            mask = !(MAX_PREFIX_HOSTS / 4 - 1);
        }
        let (network, broadcast) = (address & mask, address | !mask);
        hosts.extend((network + 1..broadcast).filter(|ip| *ip != address).map(Ipv4Addr::from));
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Zieladressen für eine Druckersuche durch einen WireGuard-Tunnel, aufgeteilt in Stufen:
/// 1. Konkrete private Netze aus `AllowedIPs` (Präfix >= 22), plus das `/24` des gespeicherten Hosts
///    und privater DNS-Server aus dem Profil (z. B. Router-IP `192.168.1.1`).
/// 2. Häufige Heimnetze als Fallback, sofern sie von `AllowedIPs` abgedeckt sind.
pub fn tunnel_host_groups(profile: &WgProfile, saved_host: &str) -> Vec<Vec<Ipv4Addr>> {
    let own: HashSet<Ipv4Addr> = profile
        .addresses
        .iter()
        .filter_map(|c| match c.addr {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .collect();
    let allowed = |ip: Ipv4Addr| {
        ip.is_private()
            && !own.contains(&ip)
            && profile.peers.iter().any(|p| p.allowed_ips.iter().any(|c| c.contains(IpAddr::V4(ip))))
    };

    let mut seen: HashSet<Ipv4Addr> = HashSet::new();
    let mut collect_net = |base: Ipv4Addr, prefix: u8| -> Vec<Ipv4Addr> {
        let mut out = Vec::new();
        if prefix == 32 {
            if allowed(base) && seen.insert(base) {
                out.push(base);
            }
            return out;
        }
        let prefix = prefix.clamp(22, 31);
        let mask = !((1u32 << (32 - prefix)) - 1);
        let addr = u32::from(base);
        let (network, broadcast) = (addr & mask, addr | !mask);
        let range = if prefix == 31 { network..=broadcast } else { (network + 1)..=(broadcast.saturating_sub(1)) };
        for ip in range.map(Ipv4Addr::from) {
            if allowed(ip) && seen.insert(ip) {
                out.push(ip);
            }
        }
        out
    };

    let same_24 = |a: Ipv4Addr, b: Ipv4Addr| a.octets()[..3] == b.octets()[..3];
    let in_own_24 = |ip: Ipv4Addr| own.iter().any(|o| same_24(*o, ip));

    let mut primary = Vec::new();
    // 1a) Bereits eingetragene private IP (falls vorhanden) + deren /24 zuerst
    if let Ok(ip) = saved_host.trim().parse::<Ipv4Addr>() {
        if ip.is_private() {
            primary.extend(collect_net(ip, 24));
        }
    }
    // 1b) Private DNS-Server außerhalb des VPN-Client-Subnetzes sind meist das Heimnetz-Gateway (z. B. 192.168.1.1).
    //     Liegt der DNS im selben /24 wie die eigene Tunnel-IP (typisch UniFi: 192.168.2.1 bei Client 192.168.2.2),
    //     ist das nur das VPN-Subnetz – dann erst die üblichen Heimnetze (192.168.1.0/24 usw.) scannen.
    let mut vpn_dns_nets = Vec::new();
    for dns in &profile.dns {
        if let IpAddr::V4(ip) = *dns {
            if ip.is_private() {
                if in_own_24(ip) {
                    vpn_dns_nets.push(ip);
                } else {
                    primary.extend(collect_net(ip, 24));
                }
            }
        }
    }
    // 1c) Konkrete private Netze aus AllowedIPs (z. B. 192.168.1.0/24, 10.0.10.0/24).
    //     Einzelne /32-Adressen im eigenen VPN-Subnetz (typisch UniFi: 192.168.2.1/32 bei Client 192.168.2.2/32)
    //     sind nur das VPN-Gateway und gehören hinter die eigentlichen Heimnetze.
    for peer in &profile.peers {
        for cidr in &peer.allowed_ips {
            if let IpAddr::V4(ip) = cidr.addr {
                if cidr.prefix >= 22 && ip.is_private() {
                    if cidr.prefix >= 31 && in_own_24(ip) {
                        vpn_dns_nets.push(ip);
                    } else {
                        primary.extend(collect_net(ip, cidr.prefix));
                    }
                }
            }
        }
    }

    let mut groups = Vec::new();
    if !primary.is_empty() {
        groups.push(primary);
    }

    // 2) Häufige Heimnetze als Fallback (nur wenn noch nicht gescannt und in AllowedIPs erlaubt)
    for net in [
        Ipv4Addr::new(192, 168, 1, 0),
        Ipv4Addr::new(192, 168, 178, 0),
        Ipv4Addr::new(192, 168, 0, 0),
        Ipv4Addr::new(192, 168, 2, 0),
        Ipv4Addr::new(10, 0, 0, 0),
    ] {
        let hosts = collect_net(net, 24);
        if !hosts.is_empty() {
            groups.push(hosts);
        }
    }
    for ip in vpn_dns_nets {
        let hosts = collect_net(ip, 24);
        if !hosts.is_empty() {
            groups.push(hosts);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interface(name: &str, address: [u8; 4], netmask: [u8; 4]) -> Interface {
        Interface { name: name.to_owned(), address: address.into(), netmask: netmask.into() }
    }

    #[test]
    fn hosts_of_home_network() {
        let hosts = lan_hosts(&[interface("wlan0", [192, 168, 1, 41], [255, 255, 255, 0])]);
        assert_eq!(hosts.len(), 253);
        assert_eq!((hosts[0], hosts[252]), (Ipv4Addr::new(192, 168, 1, 1), Ipv4Addr::new(192, 168, 1, 254)));
        assert!(!hosts.contains(&Ipv4Addr::new(192, 168, 1, 41)));
    }

    #[test]
    fn skips_mobile_vpn_and_public_networks() {
        assert!(lan_hosts(&[interface("rmnet_data0", [10, 23, 4, 5], [255, 255, 255, 252])]).is_empty());
        assert!(lan_hosts(&[interface("tun0", [10, 8, 0, 2], [255, 255, 255, 0])]).is_empty());
        assert!(lan_hosts(&[interface("wlan0", [62, 27, 1, 2], [255, 255, 255, 0])]).is_empty());
    }

    #[test]
    fn large_networks_are_limited() {
        let hosts = lan_hosts(&[interface("wlan0", [10, 0, 7, 9], [255, 0, 0, 0])]);
        assert_eq!(hosts.len(), 253);
        assert!(hosts.iter().all(|ip| ip.octets()[..3] == [10, 0, 7]));
        // Netze bis 1024 Adressen werden ganz abgesucht.
        assert_eq!(lan_hosts(&[interface("eth0", [172, 16, 5, 9], [255, 255, 252, 0])]).len(), 1021);
    }

    #[test]
    fn lists_real_interfaces() {
        // Darf auf jedem System laufen, auch ohne Netz.
        for interface in interfaces() {
            assert!(!interface.address.is_loopback(), "{interface:?}");
        }
    }

    #[test]
    fn tunnel_hosts_prioritize_dns_and_allowed_ips() {
        use core_types::{IpCidr, WgKey, WgPeer};
        let profile = WgProfile {
            name: "Zuhause".into(),
            private_key: WgKey([1; 32]),
            addresses: vec!["192.168.2.2/32".parse::<IpCidr>().unwrap()],
            dns: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))],
            mtu: None,
            peers: vec![WgPeer {
                public_key: WgKey([2; 32]),
                preshared_key: None,
                endpoint: Some("vpn.example.org:51820".into()),
                allowed_ips: vec!["0.0.0.0/0".parse::<IpCidr>().unwrap()],
                persistent_keepalive: None,
            }],
        };
        let groups = tunnel_host_groups(&profile, "");
        assert!(!groups.is_empty());
        // Gruppe 1 enthält das DNS-Heimnetz 192.168.1.1..=254
        assert_eq!(groups[0].len(), 254);
        assert!(groups[0].contains(&Ipv4Addr::new(192, 168, 1, 44)));
        // Eigene Tunnel-Adresse wird nirgends gescannt
        assert!(groups.iter().flatten().all(|ip| *ip != Ipv4Addr::new(192, 168, 2, 2)));
        // Fallback-Netze folgen danach ohne Duplikate
        assert!(groups.len() >= 2);
        assert!(groups[1].contains(&Ipv4Addr::new(192, 168, 178, 1)));
    }

    #[test]
    fn unifi_profile_scans_home_lan_first() {
        use core_types::{IpCidr, WgKey, WgPeer};
        let profile = WgProfile {
            name: "UniFi".into(),
            private_key: WgKey([1; 32]),
            addresses: vec!["192.168.2.2/32".parse::<IpCidr>().unwrap()],
            dns: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 2, 1))],
            mtu: None,
            peers: vec![WgPeer {
                public_key: WgKey([2; 32]),
                preshared_key: None,
                endpoint: Some("vpn.example.org:51820".into()),
                allowed_ips: vec![
                    "192.168.2.1/32".parse::<IpCidr>().unwrap(),
                    "192.168.2.2/32".parse::<IpCidr>().unwrap(),
                    "0.0.0.0/0".parse::<IpCidr>().unwrap(),
                ],
                persistent_keepalive: None,
            }],
        };
        let groups = tunnel_host_groups(&profile, "");
        assert!(!groups.is_empty());
        // Erste Gruppe muss sofort das Heimnetz 192.168.1.0/24 sein, nicht nur 192.168.2.1
        assert!(groups[0].contains(&Ipv4Addr::new(192, 168, 1, 44)));
        assert_eq!(groups[0].len(), 254);
    }
}
