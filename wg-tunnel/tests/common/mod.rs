//! Gegenstelle für die Tests: boringtun + zweiter smoltcp-Stapel in einem eigenen Thread, erreichbar über Loopback-UDP.
#![allow(dead_code)]

use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use boringtun::noise::{Tunn, TunnResult};
use core_types::{WgKey, WgPeer, WgProfile};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{self, DeviceCapabilities, Medium},
    socket::tcp::{Socket, SocketBuffer, State},
    time::Instant as SmolInstant,
    wire::{HardwareAddress, IpCidr},
};
use x25519_dalek::{PublicKey, StaticSecret};

pub const SERVER_IP: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
pub const CLIENT_IP: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 2);

/// Gibt alles zurück; schließt, wenn der Client schließt
pub const ECHO: u16 = 7;
/// Liest bis EOF und antwortet mit der 8-Byte-Prüfsumme
pub const SINK: u16 = 9;
/// Liest eine u64-Länge und sendet so viele Bytes [`pattern`], danach FIN
pub const SOURCE: u16 = 19;
/// Antwortet auf das erste Byte mit RST
pub const RESET: u16 = 20;
/// Sendet sofort „hallo“ und schließt, liest danach weiter
pub const HALF: u16 = 21;
pub const DNS: u16 = 53;
pub const CLOSED: u16 = 81;

pub fn pattern(pos: u64) -> u8 {
    (pos.wrapping_mul(2654435761) >> 13) as u8 ^ pos as u8
}

#[derive(Clone, Copy)]
pub struct Sum(pub u64);
impl Default for Sum {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}
impl Sum {
    pub fn add(&mut self, data: &[u8]) {
        for b in data {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[derive(Default)]
pub struct Control {
    stop: AtomicBool,
    /// Verwirft alles, als wäre die Gegenstelle weg
    pub offline: AtomicBool,
    /// Neuen UDP-Socket (anderer Port) aufmachen
    pub move_port: AtomicBool,
    /// Sitzung vergessen wie nach einem Neustart
    pub restart: AtomicBool,
    /// Verlust je Richtung in Promille
    pub loss: AtomicU32,
    /// Sendet Pakete mit fremder Absenderadresse
    pub spoof: AtomicBool,
    pub open_connections: AtomicUsize,
    pub syns: AtomicUsize,
    /// Port 9 liest nichts mehr; das Empfangsfenster läuft voll
    pub sink_paused: AtomicBool,
    /// Port 53 antwortet nicht
    pub dns_dead: AtomicBool,
    pub address: Mutex<Option<SocketAddr>>,
    /// Alle je gesehenen Absenderadressen des Clients
    pub seen: Mutex<Vec<SocketAddr>>,
}

pub struct Server {
    pub ctl: Arc<Control>,
    pub public: [u8; 32],
    thread: Option<JoinHandle<()>>,
}

pub fn secret(n: u8) -> StaticSecret {
    StaticSecret::from([n.wrapping_mul(37) | 1; 32])
}

impl Server {
    pub fn start(client_public: PublicKey, key: u8, psk: Option<[u8; 32]>) -> Self {
        let ctl = Arc::new(Control::default());
        let private = secret(key);
        let public = *PublicKey::from(&private).as_bytes();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        *ctl.address.lock().unwrap() = Some(socket.local_addr().unwrap());
        let c = ctl.clone();
        let thread = std::thread::spawn(move || run(c, socket, private, client_public, psk));
        Self { ctl, public, thread: Some(thread) }
    }

    pub fn addr(&self) -> SocketAddr {
        self.ctl.address.lock().unwrap().unwrap()
    }

    pub async fn change_port(&self) -> SocketAddr {
        let old = self.addr();
        self.ctl.move_port.store(true, SeqCst);
        while self.addr() == old {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.addr()
    }

    pub fn peer(&self, psk: Option<[u8; 32]>) -> WgPeer {
        WgPeer {
            public_key: WgKey(self.public),
            preshared_key: psk.map(WgKey),
            endpoint: Some(self.addr().to_string()),
            allowed_ips: vec!["10.77.0.0/24".parse().unwrap()],
            persistent_keepalive: None,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.ctl.stop.store(true, SeqCst);
        let r = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            r.unwrap();
        }
    }
}

pub fn client_profile(peers: Vec<WgPeer>) -> WgProfile {
    WgProfile {
        name: "Test".into(),
        private_key: WgKey(secret(1).to_bytes()),
        addresses: vec![format!("{CLIENT_IP}/32").parse().unwrap()],
        dns: vec![],
        mtu: None,
        peers,
    }
}

pub fn client_public() -> PublicKey {
    PublicKey::from(&secret(1))
}

struct Dev {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}
struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);
impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}
impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut b = vec![0; len];
        let r = f(&mut b);
        self.0.push_back(b);
        r
    }
}
impl phy::Device for Dev {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: SmolInstant) -> Option<(Rx, Tx<'_>)> {
        self.rx.pop_front().map(|p| (Rx(p), Tx(&mut self.tx)))
    }
    fn transmit(&mut self, _: SmolInstant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = 1420;
        c
    }
}

