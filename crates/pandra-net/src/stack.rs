//! The stack: one thread that reads the guest's frames, terminates every TCP connection in a
//! socket set of its own, and hands each allowed one to the tokio side as a [`TcpFlow`].

use std::collections::HashMap;
use std::io;
use std::net::SocketAddrV4;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram as StdUnixDatagram;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Waker;
use std::time::Duration;

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, State};
use smoltcp::wire::{EthernetAddress, IpAddress, IpCidr, IpListenEndpoint};
use tokio::net::UnixDatagram;
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

use crate::device::{QueueDevice, TX_FRAME_BUDGET, send_frames};
use crate::dns::{NameService, QueryAction, lookup};
use crate::frame::{ETHERNET_HEADER_BYTES, FrameAction, Tuple, classify};
use crate::publish::{FIRST_LOCAL_PORT, MAX_PUBLISHED_CONNECTIONS};
use crate::rules::{Admission, admit};
use crate::sni::{self, ClientHello, NameDecision, TLS_PORT, judge_name, read_client_hello};
use crate::{BoxIo, Egress, NetConfig, Rules, Target, TcpFlow};

/// Guest connections at once, published ones included.
pub const MAX_CONNECTIONS: usize = 1024;
/// Connections waiting for a decision.
pub const MAX_PENDING: usize = 256;
/// Each way, per connection.
pub(crate) const SOCKET_BUFFER_BYTES: usize = 256 * 1024;
/// Frames read from the socket per turn of the loop, so one flood cannot starve the rest.
pub(crate) const FRAMES_PER_TURN: usize = 64;
/// From the released SYN-ACK to the guest's ACK.
pub const GUEST_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// The gateway's MAC address, locally administered.
pub(crate) const GATEWAY_MAC: [u8; 6] = [0x02, 0x70, 0x61, 0x6e, 0x64, 0x01];
/// The prefix of the guest's network.
const PREFIX_LEN: u8 = 24;

/// The bounds a guest cannot exceed. Production code passes [`Limits::default`]; tests set
/// them smaller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Guest connections at once, published ones included.
    pub connections: usize,
    /// Connections waiting for a decision.
    pub pending: usize,
    /// Published connections at once, over every published port.
    pub published: usize,
    /// How long a released SYN-ACK waits for the guest's ACK, and a published connection for
    /// the guest's SYN-ACK.
    pub handshake: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            connections: MAX_CONNECTIONS,
            pending: MAX_PENDING,
            published: MAX_PUBLISHED_CONNECTIONS,
            handshake: GUEST_HANDSHAKE_TIMEOUT,
        }
    }
}

/// The running stack. Dropping it stops the thread, resets every connection, and closes every
/// published listener.
#[derive(Debug)]
pub struct Stack {
    _stop: watch::Sender<()>,
    pub(crate) stopped: watch::Receiver<()>,
    pub(crate) events: mpsc::UnboundedSender<Event>,
    pub(crate) runtime: Handle,
    pub(crate) limits: Limits,
    /// Published connections open now, over every published port.
    pub(crate) published: Arc<AtomicUsize>,
}

impl Stack {
    /// Starts the stack on the host end of the VM's network device. Every [`Egress`] future and
    /// every relay runs on `runtime`.
    ///
    /// # Errors
    ///
    /// When the descriptor cannot be made nonblocking or registered, or the thread cannot be
    /// spawned.
    pub fn start(
        device: OwnedFd,
        config: NetConfig,
        limits: Limits,
        rules: Arc<Rules>,
        egress: Arc<dyn Egress>,
        runtime: Handle,
    ) -> io::Result<Stack> {
        let std_socket = StdUnixDatagram::from(device);
        std_socket.set_nonblocking(true)?;
        let (stop, stopped) = watch::channel(());
        let (events_tx, events) = mpsc::unbounded_channel();
        let engine = Engine::new(
            config,
            limits,
            rules,
            egress,
            runtime.clone(),
            events_tx.clone(),
        );
        let thread_stopped = stopped.clone();
        // The thread's runtime is made and dropped on that thread: dropping a runtime inside the
        // caller's async context panics.
        let (started_tx, started) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("pandra-net".to_owned())
            .spawn(move || {
                let registered = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .and_then(|thread_runtime| {
                        let socket = {
                            let _guard = thread_runtime.enter();
                            UnixDatagram::from_std(std_socket)?
                        };
                        Ok((thread_runtime, socket))
                    });
                match registered {
                    Ok((thread_runtime, socket)) => {
                        let _ = started_tx.send(Ok(()));
                        thread_runtime.block_on(engine.run(socket, events, thread_stopped));
                    }
                    Err(error) => {
                        let _ = started_tx.send(Err(error));
                    }
                }
            })?;
        started.recv().unwrap_or_else(|_| {
            Err(io::Error::other(
                "the network thread ended before it started",
            ))
        })?;
        Ok(Stack {
            _stop: stop,
            stopped,
            events: events_tx,
            runtime,
            limits,
            published: Arc::new(AtomicUsize::new(0)),
        })
    }
}

