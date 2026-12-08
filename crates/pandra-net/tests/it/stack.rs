//! The stack end to end, between the test guest and in-process listeners.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::task::Poll;
use std::time::Duration;

use pandra_net::Limits;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::common::{
    Checksums, Net, RawNet, ScriptedEgress, client_hello, dns_query_frame, echo_listener,
    lossy_link, read_exactly, small_buffer_listener, wait_until,
};
use pandra_net::{Refusal, RefusalReason, Rules, Scope, Target};
use pandra_test_support::DnsAnswer;

const REMOTE: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);
/// A SYN the stack answers gets its SYN-ACK within milliseconds; this long without one shows
/// that the stack dropped it.
const DROPPED_WITHIN: Duration = Duration::from_millis(300);

fn remote(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(REMOTE, port)
}

#[tokio::test]
async fn a_connection_is_relayed_with_a_half_close_each_way() {
    let net = Net::start(Limits::default());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    net.egress
        .map(remote(80), listener.local_addr().expect("its address"));

    let mut guest = net.guest.connect(remote(80)).await.expect("relayed");
    let (mut upstream, _) = listener.accept().await.expect("the dial arrives");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut upstream, 4).await, b"ping");
    upstream.write_all(b"pong").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"pong");

    guest.shutdown().await.expect("FIN");
    let mut rest = Vec::new();
    upstream
        .read_to_end(&mut rest)
        .await
        .expect("end of input upstream");
    assert_eq!(rest, b"");
    upstream
        .write_all(b"after")
        .await
        .expect("the other way stays open");
    assert_eq!(read_exactly(&mut guest, 5).await, b"after");
    drop(upstream);
    let mut rest = Vec::new();
    guest
        .read_to_end(&mut rest)
        .await
        .expect("end of input in the guest");
    assert_eq!(rest, b"");
    assert_eq!(net.egress.dialed().len(), 1);
}

/// Writes until a write is pending, and returns how much was written.
async fn write_until_pending<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> usize {
    let mut written = 0;
    std::future::poll_fn(|cx| {
        loop {
            match Pin::new(&mut *writer).poll_write(cx, &data[written..]) {
                Poll::Ready(Ok(n)) if n > 0 && written + n < data.len() => written += n,
                Poll::Ready(result) => {
                    panic!("the window never closed: {result:?} after {written}")
                }
                Poll::Pending => return Poll::Ready(()),
            }
        }
    })
    .await;
    written
}

async fn transfer<W, R>(writer: &mut W, reader: &mut R, data: &[u8])
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    let written = write_until_pending(writer, data).await;
    assert!(written < data.len(), "the writer stalled with nothing read");
    let mut received = vec![0; data.len()];
    let (write, read) = tokio::join!(
        async {
            writer
                .write_all(&data[written..])
                .await
                .expect("the rest is written");
            writer.flush().await.expect("flushed");
        },
        reader.read_exact(&mut received),
    );
    let ((), read) = (write, read);
    read.expect("every byte arrives");
    assert!(received == data, "the bytes received are the bytes sent");
}

#[tokio::test]
async fn a_full_window_stalls_the_writer_until_the_reader_reads() {
    let net = Net::start(Limits::default());
    // Small kernel buffers on the upstream side, which would otherwise hold the whole transfer.
    let listener = small_buffer_listener();
    net.egress
        .map(remote(80), listener.local_addr().expect("its address"));
    let mut guest = net.guest.connect(remote(80)).await.expect("relayed");
    let (mut upstream, _) = listener.accept().await.expect("the dial arrives");
    let data: Vec<u8> = (0..1024 * 1024u32)
        .map(|i| u8::try_from(i % 251).expect("below 251"))
        .collect();

    transfer(&mut guest, &mut upstream, &data).await;
    transfer(&mut upstream, &mut guest, &data).await;
}

#[tokio::test]
async fn an_unreachable_upstream_is_a_reset() {
    let net = Net::start(Limits::default());
    let error = net
        .guest
        .connect(remote(81))
        .await
        .expect_err("nothing listens");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    assert_eq!(net.egress.dialed().len(), 1);
    assert!(
        net.egress.refusals().is_empty(),
        "an unreachable upstream is not a refusal"
    );
}

