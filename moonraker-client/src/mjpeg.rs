//! Kamerabild: MJPEG-Stream (`multipart/x-mixed-replace`) oder wiederholter Schnappschuss.

use std::{
    io::Cursor,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use core_types::{Connector, FrameSlot, MoonrakerConfig, VideoFrame};
use hyper::{body::Bytes, header, Method};
use image::{ImageDecoder, ImageFormat, ImageReader};
use tokio::{
    sync::watch,
    time::{sleep_until, timeout, Instant},
};

use crate::{http, url, MoonrakerError, Result};

const MAX_IMAGE: usize = 16 * 1024 * 1024;
const MAX_PART_HEADER: usize = 16 * 1024;
const MAX_REDIRECTS: usize = 3;
const IDLE_LIMIT: Duration = Duration::from_secs(10);
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(500);
/// Bis zu dieser Bildrate wird (wenn verfügbar) per Einzelbild abgerufen, um im Tunnel Datenvolumen zu sparen.
const SNAPSHOT_SAVER_MAX_FPS: u8 = 5;
/// So viele fehlgeschlagene Abrufe bzw. unlesbare Bilder in Folge beenden den Stream.
const MAX_SNAPSHOT_ERRORS: u32 = 3;
const MAX_BAD_IMAGES: u32 = 30;
/// 8K reicht für jede Druckerkamera und begrenzt den Speicherbedarf bei kaputten Bildern.
const MAX_DIMENSION: u32 = 8192;

/// Liest die Kamera ohne Bildratenbegrenzung und legt immer das neueste Bild in `frames` ab.
pub async fn run_mjpeg(
    connector: Arc<dyn Connector>,
    config: &MoonrakerConfig,
    webcam_url: &str,
    frames: watch::Sender<FrameSlot>,
) -> Result<()> {
    run_mjpeg_limited(connector, config, webcam_url, None, 0, frames).await
}

/// Liest die Kamera mit optionaler Bildratenbegrenzung (`max_fps == 0` = unbegrenzt).
///
/// Bei niedrigen Bildraten (`1..=5` Bilder/s) versucht der Client zuerst, Einzelbilder über `snapshot_url`
/// (oder eine aus `webcam_url` abgeleitete `?action=snapshot`-Adresse) abzurufen, damit über Mobilfunk/WireGuard
/// keine ungenutzten Bilder übertragen werden. Unterstützt die Kamera keine Einzelbilder, fällt er nahtlos auf
/// den gedrosselten MJPEG-Stream zurück.
pub async fn run_mjpeg_limited(
    connector: Arc<dyn Connector>,
    config: &MoonrakerConfig,
    webcam_url: &str,
    snapshot_url: Option<&str>,
    max_fps: u8,
    frames: watch::Sender<FrameSlot>,
) -> Result<()> {
    let (jpeg_tx, jpeg_rx) = watch::channel(Bytes::new());
    let read = read_stream(&*connector, config, webcam_url, snapshot_url, max_fps, jpeg_tx);
    let work = async {
        let decode = decode_latest(jpeg_rx, &frames);
        tokio::pin!(read, decode);
        tokio::select! {
            end = &mut read => {
                // Das zuletzt empfangene Bild noch zeigen.
                decode.await?;
                end
            }
            broken = &mut decode => broken,
        }
    };
    tokio::select! {
        result = work => result,
        () = frames.closed() => Ok(()),
    }
}

// ───────────── Netz ─────────────

async fn open(connector: &dyn Connector, config: &MoonrakerConfig, webcam_url: &str) -> Result<http::Response> {
    let printer = crate::clean_host(config)?;
    let (mut host, mut port, mut path) = url::resolve_webcam_url(webcam_url, &printer)?;
    for _ in 0..=MAX_REDIRECTS {
        // Der Schlüssel geht nur an den Drucker, nicht an fremde Kameras.
        let key = if host == printer { http::api_key(config)? } else { None };
        let request = http::request(Method::GET, &host, port, &path, key, http::empty())?;
        let response = timeout(IDLE_LIMIT * 2, http::send(connector, &host, port, request))
            .await
            .map_err(|_| MoonrakerError::Timeout(core_types::tr!("mr.cam_no_reply", url::authority(&host, port))))??;
        if !response.status.is_redirection() {
            return Ok(response);
        }
        let location = response.headers.get(header::LOCATION).and_then(|l| std::str::from_utf8(l.as_bytes()).ok());
        let location = location.ok_or_else(|| MoonrakerError::Protocol(core_types::tr!("mr.cam_redirect_no_target")))?;
        (host, port, path) = url::resolve_redirect(location, &host, port, &path)?;
    }
    Err(MoonrakerError::TooManyRedirects)
}

/// Leitet für bekannte Klipper-Kameradienste (`mjpg-streamer`, `ustreamer`, `crowsnest`) eine Einzelbild-URL ab.
fn derive_snapshot_url(webcam_url: &str, snapshot_url: Option<&str>) -> Option<String> {
    if let Some(s) = snapshot_url.map(str::trim).filter(|s| !s.is_empty() && *s != webcam_url.trim()) {
        return Some(s.to_owned());
    }
    let u = webcam_url.trim();
    let lower = u.to_ascii_lowercase();
    if let Some(pos) = lower.find("action=stream") {
        let after = pos + "action=stream".len();
        if after == lower.len() || matches!(lower.as_bytes()[after], b'&' | b'#') {
            let mut out = String::with_capacity(u.len() + 2);
            out.push_str(&u[..pos]);
            out.push_str("action=snapshot");
            out.push_str(&u[after..]);
            return Some(out);
        }
    }
    let (path, query) = match u.find('?') {
        Some(q) => (&u[..q], &u[q..]),
        None => (u, ""),
    };
    if let Some(prefix) = path.strip_suffix("/stream") {
        return Some(format!("{prefix}/snapshot{query}"));
    }
    None
}

async fn read_stream(
    connector: &dyn Connector,
    config: &MoonrakerConfig,
    webcam_url: &str,
    snapshot_url: Option<&str>,
    max_fps: u8,
    jpegs: watch::Sender<Bytes>,
) -> Result<()> {
    let min_interval = (max_fps > 0).then(|| Duration::from_secs_f64(1.0 / f64::from(max_fps)));

    // Datensparmodus: Bei 1–5 Bildern/s zuerst Einzelbild-Abruf probieren, damit kein voller MJPEG-Stream läuft.
    if (1..=SNAPSHOT_SAVER_MAX_FPS).contains(&max_fps) {
        if let Some(snap_url) = derive_snapshot_url(webcam_url, snapshot_url) {
            if let Ok(resp) = open(connector, config, &snap_url).await {
                let ct = content_type(&resp);
                let kind = ct.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
                if resp.status.is_success() && (kind == "image/jpeg" || kind == "image/jpg") {
                    return poll_snapshots(
                        connector,
                        config,
                        &snap_url,
                        Some(resp),
                        min_interval.unwrap_or(SNAPSHOT_INTERVAL),
                        &jpegs,
                    )
                    .await;
                }
            }
            log::debug!("Einzelbild-Abruf unter {snap_url} nicht verfügbar, nutze gedrosselten Stream");
        }
    }

    let mut response = open(connector, config, webcam_url).await?;
    check_status(&response)?;
    let content_type = content_type(&response);
    let kind = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if kind.starts_with("multipart/") {
        let mut parser = MultipartParser::new(boundary(&content_type));
        let mut next_emit = Instant::now();
        while let Some(chunk) = response.chunk(IDLE_LIMIT).await? {
            parser.push(&chunk);
            while let Some(image) = parser.next_image()? {
                match min_interval {
                    None => {
                        jpegs.send_replace(image);
                    }
                    Some(iv) => {
                        let now = Instant::now();
                        if now >= next_emit {
                            jpegs.send_replace(image);
                            next_emit = now + iv;
                        }
                    }
                }
            }
            if parser.finished {
                break;
            }
        }
        return Err(MoonrakerError::ConnectionLost(core_types::tr!("mr.cam_stream_ended")));
    }
    if kind != "image/jpeg" && kind != "image/jpg" {
        let what = if kind.is_empty() { core_types::tr!("mr.cam_nothing") } else { format!("„{kind}“") };
        return Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_not_video", what)));
    }
    poll_snapshots(connector, config, webcam_url, Some(response), min_interval.unwrap_or(SNAPSHOT_INTERVAL), &jpegs).await
}

async fn poll_snapshots(
    connector: &dyn Connector,
    config: &MoonrakerConfig,
    url: &str,
    mut pending: Option<http::Response>,
    interval: Duration,
    jpegs: &watch::Sender<Bytes>,
) -> Result<()> {
    let mut errors = 0;
    loop {
        let due = Instant::now() + interval;
        match snapshot(connector, config, url, pending.take()).await {
            Ok(image) => {
                errors = 0;
                jpegs.send_replace(image);
            }
            Err(e) => {
                errors += 1;
                log::info!("Schnappschuss fehlgeschlagen ({errors}): {e}");
                if errors >= MAX_SNAPSHOT_ERRORS {
                    return Err(e);
                }
            }
        }
        sleep_until(due).await;
    }
}

async fn snapshot(
    connector: &dyn Connector,
    config: &MoonrakerConfig,
    webcam_url: &str,
    opened: Option<http::Response>,
) -> Result<Bytes> {
    let mut response = match opened {
        Some(response) => response,
        None => open(connector, config, webcam_url).await?,
    };
    check_status(&response)?;
    Ok(response.read_all(MAX_IMAGE, IDLE_LIMIT).await?.into())
}

fn check_status(response: &http::Response) -> Result<()> {
    match response.status.as_u16() {
        200..=299 => Ok(()),
        401 => Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_http_401"))),
        404 => Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_http_404"))),
        status @ 502..=504 => Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_http_502", status))),
        status => Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_http_other", status))),
    }
}

fn content_type(response: &http::Response) -> String {
    response.headers.get(header::CONTENT_TYPE).map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default()
}

// ───────────── multipart ─────────────

/// Trennzeichen aus dem Content-Type ohne Anführungszeichen und ohne führende Striche.
fn boundary(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (key, value) = p.split_once('=')?;
        let token = value.trim().trim_matches('"').trim().trim_start_matches('-');
        (key.trim().eq_ignore_ascii_case("boundary") && !token.is_empty()).then(|| token.to_owned())
    })
}

