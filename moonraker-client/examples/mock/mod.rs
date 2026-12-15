//! Simulierter Drucker: Moonraker (HTTP + WebSocket) und MJPEG-Kamera.
//! Gemeinsam benutzt von `examples/mock_moonraker.rs` und den Integrationstests.
#![allow(dead_code)] // Beispiel und Tests nutzen verschiedene Teile

mod printer;
mod webcam;

use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll},
    time::Duration,
};

use futures_util::{stream::FuturesUnordered, SinkExt, StreamExt};
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::{
    body::{Body, Bytes, Frame, Incoming},
    header, service::service_fn,
    Request, Response, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use tokio::{
    net::TcpListener,
    sync::{broadcast, mpsc},
    task::{JoinHandle, JoinSet},
    time::interval,
};
use tokio_tungstenite::{
    tungstenite::{handshake::derive_accept_key, protocol::Role, Message},
    WebSocketStream,
};

pub use printer::Printer;

/// (Code, Meldung) wie bei Moonraker
pub type RpcResult = Result<Value, (i64, String)>;
type ReplyBody = UnsyncBoxBody<Bytes, Infallible>;

#[derive(Clone, Debug)]
pub struct Options {
    pub api_key: Option<String>,
    pub home_seconds: f64,
    pub print_seconds: f64,
    pub restart_seconds: f64,
    /// Aufheizen in °C je Sekunde
    pub heat_rate: f64,
    /// "ready", "startup", "error", "shutdown" oder "disconnected"
    pub start_state: String,
    pub fan_object: String,
    pub max_upload: u64,
    pub webcam_size: (u32, u32),
    pub webcam_fps: u32,
    /// Jeden Befehl auf stdout ausgeben
    pub verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            api_key: None,
            home_seconds: 4.0,
            print_seconds: 600.0,
            restart_seconds: 4.0,
            heat_rate: 8.0,
            start_state: "ready".to_owned(),
            fan_object: "fan".to_owned(),
            max_upload: 1024 * 1024 * 1024,
            webcam_size: (1280, 720),
            webcam_fps: 15,
            verbose: false,
        }
    }
}

pub struct Mock {
    pub addr: SocketAddr,
    pub webcam_addr: SocketAddr,
    pub printer: Arc<Printer>,
    tasks: Vec<JoinHandle<()>>,
}

impl Mock {
    pub async fn start(listen: SocketAddr, webcam: SocketAddr, options: Options) -> io::Result<Self> {
        let api = TcpListener::bind(listen).await?;
        let camera = TcpListener::bind(webcam).await?;
        let (addr, webcam_addr) = (api.local_addr()?, camera.local_addr()?);
        let images = webcam::render(options.webcam_size).await;
        let printer = Printer::new(options, webcam_addr.port(), images);
        let tasks = vec![
            tokio::spawn(printer.clone().run()),
            tokio::spawn(serve(api, printer.clone(), false)),
            tokio::spawn(serve(camera, printer.clone(), true)),
        ];
        Ok(Self { addr, webcam_addr, printer, tasks })
    }

