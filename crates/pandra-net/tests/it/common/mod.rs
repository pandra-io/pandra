//! The stack's tests' egress, and a link between the stack and the test guest that loses one
//! frame.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram as StdUnixDatagram;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_net::{
    BoxIo, Egress, EgressFuture, Limits, NetConfig, Refusal, Rules, Scope, Stack, Target, TcpFlow,
};
use pandra_test_support::{GuestNet, socket_pair};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixDatagram};
use tokio::sync::Semaphore;

/// An egress the test scripts: names to addresses, targets to in-process listeners, and a record
/// of every call.
#[derive(Debug, Default)]
pub(crate) struct ScriptedEgress {
    pub(crate) names: Mutex<HashMap<String, io::Result<Vec<Ipv4Addr>>>>,
    pub(crate) listeners: Mutex<HashMap<SocketAddrV4, SocketAddr>>,
    pub(crate) resolved: Mutex<Vec<String>>,
    pub(crate) dialed: Mutex<Vec<Target>>,
    pub(crate) refusals: Mutex<Vec<Refusal>>,
    /// A lookup of a name in this map waits for a permit of its semaphore.
    pub(crate) lookup_gates: Mutex<HashMap<String, Arc<Semaphore>>>,
    pub(crate) lookups_waiting: AtomicU16,
    /// The ports on which the server name is read first.
    pub(crate) decrypt_ports: Vec<u16>,
    /// The name targets `intercept` is true for, as `(name, port)`.
    pub(crate) intercepts: Vec<(String, u16)>,
    /// Every target `serve` got, with the first `serve_bytes` bytes of its flow.
    pub(crate) served: Mutex<Vec<(Target, Vec<u8>)>>,
    pub(crate) serve_bytes: usize,
    /// When set, every dial waits for a permit of this semaphore.
    pub(crate) hold_dials: Option<Arc<Semaphore>>,
    pub(crate) dials_waiting: AtomicU16,
    /// The dials waiting for `hold_dials` whose futures are not dropped yet.
    pub(crate) dials_held: Arc<AtomicUsize>,
}

impl ScriptedEgress {
    /// Maps `target` to `listener`.
    pub(crate) fn map(&self, target: SocketAddrV4, listener: SocketAddr) {
        self.listeners
            .lock()
            .expect("lock")
            .insert(target, listener);
    }

    /// Scripts the answer for `name`.
    pub(crate) fn answer(&self, name: &str, addrs: &[Ipv4Addr]) {
        self.names
            .lock()
            .expect("lock")
            .insert(name.to_owned(), Ok(addrs.to_vec()));
    }

    /// Holds every lookup of `name` until the returned semaphore gets a permit.
    pub(crate) fn hold_lookup(&self, name: &str) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        self.lookup_gates
            .lock()
            .expect("lock")
            .insert(name.to_owned(), Arc::clone(&gate));
        gate
    }

    pub(crate) fn resolved(&self) -> Vec<String> {
        self.resolved.lock().expect("lock").clone()
    }

    pub(crate) fn dialed(&self) -> Vec<Target> {
        self.dialed.lock().expect("lock").clone()
    }

    pub(crate) fn refusals(&self) -> Vec<Refusal> {
        self.refusals.lock().expect("lock").clone()
    }
}