#[derive(Default)]
struct App {
    port: u16,
    sum: Sum,
    input: Vec<u8>,
    to_send: u64,
    sent: u64,
    started: bool,
    out: VecDeque<u8>,
}

fn listener(port: u16) -> Socket<'static> {
    let mut s = Socket::new(SocketBuffer::new(vec![0; 131072]), SocketBuffer::new(vec![0; 131072]));
    s.set_nagle_enabled(false);
    s.listen(port).unwrap();
    s
}

struct Rng(u32);
impl Rng {
    fn hit(&mut self, promille: u32) -> bool {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % 1000 < promille
    }
}

fn run(ctl: Arc<Control>, mut socket: UdpSocket, private: StaticSecret, client: PublicKey, psk: Option<[u8; 32]>) {
    let start = Instant::now();
    let new_tunn = |i| Tunn::new(private.clone(), client, psk, None, i, None);
    let mut tunn = new_tunn(5);
    let mut dev = Dev { rx: VecDeque::new(), tx: VecDeque::new() };
    let mut cfg = Config::new(HardwareAddress::Ip);
    cfg.random_seed = 4711;
    let mut iface = Interface::new(cfg, &mut dev, SmolInstant::ZERO);
    iface.update_ip_addrs(|a| a.push(IpCidr::new(SERVER_IP.into(), 24)).unwrap());
    let mut sockets = SocketSet::new(Vec::new());
    let mut apps: HashMap<SocketHandle, App> = HashMap::new();
    let mut client_addr: Option<SocketAddr> = None;
    let mut rng = Rng(0x1234_5678);
    let (mut inbuf, mut out) = (vec![0u8; 65536], vec![0u8; 65536]);
    socket.set_nonblocking(true).unwrap();
    let mut last_tick = Instant::now();

    while !ctl.stop.load(SeqCst) {
        if ctl.move_port.swap(false, SeqCst) {
            socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.set_nonblocking(true).unwrap();
            *ctl.address.lock().unwrap() = Some(socket.local_addr().unwrap());
        }
        if ctl.restart.swap(false, SeqCst) {
            tunn = new_tunn(6);
        }
        let offline = ctl.offline.load(SeqCst);
        let loss = ctl.loss.load(SeqCst);
        let mut idle = true;
        let mut wire: Vec<Vec<u8>> = Vec::new();

        for _ in 0..64 {
            match socket.recv_from(&mut inbuf) {
                Ok((n, from)) => {
                    idle = false;
                    if offline || rng.hit(loss) {
                        continue;
                    }
                    let mut r = tunn.decapsulate(Some(from.ip()), &inbuf[..n], &mut out);
                    if !matches!(r, TunnResult::Err(_)) {
                        client_addr = Some(from);
                        let mut seen = ctl.seen.lock().unwrap();
                        if seen.last() != Some(&from) {
                            seen.push(from);
                        }
                    }
                    loop {
                        match r {
                            TunnResult::WriteToNetwork(d) => {
                                wire.push(d.to_vec());
                                r = tunn.decapsulate(None, &[], &mut out);
                            }
                            TunnResult::WriteToTunnelV4(p, src) => {
                                assert_eq!(src, CLIENT_IP, "Client sendet mit falscher Quelladresse");
                                if p[9] == 6 && p[33] & 2 != 0 {
                                    ctl.syns.fetch_add(1, SeqCst);
                                }
                                dev.rx.push_back(p.to_vec());
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }

        // Für jeden Port immer genügend Sockets im LISTEN-Zustand halten.
        for port in [ECHO, SINK, SOURCE, RESET, HALF, DNS] {
            let free = sockets.iter().filter(|(h, s)| {
                let smoltcp::socket::Socket::Tcp(s) = s;
                s.state() == State::Listen && apps[h].port == port
            });
            for _ in free.count()..20 {
                let h = sockets.add(listener(port));
                apps.insert(h, App { port, ..App::default() });
            }
        }

        let now = SmolInstant::from_micros(start.elapsed().as_micros() as i64);
        iface.poll(now, &mut dev, &mut sockets);
        let mut open = 0;
        apps.retain(|h, app| {
            let s = sockets.get_mut::<Socket>(*h);
            let was_open = s.is_active();
            serve(s, app, &ctl);
            if was_open {
                open += 1;
            }
            let gone = !s.is_open() && s.remote_endpoint().is_none() || s.state() == State::TimeWait;
            if gone {
                sockets.remove(*h);
            }
            !gone
        });
        ctl.open_connections.store(open, SeqCst);
        iface.poll(now, &mut dev, &mut sockets);

        if last_tick.elapsed() > Duration::from_millis(100) {
            last_tick = Instant::now();
            if let TunnResult::WriteToNetwork(d) = tunn.update_timers(&mut out) {
                wire.push(d.to_vec());
            }
        }
        for mut p in dev.tx.drain(..) {
            if ctl.spoof.load(SeqCst) {
                p[12..16].copy_from_slice(&[172, 16, 0, 1]);
            }
            if let TunnResult::WriteToNetwork(d) = tunn.encapsulate(&p, &mut out) {
                wire.push(d.to_vec());
            }
        }
        if let Some(to) = client_addr {
            for d in wire {
                idle = false;
                if !offline && !rng.hit(loss) {
                    let _ = socket.send_to(&d, to);
                }
            }
        }
        if idle {
            std::thread::sleep(Duration::from_micros(300));
        }
    }
}

/// smoltcp 0.14 wiederholt ein verlorenes FIN nie, wenn es nach drei doppelten ACKs nur noch das FIN offen hat
/// (schnelle Wiederholung ohne Daten, danach ruht der Timer). Erst schließen, wenn alles bestätigt ist; dann ist das
/// FIN allein unterwegs und wird nach Timeout wiederholt. Linux ist davon nicht betroffen, die eigene Seite schützt
/// `segments.rs`.
fn close_when_acked(s: &mut Socket<'static>) {
    if s.send_queue() == 0 {
        s.close();
    }
}

fn serve(s: &mut Socket<'static>, app: &mut App, ctl: &Control) {
    let closing = s.state() == State::CloseWait;
    match app.port {
        ECHO => {
            while app.out.len() < 65536 && s.can_recv() {
                let _ = s.recv(|d| (d.len(), app.out.extend(&*d)));
            }
            while !app.out.is_empty() && s.can_send() {
                let n = s.send_slice(app.out.as_slices().0).unwrap();
                app.out.drain(..n);
            }
            if closing && app.out.is_empty() && !s.can_recv() {
                close_when_acked(s);
            }
        }
        SINK => {
            while s.can_recv() && !ctl.sink_paused.load(SeqCst) {
                let _ = s.recv(|d| (d.len(), app.sum.add(d)));
            }
            if closing {
                if !app.started {
                    app.started = true;
                    let _ = s.send_slice(&app.sum.0.to_be_bytes());
                }
                close_when_acked(s);
            }
        }
        SOURCE => {
            while s.can_recv() && app.input.len() < 8 {
                let _ = s.recv(|d| (d.len().min(8), app.input.extend(&d[..d.len().min(8)])));
            }
            if app.input.len() == 8 && !app.started {
                app.started = true;
                app.to_send = u64::from_be_bytes(app.input[..].try_into().unwrap());
            }
            while app.sent < app.to_send && s.can_send() {
                let (from, left) = (app.sent, app.to_send - app.sent);
                let n = s.send(|b| {
                    let n = b.len().min(left as usize);
                    b[..n].iter_mut().enumerate().for_each(|(i, b)| *b = pattern(from + i as u64));
                    (n, n)
                });
                app.sent += n.unwrap() as u64;
            }
            if app.started && app.sent == app.to_send {
                close_when_acked(s);
            }
        }
        RESET => {
            if s.can_recv() {
                s.abort();
            }
        }
        HALF => {
            if s.may_send() && !app.started {
                app.started = true;
                s.send_slice(b"hallo").unwrap();
            }
            if app.started && matches!(s.state(), State::Established | State::CloseWait) {
                close_when_acked(s);
            }
            while s.can_recv() {
                let _ = s.recv(|d| (d.len(), ()));
            }
        }
        DNS => {
            while s.can_recv() {
                let _ = s.recv(|d| (d.len(), app.input.extend(&*d)));
            }
            if app.input.len() > 14 && !app.started && !ctl.dns_dead.load(SeqCst) {
                app.started = true;
                let reply = dns_reply(&app.input[2..]);
                let _ = s.send_slice(&(reply.len() as u16).to_be_bytes());
                let _ = s.send_slice(&reply);
            }
            if closing {
                close_when_acked(s);
            }
        }
        _ => unreachable!(),
    }
}

/// „drucker.test“ → Server, „alias.test“ → CNAME auf drucker.test ohne Adresse, „aaaa.test“ → leer, sonst NXDOMAIN.
fn dns_reply(q: &[u8]) -> Vec<u8> {
    let mut r = q.to_vec();
    let name = String::from_utf8_lossy(&q[12..]).to_ascii_lowercase();
    let mut record = |kind: u16, data: &[u8]| {
        r[6..8].copy_from_slice(&1u16.to_be_bytes());
        r.extend([0xC0, 12]);
        r.extend(kind.to_be_bytes());
        r.extend([0, 1, 0, 0, 0, 60]);
        r.extend((data.len() as u16).to_be_bytes());
        r.extend(data);
    };
    let mut code = 0x80;
    if name.contains("drucker") {
        record(1, &SERVER_IP.octets());
    } else if name.contains("alias") {
        record(5, b"\x07drucker\x04test\0");
    } else if !name.contains("aaaa") {
        code = 0x83;
    }
    r[2..4].copy_from_slice(&[0x81, code]);
    r
}
