//! Schlanker HTTP/1.1-Client über [`HybridStream`]: eine Verbindung je Anfrage.

use std::{
    io,
    pin::Pin,
    task::{ready, Context, Poll},
    time::Duration,
};

use core_types::{Connector, HybridStream, MoonrakerConfig};
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Empty};
use hyper::{
    body::{Bytes, Incoming},
    header::{self, HeaderMap, HeaderValue},
    Method, Request, StatusCode, Uri,
};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    task::JoinHandle,
    time::timeout,
};

use crate::{url, MoonrakerError, Result};

pub(crate) type ReqBody = UnsyncBoxBody<Bytes, io::Error>;

pub(crate) const USER_AGENT: &str = concat!("klipper-remote/", env!("CARGO_PKG_VERSION"));
/// Fehlerseiten und JSON-Antworten; Bilder haben eine eigene Grenze.
const MAX_REPLY: usize = 4 * 1024 * 1024;

/// Verbindet die Tokio-Traits mit denen von hyper (ohne `hyper-util`).
struct Io(HybridStream);

impl hyper::rt::Read for Io {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, mut buf: hyper::rt::ReadBufCursor<'_>) -> Poll<io::Result<()>> {
        let mut chunk = [0u8; 16 * 1024];
        let len = buf.remaining().min(chunk.len());
        let mut filled = ReadBuf::new(&mut chunk[..len]);
        ready!(Pin::new(&mut self.0).poll_read(cx, &mut filled))?;
        buf.put_slice(filled.filled());
        Poll::Ready(Ok(()))
    }
}

impl hyper::rt::Write for Io {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

/// Beendet die Verbindungs-Task, sobald die Antwort nicht mehr gebraucht wird.
struct ConnGuard(JoinHandle<()>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    body: Incoming,
    _connection: ConnGuard,
}

impl Response {
    /// Nächstes Stück des Inhalts; `None` = vollständig. `idle` begrenzt die Wartezeit ohne Daten.
    pub async fn chunk(&mut self, idle: Duration) -> Result<Option<Bytes>> {
        loop {
            let frame = timeout(idle, self.body.frame())
                .await
                .map_err(|_| MoonrakerError::Timeout(format!("– seit {} s keine Daten vom Server", idle.as_secs())))?;
            match frame {
                None => return Ok(None),
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
                Some(Err(e)) => return Err(map_error(&e)),
            }
        }
    }

    pub async fn read_all(&mut self, limit: usize, idle: Duration) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(chunk) = self.chunk(idle).await? {
            if out.len() + chunk.len() > limit {
                return Err(MoonrakerError::Protocol("Die Antwort ist zu groß".to_owned()));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }
}

pub(crate) fn map_error(e: &hyper::Error) -> MoonrakerError {
    if e.is_parse() {
        return MoonrakerError::Protocol(format!("keine gültige HTTP-Antwort ({e})"));
    }
    let cause = std::error::Error::source(e).map(|s| format!(" ({s})")).unwrap_or_default();
    MoonrakerError::ConnectionLost(format!("Die Verbindung zum Server wurde unterbrochen{cause}"))
}

pub(crate) fn empty() -> ReqBody {
    Empty::new().map_err(|never| match never {}).boxed_unsync()
}

/// API-Schlüssel als Headerwert; `None` = keiner eingetragen.
pub(crate) fn api_key(config: &MoonrakerConfig) -> Result<Option<HeaderValue>> {
    let key = config.api_key.trim();
    if key.is_empty() {
        return Ok(None);
    }
    let mut value = HeaderValue::from_str(key)
        .map_err(|_| MoonrakerError::InvalidAddress("Der API-Schlüssel enthält unzulässige Zeichen".to_owned()))?;
    value.set_sensitive(true);
    Ok(Some(value))
}

pub(crate) fn request(method: Method, host: &str, port: u16, path: &str, key: Option<HeaderValue>, body: ReqBody) -> Result<Request<ReqBody>> {
    let invalid = |e: &dyn std::fmt::Display| MoonrakerError::InvalidAddress(e.to_string());
    let mut request = Request::new(body);
    *request.method_mut() = method;
    *request.uri_mut() = path.parse::<Uri>().map_err(|e| invalid(&e))?;
    let headers = request.headers_mut();
    headers.insert(header::HOST, HeaderValue::from_str(&url::authority(host, port)).map_err(|e| invalid(&e))?);
    headers.insert(header::USER_AGENT, HeaderValue::from_static(USER_AGENT));
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    if let Some(key) = key {
        headers.insert("x-api-key", key);
    }
    Ok(request)
}

/// Verbindet, sendet und wartet auf den Antwortkopf. Das Zeitlimit dafür setzt der Aufrufer.
pub(crate) async fn send(connector: &dyn Connector, host: &str, port: u16, request: Request<ReqBody>) -> Result<Response> {
    let stream = crate::open(connector, host, port).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(Io(stream)).await.map_err(|e| map_error(&e))?;
    let guard = ConnGuard(tokio::spawn(async move {
        if let Err(e) = connection.await {
            // Der eigentliche Fehler kommt beim Aufrufer über die Antwort bzw. den Body an.
            log::debug!("HTTP-Verbindung beendet: {e}");
        }
    }));
    let response = sender.send_request(request).await.map_err(|e| map_error(&e))?;
    let (parts, body) = response.into_parts();
    Ok(Response { status: parts.status, headers: parts.headers, body, _connection: guard })
}

/// Liest die Antwort eines Moonraker-Endpunkts und liefert `result` oder den Fehler im Klartext.
pub(crate) async fn json_reply(mut response: Response) -> Result<Value> {
    let body = response.read_all(MAX_REPLY, Duration::from_secs(20)).await?;
    if !response.status.is_success() {
        return Err(MoonrakerError::from_http(response.status.as_u16(), &body));
    }
    if body.is_empty() {
        return Ok(Value::Null);
    }
    let mut value: Value =
        serde_json::from_slice(&body).map_err(|_| MoonrakerError::Protocol("Antwort ist kein JSON – läuft dort Moonraker?".to_owned()))?;
    Ok(value.get_mut("result").map(Value::take).unwrap_or(value))
}

/// POST ohne Inhalt an einen Moonraker-Endpunkt.
pub(crate) async fn post(connector: &dyn Connector, config: &MoonrakerConfig, path: &str) -> Result<Value> {
    let host = crate::clean_host(config)?;
    let mut request = request(Method::POST, &host, config.port, path, api_key(config)?, empty())?;
    request.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    json_reply(send(connector, &host, config.port, request).await?).await
}
