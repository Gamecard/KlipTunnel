//! smoltcp-Stapel und der Zustand, den Engine-Task und Streams gemeinsam benutzen.

use std::{
    collections::{hash_map::RandomState, HashMap, VecDeque},
    hash::{BuildHasher, Hasher},
    io,
    net::Ipv4Addr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

use core_types::TunnelStatus;
use smoltcp::{
    iface::{Interface, SocketHandle, SocketSet},
    phy::{self, DeviceCapabilities, Medium},
    socket::tcp::{self, State},
    time::Instant as SmolInstant,
    wire::{HardwareAddress, IpCidr, IpEndpoint, IpListenEndpoint},
};
use tokio::sync::{watch, Notify};

use crate::{config::Config, segments::Flows};

/// smoltcp meldet ein größeres Fenster erst, wenn es sich verdoppelt hat (wie Linux); mit 256 KiB erreichte ein
/// Download bei 50 ms Laufzeit nur 34 Mbit/s, mit 512 KiB 67.
const RX_BUFFER: usize = 512 * 1024;
/// Begrenzt die Datenmenge unterwegs zusätzlich zur Staukontrolle in `segments.rs`.
const TX_BUFFER: usize = 128 * 1024;
/// So viele IP-Pakete darf der Stapel höchstens vor dem UDP-Socket aufstauen.
const TX_QUEUE: usize = 512;

const TCP_KEEPALIVE: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(10);
/// Ohne Lebenszeichen der Gegenseite gilt die Verbindung danach als tot.
const TCP_TIMEOUT: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(30);

/// Nach dem Schließen des Streams: so lange darf das Verabschieden dauern.
const LINGER_IDLE: Duration = Duration::from_secs(5);
const LINGER_SENDING: Duration = Duration::from_secs(30);
const LINGER_TIME_WAIT: Duration = Duration::from_secs(1);

const FIRST_PORT: u16 = 49152;

/// Zufall vom Betriebssystem ohne zusätzliche Abhängigkeit.
pub(crate) fn random_u64() -> u64 {
    RandomState::new().build_hasher().finish()
}

// ───────────────────────────── Gerät ─────────────────────────────

pub(crate) struct Device {
    pub rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
    flows: Flows,
    mtu: usize,
}

pub(crate) struct RxToken(Vec<u8>);
pub(crate) struct TxToken<'a> {
    device: &'a mut Device,
    now: SmolInstant,
}

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0; len];
        let r = f(&mut packet);
        if self.device.flows.outgoing(&mut packet, self.now) {
            self.device.tx.push_back(packet);
        }
        r
    }
}

impl phy::Device for Device {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, now: SmolInstant) -> Option<(RxToken, TxToken<'_>)> {
        let packet = self.rx.pop_front()?;
        self.flows.incoming(&packet, now);
        Some((RxToken(packet), TxToken { device: self, now }))
    }

    fn transmit(&mut self, now: SmolInstant) -> Option<TxToken<'_>> {
        (self.tx.len() < TX_QUEUE).then_some(TxToken { device: self, now })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// ───────────────────────────── Verbindungen ─────────────────────────────

#[derive(Default)]
pub(crate) struct Conn {
    local_port: u16,
    /// smoltcp leert beim Ende von TIME-WAIT den Empfangspuffer; ungelesene Daten werden vorher hierher gerettet.
    pub stash: VecDeque<u8>,
    pub eof: bool,
    /// Stream wurde fallen gelassen
    detached: Option<Instant>,
    time_wait: Option<Instant>,
}

pub(crate) struct Net {
    iface: Interface,
    pub device: Device,
    sockets: SocketSet<'static>,
    pub conns: HashMap<SocketHandle, Conn>,
    addresses: Vec<(Ipv4Addr, u8)>,
    next_port: u16,
    /// Gesetzt, sobald der Engine-Task beendet ist
    ended: bool,
}

