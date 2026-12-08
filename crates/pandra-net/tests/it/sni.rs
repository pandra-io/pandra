//! The TLS server name decides a connection on port 443 and on a port Pandra decrypts.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use pandra_net::{Limits, Refusal, RefusalReason, Rules, Scope, Target};
use pandra_test_support::{DnsAnswer, GuestStream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::common::{Net, ScriptedEgress, client_hello, echo_listener, read_exactly, wait_until};

const SHARED: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);
const ALIAS: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 254);

fn rules(scope: Scope, destinations: &[&str]) -> Rules {
    Rules::new(
        scope,
        destinations
            .iter()
            .map(|d| d.parse().expect("a destination"))
            .collect(),
    )
}

/// The stack with `allowed.test` and `forbidden.test` both scripted to one address.
async fn net(scope: Scope, destinations: &[&str], egress: ScriptedEgress) -> Net {
    egress.answer("allowed.test", &[SHARED]);
    egress.answer("forbidden.test", &[SHARED]);
    let net = Net::with(Limits::default(), rules(scope, destinations), egress);
    assert_eq!(
        net.guest.resolve("allowed.test").await,
        DnsAnswer::Addresses(vec![SHARED]),
        "the guest resolved allowed.test"
    );
    net
}

fn at(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(SHARED, port)
}

fn refusal(host: &str, port: u16, reason: RefusalReason) -> Refusal {
    Refusal {
        host: host.to_owned(),
        port: Some(port),
        reason,
    }
}

/// Sends `bytes` and expects the connection reset with nothing dialed.
async fn expect_reset(net: &Net, to: SocketAddrV4, bytes: &[u8]) {
    let mut guest = net
        .guest
        .connect(to)
        .await
        .expect("the handshake completes first");
    guest.write_all(bytes).await.expect("written");
    let mut buf = [0; 1];
    let error = guest.read(&mut buf).await.expect_err("reset");
    assert_eq!(
        error.kind(),
        io::ErrorKind::ConnectionReset,
        "reset, not closed"
    );
    assert_eq!(net.egress.dialed(), vec![], "nothing went upstream");
}

/// Connects, sends a hello, and checks that the upstream listener gets it first.
async fn expect_relayed(net: &Net, to: SocketAddrV4, hello: &[u8]) -> GuestStream {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    net.egress
        .map(to, listener.local_addr().expect("its address"));
    let mut guest = net.guest.connect(to).await.expect("connected");
    guest.write_all(hello).await.expect("written");
    let (mut upstream, _) = listener.accept().await.expect("dialed");
    assert_eq!(
        read_exactly(&mut upstream, hello.len()).await,
        hello,
        "the hello first"
    );
    guest
}

#[tokio::test]
async fn an_allowed_server_name_is_relayed_with_its_hello_first() {
    let net = net(
        Scope::Listed,
        &["allowed.test", "allowed.test:8080"],
        ScriptedEgress::default(),
    )
    .await;
    expect_relayed(&net, at(443), &client_hello(Some("allowed.test"))).await;
    assert_eq!(
        net.egress.dialed(),
        vec![Target {
            name: Some("allowed.test".to_owned()),
            addr: SHARED,
            port: 443
        }]
    );
    assert_eq!(net.egress.refusals(), vec![]);
}

#[tokio::test]
async fn a_server_name_that_is_not_allowed_is_reset_on_an_allowed_address() {
    let rows = [
        (
            "another name",
            client_hello(Some("forbidden.test")),
            refusal("forbidden.test", 443, RefusalReason::ServerNameNotAllowed),
        ),
        (
            "no server name",
            client_hello(None),
            refusal("allowed.test", 443, RefusalReason::NoServerName),
        ),
        (
            "not TLS",
            b"GET / HTTP/1.1\r\n\r\n".to_vec(),
            refusal("allowed.test", 443, RefusalReason::NotTls),
        ),
    ];
    for (row, bytes, expected) in rows {
        let net = net(Scope::Listed, &["allowed.test"], ScriptedEgress::default()).await;
        expect_reset(&net, at(443), &bytes).await;
        assert_eq!(net.egress.refusals(), vec![expected], "{row}");
    }
}