impl Egress for ScriptedEgress {
    fn resolve(&self, name: &str) -> EgressFuture<'_, io::Result<Vec<Ipv4Addr>>> {
        self.resolved.lock().expect("lock").push(name.to_owned());
        // The script's names are relative; the stack asks for absolute ones.
        let answer = match self
            .names
            .lock()
            .expect("lock")
            .get(name.trim_end_matches('.'))
        {
            Some(Ok(addrs)) => Ok(addrs.clone()),
            Some(Err(error)) => Err(io::Error::new(error.kind(), error.to_string())),
            None => Err(io::ErrorKind::NotFound.into()),
        };
        let gate = self
            .lookup_gates
            .lock()
            .expect("lock")
            .get(name.trim_end_matches('.'))
            .cloned();
        Box::pin(async move {
            if let Some(gate) = gate {
                self.lookups_waiting.fetch_add(1, Ordering::SeqCst);
                let _permit = gate.acquire().await.expect("the semaphore stays open");
            }
            answer
        })
    }

    fn dial(&self, target: &Target) -> EgressFuture<'_, io::Result<BoxIo>> {
        self.dialed.lock().expect("lock").push(target.clone());
        let listener = self
            .listeners
            .lock()
            .expect("lock")
            .get(&SocketAddrV4::new(target.addr, target.port))
            .copied();
        let hold = self.hold_dials.clone();
        Box::pin(async move {
            if let Some(hold) = hold {
                self.dials_waiting.fetch_add(1, Ordering::SeqCst);
                let _held = Counted::new(&self.dials_held);
                let _permit = hold.acquire().await.expect("the semaphore stays open");
            }
            let Some(listener) = listener else {
                return Err(io::ErrorKind::ConnectionRefused.into());
            };
            let stream = TcpStream::connect(listener).await?;
            let stream: BoxIo = Box::new(stream);
            Ok(stream)
        })
    }

    fn intercept(&self, target: &Target) -> bool {
        self.intercepts
            .iter()
            .any(|(name, port)| target.name.as_deref() == Some(name) && target.port == *port)
    }

    fn decrypts_port(&self, port: u16) -> bool {
        self.decrypt_ports.contains(&port)
    }

    fn serve(&self, mut flow: TcpFlow, target: Target) -> EgressFuture<'_, ()> {
        Box::pin(async move {
            let mut first = vec![0; self.serve_bytes];
            flow.read_exact(&mut first)
                .await
                .expect("the flow's first bytes");
            self.served.lock().expect("lock").push((target, first));
        })
    }

    fn refused(&self, refusal: &Refusal) {
        self.refusals.lock().expect("lock").push(refusal.clone());
    }
}

/// A minimal TLS `ClientHello` in one record, with a server-name extension when `name` is given.
pub(crate) fn client_hello(name: Option<&str>) -> Vec<u8> {
    let mut extensions = Vec::new();
    if let Some(name) = name {
        let len = u16::try_from(name.len()).expect("a short name");
        extensions.extend_from_slice(&[0, 0]);
        extensions.extend_from_slice(&(len + 5).to_be_bytes());
        extensions.extend_from_slice(&(len + 3).to_be_bytes());
        extensions.push(0);
        extensions.extend_from_slice(&len.to_be_bytes());
        extensions.extend_from_slice(name.as_bytes());
    }
    let mut body = vec![0x03, 0x03];
    body.extend_from_slice(&[0x22; 32]);
    body.extend_from_slice(&[0, 0, 2, 0x13, 0x01, 1, 0]);
    body.extend_from_slice(
        &u16::try_from(extensions.len())
            .expect("short")
            .to_be_bytes(),
    );
    body.extend_from_slice(&extensions);
    let body_len = u32::try_from(body.len()).expect("short").to_be_bytes();
    let mut handshake = vec![0x01, body_len[1], body_len[2], body_len[3]];
    handshake.extend_from_slice(&body);
    let mut record = vec![0x16, 0x03, 0x01];
    record.extend_from_slice(&u16::try_from(handshake.len()).expect("short").to_be_bytes());
    record.extend_from_slice(&handshake);
    record
}

/// A stack and its test guest over one socket pair.
pub(crate) struct Net {
    pub(crate) guest: GuestNet,
    pub(crate) egress: Arc<ScriptedEgress>,
    pub(crate) rules: Arc<Rules>,
    pub(crate) stack: Option<Stack>,
}

impl Net {
    /// A stack with the open scope and `limits`, and the test guest.
    pub(crate) fn start(limits: Limits) -> Net {
        Net::with(
            limits,
            Rules::new(Scope::AllPublic, vec![]),
            ScriptedEgress::default(),
        )
    }

