//! smoltcp's view of the guest's network device, and sending frames to the guest.

use std::collections::VecDeque;
use std::time::Duration;

use rustix::io::Errno;
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::time::Instant;
use tokio::net::UnixDatagram;

use crate::frame::ETHERNET_HEADER_BYTES;

/// How long a send waits after `ENOBUFS` before it tries again.
const SEND_RETRY_SLEEP: Duration = Duration::from_millis(1);
/// The frames the sockets queue for the guest in one turn: past it smoltcp keeps the rest of a
/// connection's data in its socket buffer for the next turn, not every due connection's whole
/// window as frames. Replies outside the budget are bounded on their own: what smoltcp answers
/// while it reads (one per frame read, at most `FRAMES_PER_TURN`), DNS answers (one per query
/// read, and at most `MAX_LOOKUPS` x `MAX_WAITING_QUERIES` for the lookups that finished), and
/// the resets owed by aborted sockets (one per connection).
pub(crate) const TX_FRAME_BUDGET: usize = 1024;
/// How long the sends of one turn wait for room in all, so a guest that stops reading never
/// holds the loop that reads its frames.
const SEND_TURN_TOTAL: Duration = Duration::from_millis(100);

/// smoltcp's device over two in-memory queues: the stack fills `rx` with the frames of the
/// connection it polls and sends what smoltcp leaves in `tx`.
#[derive(Debug)]
pub(crate) struct QueueDevice {
    pub(crate) rx: VecDeque<Vec<u8>>,
    pub(crate) tx: VecDeque<Vec<u8>>,
    mtu: usize,
    /// The frames `transmit` queues before it refuses: [`TX_FRAME_BUDGET`], lifted only to queue
    /// a reset.
    pub(crate) limit: usize,
}

impl QueueDevice {
    /// A device with empty queues for an IP MTU of `mtu`.
    pub(crate) fn new(mtu: usize) -> QueueDevice {
        QueueDevice {
            rx: VecDeque::new(),
            tx: VecDeque::new(),
            limit: TX_FRAME_BUDGET,
            mtu,
        }
    }
}

impl Device for QueueDevice {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: Instant) -> Option<(RxToken, TxToken<'_>)> {
        let frame = self.rx.pop_front()?;
        Some((RxToken(frame), TxToken(&mut self.tx)))
    }

    fn transmit(&mut self, _: Instant) -> Option<TxToken<'_>> {
        (self.tx.len() < self.limit).then_some(TxToken(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = self.mtu + ETHERNET_HEADER_BYTES;
        capabilities
    }
}

#[derive(Debug)]
pub(crate) struct RxToken(Vec<u8>);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

#[derive(Debug)]
pub(crate) struct TxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let result = f(&mut frame);
        self.0.push_back(frame);
        result
    }
}

/// Sends the frames of one turn to the guest, in order, waiting for room for at most
/// `SEND_TURN_TOTAL` in all: on `ENOBUFS` a send is tried again every `SEND_RETRY_SLEEP`, and a
/// full socket is waited on, until the turn's time is spent; the frames left are then dropped,
/// and TCP retransmits. Any other error drops its frame alone.
pub(crate) async fn send_frames(socket: &UnixDatagram, frames: &mut VecDeque<Vec<u8>>) {
    let deadline = tokio::time::Instant::now() + SEND_TURN_TOTAL;
    // One deadline over the sends and the sleeps between them: a send that fails at once
    // never reaches a timer of its own.
    let sent = tokio::time::timeout_at(deadline, async {
        while let Some(frame) = frames.front() {
            match socket.send(frame).await {
                Err(error) if Errno::from_io_error(&error) == Some(Errno::NOBUFS) => {
                    tokio::time::sleep(SEND_RETRY_SLEEP).await;
                }
                _ => {
                    frames.pop_front();
                }
            }
        }
    })
    .await;
    if sent.is_err() {
        frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use smoltcp::phy::TxToken as _;

    use super::*;

    #[test]
    fn transmit_refuses_past_the_budget() {
        let mut device = QueueDevice::new(1500);
        for _ in 0..TX_FRAME_BUDGET {
            let token = device.transmit(Instant::ZERO).expect("room");
            token.consume(60, |_| ());
        }
        assert!(
            device.transmit(Instant::ZERO).is_none(),
            "the 1,025th frame waits"
        );
        device.limit = usize::MAX;
        assert!(
            device.transmit(Instant::ZERO).is_some(),
            "a reset still goes out"
        );
    }
}
