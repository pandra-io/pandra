//! Name resolution at the gateway, through the stack with the test guest.

use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use pandra_net::{Destination, Limits, Refusal, RefusalReason, Rules, Scope};
use pandra_test_support::DnsAnswer;

use crate::common::{Checksums, Net, RawNet, ScriptedEgress, dns_query_frame, wait_until};

const PUBLIC: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

fn rules(destinations: &[&str]) -> Rules {
    let destinations: Vec<Destination> = destinations
        .iter()
        .map(|d| d.parse().expect("a destination"))
        .collect();
    Rules::new(Scope::Listed, destinations)
}

fn net(egress: ScriptedEgress) -> Net {
    Net::with(
        Limits::default(),
        rules(&["example.com", "*.example.org", "localhost:8000"]),
        egress,
    )
}

fn refusal(host: &str) -> Refusal {
    Refusal {
        host: host.to_owned(),
        port: None,
        reason: RefusalReason::NameNotAllowed,
    }
}

#[tokio::test]
async fn allowed_names_are_answered_with_their_addresses() {
    let egress = ScriptedEgress::default();
    egress.answer("example.com", &[PUBLIC]);
    egress.answer("a.b.example.org", &[Ipv4Addr::new(93, 184, 216, 35)]);
    egress.answer("both.example.org", &[Ipv4Addr::new(10, 0, 0, 7), PUBLIC]);
    egress.answer("none.example.org", &[]);
    egress.names.lock().expect("lock").insert(
        "broken.example.org".to_owned(),
        Err(io::ErrorKind::Other.into()),
    );
    let net = net(egress);
    let rows = [
        (
            "an exact name",
            "example.com",
            DnsAnswer::Addresses(vec![PUBLIC]),
        ),
        (
            "a wildcard's name",
            "a.b.example.org",
            DnsAnswer::Addresses(vec![Ipv4Addr::new(93, 184, 216, 35)]),
        ),
        (
            "case and trailing dot",
            "Example.COM.",
            DnsAnswer::Addresses(vec![PUBLIC]),
        ),
        (
            "a local address too",
            "both.example.org",
            DnsAnswer::Addresses(vec![Ipv4Addr::new(10, 0, 0, 7), PUBLIC]),
        ),
        ("no address", "none.example.org", DnsAnswer::Empty),
        (
            "a failed lookup",
            "broken.example.org",
            DnsAnswer::ServerFailure,
        ),
    ];
    for (row, name, expected) in rows {
        assert_eq!(net.guest.resolve(name).await, expected, "{row}");
    }
    assert_eq!(
        net.egress.resolved(),
        [
            "example.com.",
            "a.b.example.org.",
            "example.com.",
            "both.example.org.",
            "none.example.org.",
            "broken.example.org."
        ]
    );
    assert_eq!(net.egress.refusals(), vec![]);
}

#[tokio::test]
async fn a_name_no_rule_allows_is_never_looked_up() {
    let net = net(ScriptedEgress::default());
    assert_eq!(
        net.guest.resolve("forbidden.test").await,
        DnsAnswer::NoSuchName
    );
    assert_eq!(net.egress.resolved(), Vec::<String>::new());
    assert_eq!(net.egress.refusals(), vec![refusal("forbidden.test")]);
}

#[tokio::test]
async fn the_host_alias_resolves_only_with_a_localhost_rule() {
    let with_rule = net(ScriptedEgress::default());
    assert_eq!(
        with_rule.guest.resolve("host.pandra.internal").await,
        DnsAnswer::Addresses(vec![Ipv4Addr::new(192, 168, 127, 254)])
    );
    let without = Net::with(
        Limits::default(),
        rules(&["example.com"]),
        ScriptedEgress::default(),
    );
    assert_eq!(
        without.guest.resolve("host.pandra.internal").await,
        DnsAnswer::NoSuchName
    );
    assert_eq!(
        without.egress.refusals(),
        vec![refusal("host.pandra.internal")]
    );
    assert_eq!(
        with_rule.egress.resolved(),
        Vec::<String>::new(),
        "never asked the host"
    );
}