    pub(crate) fn with(limits: Limits, rules: Rules, egress: ScriptedEgress) -> Net {
        let (stack_end, guest_end) = socket_pair().expect("a socket pair");
        Net::over(limits, rules, egress, stack_end, guest_end)
    }

    pub(crate) fn over(
        limits: Limits,
        rules: Rules,
        egress: ScriptedEgress,
        stack_end: OwnedFd,
        guest_end: OwnedFd,
    ) -> Net {
        let runtime = tokio::runtime::Handle::current();
        Net::on(runtime, limits, rules, egress, stack_end, guest_end)
    }

    /// A stack whose egress futures and relays run on `runtime`.
    pub(crate) fn on(
        runtime: tokio::runtime::Handle,
        limits: Limits,
        rules: Rules,
        egress: ScriptedEgress,
        stack_end: OwnedFd,
        guest_end: OwnedFd,
    ) -> Net {
        let egress = Arc::new(egress);
        let rules = Arc::new(rules);
        let dyn_egress: Arc<dyn Egress> = Arc::<ScriptedEgress>::clone(&egress);
        let stack = Stack::start(
            stack_end,
            NetConfig::default(),
            limits,
            Arc::clone(&rules),
            dyn_egress,
            runtime,
        )
        .expect("the stack starts");
        Net {
            guest: GuestNet::start(guest_end),
            egress,
            rules,
            stack: Some(stack),
        }
    }
}

/// A listener that echoes every connection until its end of input, then closes.
pub(crate) async fn echo_listener() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback listener");
    let addr = listener.local_addr().expect("its address");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut reader, mut writer) = stream.split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
                let _ = writer.shutdown().await;
            });
        }
    });
    addr
}

/// Reads exactly `len` bytes.
pub(crate) async fn read_exactly<R: AsyncReadExt + Unpin>(reader: &mut R, len: usize) -> Vec<u8> {
    let mut buf = vec![0; len];
    reader.read_exact(&mut buf).await.expect("the bytes arrive");
    buf
}

/// A link between the stack's end and the guest's end that drops the first frame from the stack
/// that carries payload to the guest's port held in `port` (0: none yet).
pub(crate) fn lossy_link(port: Arc<AtomicU16>) -> (OwnedFd, OwnedFd) {
    let (stack_end, relay_stack) = socket_pair().expect("a socket pair");
    let (relay_guest, guest_end) = socket_pair().expect("a socket pair");
    let relay_stack = registered(relay_stack);
    let relay_guest = registered(relay_guest);
    let dropped = AtomicBool::new(false);
    tokio::spawn(async move {
        let mut from_stack = vec![0; 2048];
        let mut from_guest = vec![0; 2048];
        loop {
            tokio::select! {
                Ok(n) = relay_stack.recv(&mut from_stack) => {
                    let frame = &from_stack[..n];
                    let target = port.load(Ordering::SeqCst);
                    if target != 0
                        && payload_to_port(frame) == Some(target)
                        && !dropped.swap(true, Ordering::SeqCst)
                    {
                        continue;
                    }
                    let _ = relay_guest.send(frame).await;
                }
                Ok(n) = relay_guest.recv(&mut from_guest) => {
                    let _ = relay_stack.send(&from_guest[..n]).await;
                }
            }
        }
    });
    (stack_end, guest_end)
}

fn registered(fd: OwnedFd) -> UnixDatagram {
    let socket = StdUnixDatagram::from(fd);
    socket.set_nonblocking(true).expect("nonblocking");
    UnixDatagram::from_std(socket).expect("registered")
}

