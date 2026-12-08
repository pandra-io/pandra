//! Published guest ports: host connections carried into the guest through the stack.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use std::net::{Ipv4Addr, SocketAddrV4};

use pandra_net::{Limits, Rules, Scope, Stack};
use pandra_test_support::GuestNet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::{Net, RawNet, ScriptedEgress, echo_listener, read_exactly};

/// Publishes `guest_port` on a loopback listener the test bound, and returns its address.
fn publish(net: &Net, guest_port: u16) -> SocketAddr {
    publish_on(net.stack.as_ref().expect("running"), guest_port)
}

fn publish_on(stack: &Stack, guest_port: u16) -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
    let addr = listener.local_addr().expect("its address");
    stack
        .publish_listener(listener, guest_port)
        .expect("published");
    addr
}

/// Connects to `addr` and checks one echo.
async fn echoing(addr: SocketAddr) -> TcpStream {
    let mut host = TcpStream::connect(addr).await.expect("connected");
    host.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut host, 4).await, b"ping", "echoed");
    host
}

/// A guest server on `port` that echoes each connection until its end of input.
fn echo_in_guest(guest: &GuestNet, port: u16) {
    let listener = guest.listen(port);
    tokio::spawn(async move {
        loop {
            let mut stream = listener.accept().await;
            tokio::spawn(async move {
                let mut buf = [0; 1024];
                loop {
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
}

/// Expects the host side to end at once: end of input or a reset, well within 3 seconds.
async fn expect_closed(stream: &mut TcpStream) {
    let mut buf = [0; 1];
    let read = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf)).await;
    match read.expect("the connection ended") {
        Ok(0) => {}
        Ok(n) => panic!("{n} bytes from a connection that should have closed"),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset, "a reset"),
    }
}

#[tokio::test]
async fn a_host_connection_reaches_the_guests_listener() {
    let net = Net::start(Limits::default());
    echo_in_guest(&net.guest, 3000);
    let addr = publish(&net, 3000);

    let mut host = TcpStream::connect(addr).await.expect("connected");
    host.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut host, 4).await, b"ping");
    host.shutdown().await.expect("FIN");
    let mut rest = Vec::new();
    host.read_to_end(&mut rest)
        .await
        .expect("the guest's server closes after our FIN");
    assert_eq!(rest, b"");
}

#[tokio::test]
async fn a_port_nobody_listens_on_closes_the_host_connection() {
    let net = Net::start(Limits::default());
    let addr = publish(&net, 3001);
    let mut host = TcpStream::connect(addr).await.expect("accepted");
    expect_closed(&mut host).await;
}

#[tokio::test]
async fn dropping_the_stack_closes_its_listeners() {
    let mut net = Net::start(Limits::default());
    let addr = publish(&net, 3000);
    drop(net.stack.take());
    // The accept task sees the stop on its next turn; until then the kernel still accepts.
    let mut refused = None;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if let Err(error) = TcpStream::connect(addr).await {
            refused = Some(error.kind());
            break;
        }
    }
    assert_eq!(refused, Some(io::ErrorKind::ConnectionRefused));
}

#[tokio::test]
async fn the_published_limit_counts_every_port() {
    let net = Net::start(Limits {
        published: 2,
        ..Limits::default()
    });
    echo_in_guest(&net.guest, 3000);
    echo_in_guest(&net.guest, 3001);
    let first = publish(&net, 3000);
    let second = publish(&net, 3001);
    let mut open = vec![echoing(first).await, echoing(second).await];

    for addr in [first, second] {
        let mut past = TcpStream::connect(addr)
            .await
            .expect("accepted by the kernel");
        expect_closed(&mut past).await;
    }
    for host in &mut open {
        host.write_all(b"again").await.expect("written");
        assert_eq!(read_exactly(host, 5).await, b"again", "the two still echo");
    }
}

#[tokio::test]
async fn a_published_connection_past_the_connection_limit_is_closed() {
    let net = Net::start(Limits {
        connections: 2,
        ..Limits::default()
    });
    let remote = SocketAddrV4::new(Ipv4Addr::new(93, 184, 216, 34), 80);
    net.egress.map(remote, echo_listener().await);
    let mut guests = Vec::new();
    for _ in 0..2 {
        guests.push(net.guest.connect(remote).await.expect("within the limit"));
    }
    echo_in_guest(&net.guest, 3000);
    let addr = publish(&net, 3000);

    let mut host = TcpStream::connect(addr)
        .await
        .expect("accepted by the kernel");
    expect_closed(&mut host).await;
    for guest in &mut guests {
        guest.write_all(b"ping").await.expect("written");
        assert_eq!(
            read_exactly(guest, 4).await,
            b"ping",
            "the guest's own still work"
        );
    }
}

#[tokio::test]
async fn a_guest_that_never_answers_a_published_connection_closes_it_at_its_deadline() {
    let limits = Limits {
        handshake: Duration::from_millis(300),
        ..Limits::default()
    };
    let net = RawNet::start(
        limits,
        Rules::new(Scope::Listed, vec![]),
        ScriptedEgress::default(),
    );
    net.introduce().await;
    let addr = publish_on(&net.stack, 3000);

    // Taken before the connection, so before the stack starts its deadline.
    let connected = std::time::Instant::now();
    let mut host = TcpStream::connect(addr).await.expect("accepted");
    assert_eq!(
        net.tcp_flags_to(3000).await,
        0x02,
        "the gateway's SYN to the guest"
    );
    expect_closed(&mut host).await;
    assert!(
        connected.elapsed() >= Duration::from_millis(300),
        "not before the deadline"
    );
}