#[tokio::test]
async fn a_query_past_the_running_lookups_is_dropped() {
    let egress = ScriptedEgress::default();
    let names: Vec<String> = (0..256).map(|i| format!("n{i}.example.org")).collect();
    let gates: Vec<_> = names.iter().map(|name| egress.hold_lookup(name)).collect();
    egress.answer("n0.example.org", &[PUBLIC]);
    egress.answer("next.example.org", &[PUBLIC]);
    let net = net(egress);
    let guest = Arc::new(net.guest);
    for name in names {
        let guest = Arc::clone(&guest);
        tokio::spawn(async move { guest.resolve(&name).await });
    }
    let egress = Arc::clone(&net.egress);
    wait_until("256 lookups", || {
        egress.lookups_waiting.load(Ordering::SeqCst) == 256
    })
    .await;
    assert_eq!(guest.resolve("extra.example.org").await, DnsAnswer::NoReply);
    assert!(
        !net.egress
            .resolved()
            .contains(&"extra.example.org.".to_owned()),
        "never looked up"
    );

    gates[0].add_permits(1);
    // The finished lookup frees its place once the stack has its result; ask until it has.
    let mut answer = DnsAnswer::NoReply;
    for _ in 0..10 {
        answer = guest.resolve("next.example.org").await;
        if answer != DnsAnswer::NoReply {
            break;
        }
    }
    assert_eq!(answer, DnsAnswer::Addresses(vec![PUBLIC]));
}

#[tokio::test]
async fn a_query_past_the_waiting_queries_of_a_lookup_is_dropped() {
    let egress = ScriptedEgress::default();
    let gate = egress.hold_lookup("held.example.org");
    egress.answer("held.example.org", &[PUBLIC]);
    let net = net(egress);
    let guest = Arc::new(net.guest);
    let queries: Vec<_> = (0..9)
        .map(|_| {
            let guest = Arc::clone(&guest);
            tokio::spawn(async move { guest.resolve("held.example.org").await })
        })
        .collect();
    tokio::task::yield_now().await;
    // The stack reads in order: once a later query is answered, the nine have been read.
    assert_eq!(guest.resolve("forbidden.test").await, DnsAnswer::NoSuchName);
    gate.add_permits(1);
    let mut answers = Vec::new();
    for query in queries {
        answers.push(query.await.expect("joined"));
    }
    let answered = answers
        .iter()
        .filter(|a| **a == DnsAnswer::Addresses(vec![PUBLIC]))
        .count();
    let dropped = answers.iter().filter(|a| **a == DnsAnswer::NoReply).count();
    assert_eq!((answered, dropped), (8, 1), "{answers:?}");
    assert_eq!(
        net.egress.resolved(),
        ["held.example.org."],
        "one lookup for all of them"
    );
}

/// The response code and the answer count of a DNS reply.
fn code_and_answers(reply: &[u8]) -> (u8, u16) {
    (reply[3] & 0x0f, u16::from_be_bytes([reply[6], reply[7]]))
}

#[tokio::test]
async fn a_query_whose_checksums_fail_is_dropped() {
    let egress = ScriptedEgress::default();
    egress.answer("example.com", &[PUBLIC]);
    let net = RawNet::start(Limits::default(), rules(&["example.com"]), egress);
    for (port, checksums) in [(41001, Checksums::WrongIp), (41002, Checksums::WrongUdp)] {
        let frame = dns_query_frame(port, "example.com", 1, checksums);
        net.guest.send(&frame).await.expect("sent");
    }
    // The stack reads in order: the answer to a later query shows that the two were read.
    let later = dns_query_frame(41003, "forbidden.test", 1, Checksums::Right);
    net.guest.send(&later).await.expect("sent");
    let (port, reply) = net.reply().await;
    assert_eq!(
        (port, code_and_answers(&reply)),
        (41003, (3, 0)),
        "the first reply is the later query's"
    );
    assert_eq!(
        net.egress.resolved(),
        Vec::<String>::new(),
        "no lookup for a corrupt query"
    );

    let unchecked = dns_query_frame(41004, "example.com", 1, Checksums::NoUdp);
    net.guest.send(&unchecked).await.expect("sent");
    let (port, reply) = net.reply().await;
    assert_eq!(
        (port, code_and_answers(&reply)),
        (41004, (0, 1)),
        "a UDP checksum of 0 is none"
    );
}

#[tokio::test]
async fn an_aaaa_query_for_an_allowed_name_gets_an_empty_answer_without_a_lookup() {
    let net = RawNet::start(
        Limits::default(),
        rules(&["example.com"]),
        ScriptedEgress::default(),
    );
    let aaaa = dns_query_frame(41001, "example.com", 28, Checksums::Right);
    net.guest.send(&aaaa).await.expect("sent");
    let (port, reply) = net.reply().await;
    assert_eq!((port, code_and_answers(&reply)), (41001, (0, 0)));
    assert_eq!(net.egress.resolved(), Vec::<String>::new());
}
