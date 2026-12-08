//! Published ports: host connections to a listener on the host's loopback, connected into the
//! guest from the gateway through the stack. They leave nothing of the host, so no rule applies.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};

use crate::Stack;
use crate::stack::Event;

/// Published connections at once, per stack, over every published port.
pub const MAX_PUBLISHED_CONNECTIONS: usize = 256;
/// The first local port of a connection the gateway opens into the guest; the ports up to 65535
/// are used in turn.
pub(crate) const FIRST_LOCAL_PORT: u16 = 49152;
/// How long the accept loop waits after an error before it accepts again, as hyper's servers do.
const ACCEPT_ERROR_PAUSE: Duration = Duration::from_millis(100);

impl Stack {
    /// Publishes `guest_port` on a listener bound before the run began: each connection it
    /// accepts is connected to the guest's port. The listener closes when the stack is dropped.
    ///
    /// # Errors
    ///
    /// When the listener cannot be made nonblocking or registered on the stack's runtime.
    pub fn publish_listener(
        &self,
        listener: std::net::TcpListener,
        guest_port: u16,
    ) -> io::Result<()> {
        listener.set_nonblocking(true)?;
        let listener = {
            let _guard = self.runtime.enter();
            TcpListener::from_std(listener)?
        };
        let publisher = Publisher {
            guest_port,
            limit: self.limits.published,
            open: Arc::clone(&self.published),
            events: self.events.clone(),
        };
        self.runtime
            .spawn(publisher.accept(listener, self.stopped.clone()));
        Ok(())
    }
}

struct Publisher {
    guest_port: u16,
    limit: usize,
    open: Arc<AtomicUsize>,
    events: mpsc::UnboundedSender<Event>,
}

impl Publisher {
    async fn accept(self, listener: TcpListener, mut stopped: watch::Receiver<()>) {
        let publisher = Arc::new(self);
        loop {
            let accepted = tokio::select! {
                biased;
                _ = stopped.changed() => return,
                accepted = listener.accept() => accepted,
            };
            let Ok((host, _)) = accepted else {
                // An error that lasts, such as no descriptor left, would otherwise spin.
                tokio::time::sleep(ACCEPT_ERROR_PAUSE).await;
                continue;
            };
            // Past the limit the connection is dropped at once, and the host client reads end of
            // input or a reset.
            let Some(slot) = Slot::take(&publisher.open, publisher.limit) else {
                continue;
            };
            tokio::spawn(Arc::clone(&publisher).carry(host, slot));
        }
    }

    async fn carry(self: Arc<Self>, mut host: TcpStream, _slot: Slot) {
        let (reply, flow) = oneshot::channel();
        let connect = Event::Connect {
            guest_port: self.guest_port,
            reply,
        };
        if self.events.send(connect).is_err() {
            return;
        }
        if let Ok(Ok(mut flow)) = flow.await {
            // Either side that failed is dropped with the other.
            let _ = tokio::io::copy_bidirectional(&mut host, &mut flow).await;
        }
    }
}

/// One published connection counted while it is open.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(open: &Arc<AtomicUsize>, limit: usize) -> Option<Slot> {
        open.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < limit).then_some(n + 1)
        })
        .ok()
        .map(|_| Slot(Arc::clone(open)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
