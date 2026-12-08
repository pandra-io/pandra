//! The tests' guest: a second smoltcp interface at `192.168.127.2/24` on the other end of a
//! datagram socket pair, which opens and accepts TCP connections, sends UDP datagrams and raw
//! frames, and resolves names at the gateway as a VM's guest would.

use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram as StdUnixDatagram;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::socket::tcp::{self, RecvError, State};
use smoltcp::wire::{
    EthernetAddress, EthernetFrame, EthernetProtocol, EthernetRepr, IpAddress, IpCidr, IpProtocol,
    Ipv4Packet, Ipv4Repr, UdpPacket, UdpRepr,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixDatagram;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

const GUEST: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 2);
const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 1);
const GUEST_MAC: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];
const MTU: usize = 1500;
const ETHERNET_HEADER: usize = 14;
const BUFFER_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const UDP_REPLY_TIMEOUT: Duration = Duration::from_millis(300);
/// Listening sockets kept ready per listened port, so several connections can arrive at once.
const BACKLOG: usize = 4;

/// One datagram socket pair as descriptors: one end for `Stack::start`, one for
/// [`GuestNet::start`].
///
/// # Errors
///
/// When the pair cannot be made.
pub fn socket_pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let (a, b) = StdUnixDatagram::pair()?;
    Ok((a.into(), b.into()))
}

/// The answer to one query at the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsAnswer {
    /// The addresses of the answer's A records, in order.
    Addresses(Vec<Ipv4Addr>),
    /// No error and no answer.
    Empty,
    /// NXDOMAIN.
    NoSuchName,
    /// SERVFAIL.
    ServerFailure,
    /// Nothing came back within 300 ms.
    NoReply,
}

/// The tests' guest, running on a task of the test's runtime until it is dropped.
#[derive(Debug)]
pub struct GuestNet {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

struct Shared {
    state: Mutex<GuestState>,
    notify: Notify,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

struct GuestState {
    iface: Interface,
    device: Queues,
    sockets: SocketSet<'static>,
    epoch: Instant,
    wakers: Vec<Waker>,
    listeners: HashMap<u16, Vec<SocketHandle>>,
    udp_inbox: Vec<(SocketAddrV4, u16, Vec<u8>)>,
    raw_out: VecDeque<Vec<u8>>,
    next_port: u16,
    next_query_id: u16,
}

impl GuestState {
    fn now(&self) -> smoltcp::time::Instant {
        smoltcp_time(self.epoch)
    }

    fn port(&mut self) -> u16 {
        self.next_port = self.next_port.checked_add(1).unwrap_or(40000);
        self.next_port
    }

    fn socket(&mut self, handle: SocketHandle) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(handle)
    }

    fn new_socket() -> tcp::Socket<'static> {
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; BUFFER_BYTES]),
            tcp::SocketBuffer::new(vec![0; BUFFER_BYTES]),
        );
        socket.set_nagle_enabled(false);
        socket.set_ack_delay(None);
        socket
    }

    fn add_listener(&mut self, port: u16) {
        let mut socket = Self::new_socket();
        socket.listen(port).expect("a listening port is not 0");
        let handle = self.sockets.add(socket);
        self.listeners.entry(port).or_default().push(handle);
    }
}

fn smoltcp_time(epoch: Instant) -> smoltcp::time::Instant {
    let micros = i64::try_from(epoch.elapsed().as_micros()).unwrap_or(i64::MAX);
    smoltcp::time::Instant::from_micros(micros)
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, GuestState> {
        self.state.lock().expect("the guest's lock is not poisoned")
    }
}