/// What the stack's thread and the flows share.
#[derive(Debug)]
pub(crate) struct Shared {
    conns: Mutex<Connections>,
    pub(crate) notify: Notify,
}

impl Shared {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Connections> {
        self.conns.lock().expect("the stack's lock is not poisoned")
    }
}

/// Every connection the stack holds.
#[derive(Debug, Default)]
pub(crate) struct Connections {
    entries: HashMap<u64, Entry>,
    by_tuple: HashMap<Tuple, u64>,
    next_id: u64,
}

impl Connections {
    pub(crate) fn entry(&mut self, id: u64) -> Option<&mut Entry> {
        self.entries.get_mut(&id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The SYN-ACK is paused while the destination is judged.
    Deciding,
    /// The SYN-ACK is paused while the upstream connection opens.
    Dialing,
    /// The SYN-ACK is sent; the guest's ACK is awaited.
    Released,
    /// The flow is read for the server name, which decides the connection.
    Naming,
    /// A published connection into the guest waits for the guest's SYN-ACK.
    Connecting,
    /// A flow carries the connection.
    Relayed,
}

/// One guest connection: its socket alone in a set of its own.
pub(crate) struct Entry {
    tuple: Tuple,
    set: SocketSet<'static>,
    handle: SocketHandle,
    phase: Phase,
    frames: Vec<Vec<u8>>,
    pub(crate) dirty: bool,
    deadline: Option<Instant>,
    released_at: Option<Instant>,
    task: Option<AbortHandle>,
    upstream: Option<BoxIo>,
    pub(crate) read_waker: Option<Waker>,
    pub(crate) write_waker: Option<Waker>,
    pub(crate) flow_dropped: bool,
    /// Where a published connection's flow goes once the guest accepted it.
    connect_reply: Option<oneshot::Sender<io::Result<TcpFlow>>>,
    /// The target to judge by its server name once the guest's handshake completes.
    read_name: Option<Target>,
    /// The name and address pinned in the memory of names while the entry lives.
    pinned: Option<(String, std::net::Ipv4Addr)>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("tuple", &self.tuple)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

impl Entry {
    pub(crate) fn socket(&mut self) -> &mut tcp::Socket<'static> {
        self.set.get_mut(self.handle)
    }

    fn wake(&mut self) {
        for waker in [self.read_waker.take(), self.write_waker.take()]
            .into_iter()
            .flatten()
        {
            waker.wake();
        }
    }
}

/// A task that owns a flow.
type FlowTask = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

pub(crate) enum Event {
    /// A published connection to the guest's port.
    Connect {
        guest_port: u16,
        reply: oneshot::Sender<io::Result<TcpFlow>>,
    },
    Dialed {
        id: u64,
        result: io::Result<BoxIo>,
    },
    Resolved {
        name: String,
        result: io::Result<Vec<std::net::Ipv4Addr>>,
    },
    NameRead {
        id: u64,
        hello: ClientHello,
        target: Target,
        reply: oneshot::Sender<NameDecision>,
    },
}

struct Engine {
    shared: Arc<Shared>,
    iface: Interface,
    device: QueueDevice,
    arp_set: SocketSet<'static>,
    epoch: Instant,
    config: NetConfig,
    limits: Limits,
    rules: Arc<Rules>,
    egress: Arc<dyn Egress>,
    runtime: Handle,
    events: mpsc::UnboundedSender<Event>,
    dns: NameService,
    /// Flows that lost their receiver, dropped after the lock is released, since a flow's drop
    /// takes the lock.
    orphans: Vec<TcpFlow>,
    /// Tasks that own a flow, spawned after the lock is released: a runtime that is shutting
    /// down drops a spawned future at once, and a flow's drop takes the lock.
    flow_tasks: Vec<(u64, FlowTask)>,
    /// Where the search for a published connection's local port starts.
    next_local_port: u16,
}

impl Engine {
    fn new(
        config: NetConfig,
        limits: Limits,
        rules: Arc<Rules>,
        egress: Arc<dyn Egress>,
        runtime: Handle,
        events: mpsc::UnboundedSender<Event>,
    ) -> Engine {
        let epoch = Instant::now();
        let mut device = QueueDevice::new(config.mtu);
        let iface_config = Config::new(EthernetAddress(GATEWAY_MAC).into());
        let mut iface = Interface::new(iface_config, &mut device, smoltcp::time::Instant::ZERO);
        iface.update_ip_addrs(|addrs| {
            for cidr in [
                IpCidr::new(IpAddress::Ipv4(config.gateway), PREFIX_LEN),
                IpCidr::new(IpAddress::Ipv4(config.host_alias), 32),
            ] {
                addrs.push(cidr).expect("an interface holds two addresses");
            }
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(config.gateway)
            .expect("an interface holds a default route");
        iface.set_any_ip(true);
        Engine {
            shared: Arc::new(Shared {
                conns: Mutex::new(Connections::default()),
                notify: Notify::new(),
            }),
            iface,
            device,
            arp_set: SocketSet::new(vec![]),
            epoch,
            config,
            limits,
            rules,
            egress,
            runtime,
            events,
            dns: NameService::default(),
            orphans: Vec::new(),
            flow_tasks: Vec::new(),
            next_local_port: FIRST_LOCAL_PORT,
        }
    }

    fn smoltcp_now(&self, now: Instant) -> smoltcp::time::Instant {
        let micros = i64::try_from(now.duration_since(self.epoch).as_micros()).unwrap_or(i64::MAX);
        smoltcp::time::Instant::from_micros(micros)
    }

    async fn run(
        mut self,
        socket: UnixDatagram,
        mut events: mpsc::UnboundedReceiver<Event>,
        mut stopped: watch::Receiver<()>,
    ) {
        // A datagram that fills the buffer was longer than any frame, and is dropped.
        let mut buf = vec![0; self.config.mtu + ETHERNET_HEADER_BYTES + 1];
        loop {
            let deadline = self.next_deadline();
            let mut event = None;
            tokio::select! {
                _ = stopped.changed() => break,
                _ = socket.readable() => {}
                () = self.shared.notify.notified() => {}
                received = events.recv() => event = received,
                () = sleep_until(deadline) => {}
            }
            self.turn(event, &mut events, &socket, &mut buf);
            self.orphans.clear();
            self.spawn_flow_tasks();
            self.send(&socket).await;
        }
        self.shut_down(&socket).await;
    }

    /// One turn of the loop, after the wait: events, frames, and the entries that are due.
    fn turn(
        &mut self,
        event: Option<Event>,
        events: &mut mpsc::UnboundedReceiver<Event>,
        socket: &UnixDatagram,
        buf: &mut [u8],
    ) {
        let now = Instant::now();
        let shared = Arc::clone(&self.shared);
        let mut conns = shared.lock();
        for event in event
            .into_iter()
            .chain(std::iter::from_fn(|| events.try_recv().ok()))
        {
            self.on_event(&mut conns, event, now);
        }
        self.read_frames(&mut conns, socket, buf, now);
        self.service_entries(&mut conns, now);
    }

    /// Spawns the turn's flow tasks, and keeps each one's handle on its entry, so that removing
    /// the entry, or stopping the stack, cancels it.
    fn spawn_flow_tasks(&mut self) {
        if self.flow_tasks.is_empty() {
            return;
        }
        let handles: Vec<(u64, AbortHandle)> = self
            .flow_tasks
            .drain(..)
            .map(|(id, task)| (id, self.runtime.spawn(task).abort_handle()))
            .collect();
        let mut conns = self.shared.lock();
        for (id, handle) in handles {
            match conns.entry(id) {
                Some(entry) => entry.task = Some(handle),
                None => handle.abort(),
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.shared
            .lock()
            .entries
            .values()
            .filter_map(|entry| entry.deadline)
            .min()
    }

    fn read_frames(
        &mut self,
        conns: &mut Connections,
        socket: &UnixDatagram,
        buf: &mut [u8],
        now: Instant,
    ) {
        let mut arp = Vec::new();
        for _ in 0..FRAMES_PER_TURN {
            let Ok(n) = socket.try_recv(buf) else { break };
            if n == buf.len() {
                continue;
            }
            let frame = &buf[..n];
            match classify(frame, &self.config) {
                FrameAction::Drop => {}
                FrameAction::Dns => self.on_query(frame),
                FrameAction::Arp => arp.push(frame.to_vec()),
                FrameAction::Tcp(tuple) => {
                    if let Some(entry) = conns
                        .by_tuple
                        .get(&tuple)
                        .and_then(|id| conns.entries.get_mut(id))
                    {
                        entry.frames.push(frame.to_vec());
                        entry.dirty = true;
                    }
                }
                FrameAction::TcpSyn(tuple) => self.on_syn(conns, tuple, frame, now),
            }
        }
        if !arp.is_empty() {
            self.device.rx.extend(arp);
            let at = self.smoltcp_now(now);
            self.iface.poll(at, &mut self.device, &mut self.arp_set);
            // A connection waiting for the guest's address sends at once instead of after
            // smoltcp's second of neighbor silence.
            for entry in conns.entries.values_mut() {
                entry.dirty = true;
            }
        }
    }

    fn on_query(&mut self, frame: &[u8]) {
        match self
            .dns
            .on_query(frame, &self.config, &self.rules, self.egress.as_ref())
        {
            QueryAction::Nothing => {}
            QueryAction::Reply(reply) => self.device.tx.push_back(reply),
            QueryAction::Lookup(name) => {
                let egress = Arc::clone(&self.egress);
                let events = self.events.clone();
                self.runtime.spawn(async move {
                    // Absolute, so the host's resolver never tries a name of its search list.
                    let result = lookup(egress.as_ref(), &format!("{name}.")).await;
                    // The stack may have stopped; the answer then goes nowhere.
                    let _ = events.send(Event::Resolved { name, result });
                });
            }
        }
    }

    fn on_syn(&mut self, conns: &mut Connections, tuple: Tuple, frame: &[u8], now: Instant) {
        if let Some(entry) = conns
            .by_tuple
            .get(&tuple)
            .and_then(|id| conns.entries.get_mut(id))
            && entry.socket().state() != State::Closed
        {
            entry.frames.push(frame.to_vec());
            entry.dirty = true;
            return;
        }
        let pending = conns
            .entries
            .values()
            .filter(|entry| !matches!(entry.phase, Phase::Relayed | Phase::Connecting))
            .count();
        if conns.entries.len() >= self.limits.connections || pending >= self.limits.pending {
            return;
        }
        let mut socket = new_socket();
        socket.pause_synack(true);
        let endpoint = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(*tuple.remote.ip())),
            port: tuple.remote.port(),
        };
        if socket.listen(endpoint).is_err() {
            return;
        }
        let id = Self::insert(conns, tuple, socket, Phase::Deciding, vec![frame.to_vec()]);
        let state = self.poll_entry(conns, id, now);
        if state == State::SynReceived {
            self.decide(conns, id, tuple, now);
        } else {
            self.remove(conns, id);
        }
    }

    /// Adds an entry with its socket alone in a set of its own.
    fn insert(
        conns: &mut Connections,
        tuple: Tuple,
        socket: tcp::Socket<'static>,
        phase: Phase,
        frames: Vec<Vec<u8>>,
    ) -> u64 {
        let mut set = SocketSet::new(vec![]);
        let handle = set.add(socket);
        let id = conns.next_id;
        conns.next_id += 1;
        conns.by_tuple.insert(tuple, id);
        conns.entries.insert(
            id,
            Entry {
                tuple,
                set,
                handle,
                phase,
                frames,
                dirty: true,
                deadline: None,
                released_at: None,
                task: None,
                upstream: None,
                read_waker: None,
                write_waker: None,
                flow_dropped: false,
                connect_reply: None,
                read_name: None,
                pinned: None,
            },
        );
        id
    }

    /// Judges a connection whose SYN the socket took: a refusal resets it in this turn.
    fn decide(&mut self, conns: &mut Connections, id: u64, tuple: Tuple, now: Instant) {
        match admit(
            &self.rules,
            &self.dns.names,
            &self.config,
            tuple.remote,
            now.into_std(),
        ) {
            Admission::Refuse(refusal) => {
                self.egress.refused(&refusal);
                self.abort_entry(conns, id, now);
            }
            Admission::Allow(target) => {
                let Some(entry) = conns.entry(id) else { return };
                if let Some(name) = &target.name {
                    self.dns.names.pin(name, target.addr);
                    entry.pinned = Some((name.clone(), target.addr));
                }
                if target.port == TLS_PORT || self.egress.decrypts_port(target.port) {
                    // The client speaks only after the handshake: complete it, then read the
                    // name before anything goes upstream.
                    entry.read_name = Some(target);
                    release(entry, now);
                } else {
                    self.dial(conns, id, target);
                }
            }
        }
    }

    /// Opens a published connection from the gateway to the guest's port; its entry counts toward
    /// the connection limit.
    fn connect(
        &mut self,
        conns: &mut Connections,
        guest_port: u16,
        reply: oneshot::Sender<io::Result<TcpFlow>>,
        now: Instant,
    ) {
        let guest = SocketAddrV4::new(self.config.guest, guest_port);
        let gateway = self.config.gateway;
        // The next free local port, from where the last search ended, around to the first.
        let free = (conns.entries.len() < self.limits.connections)
            .then(|| {
                (self.next_local_port..=u16::MAX)
                    .chain(FIRST_LOCAL_PORT..self.next_local_port)
                    .map(|port| Tuple {
                        guest,
                        remote: SocketAddrV4::new(gateway, port),
                    })
                    .find(|tuple| !conns.by_tuple.contains_key(tuple))
            })
            .flatten();
        let Some(tuple) = free else {
            // The accept task may have ended; the host connection went with it.
            let _ = reply.send(Err(io::ErrorKind::ConnectionRefused.into()));
            return;
        };
        self.next_local_port = tuple
            .remote
            .port()
            .checked_add(1)
            .unwrap_or(FIRST_LOCAL_PORT);
        let mut socket = new_socket();
        let local = (IpAddress::Ipv4(self.config.gateway), tuple.remote.port());
        if socket
            .connect(
                self.iface.context(),
                (IpAddress::Ipv4(self.config.guest), guest_port),
                local,
            )
            .is_err()
        {
            let _ = reply.send(Err(io::ErrorKind::ConnectionRefused.into()));
            return;
        }
        let id = Self::insert(conns, tuple, socket, Phase::Connecting, Vec::new());
        if let Some(entry) = conns.entry(id) {
            entry.connect_reply = Some(reply);
            entry.released_at = Some(now);
        }
        self.poll_entry(conns, id, now);
    }

    /// Opens the upstream connection; the SYN-ACK stays paused until it is open.
    fn dial(&mut self, conns: &mut Connections, id: u64, target: Target) {
        let Some(entry) = conns.entry(id) else { return };
        entry.phase = Phase::Dialing;
        let egress = Arc::clone(&self.egress);
        let events = self.events.clone();
        let task = self.runtime.spawn(async move {
            let result = egress.dial(&target).await;
            // The stack may have stopped; the connection then goes with it.
            let _ = events.send(Event::Dialed { id, result });
        });
        entry.task = Some(task.abort_handle());
    }

    fn on_event(&mut self, conns: &mut Connections, event: Event, now: Instant) {
        match event {
            Event::Connect { guest_port, reply } => self.connect(conns, guest_port, reply, now),
            Event::Dialed { id, result } => {
                let Some(entry) = conns.entry(id) else { return };
                if entry.phase != Phase::Dialing {
                    return;
                }
                entry.task = None;
                match result {
                    Ok(upstream) => {
                        entry.upstream = Some(upstream);
                        release(entry, now);
                    }
                    Err(_) => self.abort_entry(conns, id, now),
                }
            }
            Event::NameRead {
                id,
                hello,
                target,
                reply,
            } => {
                let Some(entry) = conns.entry(id) else { return };
                entry.phase = Phase::Relayed;
                let judged = judge_name(
                    hello,
                    &target,
                    &self.rules,
                    &self.dns.names,
                    &self.config,
                    now.into_std(),
                );
                let decision = match judged {
                    Err(refusal) => {
                        self.egress.refused(&refusal);
                        NameDecision::Refuse
                    }
                    Ok((named, _)) if self.egress.intercept(&named) => NameDecision::Serve(named),
                    Ok((_, dial)) => NameDecision::Dial(dial),
                };
                // The flow's task may have ended; the flow then went with it.
                let _ = reply.send(decision);
            }
            Event::Resolved { name, result } => {
                let replies = self
                    .dns
                    .on_resolved(&name, result, &self.config, now.into_std());
                self.device.tx.extend(replies);
            }
        }
    }

    fn service_entries(&mut self, conns: &mut Connections, now: Instant) {
        let due: Vec<u64> = conns
            .entries
            .iter()
            .filter(|(_, entry)| entry.dirty || entry.deadline.is_some_and(|at| at <= now))
            .map(|(&id, _)| id)
            .collect();
        for id in due {
            self.service(conns, id, now);
        }
    }

    fn service(&mut self, conns: &mut Connections, id: u64, now: Instant) {
        let state = self.poll_entry(conns, id, now);
        let Some(entry) = conns.entry(id) else { return };
        match entry.phase {
            Phase::Deciding | Phase::Dialing => {
                if matches!(state, State::Closed | State::Listen) {
                    self.remove(conns, id);
                }
            }
            Phase::Released => match state {
                State::Closed | State::Listen => self.remove(conns, id),
                State::SynReceived => {
                    if entry
                        .released_at
                        .is_some_and(|at| now >= at + self.limits.handshake)
                    {
                        self.abort_entry(conns, id, now);
                    }
                }
                _ => self.relay(conns, id),
            },
            Phase::Connecting => match state {
                State::Established | State::CloseWait => {
                    entry.phase = Phase::Relayed;
                    let flow = TcpFlow::new(Arc::clone(&self.shared), id, entry.tuple);
                    if let Some(Err(flow)) =
                        entry.connect_reply.take().map(|reply| reply.send(Ok(flow)))
                    {
                        self.orphans.extend(flow.ok());
                    }
                }
                State::SynSent
                    if entry
                        .released_at
                        .is_some_and(|at| now < at + self.limits.handshake) => {}
                _ => {
                    if let Some(reply) = entry.connect_reply.take() {
                        // The accept task may have ended; the host connection went with it.
                        let _ = reply.send(Err(io::ErrorKind::ConnectionRefused.into()));
                    }
                    self.abort_entry(conns, id, now);
                }
            },
            Phase::Naming | Phase::Relayed => {
                entry.wake();
                if state == State::Closed && entry.flow_dropped {
                    self.remove(conns, id);
                }
            }
        }
    }

    /// Hands an established connection to its relay, or to the task that reads its name.
    fn relay(&mut self, conns: &mut Connections, id: u64) {
        let Some(entry) = conns.entry(id) else { return };
        if let Some(target) = entry.read_name.take() {
            entry.phase = Phase::Naming;
            let flow = TcpFlow::new(Arc::clone(&self.shared), id, entry.tuple);
            let task = read_name(
                flow,
                id,
                target,
                Arc::clone(&self.egress),
                self.events.clone(),
            );
            self.flow_tasks.push((id, Box::pin(task)));
            return;
        }
        let Some(mut upstream) = entry.upstream.take() else {
            return;
        };
        entry.phase = Phase::Relayed;
        let mut flow = TcpFlow::new(Arc::clone(&self.shared), id, entry.tuple);
        let task = async move {
            // Either side that failed is dropped with the other; the flow then resets.
            let _ = tokio::io::copy_bidirectional(&mut flow, &mut upstream).await;
        };
        self.flow_tasks.push((id, Box::pin(task)));
    }

    /// Polls one entry with its queued frames, and returns its socket's state after.
    fn poll_entry(&mut self, conns: &mut Connections, id: u64, now: Instant) -> State {
        let at = self.smoltcp_now(now);
        let Some(entry) = conns.entry(id) else {
            return State::Closed;
        };
        self.device.rx.extend(entry.frames.drain(..));
        // An aborted socket that still knows its peer owes it a reset, which goes out past the
        // turn's budget: the entry may be removed after this poll, and nothing would send it.
        let socket = entry.socket();
        if socket.state() == State::Closed && socket.remote_endpoint().is_some() {
            self.device.limit = usize::MAX;
        }
        self.iface.poll(at, &mut self.device, &mut entry.set);
        self.device.limit = TX_FRAME_BUDGET;
        entry.dirty = false;
        let state = entry.socket().state();
        // A paused SYN-ACK asks to be polled at once forever; it waits for an event instead.
        let paused = matches!(entry.phase, Phase::Deciding | Phase::Dialing);
        let poll_at = (!paused)
            .then(|| self.iface.poll_delay(at, &entry.set))
            .flatten()
            .map(|delay| now + Duration::from_micros(delay.total_micros()));
        let handshake = matches!(entry.phase, Phase::Released | Phase::Connecting)
            .then_some(entry.released_at)
            .flatten()
            .map(|at| at + self.limits.handshake);
        entry.deadline = [poll_at, handshake].into_iter().flatten().min();
        state
    }

    /// Resets a connection and removes it: abort, one more poll so that the reset is queued,
    /// then removal.
    fn abort_entry(&mut self, conns: &mut Connections, id: u64, now: Instant) {
        let Some(entry) = conns.entry(id) else { return };
        entry.socket().abort();
        self.poll_entry(conns, id, now);
        self.remove(conns, id);
    }

    /// Removes an entry, releases its pin, cancels its task, and wakes its flow, which then finds
    /// it gone.
    fn remove(&mut self, conns: &mut Connections, id: u64) {
        let Some(mut entry) = conns.entries.remove(&id) else {
            return;
        };
        if conns.by_tuple.get(&entry.tuple) == Some(&id) {
            conns.by_tuple.remove(&entry.tuple);
        }
        if let Some((name, addr)) = entry.pinned.take() {
            self.dns.names.unpin(&name, addr);
        }
        if let Some(task) = entry.task.take() {
            task.abort();
        }
        entry.wake();
    }

    async fn send(&mut self, socket: &UnixDatagram) {
        send_frames(socket, &mut self.device.tx).await;
        // A turn of resets or answers can grow the queue past the budget; its room goes back.
        self.device.tx.shrink_to(TX_FRAME_BUDGET);
    }

    async fn shut_down(&mut self, socket: &UnixDatagram) {
        self.abort_all();
        self.send(socket).await;
    }

    fn abort_all(&mut self) {
        let now = Instant::now();
        let shared = Arc::clone(&self.shared);
        let mut conns = shared.lock();
        let ids: Vec<u64> = conns.entries.keys().copied().collect();
        for id in ids {
            self.abort_entry(&mut conns, id, now);
        }
    }
}

/// A socket with the stack's buffers, Nagle off, and no delayed ACK.
fn new_socket() -> tcp::Socket<'static> {
    let mut socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER_BYTES]),
        tcp::SocketBuffer::new(vec![0; SOCKET_BUFFER_BYTES]),
    );
    socket.set_nagle_enabled(false);
    socket.set_ack_delay(None);
    socket
}

/// Sends the SYN-ACK the entry held.
fn release(entry: &mut Entry, now: Instant) {
    entry.socket().pause_synack(false);
    entry.phase = Phase::Released;
    entry.released_at = Some(now);
    entry.dirty = true;
}

/// Reads the server name from an established flow, has the stack judge it, and carries out the
/// decision.
async fn read_name(
    mut flow: TcpFlow,
    id: u64,
    target: Target,
    egress: Arc<dyn Egress>,
    events: mpsc::UnboundedSender<Event>,
) {
    let (hello, bytes) = read_client_hello(&mut flow).await;
    flow.replay(bytes);
    let (reply, decision) = oneshot::channel();
    if events
        .send(Event::NameRead {
            id,
            hello,
            target,
            reply,
        })
        .is_err()
    {
        return;
    }
    if let Ok(decision) = decision.await {
        sni::finish(flow, decision, egress.as_ref()).await;
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