    /// Für Tests: freie Ports auf localhost
    pub async fn local(options: Options) -> Self {
        let any: SocketAddr = ([127, 0, 0, 1], 0).into();
        Self::start(any, any, options).await.expect("Simulator startet")
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn serve(listener: TcpListener, printer: Arc<Printer>, camera_only: bool) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let _ = stream.set_nodelay(true);
                    let printer = printer.clone();
                    connections.spawn(async move {
                        let mut killed = printer.kill.subscribe();
                        let service = service_fn(|request| {
                            let printer = printer.clone();
                            async move { Ok::<_, Infallible>(handle(request, printer, camera_only).await) }
                        });
                        let connection = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(stream), service)
                            .with_upgrades();
                        tokio::select! {
                            result = connection => if let Err(e) = result {
                                printer.log(&format!("Verbindung {peer}: {e}"));
                            },
                            _ = killed.recv() => {}
                        }
                    });
                }
                Err(e) => {
                    eprintln!("accept: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

fn reply(status: u16, content_type: &str, body: impl Into<Bytes>) -> Response<ReplyBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .body(Full::new(body.into()).boxed_unsync())
        .expect("gültige Antwort")
}

fn json_reply(status: u16, value: &Value) -> Response<ReplyBody> {
    reply(status, "application/json; charset=UTF-8", value.to_string())
}

fn error_reply(code: i64, message: &str) -> Response<ReplyBody> {
    let status = match code {
        -32601 => 404,
        -32602 => 401,
        c => u16::try_from(c).unwrap_or(500),
    };
    json_reply(status, &json!({"error": {"code": status, "message": message, "traceback": format!("Traceback\nServerError: {message}\n")}}))
}

async fn handle(request: Request<Incoming>, printer: Arc<Printer>, camera_only: bool) -> Response<ReplyBody> {
    let path = request.uri().path().to_owned();
    let query = parse_query(request.uri().query().unwrap_or_default());
    if camera_only || path.starts_with("/webcam") {
        return webcam::respond(&printer, query.get("action").map_or("stream", String::as_str));
    }
    let key = request.headers().get("x-api-key").and_then(|k| k.to_str().ok());
    let authorized = printer.options.api_key.is_none() || printer.options.api_key.as_deref() == key;
    if path == "/websocket" {
        return upgrade(request, printer, authorized);
    }
    if !authorized {
        return error_reply(401, "Unauthorized");
    }
    if path == "/server/files/upload" {
        return upload(request, printer).await;
    }
    let method = path.trim_matches('/').replace('/', ".");
    let params = Value::Object(query.into_iter().map(|(k, v)| (k, Value::String(v))).collect());
    let host = host_name(&request);
    match printer.call(&method, &params, &host).await {
        Ok(result) => json_reply(200, &json!({ "result": result })),
        Err((code, message)) => error_reply(code, &message),
    }
}

/// Name aus dem Host-Header, damit die Kamera-Adresse auch aus dem Emulator stimmt.
fn host_name(request: &Request<Incoming>) -> String {
    let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("127.0.0.1");
    match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_owned(),
        _ => host.to_owned(),
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let decode = |s: &str| {
        let mut out = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
            match (bytes[i], hex) {
                (b'%', Some(b)) => {
                    out.push(b);
                    i += 2;
                }
                (b'+', _) => out.push(b' '),
                (b, _) => out.push(b),
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    query.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (decode(k), decode(v))).collect()
}

// ───────────── Upload ─────────────

async fn upload(request: Request<Incoming>, printer: Arc<Printer>) -> Response<ReplyBody> {
    let length = request.body().size_hint().exact();
    let Some(length) = length else { return error_reply(411, "Content-Length fehlt") };
    if length > printer.options.max_upload {
        // Wie nginx: antwortet, ohne den Rest zu lesen.
        return reply(413, "text/html", "<html><h1>413 Request Entity Too Large</h1></html>");
    }
    let content_type = request.headers().get(header::CONTENT_TYPE).and_then(|c| c.to_str().ok()).unwrap_or_default().to_owned();
    let body = match request.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(e) => return error_reply(400, &e.to_string()),
    };
    let Some(parts) = content_type.split_once("boundary=").and_then(|(_, b)| split_multipart(&body, b)) else {
        return error_reply(500, "File Upload Parsing Failed");
    };
    let field = |name: &str| parts.iter().find(|p| p.name == name);
    let Some((name, content)) = field("file").and_then(|f| Some((f.file_name.clone()?, f.content.clone()))) else {
        return error_reply(400, "Multipart filename omitted");
    };
    let print = field("print").is_some_and(|p| &p.content[..] == b"true");
    match printer.add_upload(&name, content, print).await {
        Ok(result) => json_reply(201, &result),
        Err((code, message)) => error_reply(code, &message),
    }
}

struct FormPart {
    name: String,
    file_name: Option<String>,
    content: Bytes,
}

fn split_multipart(body: &Bytes, boundary: &str) -> Option<Vec<FormPart>> {
    let find = |needle: &[u8], from: usize| {
        (from..=body.len().checked_sub(needle.len())?).find(|i| body[*i] == needle[0] && body[*i..].starts_with(needle))
    };
    let open = format!("--{boundary}\r\n");
    let close = format!("\r\n--{boundary}");
    let mut parts = Vec::new();
    let mut at = find(open.as_bytes(), 0)? + open.len();
    loop {
        let head_end = find(b"\r\n\r\n", at)?;
        let head = std::str::from_utf8(&body[at..head_end]).ok()?;
        let attribute = |key: &str| {
            let start = head.find(&format!("; {key}=\""))? + key.len() + 4;
            head[start..].split('"').next().map(str::to_owned)
        };
        let end = find(close.as_bytes(), head_end + 4)?;
        parts.push(FormPart { name: attribute("name")?, file_name: attribute("filename"), content: body.slice(head_end + 4..end) });
        let next = end + close.len();
        if body[next..].starts_with(b"--") {
            return Some(parts);
        }
        at = next + 2;
    }
}

// ───────────── WebSocket ─────────────

fn upgrade(mut request: Request<Incoming>, printer: Arc<Printer>, authorized: bool) -> Response<ReplyBody> {
    let Some(key) = request.headers().get(header::SEC_WEBSOCKET_KEY).cloned() else {
        return reply(400, "text/plain", "Can \"Upgrade\" only to \"WebSocket\".");
    };
    let host = host_name(&request);
    tokio::spawn(async move {
        match hyper::upgrade::on(&mut request).await {
            Ok(upgraded) => {
                let socket = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
                websocket(socket, printer, authorized, host).await;
            }
            Err(e) => eprintln!("Upgrade: {e}"),
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, derive_accept_key(key.as_bytes()))
        .body(Full::new(Bytes::new()).boxed_unsync())
        .expect("gültige Antwort")
}

type Subscription = Arc<Mutex<Option<Subscribed>>>;

struct Subscribed {
    objects: Map<String, Value>,
    /// Ein Neustart von Klipper beendet das Abonnement wie beim echten Moonraker.
    generation: u64,
    last: Map<String, Value>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

async fn websocket(
    socket: WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>,
    printer: Arc<Printer>,
    authorized: bool,
    host: String,
) {
    let (mut sink, mut stream) = socket.split();
    let (out, mut replies) = mpsc::unbounded_channel::<String>();
    let mut notifications = printer.notify.subscribe();
    let mut killed = printer.kill.subscribe();
    let mut tick = interval(Duration::from_millis(250));
    let subscription: Subscription = Arc::default();
    // Alle Anfragen laufen in dieser einen Task: So erreichen Skripte den Drucker in der Reihenfolge des Eintreffens.
    let mut requests = FuturesUnordered::new();
    loop {
        let message = tokio::select! {
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        // Jede Anfrage läuft für sich: Ein langes G28 hält die anderen nicht auf.
                        let (printer, out, host, sub) = (printer.clone(), out.clone(), host.clone(), subscription.clone());
                        requests.push(async move {
                            let _ = out.send(answer(&text, &printer, authorized, &host, &sub).await);
                        });
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
                continue;
            }
            Some(reply) = replies.recv() => reply,
            note = notifications.recv() => match note {
                Ok(note) if authorized => note.to_string(),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            },
            _ = tick.tick() => match status_update(&printer, &subscription) {
                Some(update) => update,
                None => continue,
            },
            Some(()) = requests.next() => continue,
            _ = killed.recv() => return,
        };
        if sink.send(Message::text(message)).await.is_err() {
            return;
        }
    }
}

async fn answer(text: &str, printer: &Arc<Printer>, authorized: bool, host: &str, subscription: &Subscription) -> String {
    let request: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return json!({"jsonrpc": "2.0", "error": {"code": -32700, "message": "Parse error"}, "id": null}).to_string(),
    };
    let id = request.get("id").cloned().unwrap_or_default();
    let method = request.get("method").and_then(Value::as_str).unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or_default();
    let result = if !authorized {
        Err((-32602, "Unauthorized".to_owned()))
    } else if method == "printer.objects.subscribe" {
        subscribe(printer, &params, subscription)
    } else {
        printer.call(method, &params, host).await
    };
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "result": result, "id": id}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "error": {"code": code, "message": message}, "id": id}),
    }
    .to_string()
}