impl Net {
    fn new(cfg: &Config) -> Self {
        let mut device = Device { rx: VecDeque::new(), tx: VecDeque::new(), flows: Flows::default(), mtu: usize::from(cfg.mtu) };
        let mut ic = smoltcp::iface::Config::new(HardwareAddress::Ip);
        ic.random_seed = random_u64();
        let mut iface = Interface::new(ic, &mut device, SmolInstant::ZERO);
        let mut addresses = cfg.addresses.clone();
        iface.update_ip_addrs(|list| {
            addresses.retain(|(ip, prefix)| {
                let cidr = IpCidr::new((*ip).into(), *prefix);
                let fits = list.push(cidr).is_ok();
                if !fits {
                    log::warn!("WireGuard: zu viele eigene Adressen, {ip} wird ignoriert");
                }
                fits
            });
        });
        let span = u16::MAX - FIRST_PORT;
        Self {
            iface,
            device,
            sockets: SocketSet::new(Vec::new()),
            conns: HashMap::new(),
            addresses,
            next_port: FIRST_PORT + (random_u64() % u64::from(span)) as u16,
            ended: false,
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.ended
    }

    pub(crate) fn socket(&mut self, handle: SocketHandle) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(handle)
    }

    /// Eigene Adresse für dieses Ziel: die mit dem engsten passenden Netz, sonst die erste.
    fn source_for(&self, dst: Ipv4Addr) -> Ipv4Addr {
        let in_net = |ip: Ipv4Addr, prefix: u8| core_types::IpCidr { addr: ip.into(), prefix }.contains(dst.into());
        self.addresses
            .iter()
            .filter(|(ip, prefix)| in_net(*ip, *prefix))
            .max_by_key(|(_, prefix)| *prefix)
            .or(self.addresses.first())
            .map_or(Ipv4Addr::UNSPECIFIED, |(ip, _)| *ip)
    }

    fn free_port(&mut self) -> Option<u16> {
        for _ in FIRST_PORT..=u16::MAX {
            let port = self.next_port;
            self.next_port = if port == u16::MAX { FIRST_PORT } else { port + 1 };
            if self.conns.values().all(|c| c.local_port != port) {
                return Some(port);
            }
        }
        None
    }

    pub(crate) fn open(&mut self, dst: Ipv4Addr, port: u16) -> io::Result<SocketHandle> {
        self.open_sized(dst, port, RX_BUFFER, TX_BUFFER)
    }

    pub(crate) fn open_sized(&mut self, dst: Ipv4Addr, port: u16, rx_len: usize, tx_len: usize) -> io::Result<SocketHandle> {
        if self.ended {
            return Err(ended());
        }
        let local_port = self
            .free_port()
            .ok_or_else(|| io::Error::new(io::ErrorKind::AddrInUse, "keine freien lokalen Ports im Tunnel"))?;
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; rx_len]),
            tcp::SocketBuffer::new(vec![0; tx_len]),
        );
        socket.set_nagle_enabled(false);
        socket.set_keep_alive(Some(TCP_KEEPALIVE));
        socket.set_timeout(Some(TCP_TIMEOUT));
        let local = IpListenEndpoint { addr: Some(self.source_for(dst).into()), port: local_port };
        socket
            .connect(self.iface.context(), IpEndpoint::new(dst.into(), port), local)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("ungültiges Ziel {dst}:{port}")))?;
        let handle = self.sockets.add(socket);
        self.device.flows.open(local_port);
        self.conns.insert(handle, Conn { local_port, ..Conn::default() });
        Ok(handle)
    }

    /// Der Stream ist weg: ordentlich schließen, oder sofort verwerfen, wenn noch gar keine Sitzung stand bzw. Daten ungelesen sind.
    pub(crate) fn detach(&mut self, handle: SocketHandle) {
        if let Some(conn) = self.conns.get_mut(&handle) {
            conn.detached = Some(Instant::now());
            let socket = self.sockets.get_mut::<tcp::Socket>(handle);
            if socket.recv_queue() > 0 || matches!(socket.state(), State::SynSent | State::SynReceived | State::Closed) {
                socket.abort();
            } else {
                socket.close();
            }
        }
    }

    /// Lässt smoltcp arbeiten. Liefert die ausgehenden Pakete und die Zeit bis zum nächsten nötigen Aufruf.
    pub(crate) fn poll(&mut self, now: Instant, smol_now: SmolInstant) -> (VecDeque<Vec<u8>>, Option<Duration>) {
        self.iface.poll(smol_now, &mut self.device, &mut self.sockets);
        self.reap(now);
        let resend_at = self.device.flows.resend(smol_now, &mut self.device.tx);
        let delay = [self.iface.poll_at(smol_now, &self.sockets), resend_at]
            .into_iter()
            .flatten()
            .min()
            .map(|at| if at > smol_now { (at - smol_now).into() } else { Duration::ZERO });
        (std::mem::take(&mut self.device.tx), delay)
    }

    /// Nach jedem `poll`: verabschiedete Sockets entfernen, Daten vor dem Ende von TIME-WAIT retten.
    fn reap(&mut self, now: Instant) {
        let (sockets, flows) = (&mut self.sockets, &mut self.device.flows);
        self.conns.retain(|handle, conn| {
            let socket = sockets.get_mut::<tcp::Socket>(*handle);
            let state = socket.state();
            let Some(since) = conn.detached else {
                if state == State::TimeWait && !conn.eof {
                    while socket.recv(|data| (data.len(), conn.stash.extend(&*data))).is_ok() && socket.recv_queue() > 0 {}
                    conn.eof = true;
                }
                return true;
            };
            let done = match state {
                // Solange der Endpunkt gesetzt ist, steht das RST noch aus.
                State::Closed => socket.remote_endpoint().is_none(),
                State::TimeWait => now - *conn.time_wait.get_or_insert(now) >= LINGER_TIME_WAIT,
                _ => {
                    let limit = if socket.send_queue() > 0 { LINGER_SENDING } else { LINGER_IDLE };
                    if socket.recv_queue() > 0 || now - since >= limit {
                        socket.abort();
                    }
                    false
                }
            };
            if done {
                sockets.remove(*handle);
                flows.close(conn.local_port);
            }
            !done
        });
    }

    /// Ab jetzt keine neuen Verbindungen; alle bestehenden werden zurückgesetzt und ihre Streams geweckt.
    pub(crate) fn end(&mut self) {
        self.ended = true;
        for handle in self.conns.keys() {
            self.sockets.get_mut::<tcp::Socket>(*handle).abort();
        }
    }
}

