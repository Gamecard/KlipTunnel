//! Gemeinsame Typen, Befehle und Traits aller Crates.
//!
//! Datenfluss:
//! ```text
//!  printer-ui ──AppCommand (mpsc)──▶ app-main::engine ──MoonrakerRequest──▶ moonraker-client
//!       ▲                                  │                                       │
//!       └──AppSnapshot/VideoFrame (watch)──┘◀──────────MoonrakerEvent──────────────┘
//!  moonraker-client ──Connector::connect──▶ HybridStream (LAN oder WireGuard, wg-tunnel)
//! ```

pub mod app;
pub mod command;
pub mod net;
pub mod telemetry;
pub mod wg;

pub use app::*;
pub use command::*;
pub use net::*;
pub use telemetry::*;
pub use wg::*;