/// The destination port of a TCP segment with payload, read from the frame's literal offsets.
fn payload_to_port(frame: &[u8]) -> Option<u16> {
    // Ethernet (14), IPv4 of version 4 with its header length, TCP with its data offset.
    if frame.len() < 14 + 20 || frame[12..14] != [0x08, 0x00] || frame[14 + 9] != 6 {
        return None;
    }
    let ip_header = usize::from(frame[14] & 0x0f) * 4;
    let total = usize::from(u16::from_be_bytes([frame[16], frame[17]]));
    let tcp = 14 + ip_header;
    let tcp_header = usize::from(frame.get(tcp + 12)? >> 4) * 4;
    let payload = total.checked_sub(ip_header + tcp_header)?;
    (payload > 0).then(|| u16::from_be_bytes([frame[tcp + 2], frame[tcp + 3]]))
}

/// One more in a counter until it is dropped.
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Counted {
        count.fetch_add(1, Ordering::SeqCst);
        Counted(Arc::clone(count))
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits until `done` holds, polling every millisecond, for at most 5 seconds.
///
/// # Panics
///
/// When the 5 seconds pass first, naming `what`.
pub(crate) async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "waited 5 s for {what}");
}

/// A loopback listener whose accepted connections have small kernel buffers, so an upstream
/// that does not read stalls the writer soon.
pub(crate) fn small_buffer_listener() -> TcpListener {
    let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
    socket.set_send_buffer_size(4096).expect("a send buffer");
    socket.set_recv_buffer_size(4096).expect("a receive buffer");
    socket
        .bind("127.0.0.1:0".parse().expect("an address"))
        .expect("bound");
    socket.listen(1).expect("listening")
}

/// A stack whose guest end the test reads and writes as raw frames.
pub(crate) struct RawNet {
    pub(crate) guest: UnixDatagram,
    pub(crate) egress: Arc<ScriptedEgress>,
    pub(crate) stack: Stack,
}

impl RawNet {
    pub(crate) fn start(limits: Limits, rules: Rules, egress: ScriptedEgress) -> RawNet {
        let (stack_end, guest_end) = socket_pair().expect("a socket pair");
        let egress = Arc::new(egress);
        let dyn_egress: Arc<dyn Egress> = Arc::<ScriptedEgress>::clone(&egress);
        let stack = Stack::start(
            stack_end,
            NetConfig::default(),
            limits,
            Arc::new(rules),
            dyn_egress,
            tokio::runtime::Handle::current(),
        )
        .expect("the stack starts");
        RawNet {
            guest: registered(guest_end),
            egress,
            stack,
        }
    }

    /// Sends the gateway an ARP request from the guest, which gives the stack the guest's
    /// address, so the stack's own segments go out without an ARP of its own.
    pub(crate) async fn introduce(&self) {
        use smoltcp::wire::{ArpOperation, ArpPacket, ArpRepr, EthernetAddress, EthernetFrame};
        let request = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Request,
            source_hardware_addr: EthernetAddress([0x02, 0, 0, 0, 0, 0x02]),
            source_protocol_addr: Ipv4Addr::new(192, 168, 127, 2),
            target_hardware_addr: EthernetAddress([0; 6]),
            target_protocol_addr: Ipv4Addr::new(192, 168, 127, 1),
        };
        let mut frame = vec![0; 14 + request.buffer_len()];
        frame[..6].copy_from_slice(&[0xff; 6]);
        frame[6..12].copy_from_slice(&[0x02, 0, 0, 0, 0, 0x02]);
        frame[12..14].copy_from_slice(&[0x08, 0x06]);
        let mut eth = EthernetFrame::new_unchecked(&mut frame[..]);
        request.emit(&mut ArpPacket::new_unchecked(eth.payload_mut()));
        self.guest.send(&frame).await.expect("sent");
    }

    /// The flags of the next TCP segment the stack sends to the guest's `port`.
    pub(crate) async fn tcp_flags_to(&self, port: u16) -> u8 {
        let mut buf = vec![0; 2048];
        loop {
            let read =
                tokio::time::timeout(Duration::from_secs(5), self.guest.recv(&mut buf)).await;
            let n = read.expect("a frame within 5 s").expect("received");
            let frame = &buf[..n];
            // Ethernet (14) and a 20-byte IPv4 header, then TCP.
            if n >= 54
                && frame[12..14] == [0x08, 0x00]
                && frame[23] == 6
                && u16::from_be_bytes([frame[36], frame[37]]) == port
            {
                return frame[47];
            }
        }
    }

    /// The next UDP datagram from the gateway: its destination port and payload.
    pub(crate) async fn reply(&self) -> (u16, Vec<u8>) {
        let mut buf = vec![0; 2048];
        loop {
            let read =
                tokio::time::timeout(Duration::from_secs(5), self.guest.recv(&mut buf)).await;
            let n = read.expect("a frame within 5 s").expect("received");
            let frame = &buf[..n];
            // Ethernet (14) and a 20-byte IPv4 header, then UDP.
            if n > 42 && frame[12..14] == [0x08, 0x00] && frame[23] == 17 {
                return (
                    u16::from_be_bytes([frame[36], frame[37]]),
                    frame[42..].to_vec(),
                );
            }
        }
    }
}

