//! A bounded drain for graceful shutdown.
//!
//! Axum's graceful shutdown stops accepting and lets every connection finish, but its
//! connection tasks are detached: dropping the server future does not end them, and an
//! upgraded WebSocket is not waited for at all. So every accepted connection is wrapped in
//! [`Severable`]: once the brain *severs* (its drain grace is spent, or the server has
//! returned), each connection's next read or write fails, and its task — a stalled client,
//! a body nobody reads, an upgraded WebSocket — ends on that poll instead of outliving the
//! server.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

type Cut = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The brain's listener, handing out [`Severable`] connections.
pub(crate) struct SeveringListener {
    inner: TcpListener,
    sever: watch::Receiver<bool>,
}

impl SeveringListener {
    pub(crate) fn new(inner: TcpListener, sever: watch::Receiver<bool>) -> Self {
        Self { inner, sever }
    }
}

impl axum::serve::Listener for SeveringListener {
    type Io = Severable;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = <TcpListener as axum::serve::Listener>::accept(&mut self.inner).await;
        let _ = io.set_nodelay(true);
        (Severable::new(io, self.sever.clone()), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// One accepted connection whose reads and writes fail once the brain severs.
pub(crate) struct Severable {
    io: TcpStream,
    sever: watch::Receiver<bool>,
    /// Wakes a pending read when the brain severs (read and write each register their own
    /// waker, as an upgraded stream may poll them from different tasks).
    read_cut: Option<Cut>,
    write_cut: Option<Cut>,
    severed: bool,
}

fn cut_future(sever: &watch::Receiver<bool>) -> Cut {
    let mut sever = sever.clone();
    // A sender gone (the server returned) severs too.
    Box::pin(async move {
        let _ = sever.wait_for(|cut| *cut).await;
    })
}

fn aborted() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "the brain is shutting down",
    )
}

impl Severable {
    fn new(io: TcpStream, sever: watch::Receiver<bool>) -> Self {
        Self {
            io,
            sever,
            read_cut: None,
            write_cut: None,
            severed: false,
        }
    }

    /// Has the brain severed? Registers `cx` to be woken when it does.
    fn severed(&mut self, write: bool, cx: &mut Context<'_>) -> bool {
        if self.severed {
            return true;
        }
        let Self {
            sever,
            read_cut,
            write_cut,
            severed,
            ..
        } = self;
        let slot = if write { write_cut } else { read_cut };
        let cut = slot.get_or_insert_with(|| cut_future(sever));
        if cut.as_mut().poll(cx).is_ready() {
            // A finished future is never polled again.
            *severed = true;
            *slot = None;
        }
        *severed
    }
}

impl AsyncRead for Severable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.severed(false, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Severable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.severed {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A read parked on a quiet client wakes and fails the moment the brain severs, and the
    /// client then sees its connection closed.
    #[tokio::test]
    async fn severing_fails_a_parked_read_and_closes_the_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (sever, rx) = watch::channel(false);
        let mut severing = SeveringListener::new(listener, rx);
        let mut client = TcpStream::connect(addr).await.unwrap();
        let (mut io, _) = axum::serve::Listener::accept(&mut severing).await;

        client.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        io.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping", "an open connection passes bytes through");

        let server = tokio::spawn(async move {
            let mut more = [0u8; 8];
            let result = io.read(&mut more).await;
            drop(io);
            result
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            !server.is_finished(),
            "the read is parked on a quiet client"
        );
        sever.send_replace(true);
        let read = tokio::time::timeout(std::time::Duration::from_secs(1), server)
            .await
            .expect("severing wakes the read")
            .unwrap();
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        let mut rest = Vec::new();
        let closed = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client.read_to_end(&mut rest),
        )
        .await
        .expect("the client sees the close");
        assert!(closed.is_err() || rest.is_empty());
    }
}
