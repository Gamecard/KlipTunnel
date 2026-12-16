//! Sucht Moonraker im lokalen Netz: alle Adressen gleichzeitig ansprechen und die Antworten prüfen.

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use core_types::{Connector, FoundPrinter};
use hyper::Method;
use serde_json::Value;
use tokio::{sync::Semaphore, task::JoinSet, time::timeout};

use crate::{http, MoonrakerError};

/// Unerreichbare Adressen antworten gar nicht; länger zu warten bringt im lokalen Netz nichts.
const CONNECT: Duration = Duration::from_millis(1200);
const REPLY: Duration = Duration::from_secs(4);
const PARALLEL: usize = 128;

/// Fragt jede Adresse auf `port` ab und liefert alle, an denen Moonraker antwortet, nach Adresse sortiert.
/// Der API-Schlüssel wird dabei bewusst nicht mitgeschickt: er ginge sonst an jedes Gerät mit offenem Port.
pub async fn discover(connector: Arc<dyn Connector>, hosts: Vec<Ipv4Addr>, port: u16) -> Vec<FoundPrinter> {
    discover_with(connector, hosts, port, PARALLEL, CONNECT).await
}

/// Wie [`discover`], aber mit eigener Parallelität und Verbindungsfrist (z. B. für einen WireGuard-Tunnel).
pub async fn discover_with(
    connector: Arc<dyn Connector>,
    hosts: Vec<Ipv4Addr>,
    port: u16,
    parallel: usize,
    connect_timeout: Duration,
) -> Vec<FoundPrinter> {
    let limit = Arc::new(Semaphore::new(parallel.max(1)));
    let mut probes = JoinSet::new();
    for ip in hosts {
        let (connector, limit) = (connector.clone(), limit.clone());
        probes.spawn(async move {
            let _permit = limit.acquire_owned().await.ok()?;
            Some((ip, probe(&*connector, ip, port, connect_timeout).await?))
        });
    }
    let mut found = Vec::new();
    while let Some(result) = probes.join_next().await {
        found.extend(result.ok().flatten());
    }
    found.sort_by_key(|(ip, _)| *ip);
    found.dedup_by_key(|(ip, _)| *ip);
    found.into_iter().map(|(_, printer)| printer).collect()
}

async fn probe(connector: &dyn Connector, ip: Ipv4Addr, port: u16, connect_timeout: Duration) -> Option<FoundPrinter> {
    let host = ip.to_string();
    // Erst nur anklopfen: die meisten Adressen sind leer.
    drop(timeout(connect_timeout, connector.connect(&host, port)).await.ok()?.ok()?);
    let (state, needs_key) = match timeout(REPLY, get(connector, &host, port, "/server/info")).await.ok()? {
        Ok(info) if info.get("klippy_state").is_some() || info.get("moonraker_version").is_some() => {
            (info.get("klippy_state").and_then(Value::as_str).unwrap_or_default().to_owned(), false)
        }
        Err(MoonrakerError::Unauthorized) => (String::new(), true),
        // Irgendein anderer Dienst auf diesem Port
        _ => return None,
    };
    let name = if needs_key {
        String::new()
    } else {
        // Scheitert, solange Klipper nicht läuft; der Drucker ist trotzdem gefunden.
        let info = timeout(REPLY, get(connector, &host, port, "/printer/info")).await.ok().and_then(Result::ok);
        info.and_then(|v| v.get("hostname")?.as_str().map(str::to_owned)).unwrap_or_default()
    };
    Some(FoundPrinter { host, port, name, state, needs_key })
}

async fn get(connector: &dyn Connector, host: &str, port: u16, path: &str) -> crate::Result<Value> {
    let request = http::request(Method::GET, host, port, path, None, http::empty())?;
    http::json_reply(http::send(connector, host, port, request).await?).await
}
