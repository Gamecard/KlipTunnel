//! Adressen des lokalen Netzes für die Druckersuche.

use std::net::Ipv4Addr;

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
}
