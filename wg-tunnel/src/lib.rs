//! WireGuard-Tunnel, der nur im Speicher der App existiert: boringtun (Noise/Timer) + smoltcp (TCP/IP).
//!
//! ```text
//! WgTcpStream ──Mutex<Net>──▶ smoltcp ──IP-Pakete──▶ Engine-Task ──boringtun──▶ UDP-Socket je Peer
//! ```
//! Es wird weder eine TUN-Schnittstelle noch ein VpnService noch Root gebraucht.

mod config;
mod connector;
mod dns;
mod engine;
mod net;
mod peer;
mod segments;
mod stream;
mod tunnel;

pub use connector::{HybridConnector, LAN_CONNECT_TIMEOUT};
pub use stream::WgTcpStream;
pub use tunnel::{EndpointResolver, WgError, WgTunnel, TUNNEL_CONNECT_TIMEOUT};
