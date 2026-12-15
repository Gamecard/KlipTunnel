//! Eigenheiten echter Gegenstellen mit handgeschriebenen Servern: MJPEG-Varianten, stumme Server, Teil-Updates.

mod common;

use std::{
    io,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use common::{config, lan, Client};
use core_types::{BoxFuture, ConnectionMode, Connector, FrameSlot, HybridStream, KlippyState, MoonrakerConfig, MoonrakerEvent, PrinterCommand, PrinterTelemetry};
use futures_util::{SinkExt, StreamExt};
use moonraker_client::{run_mjpeg, MoonrakerError};
use serde_json::{json, Value};
use tokio::{
    io::{duplex, AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    time::{timeout, Instant},
};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

// ───────────── MJPEG ─────────────

fn jpeg(width: u32, shade: u8) -> Vec<u8> {
    let mut out = io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(width, 16, image::Rgb([shade; 3])).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

/// Beantwortet jede Verbindung mit `respond(Anfragezeile, Stream)`.
async fn http_server<F, Fut>(respond: F) -> MoonrakerConfig
where
    F: Fn(String, TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = config(listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            stream.set_nodelay(true).unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read_u8().await {
                    Ok(b) => head.push(b),
                    Err(_) => break,
                }
            }
            tokio::spawn(respond(String::from_utf8_lossy(&head).into_owned(), stream));
        }
    });
    config
}

