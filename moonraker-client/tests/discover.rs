//! Druckersuche gegen den simulierten Drucker.

mod common;
#[path = "../examples/mock/mod.rs"]
mod mock;

use std::net::Ipv4Addr;

use common::lan;
use mock::{Mock, Options};
use moonraker_client::discover;

#[tokio::test(flavor = "multi_thread")]
async fn finds_moonraker_only() {
    let mock = Mock::local(Options::default()).await;
    // 127.0.0.1 antwortet, auf den übrigen Adressen lauscht nichts.
    let hosts = (1..=40).map(|n| Ipv4Addr::new(127, 0, 0, n)).collect();
    let found = discover(lan(), hosts, mock.addr.port()).await;
    assert_eq!(found.len(), 1, "{found:?}");
    let printer = &found[0];
    assert_eq!((printer.host.as_str(), printer.port, printer.name.as_str()), ("127.0.0.1", mock.addr.port(), "simulator"));
    assert_eq!((printer.state.as_str(), printer.needs_key), ("ready", false));

    // Die Kamera spricht HTTP, ist aber kein Moonraker.
    assert!(discover(lan(), vec![Ipv4Addr::LOCALHOST], mock.webcam_addr.port()).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn reports_locked_moonraker_without_sending_a_key() {
    let mock = Mock::local(Options { api_key: Some("geheim".to_owned()), ..Options::default() }).await;
    let found = discover(lan(), vec![Ipv4Addr::LOCALHOST], mock.addr.port()).await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].needs_key && found[0].name.is_empty());
}