#[tokio::test]
async fn on_another_port_the_address_decides() {
    let net = net(
        Scope::Listed,
        &["allowed.test:8080"],
        ScriptedEgress::default(),
    )
    .await;
    let echo = echo_listener().await;
    net.egress.map(at(8080), echo);
    let mut guest = net
        .guest
        .connect(at(8080))
        .await
        .expect("relayed without a hello");
    guest.write_all(b"ping").await.expect("written");
    assert_eq!(read_exactly(&mut guest, 4).await, b"ping");
}

#[tokio::test]
async fn an_origin_pandra_decrypts_is_served_instead_of_dialed() {
    let hello = client_hello(Some("allowed.test"));
    let egress = ScriptedEgress {
        intercepts: vec![("allowed.test".to_owned(), 443)],
        serve_bytes: hello.len(),
        ..ScriptedEgress::default()
    };
    let net = net(Scope::Listed, &["allowed.test"], egress).await;
    let mut guest = net.guest.connect(at(443)).await.expect("connected");
    guest.write_all(&hello).await.expect("written");
    let egress = Arc::clone(&net.egress);
    wait_until("the flow served", || {
        !egress.served.lock().expect("lock").is_empty()
    })
    .await;
    let served = net.egress.served.lock().expect("lock").clone();
    let target = Target {
        name: Some("allowed.test".to_owned()),
        addr: SHARED,
        port: 443,
    };
    assert_eq!(served, vec![(target, hello)]);
    assert_eq!(net.egress.dialed(), vec![]);
}

#[tokio::test]
async fn a_port_pandra_decrypts_reads_the_name_on_every_address() {
    let egress = ScriptedEgress {
        decrypt_ports: vec![8443],
        ..ScriptedEgress::default()
    };
    let net = net(Scope::Listed, &["allowed.test:8443"], egress).await;
    expect_reset(&net, at(8443), b"GET / HTTP/1.1\r\n\r\n").await;
    assert_eq!(
        net.egress.refusals(),
        vec![refusal("allowed.test", 8443, RefusalReason::NotTls)]
    );
}

#[tokio::test]
async fn only_a_name_pandra_resolved_goes_upstream_as_a_name() {
    let net = net(Scope::AllPublic, &[], ScriptedEgress::default()).await;
    let never_resolved = SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 443);
    expect_relayed(&net, never_resolved, &client_hello(Some("localhost"))).await;
    expect_relayed(&net, at(443), &client_hello(Some("allowed.test"))).await;
    assert_eq!(
        net.egress.dialed(),
        vec![
            Target {
                name: None,
                addr: Ipv4Addr::new(1, 1, 1, 1),
                port: 443
            },
            Target {
                name: Some("allowed.test".to_owned()),
                addr: SHARED,
                port: 443
            },
        ]
    );
}

#[tokio::test]
async fn the_host_alias_takes_only_its_own_name() {
    let alias = SocketAddrV4::new(ALIAS, 443);
    let host_rule = || rules(Scope::Listed, &["localhost:443"]);
    let net = Net::with(Limits::default(), host_rule(), ScriptedEgress::default());
    expect_relayed(&net, alias, &client_hello(Some("host.pandra.internal"))).await;
    assert_eq!(
        net.egress.dialed(),
        vec![Target {
            name: Some("host.pandra.internal".to_owned()),
            addr: ALIAS,
            port: 443
        }]
    );

    let other = Net::with(Limits::default(), host_rule(), ScriptedEgress::default());
    expect_reset(&other, alias, &client_hello(Some("other.test"))).await;
    assert_eq!(
        other.egress.refusals(),
        vec![refusal(
            "other.test",
            443,
            RefusalReason::ServerNameNotAllowed
        )]
    );
}
