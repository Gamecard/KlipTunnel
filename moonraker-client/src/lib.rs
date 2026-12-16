//! Asynchroner Moonraker-Client (WebSocket JSON-RPC, HTTP, MJPEG) über einen beliebigen [`Connector`].
//!
//! # Konsole beim Wiederverbinden
//! Jede Sitzung spielt zuerst den Verlauf (`server.gcode_store`) als [`MoonrakerEvent::Console`] ein und sendet danach
//! [`MoonrakerEvent::Connected`]. Alle Konsolenzeilen VOR `Connected` sind also Verlauf, alle danach sind neu.
//! Der Aufrufer sammelt die Zeilen bis `Connected` getrennt und ersetzt dann damit seine bisherige Konsole
//! (ist nichts angekommen, behält er die alte). So entstehen keine Dubletten.

mod console;
mod discover;
mod error;
mod http;
mod macros;
mod mjpeg;
mod rpc;
mod session;
mod status;
mod upload;
mod url;

use core_types::{BoxFuture, Connector, HybridStream, MoonrakerConfig};

pub use discover::{discover, discover_with};
pub use error::MoonrakerError;
pub use mjpeg::{run_mjpeg, run_mjpeg_limited};
pub use session::{emergency_stop, run_session};
pub use url::resolve_webcam_url;

pub(crate) type Result<T> = std::result::Result<T, MoonrakerError>;

/// Verbindungsaufbau mit eigener Obergrenze, falls ein Connector sein Zeitlimit nicht einhält.
pub(crate) async fn open(connector: &dyn Connector, host: &str, port: u16) -> Result<HybridStream> {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
    let attempt: BoxFuture<'_, _> = connector.connect(host, port);
    match tokio::time::timeout(LIMIT, attempt).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(MoonrakerError::connect(host, port, &e)),
        Err(_) => Err(MoonrakerError::Timeout(format!("beim Verbinden mit {}", url::authority(host, port)))),
    }
}

/// Host ohne Leerraum und ohne IPv6-Klammern, wie ihn der Connector erwartet.
pub(crate) fn clean_host(config: &MoonrakerConfig) -> Result<String> {
    url::clean_host(&config.host)
}