impl GuestNet {
    /// Starts the guest on the current runtime, on one end of [`socket_pair`].
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime, or when the descriptor cannot be registered.
    pub fn start(device: OwnedFd) -> GuestNet {
        let std_socket = StdUnixDatagram::from(device);
        std_socket
            .set_nonblocking(true)
            .expect("a nonblocking datagram socket");
        let socket = UnixDatagram::from_std(std_socket).expect("the socket is registered");
        let epoch = Instant::now();
        let mut device = Queues::default();
        let mut config = Config::new(EthernetAddress(GUEST_MAC).into());
        config.random_seed = 0x5eed;
        let mut iface = Interface::new(config, &mut device, smoltcp_time(epoch));
        iface.update_ip_addrs(|addrs| {
            addrs
                .push(IpCidr::new(IpAddress::Ipv4(GUEST), 24))
                .expect("room for one address");
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(GATEWAY)
            .expect("room for one route");
        let shared = Arc::new(Shared {
            state: Mutex::new(GuestState {
                iface,
                device,
                sockets: SocketSet::new(vec![]),
                epoch,
                wakers: Vec::new(),
                listeners: HashMap::new(),
                udp_inbox: Vec::new(),
                raw_out: VecDeque::new(),
                next_port: 40000,
                next_query_id: 1,
            }),
            notify: Notify::new(),
        });
        let task = tokio::spawn(run(Arc::clone(&shared), socket));
        GuestNet { shared, task }
    }

    /// Opens a connection.
    ///
    /// # Errors
    ///
    /// `ConnectionRefused` on a reset, `TimedOut` after 3 seconds without an answer.
    pub async fn connect(&self, to: SocketAddrV4) -> io::Result<GuestStream> {
        self.connect_within(to, CONNECT_TIMEOUT).await
    }

    /// Opens a connection, waiting `wait` for an answer: a SYN the stack drops shows as
    /// `TimedOut` without the 3 seconds of [`GuestNet::connect`].
    ///
    /// # Errors
    ///
    /// `ConnectionRefused` on a reset, `TimedOut` after `wait` without an answer.
    pub async fn connect_within(
        &self,
        to: SocketAddrV4,
        wait: Duration,
    ) -> io::Result<GuestStream> {
        let port = self.shared.lock().port();
        self.open(port, to, wait).await
    }

    /// Opens a connection from the guest's `port`.
    ///
    /// # Errors
    ///
    /// As [`GuestNet::connect`].
    pub async fn connect_from(&self, port: u16, to: SocketAddrV4) -> io::Result<GuestStream> {
        self.open(port, to, CONNECT_TIMEOUT).await
    }

    async fn open(&self, port: u16, to: SocketAddrV4, wait: Duration) -> io::Result<GuestStream> {
        let (handle, local_port) = {
            let mut state = self.shared.lock();
            let mut socket = GuestState::new_socket();
            let state = &mut *state;
            socket
                .connect(state.iface.context(), (*to.ip(), to.port()), port)
                .map_err(|e| io::Error::other(e.to_string()))?;
            (state.sockets.add(socket), port)
        };
        self.shared.notify.notify_one();
        let established = poll_fn(|cx| {
            let mut state = self.shared.lock();
            match state.socket(handle).state() {
                State::Established | State::CloseWait => Poll::Ready(Ok(())),
                State::Closed => Poll::Ready(Err(io::ErrorKind::ConnectionRefused.into())),
                _ => {
                    state.wakers.push(cx.waker().clone());
                    Poll::Pending
                }
            }
        });
        let result = tokio::time::timeout(wait, established)
            .await
            .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        match result {
            Ok(()) => Ok(GuestStream {
                shared: Arc::clone(&self.shared),
                handle,
                local_port,
            }),
            Err(error) => {
                let mut state = self.shared.lock();
                state.socket(handle).abort();
                drop(state);
                self.shared.notify.notify_one();
                Err(error)
            }
        }
    }

    /// Listens on `port` of the guest's address.
    pub fn listen(&self, port: u16) -> GuestListener {
        let mut state = self.shared.lock();
        for _ in 0..BACKLOG {
            state.add_listener(port);
        }
        GuestListener {
            shared: Arc::clone(&self.shared),
            port,
        }
    }

    /// Sends one Ethernet frame as the test built it.
    pub fn send_raw(&self, frame: Vec<u8>) {
        self.shared.lock().raw_out.push_back(frame);
        self.shared.notify.notify_one();
    }

    /// Sends one UDP datagram and returns the first one that comes back from `to` within 300 ms.
    pub async fn udp_send(&self, to: SocketAddrV4, payload: &[u8]) -> Option<Vec<u8>> {
        let port = {
            let mut state = self.shared.lock();
            let port = state.port();
            let frame = udp_frame(port, to, payload);
            state.raw_out.push_back(frame);
            port
        };
        self.shared.notify.notify_one();
        let reply = poll_fn(|cx| {
            let mut state = self.shared.lock();
            let found = state
                .udp_inbox
                .iter()
                .position(|(from, dst, _)| *from == to && *dst == port);
            if let Some(index) = found {
                Poll::Ready(state.udp_inbox.remove(index).2)
            } else {
                state.wakers.push(cx.waker().clone());
                Poll::Pending
            }
        });
        tokio::time::timeout(UDP_REPLY_TIMEOUT, reply).await.ok()
    }

    /// Sends one A query for `name` to the gateway and reads the answer.
    ///
    /// # Panics
    ///
    /// When a label of `name` is longer than 255 bytes, or the answer is not one the gateway
    /// writes.
    pub async fn resolve(&self, name: &str) -> DnsAnswer {
        let id = {
            let mut state = self.shared.lock();
            state.next_query_id = state.next_query_id.wrapping_add(1);
            state.next_query_id
        };
        let mut query = Vec::new();
        query.extend_from_slice(&id.to_be_bytes());
        query.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in name.trim_end_matches('.').split('.') {
            query.push(u8::try_from(label.len()).expect("a label of a test's name"));
            query.extend_from_slice(label.as_bytes());
        }
        query.extend_from_slice(&[0, 0, 1, 0, 1]);
        let Some(reply) = self.udp_send(SocketAddrV4::new(GATEWAY, 53), &query).await else {
            return DnsAnswer::NoReply;
        };
        parse_answer(&reply, query.len())
    }
}

impl Drop for GuestNet {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn parse_answer(reply: &[u8], query_len: usize) -> DnsAnswer {
    match reply.get(3).map(|flags| flags & 0x0f) {
        Some(3) => return DnsAnswer::NoSuchName,
        Some(2) => return DnsAnswer::ServerFailure,
        Some(0) => {}
        other => panic!("an unexpected response code: {other:?}"),
    }
    let count = u16::from_be_bytes([reply[6], reply[7]]);
    if count == 0 {
        return DnsAnswer::Empty;
    }
    let mut addrs = Vec::new();
    let mut at = query_len;
    for _ in 0..count {
        // A name as a pointer (2 bytes), type, class, TTL, and length (10 bytes).
        let kind = u16::from_be_bytes([reply[at + 2], reply[at + 3]]);
        let len = usize::from(u16::from_be_bytes([reply[at + 10], reply[at + 11]]));
        let data = &reply[at + 12..at + 12 + len];
        if kind == 1 && len == 4 {
            addrs.push(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
        }
        at += 12 + len;
    }
    DnsAnswer::Addresses(addrs)
}

fn udp_frame(src_port: u16, to: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let udp = UdpRepr {
        src_port,
        dst_port: to.port(),
    };
    let ip = Ipv4Repr {
        src_addr: GUEST,
        dst_addr: *to.ip(),
        next_header: IpProtocol::Udp,
        payload_len: udp.header_len() + payload.len(),
        hop_limit: 64,
    };
    let ethernet = EthernetRepr {
        src_addr: EthernetAddress(GUEST_MAC),
        dst_addr: EthernetAddress::BROADCAST,
        ethertype: EthernetProtocol::Ipv4,
    };
    let mut frame = vec![0; ETHERNET_HEADER + ip.buffer_len() + udp.header_len() + payload.len()];
    let mut eth_frame = EthernetFrame::new_unchecked(&mut frame);
    ethernet.emit(&mut eth_frame);
    let mut ip_packet = Ipv4Packet::new_unchecked(eth_frame.payload_mut());
    ip.emit(
        &mut ip_packet,
        &smoltcp::phy::ChecksumCapabilities::default(),
    );
    let mut udp_packet = UdpPacket::new_unchecked(ip_packet.payload_mut());
    udp.emit(
        &mut udp_packet,
        &GUEST.into(),
        &(*to.ip()).into(),
        payload.len(),
        |buf| buf.copy_from_slice(payload),
        &smoltcp::phy::ChecksumCapabilities::default(),
    );
    frame
}

/// A UDP datagram from the gateway's side to the guest: its source and destination port.
fn udp_to_guest(frame: &[u8]) -> Option<(SocketAddrV4, u16, Vec<u8>)> {
    let ethernet = EthernetFrame::new_checked(frame).ok()?;
    if ethernet.ethertype() != EthernetProtocol::Ipv4 {
        return None;
    }
    let ip = Ipv4Packet::new_checked(ethernet.payload()).ok()?;
    if ip.next_header() != IpProtocol::Udp || ip.dst_addr() != GUEST {
        return None;
    }
    let udp = UdpPacket::new_checked(ip.payload()).ok()?;
    Some((
        SocketAddrV4::new(ip.src_addr(), udp.src_port()),
        udp.dst_port(),
        udp.payload().to_vec(),
    ))
}

async fn run(shared: Arc<Shared>, socket: UnixDatagram) {
    let mut buf = vec![0; MTU + ETHERNET_HEADER + 1];
    loop {
        let delay = {
            let mut state = shared.lock();
            let now = state.now();
            let state = &mut *state;
            state.iface.poll_delay(now, &state.sockets)
        };
        let sleep = delay.map_or(Duration::from_secs(3600), |d| {
            Duration::from_micros(d.total_micros())
        });
        tokio::select! {
            _ = socket.readable() => {}
            () = shared.notify.notified() => {}
            () = tokio::time::sleep(sleep) => {}
        }
        let mut received = Vec::new();
        while let Ok(n) = socket.try_recv(&mut buf) {
            received.push(buf[..n].to_vec());
        }
        let (out, wakers) = {
            let mut state = shared.lock();
            for frame in received {
                match udp_to_guest(&frame) {
                    Some(datagram) => state.udp_inbox.push(datagram),
                    None => state.device.rx.push_back(frame),
                }
            }
            let now = state.now();
            let state = &mut *state;
            state.iface.poll(now, &mut state.device, &mut state.sockets);
            // Raw frames first: a test that sends one before it connects sees it arrive first.
            let mut out: Vec<Vec<u8>> = state.raw_out.drain(..).collect();
            out.extend(state.device.tx.drain(..));
            (out, std::mem::take(&mut state.wakers))
        };
        for waker in wakers {
            waker.wake();
        }
        for frame in out {
            send(&socket, &frame).await;
        }
    }
}

/// Sends one frame, retrying while the socket's buffer is full, for at most a second.
async fn send(socket: &UnixDatagram, frame: &[u8]) {
    let start = Instant::now();
    while let Err(error) = socket.send(frame).await {
        if rustix::io::Errno::from_io_error(&error) != Some(rustix::io::Errno::NOBUFS)
            || start.elapsed() > Duration::from_secs(1)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Connections the guest accepts on one port.
#[derive(Debug)]
pub struct GuestListener {
    shared: Arc<Shared>,
    port: u16,
}

impl GuestListener {
    /// The next connection made to the port.
    ///
    /// # Panics
    ///
    /// When the guest's lock is poisoned.
    pub async fn accept(&self) -> GuestStream {
        let handle = poll_fn(|cx| {
            let mut state = self.shared.lock();
            let state = &mut *state;
            let backlog = state
                .listeners
                .get_mut(&self.port)
                .expect("a listened port");
            let ready = backlog.iter().position(|&handle| {
                let socket: &tcp::Socket<'_> = state.sockets.get(handle);
                !matches!(socket.state(), State::Listen | State::SynReceived)
            });
            if let Some(index) = ready {
                let handle = backlog.remove(index);
                state.add_listener(self.port);
                Poll::Ready(handle)
            } else {
                state.wakers.push(cx.waker().clone());
                Poll::Pending
            }
        })
        .await;
        self.shared.notify.notify_one();
        GuestStream {
            shared: Arc::clone(&self.shared),
            handle,
            local_port: self.port,
        }
    }
}

/// One TCP connection of the guest; `shutdown` sends FIN, dropping it resets.
#[derive(Debug)]
pub struct GuestStream {
    shared: Arc<Shared>,
    handle: SocketHandle,
    local_port: u16,
}

impl GuestStream {
    /// The guest's port of the connection.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }
}

impl AsyncRead for GuestStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut state = self.shared.lock();
        let socket = state.socket(self.handle);
        match socket.recv_slice(buf.initialize_unfilled()) {
            Ok(0) => {
                state.wakers.push(cx.waker().clone());
                Poll::Pending
            }
            Ok(n) => {
                buf.advance(n);
                drop(state);
                self.shared.notify.notify_one();
                Poll::Ready(Ok(()))
            }
            Err(RecvError::Finished) => Poll::Ready(Ok(())),
            Err(RecvError::InvalidState) => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
        }
    }
}

impl AsyncWrite for GuestStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = self.shared.lock();
        let socket = state.socket(self.handle);
        match socket.send_slice(data) {
            Ok(0) if !data.is_empty() => {
                state.wakers.push(cx.waker().clone());
                Poll::Pending
            }
            Ok(n) => {
                drop(state);
                self.shared.notify.notify_one();
                Poll::Ready(Ok(n))
            }
            Err(_) => Poll::Ready(Err(io::ErrorKind::ConnectionReset.into())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.shared.lock().socket(self.handle).close();
        self.shared.notify.notify_one();
        Poll::Ready(Ok(()))
    }
}

impl Drop for GuestStream {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        let socket = state.socket(self.handle);
        if !matches!(socket.state(), State::Closed | State::TimeWait) {
            socket.abort();
        }
        drop(state);
        self.shared.notify.notify_one();
    }
}

#[derive(Default)]
struct Queues {
    rx: VecDeque<Vec<u8>>,
    tx: VecDeque<Vec<u8>>,
}

impl Device for Queues {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: smoltcp::time::Instant) -> Option<(Rx, Tx<'_>)> {
        let frame = self.rx.pop_front()?;
        Some((Rx(frame), Tx(&mut self.tx)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Tx<'_>> {
        Some(Tx(&mut self.tx))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = MTU + ETHERNET_HEADER;
        capabilities
    }
}

struct Rx(Vec<u8>);

impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);

impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let result = f(&mut frame);
        self.0.push_back(frame);
        result
    }
}