#[tokio::test]
async fn a_syn_past_the_connection_limit_is_dropped() {
    let net = Net::start(Limits {
        connections: 8,
        ..Limits::default()
    });
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);
    let mut open = Vec::new();
    for _ in 0..8 {
        open.push(
            net.guest
                .connect(remote(80))
                .await
                .expect("within the limit"),
        );
    }
    let error = net
        .guest
        .connect_within(remote(80), DROPPED_WITHIN)
        .await
        .expect_err("past the limit");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);

    let mut closed = open.pop().expect("eight connections");
    closed.shutdown().await.expect("FIN");
    let mut rest = Vec::new();
    closed
        .read_to_end(&mut rest)
        .await
        .expect("the echo closes too");
    drop(closed);
    let mut again = net
        .guest
        .connect(remote(80))
        .await
        .expect("a place came free");
    again.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut again, 4).await, b"ping");
}

#[tokio::test]
async fn a_syn_past_the_pending_limit_is_dropped() {
    let hold = Arc::new(Semaphore::new(0));
    let egress = ScriptedEgress {
        hold_dials: Some(Arc::clone(&hold)),
        ..ScriptedEgress::default()
    };
    let net = Net::with(
        Limits {
            pending: 4,
            ..Limits::default()
        },
        Rules::new(Scope::AllPublic, vec![]),
        egress,
    );
    // Raw SYNs, which the guest does not retransmit or give up on while their dials wait.
    for port in 41001..=41004 {
        net.guest.send_raw(raw_syn(port, Checksum::Right));
    }
    let egress = Arc::clone(&net.egress);
    wait_until("four dials", || {
        egress.dials_waiting.load(Ordering::SeqCst) == 4
    })
    .await;
    let error = net
        .guest
        .connect_within(remote(80), DROPPED_WITHIN)
        .await
        .expect_err("past the limit");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        net.egress.dialed().len(),
        4,
        "the fifth SYN never reached a decision"
    );
    hold.add_permits(4);
}

#[tokio::test]
async fn udp_other_than_dns_at_the_gateway_gets_no_reply() {
    let net = Net::start(Limits::default());
    let ntp = SocketAddrV4::new(Ipv4Addr::new(192, 168, 127, 1), 123);
    let dns_elsewhere = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53);
    assert_eq!(net.guest.udp_send(ntp, b"x").await, None);
    assert_eq!(net.guest.udp_send(dns_elsewhere, b"x").await, None);
}

#[tokio::test]
async fn dropping_the_stack_resets_its_connections() {
    let mut net = Net::start(Limits::default());
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);
    let mut guest = net.guest.connect(remote(80)).await.expect("relayed");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"ping");

    drop(net.stack.take());
    let mut buf = [0; 1];
    let error = guest.read(&mut buf).await.expect_err("reset");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
}

/// The one's complement sum of 16-bit words, folded.
fn checksum(words: &[u8]) -> u16 {
    let sum: u32 = words
        .chunks(2)
        .map(|w| u32::from(u16::from_be_bytes([w[0], w[1]])))
        .sum();
    let sum = (sum & 0xffff) + (sum >> 16);
    !u16::try_from((sum & 0xffff) + (sum >> 16)).expect("folded twice")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Checksum {
    Right,
    Wrong,
}

/// A SYN from the guest's `port` to `remote(80)`, whose TCP checksum is right or off by one.
fn raw_syn(port: u16, tcp_checksum: Checksum) -> Vec<u8> {
    let mut frame = vec![0xff; 6];
    frame.extend_from_slice(&[0x02, 0, 0, 0, 0, 0x02, 0x08, 0x00]);
    let mut ip = vec![0x45, 0, 0, 40, 0, 1, 0x40, 0, 64, 6, 0, 0];
    ip.extend_from_slice(&[192, 168, 127, 2]);
    ip.extend_from_slice(&REMOTE.octets());
    let ip_sum = checksum(&ip);
    ip[10..12].copy_from_slice(&ip_sum.to_be_bytes());
    let mut tcp = port.to_be_bytes().to_vec();
    tcp.extend_from_slice(&80u16.to_be_bytes());
    tcp.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 0, 0x50, 0x02, 0xff, 0xff, 0, 0, 0, 0]);
    let mut pseudo = ip[12..20].to_vec();
    pseudo.extend_from_slice(&[0, 6, 0, 20]);
    pseudo.extend_from_slice(&tcp);
    let tcp_sum = checksum(&pseudo).wrapping_add(u16::from(tcp_checksum == Checksum::Wrong));
    tcp[16..18].copy_from_slice(&tcp_sum.to_be_bytes());
    frame.extend_from_slice(&ip);
    frame.extend_from_slice(&tcp);
    frame
}

