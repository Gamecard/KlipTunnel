//! Öffentlicher Griff auf den Tunnel: Start, Verbindungsaufbau, Namensauflösung.

use std::{
    collections::HashMap,
    fmt, io,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use core_types::{BoxFuture, TunnelState, TunnelStatus, WgProfile};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::watch,
    time::timeout,
};

use crate::{
    config::{Config, Routes},
    dns::{self, Answer},
    engine::Engine,
    net::{self, random_u64, Shared},
    peer::describe,
    stream::WgTcpStream,
};

/// Zeitlimit für [`WgTunnel::connect`] einschließlich Handshake und Namensauflösung.
pub const TUNNEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const DNS_TIMEOUT: Duration = Duration::from_secs(4);
const SYSTEM_DNS_TIMEOUT: Duration = Duration::from_secs(5);
const DNS_CACHE_MAX: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WgError {
    InvalidProfile(String),
    /// `start` wurde außerhalb einer Tokio-Runtime aufgerufen
    NoRuntime,
}

impl fmt::Display for WgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProfile(why) => write!(f, "WireGuard-Profil unbrauchbar: {why}"),
            Self::NoRuntime => f.write_str("WireGuard-Tunnel braucht eine Tokio-Runtime"),
        }
    }
}

impl std::error::Error for WgError {}

/// Löst den Endpoint einer Gegenstelle auf (Host, Port) und liefert die Kandidaten in bevorzugter Reihenfolge.
pub type EndpointResolver =
    Arc<dyn Fn(String, u16) -> BoxFuture<'static, io::Result<Vec<SocketAddr>>> + Send + Sync>;