/// Sendet Kopf und Inhalt in Häppchen und lässt die Verbindung dann offen, damit nur das Parsen zählt.
async fn camera(head: &'static str, body: Vec<u8>, piece: usize, chunked: bool) -> MoonrakerConfig {
    http_server(move |_, mut stream| {
        let body = body.clone();
        async move {
            let _ = stream.write_all(head.as_bytes()).await;
            for part in body.chunks(piece) {
                let sent = if chunked {
                    stream.write_all(&[format!("{:x}\r\n", part.len()).as_bytes(), part, b"\r\n"].concat()).await
                } else {
                    stream.write_all(part).await
                };
                if sent.is_err() {
                    return;
                }
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    })
    .await
}

async fn run(config: MoonrakerConfig, path: &str, frames: watch::Sender<FrameSlot>) -> Result<(), MoonrakerError> {
    let url = format!("http://{}:{}{path}", config.host, config.port);
    run_mjpeg(lan(), &config, &url, frames).await
}

async fn error_of(config: MoonrakerConfig) -> MoonrakerError {
    let (tx, _rx) = watch::channel(None);
    timeout(Duration::from_secs(20), run(config, "/x", tx)).await.expect("endet").expect_err("Fehler")
}

/// Wartet, bis ein Bild der angegebenen Breite angezeigt wird.
async fn expect_width(config: MoonrakerConfig, width: u32, what: &str) {
    let (tx, mut rx) = watch::channel(None);
    let task = tokio::spawn(run(config, "/stream?x=1", tx));
    let found = timeout(Duration::from_secs(10), rx.wait_for(|f| f.as_ref().is_some_and(|f| f.width == width))).await;
    assert!(matches!(found, Ok(Ok(_))), "{what}: Bild fehlt, Ende: {:?}", timeout(Duration::from_millis(50), task).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_framings() {
    let (a, b) = (jpeg(32, 10), jpeg(48, 200));
    let sized = |marker: &str| {
        [&a, &b].iter().flat_map(|i| [format!("{marker}\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", i.len()).into_bytes(), i.to_vec(), b"\r\n".to_vec()]).flatten().collect::<Vec<u8>>()
    };
    let unsized_ = |marker: &str| {
        let mut out: Vec<u8> = [&a, &b].iter().flat_map(|i| [format!("{marker}\r\nContent-Type: image/jpeg\r\n\r\n").into_bytes(), i.to_vec(), b"\r\n".to_vec()]).flatten().collect();
        out.extend_from_slice(format!("{marker}\r\n").as_bytes());
        out
    };
    let ustreamer = "HTTP/1.0 200 OK\r\nConnection: close\r\nContent-Type: multipart/x-mixed-replace;boundary=boundarydonotcross\r\n\r\n";
    let quoted = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=\"frame\"\r\n\r\n";
    let dashed = "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=--myboundary\r\n\r\n";
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: multipart/x-mixed-replace;boundary=frame\r\n\r\n";
    for piece in [1, 5, 333, 1 << 20] {
        for (what, head, body, is_chunked) in [
            ("uStreamer", ustreamer, sized("--boundarydonotcross"), false),
            ("Anführungszeichen", quoted, sized("--frame"), false),
            ("Striche im Header", dashed, sized("--myboundary"), false),
            ("Striche doppelt", dashed, sized("----myboundary"), false),
            ("ohne Länge", quoted, unsized_("--frame"), false),
            ("chunked", chunked, sized("--frame"), true),
            ("chunked ohne Länge", chunked, unsized_("--frame"), true),
        ] {
            expect_width(camera(head, body, piece, is_chunked).await, 48, &format!("{what}, Stück {piece}")).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mjpeg_broken_image_is_skipped_and_end_reported() {
    let good = jpeg(32, 10);
    let mut body = b"--f\r\nContent-Length: 4\r\n\r\nMist\r\n--f\r\n".to_vec();
    body.extend_from_slice(format!("Content-Length: {}\r\n\r\n", good.len()).as_bytes());
    body.extend_from_slice(&good);
    let config = http_server(move |_, mut stream| {
        let body = body.clone();
        async move {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=f\r\n\r\n").await;
            let _ = stream.write_all(&body).await;
        }
    })
    .await;
    let (tx, rx) = watch::channel(None);
    let end = timeout(Duration::from_secs(10), run(config, "/", tx)).await.expect("endet");
    assert!(matches!(end, Err(MoonrakerError::ConnectionLost(_))), "{end:?}");
    assert_eq!(rx.borrow().as_ref().map(|f| f.width), Some(32), "das letzte Bild kommt noch an");
}

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_is_polled() {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let config = http_server(move |_, mut stream| {
        let image = jpeg(32 + 16 * seen.fetch_add(1, Ordering::SeqCst) as u32, 99);
        async move {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", image.len());
            let _ = stream.write_all(&[head.as_bytes(), &image].concat()).await;
        }
    })
    .await;
    let started = Instant::now();
    expect_width(config, 64, "drittes Bild").await;
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(900) && elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert!(count.load(Ordering::SeqCst) <= 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn redirects_and_errors() {
    let image = jpeg(40, 1);
    let config = http_server(move |request, mut stream| {
        let image = image.clone();
        async move {
            let path = request.split(' ').nth(1).unwrap_or_default().to_owned();
            assert!(request.to_lowercase().contains("host: 127.0.0.1:"), "{request}");
            let reply = match path.as_str() {
                "/stream?x=1" => b"HTTP/1.1 302 Found\r\nLocation: cam/b\r\nContent-Length: 0\r\n\r\n".to_vec(),
                "/cam/b" => b"HTTP/1.1 301 Moved\r\nLocation: /c\r\nContent-Length: 0\r\n\r\n".to_vec(),
                "/c" => [format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", image.len()).as_bytes(), &image].concat(),
                _ => b"HTTP/1.1 302 Found\r\nLocation: /x\r\nContent-Length: 0\r\n\r\n".to_vec(),
            };
            let _ = stream.write_all(&reply).await;
        }
    })
    .await;
    expect_width(config.clone(), 40, "nach zwei Weiterleitungen").await;
    assert_eq!(error_of(config).await, MoonrakerError::TooManyRedirects);

    for (reply, text) in [
        ("HTTP/1.1 302 Found\r\nLocation: https://127.0.0.1/\r\nContent-Length: 0\r\n\r\n", "https://"),
        ("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n", "HTTP 404"),
        ("HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n", "Kameradienst"),
        ("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi", "text/html"),
        ("SSH-2.0-OpenSSH\r\n", "HTTP-Antwort"),
        ("", "unterbrochen"),
    ] {
        let config = http_server(move |_, mut stream| async move {
            let _ = stream.write_all(reply.as_bytes()).await;
        })
        .await;
        let error = error_of(config).await.to_string();
        assert!(error.contains(text), "{reply:?} → {error}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_decoding_skips_old_images() {
    // Große Bilder schneller, als sie dekodiert werden können; das letzte hat eine andere Größe.
    let (big, last) = (jpeg_sized(2400, 1600), jpeg(48, 7));
    let part = |i: &[u8]| [format!("--f\r\nContent-Length: {}\r\n\r\n", i.len()).as_bytes(), i, b"\r\n"].concat();
    let mut body: Vec<u8> = part(&big).repeat(60);
    body.extend_from_slice(&part(&last));
    let config = camera("HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=f\r\n\r\n", body, 1 << 20, false).await;
    let (tx, mut rx) = watch::channel(None);
    let task = tokio::spawn(run(config, "/", tx));
    let mut shown = 0;
    timeout(Duration::from_secs(15), async {
        loop {
            rx.changed().await.expect("Stream läuft");
            shown += 1;
            if rx.borrow_and_update().as_ref().is_some_and(|f| f.width == 48) {
                break;
            }
        }
    })
    .await
    .expect("das neueste Bild kommt an");
    assert!(shown < 30, "{shown} Bilder dekodiert statt übersprungen");
    task.abort();
}

fn jpeg_sized(w: u32, h: u32) -> Vec<u8> {
    let mut out = io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 7 + y * 13) as u8, (x ^ y) as u8, (x / 3) as u8])).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

// ───────────── Verbindungen im Speicher (mit angehaltener Uhr) ─────────────

/// Reicht das andere Ende jeder Verbindung an den Test weiter.
struct Memory(mpsc::UnboundedSender<DuplexStream>);

impl Connector for Memory {
    fn connect<'a>(&'a self, _: &'a str, _: u16) -> BoxFuture<'a, io::Result<HybridStream>> {
        let (near, far) = duplex(64 * 1024);
        let sent = self.0.send(far).map_err(|_| io::ErrorKind::ConnectionRefused.into());
        Box::pin(async move { sent.map(|()| HybridStream::new(ConnectionMode::WireGuard, near)) })
    }
    fn mode(&self) -> ConnectionMode {
        ConnectionMode::WireGuard
    }
}

fn memory() -> (Arc<dyn Connector>, mpsc::UnboundedReceiver<DuplexStream>, MoonrakerConfig) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Arc::new(Memory(tx)), rx, MoonrakerConfig { host: "fd00::7".to_owned(), port: 7125, api_key: "k".to_owned() })
}

#[tokio::test(start_paused = true)]
async fn silent_peer_is_detected_in_every_phase() {
    // Keine Antwort auf den WebSocket-Aufbau
    let (connector, mut streams, config) = memory();
    let mut c = Client::start(connector, config);
    let mut stream = streams.recv().await.unwrap();
    let mut head = vec![0; 4096];
    let n = stream.read(&mut head).await.unwrap();
    let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
    assert!(head.starts_with("get /websocket http/1.1\r\n") && head.contains("host: [fd00::7]:7125\r\n") && head.contains("x-api-key: k\r\n"), "{head}");
    let begin = Instant::now();
    assert!(matches!((&mut c.task).await.unwrap(), Err(MoonrakerError::Timeout(_))));
    assert!(begin.elapsed() <= Duration::from_secs(16));

    // Verbindung steht, danach verstummt die Gegenseite (Handy wechselt das Netz)
    let (connector, mut streams, config) = memory();
    let mut c = Client::start(connector, config);
    let mut socket = tokio_tungstenite::accept_async(streams.recv().await.unwrap()).await.unwrap();
    let mut server = Script::default();
    while !server.done() {
        let request = socket.next().await.unwrap().unwrap();
        server.answer(&mut socket, request).await;
    }
    c.connected().await;
    let begin = Instant::now();
    c.send(PrinterCommand::HomeAll);
    let error = (&mut c.task).await.unwrap().unwrap_err();
    assert!(error.to_string().contains("antwortet seit 25 Sekunden nicht"), "{error}");
    assert!(begin.elapsed() >= Duration::from_secs(24) && begin.elapsed() <= Duration::from_secs(27), "{:?}", begin.elapsed());
    assert!(c.drain().await.iter().any(|e| matches!(e, MoonrakerEvent::CommandFailed { .. })));
}

#[tokio::test(start_paused = true)]
async fn pings_keep_a_quiet_connection_alive() {
    let (connector, mut streams, config) = memory();
    let mut c = Client::start(connector, config);
    let mut socket = tokio_tungstenite::accept_async(streams.recv().await.unwrap()).await.unwrap();
    tokio::spawn(async move {
        let mut server = Script::default();
        while let Some(Ok(message)) = socket.next().await {
            server.answer(&mut socket, message).await;
        }
    });
    c.connected().await;
    // Ein G28, das 10 Minuten dauert, bricht nicht ab.
    c.send(PrinterCommand::HomeAll);
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(!c.task.is_finished());
}

/// Minimaler Moonraker mit festen Antworten; G-Code bleibt unbeantwortet.
#[derive(Default)]
struct Script {
    answered: Vec<String>,
}

impl Script {
    fn done(&self) -> bool {
        ["printer.objects.query", "server.gcode_store", "server.files.list", "server.webcams.list"].iter().all(|m| self.answered.iter().any(|a| a == m))
    }

    async fn answer(&mut self, socket: &mut WebSocketStream<DuplexStream>, message: Message) {
        let Message::Text(text) = message else { return };
        let request: Value = serde_json::from_str(&text).unwrap();
        let method = request["method"].as_str().unwrap().to_owned();
        let result = match method.as_str() {
            "server.info" => json!({"klippy_connected": true, "klippy_state": "ready"}),
            "printer.info" => json!({"state": "ready", "state_message": "Printer is ready", "hostname": "x"}),
            "printer.objects.list" => json!({"objects": ["extruder", "webhooks", "print_stats", "gcode_macro A", "unbekannt"]}),
            "printer.objects.subscribe" => {
                assert_eq!(request["params"]["objects"].as_object().unwrap().len(), 3);
                json!({"eventtime": 1, "status": {"extruder": {"temperature": 20, "target": 0, "power": null}, "webhooks": {"state": "ready"},
                       "print_stats": {"state": "standby", "filename": "", "info": null}}})
            }
            "printer.objects.query" => json!({"status": {}}),
            "printer.gcode.script" => return,
            "server.webcams.list" => Value::Null,
            "server.gcode_store" => json!({"gcode_store": [{"message": "alt", "time": 1.5, "type": "response"}]}),
            _ => json!([]),
        };
        self.answered.push(method);
        socket.send(Message::text(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}).to_string())).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn updates_are_throttled_but_the_last_one_arrives() {
    let (connector, mut streams, config) = memory();
    let mut c = Client::start(connector, config);
    let mut socket = tokio_tungstenite::accept_async(streams.recv().await.unwrap()).await.unwrap();
    let mut server = Script::default();
    // Vor dem Verlauf eintreffende Zeilen stehen auch im Verlauf und dürfen nicht doppelt erscheinen.
    let note = |method: &str, params: Value| Message::text(json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string());
    socket.send(note("notify_gcode_response", json!(["alt"]))).await.unwrap();
    while !server.done() {
        let request = socket.next().await.unwrap().unwrap();
        server.answer(&mut socket, request).await;
    }
    c.connected().await;
    assert_eq!(c.seen.iter().filter(|e| matches!(e, MoonrakerEvent::Console(_))).count(), 1);
    c.telemetry("erste", |_| true).await;

    let reader = tokio::spawn(async move {
        let mut all: Vec<PrinterTelemetry> = Vec::new();
        let t = |e: &MoonrakerEvent| match e {
            MoonrakerEvent::Telemetry(t) => Some(t.clone()),
            _ => None,
        };
        loop {
            let next = c.wait("Telemetrie", t).await;
            let end = next.extruder.is_some_and(|e| e.temperature == 299.0);
            all.push(next);
            if end {
                return (all, c);
            }
        }
    });
    for i in 0..300 {
        // Ganzzahlen und fehlende Felder wie bei echten Teil-Updates
        socket.send(note("notify_status_update", json!([{"extruder": {"temperature": i}}, 5.0]))).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (all, mut c) = reader.await.unwrap();
    assert!((25..=35).contains(&all.len()), "{} Telemetrien in 3 s", all.len());

    // Zustandswechsel über webhooks kommt sofort, mit Begründung.
    socket.send(note("notify_status_update", json!([{"webhooks": {"state": "shutdown", "state_message": "Grund"}}, 6.0]))).await.unwrap();
    let begin = Instant::now();
    let t = c.telemetry("Shutdown", |t| t.klippy == KlippyState::Shutdown).await;
    assert_eq!((t.klippy_message.as_str(), begin.elapsed() < Duration::from_millis(20)), ("Grund", true));
    // Unfug darf die Sitzung nicht beenden.
    for text in ["{kaputt", "[]", "null", r#"{"id":99999,"result":1}"#, r#"{"method":"notify_status_update"}"#, r#"{"method":"notify_gcode_response","params":[5]}"#] {
        socket.send(Message::text(text)).await.unwrap();
    }
    socket.send(note("notify_gcode_response", json!(["// lebt"]))).await.unwrap();
    assert_eq!(c.console("lebt").await.text, "lebt");
}

#[tokio::test(start_paused = true)]
async fn stalled_upload_gives_up_and_dropped_upload_is_reported() {
    let path = std::env::temp_dir().join(format!("moonraker-client-stau-{}.bin", std::process::id()));
    std::fs::write(&path, vec![1u8; 3_000_000]).unwrap();
    let upload = || PrinterCommand::Upload { path: path.clone(), file_name: "a.gcode".to_owned(), start_print: false };
    let finished = |e: &MoonrakerEvent| match e {
        MoonrakerEvent::UploadFinished { result, .. } => Some(result.clone()),
        _ => None,
    };
    let (connector, mut streams, config) = memory();
    let held: Arc<Mutex<Vec<DuplexStream>>> = Arc::default();
    let mut c = Client::start(connector, config);
    let mut socket = tokio_tungstenite::accept_async(streams.recv().await.unwrap()).await.unwrap();
    tokio::spawn(async move {
        let mut server = Script::default();
        while let Some(Ok(message)) = socket.next().await {
            server.answer(&mut socket, message).await;
        }
    });
    let keep = held.clone();
    tokio::spawn(async move {
        // Nimmt die Verbindung an, liest aber nie.
        while let Some(stream) = streams.recv().await {
            keep.lock().unwrap().push(stream);
        }
    });
    c.connected().await;
    c.send(upload());
    let error = c.wait_for("Stillstand", Duration::from_secs(60), finished).await.unwrap_err();
    assert!(error.contains("Zeitüberschreitung beim Hochladen"), "{error}");

    c.send(upload());
    c.wait("läuft", |e| matches!(e, MoonrakerEvent::Upload(_)).then_some(())).await;
    c.task.abort();
    let error = c.wait("Abbruch gemeldet", finished).await.unwrap_err();
    assert!(error.contains("Abgebrochen"), "{error}");
    std::fs::remove_file(&path).unwrap();
}
