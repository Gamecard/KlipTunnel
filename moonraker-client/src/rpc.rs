//! WebSocket-Verbindung und JSON-RPC 2.0: Senden, Zuordnen der Antworten, Lebenszeichen.

use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    task::{Context, Poll},
    time::Duration,
};

use core_types::{Connector, HybridStream, MoonrakerConfig};
use futures_util::{SinkExt, StreamExt};
use hyper::header::{HeaderValue, HOST, USER_AGENT};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{mpsc, oneshot},
    time::{interval_at, sleep_until, timeout, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{
    tungstenite::{
        self,
        client::IntoClientRequest,
        handshake::client::generate_key,
        protocol::WebSocketConfig,
        Message,
    },
    WebSocketStream,
};

use crate::{http, url, MoonrakerError, Result};

/// `configfile` großer Konfigurationen kommt in einer einzigen Nachricht.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(15);
const PING_INTERVAL: Duration = Duration::from_secs(10);
const SILENCE_LIMIT: Duration = Duration::from_secs(25);
/// Ab dieser Größe wird JSON außerhalb der Runtime-Threads gelesen.
const PARSE_INLINE: usize = 256 * 1024;

pub(crate) type Socket = WebSocketStream<Tracked>;

/// Merkt sich, wann zuletzt Bytes ankamen. Nur so zählt auch eine große, langsam eintreffende Nachricht als Lebenszeichen.
pub(crate) struct Tracked {
    inner: HybridStream,
    last_read: Arc<Mutex<Instant>>,
}

impl AsyncRead for Tracked {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.inner).poll_read(cx, buf);
        if buf.filled().len() > before {
            *self.last_read.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        }
        poll
    }
}

impl AsyncWrite for Tracked {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(crate) fn random_token() -> String {
    generate_key().chars().filter(char::is_ascii_alphanumeric).collect()
}

pub(crate) async fn connect(connector: &dyn Connector, config: &MoonrakerConfig) -> Result<(Socket, Arc<Mutex<Instant>>)> {
    let host = crate::clean_host(config)?;
    let authority = url::authority(&host, config.port);
    let invalid = |e: &dyn std::fmt::Display| MoonrakerError::InvalidAddress(e.to_string());
    let mut request = format!("ws://{authority}/websocket").into_client_request().map_err(|e| invalid(&e))?;
    let headers = request.headers_mut();
    headers.insert(HOST, HeaderValue::from_str(&authority).map_err(|e| invalid(&e))?);
    headers.insert(USER_AGENT, HeaderValue::from_static(http::USER_AGENT));
    if let Some(key) = http::api_key(config)? {
        headers.insert("x-api-key", key);
    }
    let stream = crate::open(connector, &host, config.port).await?;
    let last_read = Arc::new(Mutex::new(Instant::now()));
    let stream = Tracked { inner: stream, last_read: last_read.clone() };
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let handshake = tokio_tungstenite::client_async_with_config(request, stream, Some(limits));
    match timeout(HANDSHAKE_LIMIT, handshake).await {
        Ok(Ok((socket, _))) => Ok((socket, last_read)),
        Ok(Err(e)) => Err(handshake_error(e, &authority)),
        Err(_) => Err(MoonrakerError::Timeout(format!("beim WebSocket-Aufbau mit {authority}"))),
    }
}

fn handshake_error(e: tungstenite::Error, authority: &str) -> MoonrakerError {
    match e {
        tungstenite::Error::Http(response) => {
            let body = response.body().as_deref().unwrap_or_default();
            match response.status().as_u16() {
                status @ (401 | 403 | 500..=599) => MoonrakerError::from_http(status, body),
                status => MoonrakerError::Protocol(format!("{authority} bietet kein Moonraker-WebSocket an (HTTP {status}), stimmt der Port?")),
            }
        }
        tungstenite::Error::Io(e) => MoonrakerError::ConnectionLost(format!("Die Verbindung zu {authority} wurde unterbrochen: {e}")),
        e => MoonrakerError::Protocol(format!("{authority} antwortet nicht wie Moonraker ({e})")),
    }
}

/// Antworten, deren Reihenfolge gegenüber den Benachrichtigungen zählt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Forward {
    FullStatus,
    GcodeStore,
}

#[derive(Debug)]
pub(crate) enum Incoming {
    Notify { method: String, params: Value },
    /// Antwort auf `printer.objects.subscribe`
    FullStatus(Value),
    GcodeStore(Value),
}

struct Pending {
    reply: oneshot::Sender<Result<Value>>,
    forward: Option<Forward>,
}

pub(crate) enum Outgoing {
    Text(String),
    Close,
}

#[derive(Clone)]
pub(crate) struct Rpc {
    out: mpsc::UnboundedSender<Outgoing>,
    next_id: Arc<AtomicU64>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
}