fn system_resolver() -> EndpointResolver {
    Arc::new(|host, port| {
        Box::pin(async move {
            let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port)).await?.collect();
            // Reine IPv6/NAT64-Mobilfunknetze ohne lokales CLAT erreichen rohe öffentliche IPv4-Endpoints
            // nur über das DNS64-Präfix (RFC 7050: ipv4only.arpa -> 192.0.0.170 / 192.0.0.171).
            if let Ok(v4) = host.parse::<Ipv4Addr>() {
                if !v4.is_private()
                    && !v4.is_loopback()
                    && std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
                        .and_then(|s| s.connect((v4, port)))
                        .is_err()
                {
                    if let Ok(Ok(nat64_list)) =
                        timeout(Duration::from_secs(2), tokio::net::lookup_host(("ipv4only.arpa", port))).await
                    {
                        let octets = v4.octets();
                        for sa in nat64_list {
                            if let SocketAddr::V6(v6) = sa {
                                let seg = v6.ip().segments();
                                let tail = [seg[6], seg[7]];
                                if tail == [0xc000, 0x00aa] || tail == [0xc000, 0x00ab] {
                                    let synth = std::net::Ipv6Addr::new(
                                        seg[0],
                                        seg[1],
                                        seg[2],
                                        seg[3],
                                        seg[4],
                                        seg[5],
                                        u16::from_be_bytes([octets[0], octets[1]]),
                                        u16::from_be_bytes([octets[2], octets[3]]),
                                    );
                                    let cand = SocketAddr::new(IpAddr::V6(synth), port);
                                    if !addrs.contains(&cand) {
                                        addrs.push(cand);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Ok(addrs)
        })
    })
}

/// Gemeinsam von allen [`WgTunnel`]-Klonen und offenen Streams gehalten.
pub(crate) struct Handle {
    pub shared: Arc<Shared>,
    routes: Routes,
    dns: Vec<Ipv4Addr>,
    dns_cache: Mutex<HashMap<String, (Ipv4Addr, Instant)>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.signal(&self.shared.closing);
    }
}

/// Laufender Tunnel. Klone teilen sich denselben Tunnel; er endet, wenn der letzte Klon **und** der letzte
/// Stream weg sind, oder sofort mit [`WgTunnel::shutdown`].
#[derive(Clone)]
pub struct WgTunnel {
    inner: Arc<Handle>,
}

impl fmt::Debug for WgTunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgTunnel").field("profile", &self.inner.shared.status.borrow().profile).finish_non_exhaustive()
    }
}

impl WgTunnel {
    /// Prüft das Profil und startet den Hintergrund-Task. Wartet nicht auf den Handshake.
    pub async fn start(profile: &WgProfile) -> Result<WgTunnel, WgError> {
        Self::start_with_resolver(profile, system_resolver()).await
    }

    /// Wie [`WgTunnel::start`], aber mit eigener Auflösung der Endpoints.
    pub async fn start_with_resolver(profile: &WgProfile, resolver: EndpointResolver) -> Result<WgTunnel, WgError> {
        let cfg = Config::from_profile(profile)?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| WgError::NoRuntime)?;
        let status = TunnelStatus {
            state: TunnelState::Handshaking,
            profile: cfg.name.clone(),
            ..TunnelStatus::default()
        };
        let shared = Arc::new(Shared::new(&cfg, status));
        let dns = cfg.dns.iter().copied().filter(|ip| cfg.routes.lookup((*ip).into()).is_some()).collect();
        let inner = Arc::new(Handle {
            shared: shared.clone(),
            routes: cfg.routes.clone(),
            dns,
            dns_cache: Mutex::default(),
        });
        runtime.spawn(Engine::new(shared, cfg, resolver).run());
        Ok(WgTunnel { inner })
    }

    /// Mindestens einmal pro Sekunde aktualisiert. Nach dem Ende bleibt der Zustand [`TunnelState::Down`].
    pub fn status(&self) -> watch::Receiver<TunnelStatus> {
        self.inner.shared.status.subscribe()
    }

    /// Nach Netzwechsel oder Rückkehr in die App: neuer UDP-Socket, Endpoint neu auflösen, Sitzung behalten.
    pub fn rebind(&self) {
        self.inner.shared.signal(&self.inner.shared.rebind);
    }

    /// Beendet den Tunnel sofort; offene Verbindungen werden zurückgesetzt.
    pub fn shutdown(&self) {
        self.inner.shared.signal(&self.inner.shared.shutdown);
    }

    /// TCP-Verbindung durch den Tunnel, höchstens [`TUNNEL_CONNECT_TIMEOUT`].
    pub async fn connect(&self, host: &str, port: u16) -> io::Result<WgTcpStream> {
        self.connect_inner(host, port, false).await
    }

    /// Wie [`Self::connect`], aber mit kleinen Puffern für kurze Prüfverbindungen (Druckersuche).
    pub async fn connect_small(&self, host: &str, port: u16) -> io::Result<WgTcpStream> {
        self.connect_inner(host, port, true).await
    }

    async fn connect_inner(&self, host: &str, port: u16, small: bool) -> io::Result<WgTcpStream> {
        let attempt = async {
            let ip = self.resolve(host).await?;
            self.open(ip, port, small).await
        };
        match timeout(TUNNEL_CONNECT_TIMEOUT, attempt).await {
            Ok(result) => result,
            Err(_) => {
                let why = match &self.inner.shared.status.borrow().state {
                    TunnelState::Up => format!("{host}:{port} antwortet nicht (Tunnel steht)"),
                    TunnelState::Failed(reason) => format!("WireGuard-Tunnel steht nicht: {reason}"),
                    TunnelState::Handshaking => "WireGuard-Tunnel steht nicht: die Gegenstelle antwortet nicht".into(),
                    TunnelState::Down => return Err(net::ended()),
                };
                Err(io::Error::new(io::ErrorKind::TimedOut, why))
            }
        }
    }

    async fn open(&self, ip: Ipv4Addr, port: u16, small: bool) -> io::Result<WgTcpStream> {
        if self.inner.routes.lookup(ip.into()).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::HostUnreachable,
                format!("{ip} liegt außerhalb der AllowedIPs des WireGuard-Profils"),
            ));
        }
        if small {
            WgTcpStream::open_small(self.inner.clone(), SocketAddrV4::new(ip, port)).await
        } else {
            WgTcpStream::open(self.inner.clone(), SocketAddrV4::new(ip, port)).await
        }
    }

    async fn resolve(&self, host: &str) -> io::Result<Ipv4Addr> {
        let host = host.trim().trim_start_matches('[').trim_end_matches(']');
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => return Ok(ip),
            Ok(IpAddr::V6(ip)) => return Err(ipv6_target(&ip.to_string())),
            Err(_) if host.is_empty() => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "keine Druckeradresse angegeben"));
            }
            Err(_) => {}
        }
        let key = host.trim_end_matches('.').to_ascii_lowercase();
        let cached = self.cache().get(&key).copied();
        if let Some((ip, until)) = cached {
            if Instant::now() < until {
                return Ok(ip);
            }
        }
        let mut tunnel_error = None;
        if !self.inner.dns.is_empty() {
            self.wait_up().await?;
            for server in &self.inner.dns {
                let lookup = timeout(DNS_TIMEOUT, self.query(*server, &key));
                match lookup.await.unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into())) {
                    Ok((ip, ttl)) => {
                        let ttl = Duration::from_secs(ttl.into()).min(DNS_CACHE_MAX);
                        self.cache().insert(key, (ip, Instant::now() + ttl));
                        return Ok(ip);
                    }
                    Err(e) => {
                        log::info!("WireGuard: DNS {server} für „{host}“: {e}");
                        tunnel_error = Some(format!("DNS {server}: {}", describe(&e)));
                    }
                }
            }
        }
        self.resolve_by_system(host).await.map_err(|e| match tunnel_error {
            Some(t) => io::Error::new(e.kind(), format!("{e} ({t})")),
            None => e,
        })
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Ipv4Addr, Instant)>> {
        self.inner.dns_cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// DNS-Zeitlimits sollen nicht schon während des Handshakes ablaufen.
    async fn wait_up(&self) -> io::Result<()> {
        let mut status = self.status();
        let status = status
            .wait_for(|s| matches!(s.state, TunnelState::Up | TunnelState::Down))
            .await
            .map_err(|_| net::ended())?;
        if status.state == TunnelState::Up { Ok(()) } else { Err(net::ended()) }
    }

    async fn query(&self, server: Ipv4Addr, host: &str) -> io::Result<(Ipv4Addr, u32)> {
        let not_found = |why: &str| io::Error::new(io::ErrorKind::NotFound, format!("„{host}“ {why}"));
        let mut name = host.to_owned();
        for _ in 0..=dns::MAX_CNAMES {
            let id = random_u64() as u16;
            let query = dns::query(id, &name)?;
            let mut stream = self.open(server, 53, true).await?;
            stream.write_all(&query).await?;
            let len = stream.read_u16().await?;
            let mut msg = vec![0; usize::from(len)];
            stream.read_exact(&mut msg).await?;
            match dns::parse(&msg, id, &name)? {
                Answer::Found { ip, ttl } => return Ok((ip, ttl)),
                Answer::Alias(target) => name = target,
                Answer::NoAddress => return Err(not_found("hat keine IPv4-Adresse")),
                Answer::NoSuchName => return Err(not_found("ist unbekannt")),
            }
        }
        Err(not_found("hat zu viele Weiterleitungen"))
    }

    async fn resolve_by_system(&self, host: &str) -> io::Result<Ipv4Addr> {
        let addrs: Vec<SocketAddr> = match timeout(SYSTEM_DNS_TIMEOUT, tokio::net::lookup_host((host, 0))).await {
            Ok(Ok(addrs)) => addrs.collect(),
            Ok(Err(e)) => {
                return Err(io::Error::new(e.kind(), format!("„{host}“ ist nicht auflösbar: {}", describe(&e))));
            }
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("Zeitüberschreitung bei der Namensauflösung von „{host}“"),
                ));
            }
        };
        let v4 = || {
            addrs.iter().filter_map(|a| match a.ip() {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            })
        };
        v4().find(|ip| self.inner.routes.lookup((*ip).into()).is_some()).or_else(|| v4().next()).ok_or_else(|| ipv6_target(host))
    }
}

fn ipv6_target(host: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("„{host}“ hat keine IPv4-Adresse; im Tunnel wird nur IPv4 unterstützt"),
    )
}
