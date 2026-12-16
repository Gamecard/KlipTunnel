//! Einheitlicher Verbindungsaufbau für LAN und Tunnel.

use std::{io, time::Duration};

use core_types::{BoxFuture, ConnectionMode, Connector, HybridStream};
use tokio::{net::TcpStream, time::timeout};

use crate::{peer::describe, WgTunnel};

pub const LAN_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const KEEPALIVE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub struct HybridConnector {
    tunnel: Option<WgTunnel>,
    small_buffers: bool,
}

impl HybridConnector {
    pub fn lan() -> Self {
        Self { tunnel: None, small_buffers: false }
    }

    pub fn wireguard(tunnel: WgTunnel) -> Self {
        Self { tunnel: Some(tunnel), small_buffers: false }
    }

    /// Schlanke Tunnel-Verbindungen (8 KiB / 4 KiB Puffer) für parallele Druckersuche.
    pub fn wireguard_probe(tunnel: WgTunnel) -> Self {
        Self { tunnel: Some(tunnel), small_buffers: true }
    }

    pub fn tunnel(&self) -> Option<&WgTunnel> {
        self.tunnel.as_ref()
    }
}

async fn connect_lan(host: &str, port: u16) -> io::Result<TcpStream> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "keine Druckeradresse angegeben"));
    }
    let stream = timeout(LAN_CONNECT_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .map_err(|e| io::Error::new(e.kind(), format!("keine Verbindung zu {host}:{port}: {}", describe(&e))))?;
    stream.set_nodelay(true)?;
    // Erkennt auch im LAN eine Gegenstelle, die ohne Abschied verschwindet (Drucker aus, WLAN weg).
    let keepalive = socket2::TcpKeepalive::new().with_time(KEEPALIVE).with_interval(KEEPALIVE).with_retries(3);
    if let Err(e) = socket2::SockRef::from(&stream).set_tcp_keepalive(&keepalive) {
        log::debug!("TCP-Keepalive: {e}");
    }
    Ok(stream)
}

impl Connector for HybridConnector {
    fn connect<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<HybridStream>> {
        Box::pin(async move {
            Ok(match (&self.tunnel, self.small_buffers) {
                (None, _) => HybridStream::new(ConnectionMode::Lan, connect_lan(host, port).await?),
                (Some(t), false) => HybridStream::new(ConnectionMode::WireGuard, t.connect(host, port).await?),
                (Some(t), true) => HybridStream::new(ConnectionMode::WireGuard, t.connect_small(host, port).await?),
            })
        })
    }

    fn mode(&self) -> ConnectionMode {
        if self.tunnel.is_some() { ConnectionMode::WireGuard } else { ConnectionMode::Lan }
    }
}
