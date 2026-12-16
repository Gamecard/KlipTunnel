//! TCP-Verbindung durch den Tunnel als Tokio-Stream.

use std::{
    fmt, io,
    net::SocketAddrV4,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use smoltcp::{
    iface::SocketHandle,
    socket::tcp::{RecvError, State},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::{net, tunnel::Handle};

pub struct WgTcpStream {
    /// Hält den Tunnel am Leben, solange die Verbindung benutzt wird.
    tunnel: Arc<Handle>,
    socket: SocketHandle,
    remote: SocketAddrV4,
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionReset, "Verbindung im Tunnel abgebrochen (zurückgesetzt oder keine Antwort)")
}

impl WgTcpStream {
    /// Legt den Socket an und wartet auf den Aufbau. Wird das Future verworfen, räumt `Drop` auf.
    pub(crate) async fn open(tunnel: Arc<Handle>, remote: SocketAddrV4) -> io::Result<Self> {
        let socket = tunnel.shared.net().open(*remote.ip(), remote.port())?;
        Self::finish_open(tunnel, socket, remote).await
    }

    /// Wie [`Self::open`], aber mit kleinen Puffern für kurze Prüf-Abfragen (Druckersuche).
    pub(crate) async fn open_small(tunnel: Arc<Handle>, remote: SocketAddrV4) -> io::Result<Self> {
        let socket = tunnel.shared.net().open_sized(*remote.ip(), remote.port(), 8192, 4096)?;
        Self::finish_open(tunnel, socket, remote).await
    }

    async fn finish_open(tunnel: Arc<Handle>, socket: SocketHandle, remote: SocketAddrV4) -> io::Result<Self> {
        let stream = Self { tunnel, socket, remote };
        stream.tunnel.shared.notify.notify_one();
        std::future::poll_fn(|cx| stream.poll_connected(cx)).await?;
        Ok(stream)
    }

    fn poll_connected(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut net = self.tunnel.shared.net();
        let ended = net.ended();
        let socket = net.socket(self.socket);
        match socket.state() {
            State::SynSent | State::SynReceived => {
                socket.register_send_waker(cx.waker());
                Poll::Pending
            }
            State::Closed if ended => Poll::Ready(Err(net::ended())),
            State::Closed => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("{} lehnt die Verbindung ab (Port geschlossen)", self.remote),
            ))),
            _ => Poll::Ready(Ok(())),
        }
    }

    pub fn peer_addr(&self) -> SocketAddrV4 {
        self.remote
    }
}

impl fmt::Debug for WgTcpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WgTcpStream").field("remote", &self.remote).finish_non_exhaustive()
    }
}

impl AsyncRead for WgTcpStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let shared = &self.tunnel.shared;
        let mut net = shared.net();
        if let Some(conn) = net.conns.get_mut(&self.socket) {
            if !conn.stash.is_empty() {
                let n = conn.stash.as_slices().0.len().min(buf.remaining());
                buf.put_slice(&conn.stash.as_slices().0[..n]);
                conn.stash.drain(..n);
                return Poll::Ready(Ok(()));
            }
            if conn.eof {
                return Poll::Ready(Ok(()));
            }
        }
        let ended = net.ended();
        let socket = net.socket(self.socket);
        match socket.recv_slice(buf.initialize_unfilled()) {
            Ok(0) => {
                socket.register_recv_waker(cx.waker());
                Poll::Pending
            }
            Ok(n) => {
                buf.advance(n);
                drop(net);
                // Das Empfangsfenster ist größer geworden, die Gegenseite muss es sofort erfahren.
                shared.notify.notify_one();
                Poll::Ready(Ok(()))
            }
            Err(RecvError::Finished) => Poll::Ready(Ok(())),
            Err(RecvError::InvalidState) => Poll::Ready(Err(if ended { net::ended() } else { lost() })),
        }
    }
}

impl AsyncWrite for WgTcpStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let shared = &self.tunnel.shared;
        let mut net = shared.net();
        let ended = net.ended();
        let socket = net.socket(self.socket);
        if !socket.may_send() {
            return Poll::Ready(Err(match socket.state() {
                State::Closed if ended => net::ended(),
                State::Closed => lost(),
                _ => io::Error::new(io::ErrorKind::BrokenPipe, "Senderichtung ist bereits geschlossen"),
            }));
        }
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        match socket.send_slice(data) {
            Ok(0) => {
                socket.register_send_waker(cx.waker());
                Poll::Pending
            }
            Ok(n) => {
                drop(net);
                shared.notify.notify_one();
                Poll::Ready(Ok(n))
            }
            Err(_) => Poll::Ready(Err(lost())),
        }
    }

    /// Wie beim Kernel-TCP: geschriebene Daten werden ohne weiteres Zutun gesendet.
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// Schließt nur die Senderichtung; Puffer und FIN überträgt der Engine-Task.
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let shared = &self.tunnel.shared;
        shared.net().socket(self.socket).close();
        shared.notify.notify_one();
        Poll::Ready(Ok(()))
    }
}

impl Drop for WgTcpStream {
    fn drop(&mut self) {
        let shared = &self.tunnel.shared;
        shared.net().detach(self.socket);
        shared.notify.notify_one();
    }
}