/// How a DNS query frame's checksums are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Checksums {
    Right,
    WrongIp,
    WrongUdp,
    NoUdp,
}

/// A frame from the guest's `port` to the gateway's port 53 with one query for `name` of
/// `qtype`, its ID `port` too.
pub(crate) fn dns_query_frame(port: u16, name: &str, qtype: u16, checksums: Checksums) -> Vec<u8> {
    use smoltcp::wire::{
        EthernetAddress, EthernetFrame, EthernetProtocol, EthernetRepr, IpProtocol, Ipv4Packet,
        Ipv4Repr, UdpPacket, UdpRepr,
    };
    let mut query = port.to_be_bytes().to_vec();
    query.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        query.push(u8::try_from(label.len()).expect("a short label"));
        query.extend_from_slice(label.as_bytes());
    }
    query.push(0);
    query.extend_from_slice(&qtype.to_be_bytes());
    query.extend_from_slice(&[0, 1]);
    let guest = Ipv4Addr::new(192, 168, 127, 2);
    let gateway = Ipv4Addr::new(192, 168, 127, 1);
    let udp = UdpRepr {
        src_port: port,
        dst_port: 53,
    };
    let ip = Ipv4Repr {
        src_addr: guest,
        dst_addr: gateway,
        next_header: IpProtocol::Udp,
        payload_len: 8 + query.len(),
        hop_limit: 64,
    };
    let ethernet = EthernetRepr {
        src_addr: EthernetAddress([0x02, 0, 0, 0, 0, 0x02]),
        dst_addr: EthernetAddress::BROADCAST,
        ethertype: EthernetProtocol::Ipv4,
    };
    let checksum_caps = smoltcp::phy::ChecksumCapabilities::default();
    let mut frame = vec![0; 14 + 20 + 8 + query.len()];
    let mut eth_frame = EthernetFrame::new_unchecked(&mut frame[..]);
    ethernet.emit(&mut eth_frame);
    let mut ip_packet = Ipv4Packet::new_unchecked(eth_frame.payload_mut());
    ip.emit(&mut ip_packet, &checksum_caps);
    let mut udp_packet = UdpPacket::new_unchecked(ip_packet.payload_mut());
    udp.emit(
        &mut udp_packet,
        &guest.into(),
        &gateway.into(),
        query.len(),
        |buf| buf.copy_from_slice(&query),
        &checksum_caps,
    );
    match checksums {
        Checksums::Right => {}
        Checksums::WrongIp => frame[14 + 10] ^= 0xff,
        Checksums::WrongUdp => frame[14 + 20 + 6] ^= 0xff,
        Checksums::NoUdp => frame[14 + 20 + 6..14 + 20 + 8].copy_from_slice(&[0, 0]),
    }
    frame
}
