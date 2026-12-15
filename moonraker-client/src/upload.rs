//! Streamender Upload nach `/server/files/upload`.

use std::{
    io,
    path::Path,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    task::{ready, Context, Poll},
    time::Duration,
};

use core_types::{Connector, MoonrakerConfig};
use http_body_util::BodyExt;
use hyper::{
    body::{Body, Bytes, Frame, SizeHint},
    header::{self, HeaderValue},
    Method,
};
use serde_json::Value;
use tokio::{
    io::AsyncReadExt,
    sync::mpsc,
    time::{interval, Instant},
};

use crate::{http, MoonrakerError, Result};

const CHUNK: usize = 64 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
/// Abbruch, wenn so lange kein einziges Byte mehr abfließt.
const STALL_LIMIT: Duration = Duration::from_secs(30);
/// Nach dem letzten Byte liest Moonraker die Metadaten; das dauert bei großen Dateien auf kleinen Rechnern.
const REPLY_LIMIT: Duration = Duration::from_secs(300);

/// Body mit exakt bekannter Länge: Kopf, Dateiinhalt, Schluss.
struct FileBody {
    head: Option<Bytes>,
    file: mpsc::Receiver<io::Result<Bytes>>,
    file_left: u64,
    tail: Option<Bytes>,
    sent: Arc<AtomicU64>,
}

impl Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if let Some(head) = self.head.take() {
            return Poll::Ready(Some(Ok(Frame::data(head))));
        }
        if self.file_left > 0 {
            return Poll::Ready(Some(match ready!(self.file.poll_recv(cx)) {
                Some(Ok(chunk)) => {
                    let len = chunk.len() as u64;
                    self.file_left = self.file_left.saturating_sub(len);
                    self.sent.fetch_add(len, Ordering::Relaxed);
                    Ok(Frame::data(chunk))
                }
                Some(Err(e)) => Err(e),
                None => Err(io::ErrorKind::UnexpectedEof.into()),
            }));
        }
        Poll::Ready(self.tail.take().map(|tail| Ok(Frame::data(tail))))
    }

    fn is_end_stream(&self) -> bool {
        self.head.is_none() && self.file_left == 0 && self.tail.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        let part = |b: &Option<Bytes>| b.as_ref().map_or(0, |b| b.len() as u64);
        SizeHint::with_exact(part(&self.head) + self.file_left + part(&self.tail))
    }
}

/// Reiner Dateiname ohne Zeichen, die den multipart-Kopf oder `SDCARD_PRINT_FILE FILENAME="…"` sprengen.
pub(crate) fn safe_file_name(name: &str) -> Result<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let safe: String = base.trim().chars().map(|c| if c.is_control() || c == '"' { '_' } else { c }).collect();
    if matches!(safe.as_str(), "" | "." | "..") {
        return Err(MoonrakerError::File(format!("„{name}“ ist kein gültiger Dateiname")));
    }
    Ok(safe)
}

fn multipart(boundary: &str, file_name: &str, start_print: bool) -> (Bytes, Bytes) {
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"root\"\r\n\r\ngcodes\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"print\"\r\n\r\n{start_print}\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n"
    );
    (head.into(), format!("\r\n--{boundary}--\r\n").into())
}

/// Liefert die Antwort von Moonraker (`item`, `print_started`, …). `progress` bekommt (gesendet, gesamt) in Dateibytes.
pub(crate) async fn upload(
    connector: &dyn Connector,
    config: &MoonrakerConfig,
    path: &Path,
    file_name: &str,
    start_print: bool,
    mut progress: impl FnMut(u64, u64),
) -> Result<Value> {
    let local = |e: io::Error| MoonrakerError::File(format!("{} kann nicht gelesen werden: {e}", path.display()));
    let file_name = safe_file_name(file_name)?;
    let mut file = tokio::fs::File::open(path).await.map_err(local)?;
    let meta = file.metadata().await.map_err(local)?;
    if !meta.is_file() {
        return Err(MoonrakerError::File(format!("{} ist keine Datei", path.display())));
    }
    let total = meta.len();
    progress(0, total);

    // 128 zufällige Bit: kommt in der Datei nicht vor.
    let boundary = format!("klipper-remote-{}", crate::rpc::random_token());
    let (head, tail) = multipart(&boundary, &file_name, start_print);
    let (tx, rx) = mpsc::channel(4);
    let sent = Arc::new(AtomicU64::new(0));
    let body = FileBody { head: Some(head), file: rx, file_left: total, tail: Some(tail), sent: sent.clone() };
    let length = body.size_hint().exact().unwrap_or(total);

    let host = crate::clean_host(config)?;
    let mut request =
        http::request(Method::POST, &host, config.port, "/server/files/upload", http::api_key(config)?, body.boxed_unsync())?;
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let headers = request.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_str(&content_type).map_err(|e| MoonrakerError::Protocol(e.to_string()))?);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));

    let read = async {
        let mut left = total;
        while left > 0 {
            let mut chunk = vec![0u8; CHUNK.min(usize::try_from(left).unwrap_or(CHUNK))];
            let n = file.read(&mut chunk).await?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "die Datei wurde während des Hochladens kürzer"));
            }
            chunk.truncate(n);
            left -= n as u64;
            if tx.send(Ok(chunk.into())).await.is_err() {
                // Server hat vorzeitig geantwortet; die Antwort sagt, warum.
                break;
            }
        }
        Ok(())
    };
    let exchange = async { http::json_reply(http::send(connector, &host, config.port, request).await?).await };
    tokio::pin!(read, exchange);

    let mut tick = interval(PROGRESS_INTERVAL);
    let (mut reading, mut reported, mut moved_at) = (true, 0, Instant::now());
    loop {
        tokio::select! {
            reply = &mut exchange => {
                let reply = reply.map_err(|e| match e {
                    MoonrakerError::ConnectionLost(m) if sent.load(Ordering::Relaxed) < total =>
                        MoonrakerError::ConnectionLost(format!("{m}; eventuell ist die Datei größer, als der Server erlaubt")),
                    e => e,
                })?;
                progress(total, total);
                return Ok(reply);
            }
            done = &mut read, if reading => {
                reading = false;
                done.map_err(local)?;
            }
            _ = tick.tick() => {
                let now = sent.load(Ordering::Relaxed);
                if now != reported {
                    (reported, moved_at) = (now, Instant::now());
                    progress(now, total);
                } else {
                    let (limit, what) = if now < total { (STALL_LIMIT, "beim Hochladen") } else { (REPLY_LIMIT, "beim Warten auf die Bestätigung des Uploads") };
                    if moved_at.elapsed() > limit {
                        return Err(MoonrakerError::Timeout(what.to_owned()));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names() {
        assert_eq!(safe_file_name("/a/b/Würfel #1.gcode").unwrap(), "Würfel #1.gcode");
        assert_eq!(safe_file_name("C:\\x\\a\"b\r\n.gcode").unwrap(), "a_b__.gcode");
        assert!(safe_file_name("..").is_err() && safe_file_name("a/").is_err() && safe_file_name(" ").is_err());
    }

    #[test]
    fn multipart_text() {
        let (head, tail) = multipart("B", "ä.gcode", true);
        let head = std::str::from_utf8(&head).unwrap();
        assert!(head.starts_with("--B\r\nContent-Disposition: form-data; name=\"root\"\r\n\r\ngcodes\r\n--B\r\n"), "{head}");
        assert!(head.contains("name=\"print\"\r\n\r\ntrue\r\n") && head.contains("filename=\"ä.gcode\"\r\n"), "{head}");
        assert_eq!(&tail[..], b"\r\n--B--\r\n");
    }
}
