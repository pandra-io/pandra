use std::future::Future;

use super::*;
use crate::{BoxIo, EgressFuture, Target, TcpFlow};

/// A 29-byte A query for `example.com` with ID 0x1234 and recursion desired.
fn query_bytes() -> Vec<u8> {
    let mut message = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    message.extend_from_slice(b"\x07example\x03com\x00");
    message.extend_from_slice(&[0, 1, 0, 1]);
    message
}

fn with_byte(at: usize, byte: u8) -> Vec<u8> {
    let mut message = query_bytes();
    message[at] = byte;
    message
}

/// A query whose question is `labels` as written, then type A and class IN.
fn query_with_name(labels: &[u8]) -> Vec<u8> {
    let mut message = query_bytes()[..12].to_vec();
    message.extend_from_slice(labels);
    message.extend_from_slice(&[0, 1, 0, 1]);
    message
}

#[test]
fn a_plain_query_is_read() {
    let query = parse_query(&query_bytes()).expect("a valid query");
    assert_eq!(
        query,
        Query {
            id: 0x1234,
            recursion_desired: true,
            name: "example.com".to_owned(),
            qtype: 1,
            qclass: 1,
            question: b"\x07example\x03com\x00\x00\x01\x00\x01".to_vec(),
        }
    );
    assert_eq!(query_bytes().len(), 29);
}

#[test]
fn a_query_with_an_edns_record_is_read() {
    let mut message = with_byte(11, 1);
    message.extend_from_slice(&[0, 0, 41, 4, 0xd0, 0, 0, 0, 0, 0, 0]);
    let query = parse_query(&message).expect("EDNS is accepted");
    assert_eq!(query.name, "example.com");
    assert_eq!(
        query.question.len(),
        17,
        "the record is not part of the question"
    );
}

#[test]
fn the_name_is_lowercased() {
    let query = parse_query(&query_with_name(b"\x07ExAmPlE\x03COM\x00")).expect("a valid query");
    assert_eq!(query.name, "example.com");
}

#[test]
fn malformed_queries_are_dropped() {
    let label_64 = [&[64u8][..], &[b'a'; 64], b"\x00"].concat();
    let label_63 = [&[63u8][..], &[b'a'; 63]].concat();
    // Four labels of 63 bytes are 4 * 63 + 3 = 255 bytes of text; three and one of 61 are 253.
    let name_254 = [
        &label_63[..],
        &label_63,
        &label_63,
        &[62u8],
        &[b'b'; 62],
        b"\x00",
    ]
    .concat();
    let mut long = query_bytes();
    long.resize(513, 0);
    let rows: Vec<(&str, Vec<u8>)> = vec![
        ("a response", with_byte(2, 0x81)),
        ("opcode 1", with_byte(2, 0x09)),
        ("no question", with_byte(5, 0)),
        ("two questions", with_byte(5, 2)),
        ("an answer", with_byte(7, 1)),
        ("two additional records", with_byte(11, 2)),
        ("a compression pointer", query_with_name(b"\xc0\x0c")),
        ("a label of 64 bytes", query_with_name(&label_64)),
        ("a name of 254 bytes", query_with_name(&name_254)),
        (
            "a label with a space",
            query_with_name(b"\x03a b\x03com\x00"),
        ),
        ("the root name", query_with_name(b"\x00")),
        ("11 bytes", query_bytes()[..11].to_vec()),
        ("513 bytes", long),
        ("cut before the type", query_bytes()[..25].to_vec()),
    ];
    for (row, message) in rows {
        assert_eq!(parse_query(&message), None, "{row}");
    }
    let valid = query_bytes();
    for len in 0..valid.len() {
        assert_eq!(parse_query(&valid[..len]), None, "a prefix of {len} bytes");
    }
}

#[test]
fn a_name_of_253_bytes_is_read() {
    let label_63 = [&[63u8][..], &[b'a'; 63]].concat();
    let name_253 = [
        &label_63[..],
        &label_63,
        &label_63,
        &[61u8],
        &[b'b'; 61],
        b"\x00",
    ]
    .concat();
    let query = parse_query(&query_with_name(&name_253)).expect("253 bytes are allowed");
    assert_eq!(query.name.len(), 253);
}

#[test]
fn answers_are_cut_to_what_fits_in_512_bytes() {
    let query = parse_query(&query_bytes()).expect("a valid query");
    let addrs: Vec<Ipv4Addr> = (1..=40).map(|i| Ipv4Addr::new(93, 184, 216, i)).collect();
    let reply = write_reply(&query, &Reply::Addresses(addrs));
    assert_eq!(reply.len(), 509);
    assert_eq!(&reply[6..8], &[0, 30], "30 answers");
}

#[test]
fn a_reply_is_written_as_dns_has_it() {
    let query = parse_query(&query_bytes()).expect("a valid query");
    let reply = write_reply(
        &query,
        &Reply::Addresses(vec![
            Ipv4Addr::new(93, 184, 216, 34),
            Ipv4Addr::new(10, 0, 0, 7),
        ]),
    );
    let mut expected = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0];
    expected.extend_from_slice(b"\x07example\x03com\x00\x00\x01\x00\x01");
    expected.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
    expected.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 0, 7]);
    assert_eq!(reply, expected);

    let mut no_recursion = query.clone();
    no_recursion.recursion_desired = false;
    assert_eq!(
        &write_reply(&no_recursion, &Reply::NoSuchName)[2..4],
        &[0x80, 0x83]
    );
    assert_eq!(
        &write_reply(&query, &Reply::ServerFailure)[2..4],
        &[0x81, 0x82]
    );
}

const PUBLIC: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);