#[tokio::test]
async fn a_syn_with_a_bad_checksum_opens_nothing() {
    let net = Net::start(Limits::default());
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);
    net.guest.send_raw(raw_syn(40998, Checksum::Wrong));
    net.guest.send_raw(raw_syn(40999, Checksum::Wrong));
    let mut guest = net
        .guest
        .connect_from(40999, remote(80))
        .await
        .expect("relayed");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"ping");
    assert_eq!(net.egress.dialed().len(), 1, "no bad SYN was dialed");
}

#[tokio::test]
async fn a_lost_segment_is_retransmitted_while_another_connection_streams() {
    let port = Arc::new(AtomicU16::new(0));
    let (stack_end, guest_end) = lossy_link(Arc::clone(&port));
    let net = Net::over(
        Limits::default(),
        Rules::new(Scope::AllPublic, vec![]),
        ScriptedEgress::default(),
        stack_end,
        guest_end,
    );
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);
    let streamer = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    net.egress
        .map(remote(81), streamer.local_addr().expect("its address"));

    let mut b = net.guest.connect(remote(81)).await.expect("relayed");
    let (mut upstream_b, _) = streamer.accept().await.expect("the dial arrives");
    let chunk = vec![7; 16 * 1024];
    let streaming =
        tokio::spawn(async move { while upstream_b.write_all(&chunk).await.is_ok() {} });
    let draining = tokio::spawn(async move {
        let mut sink = vec![0; 64 * 1024];
        while matches!(b.read(&mut sink).await, Ok(n) if n > 0) {}
    });

    let mut a = net.guest.connect(remote(80)).await.expect("relayed");
    port.store(a.local_port(), Ordering::SeqCst);
    a.write_all(b"ping").await.expect("written");
    let echoed = tokio::time::timeout(Duration::from_secs(3), read_exactly(&mut a, 4)).await;
    assert_eq!(echoed.expect("retransmitted within 3 s"), b"ping");
    streaming.abort();
    draining.abort();
}

fn listed(destinations: &[&str]) -> Rules {
    Rules::new(
        Scope::Listed,
        destinations
            .iter()
            .map(|d| d.parse().expect("a destination"))
            .collect(),
    )
}

#[tokio::test]
async fn a_resolved_name_is_relayed_with_its_name() {
    let egress = ScriptedEgress::default();
    egress.answer("example.com", &[REMOTE]);
    let net = Net::with(Limits::default(), listed(&["example.com:80"]), egress);
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);

    assert_eq!(
        net.guest.resolve("example.com").await,
        DnsAnswer::Addresses(vec![REMOTE])
    );
    let mut guest = net.guest.connect(remote(80)).await.expect("relayed");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"ping");
    assert_eq!(
        net.egress.dialed(),
        vec![Target {
            name: Some("example.com".to_owned()),
            addr: REMOTE,
            port: 80
        }]
    );
}

#[tokio::test]
async fn an_address_never_resolved_is_refused_each_time_until_a_rule_allows_it() {
    let net = Net::with(
        Limits::default(),
        listed(&["example.com:80"]),
        ScriptedEgress::default(),
    );
    let unresolved = SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 80);
    let echo = echo_listener().await;
    net.egress.map(unresolved, echo);
    let refusal = Refusal {
        host: "1.1.1.1".to_owned(),
        port: Some(80),
        reason: RefusalReason::NotResolved,
    };

    for round in 1..=2 {
        let error = net.guest.connect(unresolved).await.expect_err("refused");
        assert_eq!(
            error.kind(),
            io::ErrorKind::ConnectionRefused,
            "round {round}"
        );
        assert_eq!(
            net.egress.refusals(),
            vec![refusal.clone(); round],
            "round {round}"
        );
    }
    assert_eq!(net.egress.dialed(), vec![], "a refusal dials nothing");

    net.rules
        .allow("1.1.1.1:80".parse().expect("a destination"));
    let mut guest = net.guest.connect(unresolved).await.expect("allowed now");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"ping");
}

