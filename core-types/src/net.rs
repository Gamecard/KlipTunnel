//! Transportabstraktion: Alles oberhalb von TCP sieht nur [`HybridStream`] und [`Connector`].

use std::{
    fmt,
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Weg zum Drucker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionMode {
    #[default]
    Lan,
    WireGuard,
}

trait AsyncStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncStream for T {}

/// TCP-Verbindung, die entweder direkt im LAN oder durch den App-Tunnel läuft.
pub struct HybridStream {
    mode: ConnectionMode,
    inner: Box<dyn AsyncStream>,
}

impl HybridStream {
    pub fn new<S>(mode: ConnectionMode, stream: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        Self { mode, inner: Box::new(stream) }
    }

    pub fn mode(&self) -> ConnectionMode {
        self.mode
    }
}

impl fmt::Debug for HybridStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridStream").field("mode", &self.mode).finish_non_exhaustive()
    }
}

impl AsyncRead for HybridStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for HybridStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.inner).poll_shutdown(cx)
    }
}

/// Baut TCP-Verbindungen auf. `host` ist eine IP oder ein Hostname (ohne eckige Klammern).
/// Implementierungen müssen selbst ein Zeitlimit für den Verbindungsaufbau einhalten.
pub trait Connector: Send + Sync + 'static {
    fn connect<'a>(&'a self, host: &'a str, port: u16) -> BoxFuture<'a, io::Result<HybridStream>>;
    fn mode(&self) -> ConnectionMode;
}