#[test]
fn a_remembered_address_expires_after_ten_minutes() {
    let t = Instant::now();
    let mut names = Names::default();
    names.remember("example.com", &[(PUBLIC, Standing::Reachable)], t);
    assert_eq!(
        names.names_of(PUBLIC, t + Duration::from_secs(599)),
        vec![("example.com", Standing::Reachable)]
    );
    assert_eq!(names.names_of(PUBLIC, t + Duration::from_secs(600)), vec![]);
}

#[test]
fn a_pinned_address_stays_until_each_pin_is_released() {
    let t = Instant::now();
    let later = t + Duration::from_secs(7200);
    let mut names = Names::default();
    names.remember("example.com", &[(PUBLIC, Standing::Reachable)], t);
    names.pin("example.com", PUBLIC);
    names.pin("example.com", PUBLIC);
    assert_eq!(names.names_of(PUBLIC, later).len(), 1, "pinned twice");
    names.unpin("example.com", PUBLIC);
    assert_eq!(names.names_of(PUBLIC, later).len(), 1, "one pin left");
    names.unpin("example.com", PUBLIC);
    assert_eq!(names.names_of(PUBLIC, later), vec![], "no pin left");
}

fn addr(i: usize) -> Ipv4Addr {
    let i = u32::try_from(i).expect("a small index");
    Ipv4Addr::from(0x0b00_0000 + i)
}

#[test]
fn a_name_past_the_limit_evicts_the_oldest_unpinned_one() {
    let t = Instant::now();
    let at = |i: usize| t + Duration::from_millis(u64::try_from(i).expect("small"));
    for pinned in [false, true] {
        let mut names = Names::default();
        for i in 0..MAX_NAMES {
            names.remember(
                &format!("n{i}.test"),
                &[(addr(i), Standing::Reachable)],
                at(i),
            );
        }
        if pinned {
            names.pin("n0.test", addr(0));
        }
        names.remember(
            "new.test",
            &[(addr(MAX_NAMES), Standing::Reachable)],
            at(MAX_NAMES),
        );
        let now = at(MAX_NAMES);
        assert_eq!(
            names.names_of(addr(MAX_NAMES), now).len(),
            1,
            "pinned {pinned}: the new name"
        );
        assert_eq!(
            names.names_of(addr(0), now).len(),
            usize::from(pinned),
            "pinned {pinned}: the first name"
        );
        assert_eq!(
            names.names_of(addr(1), now).len(),
            usize::from(!pinned),
            "pinned {pinned}: the second name"
        );
        assert_eq!(names.by_name.len(), MAX_NAMES, "pinned {pinned}");
    }
}

#[test]
fn a_name_keeps_its_newest_addresses() {
    let t = Instant::now();
    let mut names = Names::default();
    for i in 0..=MAX_ADDRS_PER_NAME {
        let at = t + Duration::from_millis(u64::try_from(i).expect("small"));
        names.remember("example.com", &[(addr(i), Standing::Reachable)], at);
    }
    let now = t + Duration::from_secs(1);
    assert_eq!(names.names_of(addr(0), now), vec![], "the oldest went");
    assert_eq!(names.names_of(addr(1), now).len(), 1, "the next stays");
    assert_eq!(
        names.names_of(addr(MAX_ADDRS_PER_NAME), now).len(),
        1,
        "the newest stays"
    );
    assert_eq!(
        names.by_addr.len(),
        MAX_ADDRS_PER_NAME,
        "the reverse map keeps the same pairs"
    );
}

#[test]
fn a_local_address_comes_back_as_local() {
    let t = Instant::now();
    let local = Ipv4Addr::new(10, 0, 0, 7);
    let mut names = Names::default();
    names.remember(
        "example.com",
        &[(local, Standing::Local), (PUBLIC, Standing::Reachable)],
        t,
    );
    assert_eq!(
        names.names_of(local, t),
        vec![("example.com", Standing::Local)]
    );
}

/// An egress whose lookups never answer.
struct SilentResolver;

impl Egress for SilentResolver {
    fn resolve(&self, _: &str) -> EgressFuture<'_, io::Result<Vec<Ipv4Addr>>> {
        Box::pin(std::future::pending())
    }
    fn dial(&self, _: &Target) -> EgressFuture<'_, io::Result<BoxIo>> {
        unreachable!("a lookup dials nothing")
    }
    fn intercept(&self, _: &Target) -> bool {
        unreachable!("a lookup intercepts nothing")
    }
    fn decrypts_port(&self, _: u16) -> bool {
        unreachable!("a lookup decrypts nothing")
    }
    fn serve(&self, _: TcpFlow, _: Target) -> EgressFuture<'_, ()> {
        unreachable!("a lookup serves nothing")
    }
    fn refused(&self, _: &Refusal) {
        unreachable!("a lookup refuses nothing")
    }
}

/// Polls a future once.
async fn poll_once<F: Future + Unpin>(future: &mut F) -> std::task::Poll<F::Output> {
    std::future::poll_fn(|cx| std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(cx)))
        .await
}

#[tokio::test(start_paused = true)]
async fn a_lookup_that_never_answers_fails_after_its_timeout() {
    let egress = SilentResolver;
    let mut lookup = Box::pin(lookup(&egress, "example.com"));
    assert!(poll_once(&mut lookup).await.is_pending(), "started");
    tokio::time::advance(Duration::from_millis(4999)).await;
    assert!(
        poll_once(&mut lookup).await.is_pending(),
        "not before the timeout"
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    match poll_once(&mut lookup).await {
        std::task::Poll::Ready(Err(error)) => assert_eq!(error.kind(), io::ErrorKind::TimedOut),
        other => panic!("the timeout's error, not {other:?}"),
    }
}