// Linux's epoll refuses a regular file; macOS's kqueue takes one.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_device_that_cannot_be_registered_is_an_error_from_async_code() {
    let dir = pandra_test_support::TempDir::new();
    let file = std::fs::File::create(dir.path().join("not-a-socket")).expect("a file");
    let egress: Arc<dyn pandra_net::Egress> = Arc::new(ScriptedEgress::default());
    let started = pandra_net::Stack::start(
        file.into(),
        pandra_net::NetConfig::default(),
        Limits::default(),
        Arc::new(Rules::new(Scope::AllPublic, vec![])),
        egress,
        tokio::runtime::Handle::current(),
    );
    let error = started.expect_err("epoll refuses a regular file");
    assert_eq!(error.raw_os_error(), Some(1), "EPERM: {error}");
}

#[tokio::test]
async fn dropping_the_stack_cancels_a_dial_its_flow_waits_for() {
    let egress = ScriptedEgress {
        hold_dials: Some(Arc::new(Semaphore::new(0))),
        ..ScriptedEgress::default()
    };
    let mut net = Net::with(
        Limits::default(),
        Rules::new(Scope::AllPublic, vec![]),
        egress,
    );
    // On port 443 the flow's own task reads the server name and then dials.
    let mut guest = net
        .guest
        .connect(remote(443))
        .await
        .expect("the handshake completes");
    guest
        .write_all(&client_hello(Some("example.com")))
        .await
        .expect("written");
    let held = Arc::clone(&net.egress.dials_held);
    wait_until("the dial", || held.load(Ordering::SeqCst) == 1).await;

    drop(net.stack.take());
    wait_until("the dial dropped", || held.load(Ordering::SeqCst) == 0).await;
}

#[tokio::test]
async fn a_flow_spawned_on_a_runtime_that_stopped_does_not_stop_the_stack() {
    let stopped = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("a runtime");
    let handle = stopped.handle().clone();
    stopped.shutdown_background();
    let (stack_end, guest_end) = pandra_test_support::socket_pair().expect("a socket pair");
    let net = Net::on(
        handle,
        Limits::default(),
        listed(&["93.184.216.34:443"]),
        ScriptedEgress::default(),
        stack_end,
        guest_end,
    );
    // Port 443 hands the established flow to a task, which the stopped runtime drops at once.
    let _guest = net.guest.connect(remote(443)).await;
    assert_eq!(
        net.guest.resolve("forbidden.test").await,
        DnsAnswer::NoSuchName,
        "the stack still answers"
    );
}

#[tokio::test]
async fn a_guest_that_stops_reading_does_not_stop_the_stack() {
    let net = Arc::new(RawNet::start(
        Limits::default(),
        listed(&[]),
        ScriptedEgress::default(),
    ));
    // Each query is refused and answered; the guest end never reads the answers.
    let sender = Arc::clone(&net);
    let sending = tokio::spawn(async move {
        for port in 40000..41000 {
            let frame = dns_query_frame(port, "forbidden.test", 1, Checksums::Right);
            // macOS answers ENOBUFS while the stack's own receive buffer is full.
            while let Err(error) = sender.guest.send(&frame).await {
                let full =
                    rustix::io::Errno::from_io_error(&error) == Some(rustix::io::Errno::NOBUFS);
                assert!(full, "query {port}: {error}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    });
    let egress = Arc::clone(&net.egress);
    wait_until("1,000 refusals", || egress.refusals().len() == 1000).await;
    sending.await.expect("every query was sent");
}

#[tokio::test]
async fn a_released_syn_ack_the_guest_never_acknowledges_is_reset_at_its_deadline() {
    assert_eq!(
        Limits::default().handshake,
        Duration::from_secs(10),
        "the default deadline"
    );
    let limits = Limits {
        handshake: Duration::from_millis(300),
        ..Limits::default()
    };
    let net = RawNet::start(
        limits,
        Rules::new(Scope::AllPublic, vec![]),
        ScriptedEgress::default(),
    );
    let echo = echo_listener().await;
    net.egress.map(remote(80), echo);
    net.introduce().await;

    // Taken before the SYN, so before the stack starts its deadline.
    let sent = std::time::Instant::now();
    net.guest
        .send(&raw_syn(41001, Checksum::Right))
        .await
        .expect("sent");
    assert_eq!(
        net.tcp_flags_to(41001).await,
        0x12,
        "the SYN-ACK once dialed"
    );
    loop {
        let flags = net.tcp_flags_to(41001).await;
        if flags & 0x04 != 0 {
            break;
        }
        assert_eq!(flags, 0x12, "only the SYN-ACK again before the reset");
    }
    assert!(
        sent.elapsed() >= Duration::from_millis(300),
        "not before the deadline"
    );
}