impl Rpc {
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Outgoing>) {
        let (out, rx) = mpsc::unbounded_channel();
        (Self { out, next_id: Arc::new(AtomicU64::new(1)), pending: Arc::default() }, rx)
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stellt die Anfrage sofort in die Sendewarteschlange; die Reihenfolge der Aufrufe bleibt erhalten.
    pub fn start(&self, method: &str, params: Value, forward: Option<Forward>) -> Call {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, reply) = oneshot::channel();
        self.pending().insert(id, Pending { reply: tx, forward });
        let mut message = json!({"jsonrpc": "2.0", "method": method, "id": id});
        if !params.is_null() {
            message["params"] = params;
        }
        // Scheitert nur nach dem Sitzungsende; dann meldet `wait` den Verbindungsverlust.
        if self.out.send(Outgoing::Text(message.to_string())).is_err() {
            self.pending().remove(&id);
        }
        Call { rpc: self.clone(), id, reply, method: method.to_owned() }
    }

    pub async fn call(&self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        self.start(method, params, None).wait(Some(limit)).await
    }

    pub fn close(&self) {
        let _ = self.out.send(Outgoing::Close);
    }

    /// Verwirft alle offenen Anfragen; ihre Aufrufer bekommen einen Verbindungsverlust.
    pub fn abandon(&self) {
        self.pending().clear();
    }

    fn resolve(&self, id: u64, result: Result<Value>, notes: &mpsc::UnboundedSender<Incoming>) {
        let Some(pending) = self.pending().remove(&id) else { return };
        let result = match (result, pending.forward) {
            (Ok(value), Some(forward)) => {
                let _ = notes.send(match forward {
                    Forward::FullStatus => Incoming::FullStatus(value),
                    Forward::GcodeStore => Incoming::GcodeStore(value),
                });
                Ok(Value::Null)
            }
            (result, _) => result,
        };
        // Der Aufrufer kann inzwischen aufgegeben haben (Zeitlimit).
        let _ = pending.reply.send(result);
    }
}

pub(crate) struct Call {
    rpc: Rpc,
    id: u64,
    reply: oneshot::Receiver<Result<Value>>,
    method: String,
}

impl Call {
    /// `None` = beliebig lange warten (G-Code); ein toter Server beendet dann die ganze Sitzung.
    pub async fn wait(mut self, limit: Option<Duration>) -> Result<Value> {
        let reply = match limit {
            Some(limit) => timeout(limit, &mut self.reply)
                .await
                .map_err(|_| MoonrakerError::Timeout(format!("– keine Antwort auf {}", self.method)))?,
            None => (&mut self.reply).await,
        };
        reply.unwrap_or_else(|_| Err(MoonrakerError::ConnectionLost("Die Verbindung wurde getrennt, bevor eine Antwort kam".to_owned())))
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.rpc.pending().remove(&self.id);
    }
}

/// Treibt die Verbindung. Endet mit `Ok` nur nach [`Rpc::close`], sonst mit dem Grund des Abbruchs.
pub(crate) async fn drive(
    socket: Socket,
    last_read: Arc<Mutex<Instant>>,
    rpc: Rpc,
    mut out: mpsc::UnboundedReceiver<Outgoing>,
    notes: mpsc::UnboundedSender<Incoming>,
) -> Result<()> {
    let (mut sink, mut stream) = socket.split();
    let lost = |e: tungstenite::Error| MoonrakerError::ConnectionLost(format!("Die Verbindung zu Moonraker ist abgebrochen: {e}"));

    let write = async {
        let mut ping = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                biased;
                next = out.recv() => match next {
                    Some(Outgoing::Text(text)) => Message::text(text),
                    Some(Outgoing::Close) | None => {
                        // Höflicher Abschied; antwortet die Gegenseite nicht mehr, ist das egal.
                        let _ = timeout(Duration::from_secs(2), sink.close()).await;
                        return Ok(());
                    }
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            sink.send(message).await.map_err(lost)?;
        }
    };

    let read = async {
        while let Some(message) = stream.next().await {
            match message.map_err(lost)? {
                Message::Text(text) => {
                    let parsed = if text.len() > PARSE_INLINE {
                        tokio::task::spawn_blocking(move || serde_json::from_str(&text))
                            .await
                            .map_err(|e| MoonrakerError::Protocol(e.to_string()))?
                    } else {
                        serde_json::from_str(&text)
                    };
                    match parsed {
                        Ok(value) => dispatch(value, &rpc, &notes),
                        Err(e) => log::warn!("Unlesbare Nachricht von Moonraker: {e}"),
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Err(MoonrakerError::ConnectionLost("Moonraker hat die Verbindung geschlossen".to_owned()))
    };

    let watchdog = async {
        loop {
            let deadline = *last_read.lock().unwrap_or_else(PoisonError::into_inner) + SILENCE_LIMIT;
            if Instant::now() >= deadline {
                return Err(MoonrakerError::ConnectionLost(format!(
                    "Der Drucker antwortet seit {} Sekunden nicht mehr",
                    SILENCE_LIMIT.as_secs()
                )));
            }
            sleep_until(deadline).await;
        }
    };

    tokio::select! {
        r = write => r,
        r = read => r,
        r = watchdog => r,
    }
}

fn dispatch(mut message: Value, rpc: &Rpc, notes: &mpsc::UnboundedSender<Incoming>) {
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        let method = method.to_owned();
        let params = message.get_mut("params").map(Value::take).unwrap_or_default();
        let _ = notes.send(Incoming::Notify { method, params });
        return;
    }
    let Some(id) = message.get("id").and_then(Value::as_u64) else {
        log::debug!("Nachricht ohne Zuordnung: {message}");
        return;
    };
    let result = match message.get("error").filter(|e| !e.is_null()) {
        Some(error) => Err(MoonrakerError::from_rpc(error)),
        None => Ok(message.get_mut("result").map(Value::take).unwrap_or_default()),
    };
    rpc.resolve(id, result, notes);
}