fn subscribe(printer: &Printer, params: &Value, subscription: &Subscription) -> RpcResult {
    let objects = params.get("objects").and_then(Value::as_object).cloned().unwrap_or_default();
    let (status, generation) = printer.query(&objects)?;
    let result = json!({"eventtime": printer.uptime(), "status": status});
    *lock(subscription) = Some(Subscribed { objects, generation, last: status });
    Ok(result)
}

/// Nur geänderte Felder, wie Klipper.
fn status_update(printer: &Printer, subscription: &Subscription) -> Option<String> {
    let mut guard = lock(subscription);
    let subscribed = guard.as_mut()?;
    let (status, generation) = printer.query(&subscribed.objects).ok()?;
    if generation != subscribed.generation {
        *guard = None;
        return None;
    }
    let mut diff = Map::new();
    for (object, fields) in &status {
        let Some(fields) = fields.as_object() else { continue };
        let old = subscribed.last.get(object);
        let changed: Map<String, Value> = fields
            .iter()
            .filter(|(k, v)| old.and_then(|o| o.get(k.as_str())) != Some(v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !changed.is_empty() {
            diff.insert(object.clone(), Value::Object(changed));
        }
    }
    subscribed.last = status;
    (!diff.is_empty())
        .then(|| json!({"jsonrpc": "2.0", "method": "notify_status_update", "params": [diff, printer.uptime()]}).to_string())
}

/// Antwortinhalt, der nach und nach aus einem Kanal kommt (chunked).
pub struct ChannelBody(pub mpsc::Receiver<Bytes>);

impl Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx).map(|data| data.map(|d| Ok(Frame::data(d))))
    }
}