pub(crate) fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, "der WireGuard-Tunnel ist beendet")
}

// ───────────────────────────── Gemeinsamer Zustand ─────────────────────────────

pub(crate) struct Shared {
    net: Mutex<Net>,
    /// Weckt den Engine-Task
    pub notify: Notify,
    pub status: watch::Sender<TunnelStatus>,
    pub rebind: AtomicBool,
    /// Letzter Handle weg: offene Abschiede noch erledigen, dann enden
    pub closing: AtomicBool,
    /// Sofort enden
    pub shutdown: AtomicBool,
}

impl Shared {
    pub(crate) fn new(cfg: &Config, status: TunnelStatus) -> Self {
        Self {
            net: Mutex::new(Net::new(cfg)),
            notify: Notify::new(),
            status: watch::Sender::new(status),
            rebind: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
        }
    }

    /// Nie über ein `await` halten.
    pub(crate) fn net(&self) -> MutexGuard<'_, Net> {
        self.net.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn signal(&self, flag: &AtomicBool) {
        flag.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Routes;

    fn net() -> Net {
        Net::new(&Config {
            name: String::new(),
            private_key: core_types::WgKey([1; 32]),
            addresses: vec![(Ipv4Addr::new(10, 0, 0, 2), 32), (Ipv4Addr::new(10, 9, 0, 2), 24)],
            dns: vec![],
            mtu: 1420,
            peers: vec![],
            routes: Routes::default(),
        })
    }

    #[test]
    fn ports_are_unique_across_wraparound() {
        let mut n = net();
        n.next_port = u16::MAX - 5;
        let handles: Vec<_> = (0..40).map(|_| n.open(Ipv4Addr::new(10, 9, 0, 1), 80).unwrap()).collect();
        n.next_port = u16::MAX - 5;
        n.open(Ipv4Addr::new(10, 9, 0, 1), 80).unwrap();
        let ports: std::collections::HashSet<_> = n.conns.values().map(|c| c.local_port).collect();
        assert_eq!(ports.len(), handles.len() + 1);
        assert!(ports.iter().all(|p| *p >= FIRST_PORT));
    }

    #[test]
    fn source_address_matches_network() {
        let n = net();
        assert_eq!(n.source_for(Ipv4Addr::new(10, 9, 0, 7)), Ipv4Addr::new(10, 9, 0, 2));
        assert_eq!(n.source_for(Ipv4Addr::new(192, 168, 1, 7)), Ipv4Addr::new(10, 0, 0, 2));
    }

    #[test]
    fn no_open_after_end() {
        let mut n = net();
        n.ended = true;
        assert_eq!(n.open(Ipv4Addr::new(10, 9, 0, 1), 80).unwrap_err().kind(), io::ErrorKind::NotConnected);
    }
}
