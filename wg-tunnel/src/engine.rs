//! Hintergrund-Task: verbindet smoltcp, boringtun und die UDP-Sockets. Er allein fasst WireGuard-Zustand an.

use std::{
    future::{poll_fn, Future},
    io,
    net::SocketAddr,
    pin::pin,
    sync::{atomic::Ordering, Arc},
    task::Poll,
    time::{Duration, Instant},
};

use core_types::{TunnelState, TunnelStatus};
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use tokio::sync::mpsc;

use crate::{
    config::{Config, Routes},
    net::Shared,
    peer::{Link, Peer, OUT_LIMIT},
    tunnel::EndpointResolver,
};

/// Längste Schlafzeit; zugleich der Takt der WireGuard-Timer.
const TICK: Duration = Duration::from_millis(250);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Datagramme je Durchlauf, damit auch unter Last regelmäßig Bestätigungen hinausgehen.
const BATCH: usize = 64;
/// Nach dem letzten Handle: Zeit, offene Verbindungen ordentlich zu schließen.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

type Resolved = (usize, io::Result<Vec<SocketAddr>>);

pub(crate) struct Engine {
    shared: Arc<Shared>,
    name: String,
    peers: Vec<Peer>,
    routes: Routes,
    resolver: EndpointResolver,
    resolved_tx: mpsc::UnboundedSender<Resolved>,
    resolved_rx: mpsc::UnboundedReceiver<Resolved>,
    recv_buf: Vec<u8>,
    ticked_at: Option<Instant>,
    status_at: Option<Instant>,
    closing_since: Option<Instant>,
    clock: Clock,
}

/// Uhr für smoltcp, die stehen bleibt, solange Android den Prozess einfriert. Sonst würden nach dem Auftauen alle
/// Verbindungen sofort als tot gelten, bevor die wartenden Pakete gelesen sind.
struct Clock {
    last: Instant,
    elapsed: SmolDuration,
}

impl Clock {
    fn now(&mut self, now: Instant) -> SmolInstant {
        let step = (now - self.last).min(4 * TICK);
        self.last = now;
        self.elapsed += step.into();
        SmolInstant::ZERO + self.elapsed
    }
}

/// Läuft auch bei Abbruch des Tasks oder Panik.
struct EndGuard(Arc<Shared>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.net().end();
        let panicked = std::thread::panicking();
        self.0.status.send_modify(|s| {
            s.state = if panicked { TunnelState::Failed("interner Fehler im Tunnel".into()) } else { TunnelState::Down };
            s.handshake_age = None;
        });
    }
}

impl Engine {
    pub(crate) fn new(shared: Arc<Shared>, cfg: Config, resolver: EndpointResolver) -> Self {
        let now = Instant::now();
        let (resolved_tx, resolved_rx) = mpsc::unbounded_channel();
        let key = cfg.private_key.0;
        Self {
            shared,
            name: cfg.name,
            peers: cfg.peers.into_iter().map(|p| Peer::new(key, p, now)).collect(),
            routes: cfg.routes,
            resolver,
            resolved_tx,
            resolved_rx,
            recv_buf: vec![0; 65536],
            ticked_at: None,
            status_at: None,
            closing_since: None,
            clock: Clock { last: now, elapsed: SmolDuration::ZERO },
        }
    }

    pub(crate) async fn run(mut self) {
        let _guard = EndGuard(self.shared.clone());
        loop {
            let now = Instant::now();
            if self.should_end(now) {
                break;
            }
            while let Ok((i, result)) = self.resolved_rx.try_recv() {
                self.peers[i].resolved(result, now);
            }
            if self.shared.rebind.swap(false, Ordering::AcqRel) {
                self.peers.iter_mut().for_each(|p| p.rebind(now));
            }
            let busy = self.read_udp(now);
            if self.ticked_at.is_none_or(|t| now - t >= TICK) {
                self.ticked_at = Some(now);
                self.peers.iter_mut().for_each(|p| p.tick(now));
            }
            self.start_resolving(now);
            let delay = self.poll_stack(now);
            self.update_status(now);
            if busy {
                tokio::task::yield_now().await;
            } else {
                let tick = self.ticked_at.map_or(TICK, |t| (t + TICK).saturating_duration_since(now));
                // Untergrenze gegen Leerlaufschleifen, falls smoltcp „sofort“ meldet, aber nichts senden kann.
                self.wait(delay.min(tick).max(Duration::from_millis(1))).await;
            }
        }
        // Offene Verbindungen mit RST beenden, solange die Sockets noch da sind.
        self.shared.net().end();
        self.poll_stack(Instant::now());
        log::info!("WireGuard „{}“ beendet", self.name);
    }

