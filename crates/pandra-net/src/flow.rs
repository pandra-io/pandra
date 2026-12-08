//! One guest connection as a byte stream on the tokio side.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use smoltcp::socket::tcp::RecvError;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::frame::Tuple;
use crate::stack::Shared;

/// One guest connection: end of input on the guest's FIN with writes still allowed, `shutdown`
/// sends FIN, and dropping it resets the connection unless both directions were closed.
pub struct TcpFlow {
    shared: Arc<Shared>,
    id: u64,
    tuple: Tuple,
    read_closed: bool,
    write_closed: bool,
    /// Bytes later reads yield first, from the given offset.
    replay: Vec<u8>,
    replayed: usize,
}

impl std::fmt::Debug for TcpFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpFlow")
            .field("guest", &self.tuple.guest)
            .field("remote", &self.tuple.remote)
            .finish_non_exhaustive()
    }
}

impl TcpFlow {
    pub(crate) fn new(shared: Arc<Shared>, id: u64, tuple: Tuple) -> TcpFlow {
        TcpFlow {
            shared,
            id,
            tuple,
            read_closed: false,
            write_closed: false,
            replay: Vec::new(),
            replayed: 0,
        }
    }

    /// Makes later reads yield `bytes` first: what was read to find the server name.
    pub(crate) fn replay(&mut self, bytes: Vec<u8>) {
        self.replay = bytes;
        self.replayed = 0;
    }

    /// Resets the connection now.
    pub fn abort(mut self) {
        self.read_closed = false;
        drop(self);
    }

    fn reset() -> io::Error {
        io::ErrorKind::ConnectionReset.into()
    }
}

impl AsyncRead for TcpFlow {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.replayed < self.replay.len() {
            let n = buf.remaining().min(self.replay.len() - self.replayed);
            let start = self.replayed;
            buf.put_slice(&self.replay[start..start + n]);
            self.replayed += n;
            if self.replayed == self.replay.len() {
                self.replay = Vec::new();
                self.replayed = 0;
            }
            return Poll::Ready(Ok(()));
        }
        let shared = Arc::clone(&self.shared);
        let mut conns = shared.lock();
        let Some(entry) = conns.entry(self.id) else {
            return Poll::Ready(Err(Self::reset()));
        };
        match entry.socket().recv_slice(buf.initialize_unfilled()) {
            Ok(0) => {
                entry.read_waker = Some(cx.waker().clone());
                Poll::Pending
            }
            Ok(n) => {
                buf.advance(n);
                entry.dirty = true;
                drop(conns);
                shared.notify.notify_one();
                Poll::Ready(Ok(()))
            }
            Err(RecvError::Finished) => {
                self.read_closed = true;
                Poll::Ready(Ok(()))
            }
            Err(RecvError::InvalidState) => Poll::Ready(Err(Self::reset())),
        }
    }
}

impl AsyncWrite for TcpFlow {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut conns = self.shared.lock();
        let Some(entry) = conns.entry(self.id) else {
            return Poll::Ready(Err(Self::reset()));
        };
        match entry.socket().send_slice(data) {
            Ok(0) if !data.is_empty() => {
                entry.write_waker = Some(cx.waker().clone());
                Poll::Pending
            }
            Ok(n) => {
                entry.dirty = true;
                drop(conns);
                self.shared.notify.notify_one();
                Poll::Ready(Ok(n))
            }
            Err(_) => Poll::Ready(Err(Self::reset())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut conns = self.shared.lock();
        let Some(entry) = conns.entry(self.id) else {
            return Poll::Ready(Err(Self::reset()));
        };
        entry.socket().close();
        entry.dirty = true;
        drop(conns);
        self.shared.notify.notify_one();
        self.write_closed = true;
        Poll::Ready(Ok(()))
    }
}

impl Drop for TcpFlow {
    fn drop(&mut self) {
        let mut conns = self.shared.lock();
        let Some(entry) = conns.entry(self.id) else {
            return;
        };
        if !(self.read_closed && self.write_closed) {
            entry.socket().abort();
        }
        entry.flow_dropped = true;
        entry.dirty = true;
        drop(conns);
        self.shared.notify.notify_one();
    }
}