enum Part {
    /// Suche nach der nächsten Trennzeile
    Boundary,
    Header { length: Option<usize> },
    Body { length: Option<usize> },
}

/// Zerlegt den Stream in Bilder, unabhängig davon, wie die Pakete geschnitten sind.
struct MultipartParser {
    /// `--` + Trennzeichen; leer, bis es bekannt ist
    marker: Vec<u8>,
    buf: Vec<u8>,
    /// Bis hierher wurde `buf` schon erfolglos durchsucht
    scanned: usize,
    part: Part,
    /// Trennzeichen schon einmal im Stream gesehen
    confirmed: bool,
    finished: bool,
}

impl MultipartParser {
    fn new(boundary: Option<String>) -> Self {
        Self {
            marker: boundary.map(|b| format!("--{b}").into_bytes()).unwrap_or_default(),
            buf: Vec::new(),
            scanned: 0,
            part: Part::Boundary,
            confirmed: false,
            finished: false,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    fn consume(&mut self, n: usize) {
        self.buf.drain(..n);
        self.scanned = 0;
    }

    /// Nächste vollständige Zeile ohne Zeilenende und ihre Länge mit Zeilenende.
    fn line(&mut self, from: usize) -> Result<Option<(usize, usize)>> {
        match self.buf[from..].iter().position(|b| *b == b'\n') {
            Some(at) => {
                let end = from + at;
                let text_end = if at > 0 && self.buf[end - 1] == b'\r' { end - 1 } else { end };
                Ok(Some((text_end, end + 1)))
            }
            None if self.buf.len() - from > MAX_PART_HEADER => Err(broken("Kopfzeile ohne Ende")),
            None => Ok(None),
        }
    }

    /// Position des Trennzeichens ab `scanned`.
    fn find_marker(&mut self) -> Option<usize> {
        let found = find(&self.buf, &self.marker, self.scanned);
        if found.is_none() {
            self.scanned = self.buf.len().saturating_sub(self.marker.len() - 1);
        }
        found
    }

    /// Nimmt das tatsächlich benutzte Trennzeichen, wenn der Content-Type keines oder ein falsches nennt.
    fn adopt_marker(&mut self) -> Result<bool> {
        let start = self.buf.iter().position(|b| !matches!(b, b'\r' | b'\n')).unwrap_or(self.buf.len());
        let Some((end, _)) = self.line(start)? else { return Ok(false) };
        let line = &self.buf[start..end];
        if !self.marker.is_empty() && find(line, &self.marker, 0).is_some() {
            self.confirmed = true;
            return Ok(true);
        }
        let dashes = line.iter().take_while(|b| **b == b'-').count();
        let token = line[dashes..].trim_ascii();
        if dashes >= 2 && !token.is_empty() {
            self.marker = [b"--", token].concat();
            self.confirmed = true;
        } else if self.marker.is_empty() {
            return Err(broken("Trennzeichen fehlt"));
        }
        // Sonst steht Vorspann vor dem ersten Bild; das angekündigte Trennzeichen wird normal gesucht.
        Ok(true)
    }

    fn next_image(&mut self) -> Result<Option<Bytes>> {
        loop {
            if self.finished {
                return Ok(None);
            }
            match self.part {
                Part::Boundary => {
                    if !self.confirmed && !self.adopt_marker()? {
                        return Ok(None);
                    }
                    self.confirmed = true;
                    let Some(at) = self.find_marker() else {
                        // Füllbytes zwischen den Teilen nicht ansammeln.
                        let keep_from = self.scanned;
                        self.consume(keep_from);
                        return Ok(None);
                    };
                    self.consume(at);
                    let Some((text_end, next)) = self.line(0)? else { return Ok(None) };
                    self.finished = self.buf[self.marker.len().min(text_end)..text_end].starts_with(b"--");
                    self.consume(next);
                    self.part = Part::Header { length: None };
                }
                Part::Header { length } => {
                    let Some((text_end, next)) = self.line(0)? else { return Ok(None) };
                    if text_end == 0 {
                        self.part = Part::Body { length };
                    } else {
                        let line = String::from_utf8_lossy(&self.buf[..text_end]).into_owned();
                        if let Some((_, value)) = line.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("content-length")) {
                            // Unlesbare Angabe: wie ohne Länge bis zum nächsten Trennzeichen suchen.
                            let length = value.trim().parse::<usize>().ok();
                            if length.is_some_and(|n| n > MAX_IMAGE) {
                                return Err(broken("Bild ist zu groß"));
                            }
                            self.part = Part::Header { length };
                        }
                    }
                    self.consume(next);
                }
                Part::Body { length: Some(length) } => {
                    if self.buf.len() < length {
                        return Ok(None);
                    }
                    let image = Bytes::copy_from_slice(&self.buf[..length]);
                    self.consume(length);
                    self.part = Part::Boundary;
                    if !image.is_empty() {
                        return Ok(Some(image));
                    }
                }
                Part::Body { length: None } => {
                    let Some(at) = self.find_marker() else {
                        if self.buf.len() > MAX_IMAGE {
                            return Err(broken("Bild ist zu groß"));
                        }
                        return Ok(None);
                    };
                    let mut end = at;
                    while end > 0 && self.buf[end - 1] == b'-' {
                        end -= 1;
                    }
                    if end > 0 && self.buf[end - 1] == b'\n' {
                        end -= 1;
                        if end > 0 && self.buf[end - 1] == b'\r' {
                            end -= 1;
                        }
                    }
                    let image = Bytes::copy_from_slice(&self.buf[..end]);
                    self.consume(at);
                    self.part = Part::Boundary;
                    if !image.is_empty() {
                        return Ok(Some(image));
                    }
                }
            }
        }
    }
}

fn broken(what: &str) -> MoonrakerError {
    MoonrakerError::NoVideo(core_types::tr!("mr.cam_broken", what))
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let first = *needle.first()?;
    let mut at = from;
    while at + needle.len() <= haystack.len() {
        let last = haystack.len() - needle.len();
        at += haystack[at..=last].iter().position(|b| *b == first)?;
        if haystack[at..].starts_with(needle) {
            return Some(at);
        }
        at += 1;
    }
    None
}

// ───────────── Dekodieren ─────────────

/// Dekodiert immer nur das neueste Bild; was währenddessen eintrifft, wird vom nächsten überschrieben.
async fn decode_latest(mut jpegs: watch::Receiver<Bytes>, frames: &watch::Sender<FrameSlot>) -> Result<()> {
    let mut bad = 0;
    while jpegs.changed().await.is_ok() {
        let jpeg = jpegs.borrow_and_update().clone();
        let decoded = tokio::task::spawn_blocking(move || decode(&jpeg))
            .await
            .map_err(|e| MoonrakerError::NoVideo(core_types::tr!("mr.cam_decode_err", e)))?;
        match decoded {
            Ok(frame) => {
                bad = 0;
                frames.send_replace(Some(Arc::new(frame)));
            }
            Err(e) => {
                bad += 1;
                log::debug!("Kamerabild verworfen: {e}");
                if bad >= MAX_BAD_IMAGES {
                    return Err(MoonrakerError::NoVideo(core_types::tr!("mr.cam_unreadable", e)));
                }
            }
        }
    }
    Ok(())
}

fn decode(jpeg: &[u8]) -> image::ImageResult<VideoFrame> {
    // Über alle Streams fortlaufend, damit die Oberfläche auch nach einem Neustart ein neues Bild erkennt.
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    let mut reader = ImageReader::with_format(Cursor::new(jpeg), ImageFormat::Jpeg);
    reader.limits(limits);
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    let data = image::DynamicImage::from_decoder(decoder)?.into_rgba8().into_raw();
    Ok(VideoFrame { width, height, data, seq: SEQ.fetch_add(1, Ordering::Relaxed) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(boundary_header: Option<&str>, stream: &[u8], step: usize) -> Vec<Vec<u8>> {
        let mut parser = MultipartParser::new(boundary_header.and_then(boundary));
        let mut out = Vec::new();
        for chunk in stream.chunks(step) {
            parser.push(chunk);
            while let Some(image) = parser.next_image().unwrap() {
                out.push(image.to_vec());
            }
        }
        out
    }

    #[test]
    fn boundary_variants() {
        let b = |s: &str| boundary(&format!("multipart/x-mixed-replace;{s}"));
        assert_eq!(b("boundary=frame").as_deref(), Some("frame"));
        assert_eq!(b(" Boundary=\"--frame\" ; x=y").as_deref(), Some("frame"));
        assert_eq!(b("charset=x"), None);
        assert_eq!(b("boundary=\"\""), None);
    }

    #[test]
    fn parser_accepts_all_framings() {
        // Binärdaten mit Zeilenumbrüchen und Strichen
        let a: &[u8] = b"\xff\xd8 eins\r\n--\r\n-- \xff\xd9";
        let b: &[u8] = b"\xff\xd8 zwei \xff\xd9";
        let join = |parts: &[&[u8]]| parts.concat();
        let with_len = |m: &str| {
            join(&[
                format!("{m}\r\nContent-Type: image/jpeg\r\ncontent-length: {}\r\n\r\n", a.len()).as_bytes(), a, b"\r\n",
                format!("{m}\r\nContent-Length: {}\r\nX-Timestamp: 1\r\n\r\n", b.len()).as_bytes(), b, b"\r\n",
                format!("{m}\r\n").as_bytes(),
            ])
        };
        let without_len = |m: &str| {
            join(&[
                format!("{m}\r\nContent-Type: image/jpeg\r\n\r\n").as_bytes(), a,
                format!("\r\n{m}\n\n").as_bytes(), b,
                format!("\r\n{m}--\r\n").as_bytes(),
            ])
        };
        let header = |b: &str| format!("multipart/x-mixed-replace;boundary={b}");
        let cases = [
            (Some(header("frame")), "--frame"),
            (Some(header("\"frame\"")), "--frame"),
            (Some(header("--frame")), "--frame"),
            (Some(header("--frame")), "----frame"),
            (Some(header("falsch")), "--frame"),
            (None, "--frame"),
        ];
        for (header, marker) in &cases {
            for stream in [with_len(marker), without_len(marker), join(&[b"\r\n", &with_len(marker)])] {
                for step in [1, 2, 3, 7, 64, 10_000] {
                    let images = collect(header.as_deref(), &stream, step);
                    assert_eq!(images, [a, b], "{header:?} {marker} Schritt {step}");
                }
            }
        }
    }

    #[test]
    fn parser_limits() {
        let mut p = MultipartParser::new(Some("f".to_owned()));
        p.push(b"--f\r\nContent-Length: 99999999\r\n\r\n");
        assert!(p.next_image().is_err());

        let mut p = MultipartParser::new(Some("f".to_owned()));
        p.push(b"--f\r\n\r\n");
        let block = vec![0u8; 1024 * 1024];
        let failed = (0..20).any(|_| {
            p.push(&block);
            p.next_image().is_err()
        });
        assert!(failed);

        let mut p = MultipartParser::new(None);
        p.push(b"<html>\r\n");
        assert!(p.next_image().is_err());
    }

    #[test]
    fn parser_stops_at_closing_boundary() {
        let mut p = MultipartParser::new(Some("f".to_owned()));
        p.push(b"--f\r\nContent-Length: 2\r\n\r\nab\r\n--f--\r\n");
        assert_eq!(p.next_image().unwrap().as_deref(), Some(&b"ab"[..]));
        assert!(p.next_image().unwrap().is_none() && p.finished);
    }

    #[test]
    fn decoding() {
        let mut jpeg = Vec::new();
        image::DynamicImage::new_luma8(16, 8).write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg).unwrap();
        let (a, b) = (decode(&jpeg).unwrap(), decode(&jpeg).unwrap());
        assert_eq!((a.width, a.height, a.data.len()), (16, 8, 16 * 8 * 4));
        assert!(b.seq > a.seq);
        assert!(decode(b"kein Bild").is_err());
    }

    #[test]
    fn snapshot_url_derivation() {
        assert_eq!(
            derive_snapshot_url("/webcam/?action=stream", None).as_deref(),
            Some("/webcam/?action=snapshot")
        );
        assert_eq!(
            derive_snapshot_url("http://192.168.1.44:8080/?action=stream&foo=1", None).as_deref(),
            Some("http://192.168.1.44:8080/?action=snapshot&foo=1")
        );
        assert_eq!(
            derive_snapshot_url("/webcam/stream", None).as_deref(),
            Some("/webcam/snapshot")
        );
        assert_eq!(
            derive_snapshot_url("/webcam/?action=stream", Some("/custom/snap.jpg")).as_deref(),
            Some("/custom/snap.jpg")
        );
        assert_eq!(derive_snapshot_url("/webcam.mjpg", None), None);
    }
}