    fn should_end(&mut self, now: Instant) -> bool {
        if self.shared.shutdown.load(Ordering::Acquire) {
            return true;
        }
        if !self.shared.closing.load(Ordering::Acquire) {
            return false;
        }
        let since = *self.closing_since.get_or_insert(now);
        now - since >= CLOSE_GRACE || self.shared.net().conns.is_empty()
    }

    fn read_udp(&mut self, now: Instant) -> bool {
        let mut packets = Vec::new();
        let mut busy = false;
        let routes = &self.routes;
        for (i, peer) in self.peers.iter_mut().enumerate() {
            busy |= peer.read_datagrams(&mut self.recv_buf, BATCH, now, |src, packet| {
                if routes.lookup(src.into()) == Some(i) {
                    packets.push(packet.to_vec());
                } else {
                    log::debug!("WireGuard: Paket mit nicht erlaubter Quelle {src} verworfen");
                }
            });
        }
        if !packets.is_empty() {
            self.shared.net().device.rx.extend(packets);
        }
        busy
    }

    /// Lässt smoltcp arbeiten und verschickt das Ergebnis. Liefert die Zeit bis zum nächsten nötigen Aufruf.
    fn poll_stack(&mut self, now: Instant) -> Duration {
        let smol_now = self.clock.now(now);
        let congested = self.peers.iter().any(|p| p.out.len() >= OUT_LIMIT);
        // Bei Stau muss erst der UDP-Socket wieder schreibbar werden; das weckt `wait`.
        let (packets, delay) =
            if congested { Default::default() } else { self.shared.net().poll(now, smol_now) };
        for packet in packets {
            let dst: Option<[u8; 4]> = packet.get(16..20).and_then(|b| b.try_into().ok());
            if let Some(i) = dst.and_then(|d| self.routes.lookup(d.into())) {
                self.peers[i].send_packet(&packet, now);
            }
        }
        self.peers.iter_mut().for_each(|p| p.flush(now));
        delay.unwrap_or(TICK)
    }

    fn start_resolving(&mut self, now: Instant) {
        for (i, peer) in self.peers.iter_mut().enumerate() {
            if !peer.wants_resolve(now) {
                continue;
            }
            peer.resolve_started();
            let lookup = (self.resolver)(peer.endpoint.host.clone(), peer.endpoint.port);
            let tx = self.resolved_tx.clone();
            let shared = self.shared.clone();
            tokio::spawn(async move {
                let result = tokio::time::timeout(RESOLVE_TIMEOUT, lookup)
                    .await
                    .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
                // Scheitert nur, wenn der Tunnel inzwischen beendet ist.
                if tx.send((i, result)).is_ok() {
                    shared.notify.notify_one();
                }
            });
        }
    }

    async fn wait(&mut self, max: Duration) {
        let mut notified = pin!(self.shared.notify.notified());
        let mut sleep = pin!(tokio::time::sleep(max));
        poll_fn(|cx| {
            if notified.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            for peer in &self.peers {
                let Some(socket) = &peer.socket else { continue };
                if socket.poll_recv_ready(cx).is_ready()
                    || (!peer.out.is_empty() && socket.poll_send_ready(cx).is_ready())
                {
                    return Poll::Ready(());
                }
            }
            sleep.as_mut().poll(cx)
        })
        .await
    }

    fn update_status(&mut self, now: Instant) {
        let links: Vec<Link> = self.peers.iter().map(|p| p.link(now)).collect();
        // Angezeigt wird die am besten erreichbare Gegenstelle, bei Gleichstand die zuerst eingetragene.
        let rank = |l: &Link| match l {
            Link::Up => 0,
            Link::Handshaking => 1,
            Link::Failed(_) => 2,
        };
        let Some((best, link)) = links.into_iter().enumerate().min_by_key(|(i, l)| (rank(l), *i)) else { return };
        let state = match link {
            Link::Up => TunnelState::Up,
            Link::Handshaking => TunnelState::Handshaking,
            Link::Failed(reason) => TunnelState::Failed(reason),
        };
        let due = self.status_at.is_none_or(|t| now - t >= STATUS_INTERVAL);
        if !due && self.shared.status.borrow().state == state {
            return;
        }
        self.status_at = Some(now);
        let (rx_bytes, tx_bytes) =
            self.peers.iter().map(Peer::traffic).fold((0, 0), |(a, b), (rx, tx)| (a + rx, b + tx));
        self.shared.status.send_replace(TunnelStatus {
            state,
            profile: self.name.clone(),
            endpoint: self.peers[best].address().map(|a| a.to_string()).unwrap_or_default(),
            handshake_age: self.peers[best].handshake_age(),
            rx_bytes,
            tx_bytes,
        });
    }
}
