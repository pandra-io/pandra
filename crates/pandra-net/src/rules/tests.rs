use std::time::Duration;

use super::*;

const EXAMPLE: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 34);
const SHARED: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 50);
const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 7);
const HOST_OWN: Ipv4Addr = Ipv4Addr::new(203, 0, 114, 7);

fn listed() -> Rules {
    let destinations = [
        "example.com",
        "example.com:8443",
        "*.example.org",
        "10.0.0.5:8080",
        "localhost:8000",
    ];
    Rules::new(
        Scope::Listed,
        destinations
            .iter()
            .map(|d| d.parse().expect("a destination"))
            .collect(),
    )
}

fn config() -> NetConfig {
    NetConfig {
        host_addrs: vec![HOST_OWN],
        ..NetConfig::default()
    }
}

fn allow(name: Option<&str>, addr: Ipv4Addr, port: u16) -> Admission {
    Admission::Allow(Target {
        name: name.map(str::to_owned),
        addr,
        port,
    })
}

fn refuse(host: &str, port: u16, reason: RefusalReason) -> Admission {
    Admission::Refuse(Refusal {
        host: host.to_owned(),
        port: Some(port),
        reason,
    })
}

fn names() -> (Names, Instant) {
    let t = Instant::now();
    let mut names = Names::default();
    names.remember("example.com", &[(EXAMPLE, Standing::Reachable)], t);
    names.remember("a.example.org", &[(SHARED, Standing::Reachable)], t);
    // Sorted before the allowed name, so the first allowed name decides, not the first name.
    names.remember("a-evil.test", &[(SHARED, Standing::Reachable)], t);
    names.remember("local.example.org", &[(LOCAL, Standing::Local)], t);
    (names, t)
}

fn decide(names: &Names, addr: Ipv4Addr, port: u16, now: Instant) -> Admission {
    admit(
        &listed(),
        names,
        &config(),
        SocketAddrV4::new(addr, port),
        now,
    )
}

#[test]
fn an_address_is_allowed_through_a_name_it_was_resolved_for() {
    use RefusalReason::{NotAllowed, NotResolved, ResolvesToLocal};
    let (names, t) = names();
    let soon = t + Duration::from_secs(1);
    let late = t + Duration::from_secs(601);
    let rows = [
        (
            "its name's port",
            EXAMPLE,
            443,
            soon,
            allow(Some("example.com"), EXAMPLE, 443),
        ),
        (
            "its name's other port",
            EXAMPLE,
            8443,
            soon,
            allow(Some("example.com"), EXAMPLE, 8443),
        ),
        (
            "a port no rule has",
            EXAMPLE,
            80,
            soon,
            refuse("example.com", 80, NotAllowed),
        ),
        (
            "past ten minutes",
            EXAMPLE,
            443,
            late,
            refuse("93.184.216.34", 443, NotResolved),
        ),
        (
            "never resolved",
            Ipv4Addr::new(1, 1, 1, 1),
            80,
            soon,
            refuse("1.1.1.1", 80, NotResolved),
        ),
        (
            "a local address",
            LOCAL,
            443,
            soon,
            refuse("local.example.org", 443, ResolvesToLocal(LOCAL)),
        ),
        (
            "an allowed and another name",
            SHARED,
            443,
            soon,
            allow(Some("a.example.org"), SHARED, 443),
        ),
    ];
    for (row, addr, port, now, expected) in rows {
        assert_eq!(decide(&names, addr, port, now), expected, "{row}");
    }
}

#[test]
fn local_addresses_and_the_host_alias_are_decided_by_their_own_rules() {
    use RefusalReason::{LocalAddress, NotAllowed};
    let (names, t) = names();
    let alias = Ipv4Addr::new(192, 168, 127, 254);
    let rule_ip = Ipv4Addr::new(10, 0, 0, 5);
    let rows = [
        ("an address rule", rule_ip, 8080, allow(None, rule_ip, 8080)),
        (
            "an address rule's address on another port",
            rule_ip,
            22,
            refuse("10.0.0.5", 22, LocalAddress),
        ),
        (
            "a private address",
            Ipv4Addr::new(10, 0, 0, 9),
            443,
            refuse("10.0.0.9", 443, LocalAddress),
        ),
        (
            "the host alias on its port",
            alias,
            8000,
            allow(Some("host.pandra.internal"), alias, 8000),
        ),
        (
            "the host alias on another port",
            alias,
            8001,
            refuse("localhost", 8001, NotAllowed),
        ),
        (
            "the gateway",
            Ipv4Addr::new(192, 168, 127, 1),
            80,
            refuse("192.168.127.1", 80, LocalAddress),
        ),
        (
            "the guest itself",
            Ipv4Addr::new(192, 168, 127, 2),
            80,
            refuse("192.168.127.2", 80, LocalAddress),
        ),
        (
            "the host's own address",
            HOST_OWN,
            443,
            refuse("203.0.114.7", 443, LocalAddress),
        ),
    ];
    for (row, addr, port, expected) in rows {
        assert_eq!(decide(&names, addr, port, t), expected, "{row}");
    }
}

#[test]
fn a_pinned_address_stays_allowed_past_its_ten_minutes() {
    let t = Instant::now();
    let mut names = Names::default();
    names.remember("example.com", &[(EXAMPLE, Standing::Reachable)], t);
    names.pin("example.com", EXAMPLE);
    let decision = admit(
        &listed(),
        &names,
        &config(),
        SocketAddrV4::new(EXAMPLE, 443),
        t + Duration::from_secs(601),
    );
    assert_eq!(decision, allow(Some("example.com"), EXAMPLE, 443));
}

#[test]
fn a_name_no_rule_knows_any_more_refuses_as_not_allowed() {
    let t = Instant::now();
    let mut names = Names::default();
    names.remember("evil.test", &[(SHARED, Standing::Reachable)], t);
    let decision = admit(
        &listed(),
        &names,
        &config(),
        SocketAddrV4::new(SHARED, 443),
        t,
    );
    assert_eq!(
        decision,
        refuse("evil.test", 443, RefusalReason::NotAllowed)
    );
}

#[test]
fn the_open_scope_allows_public_addresses_only() {
    let rules = Rules::new(Scope::AllPublic, vec![]);
    let names = Names::default();
    let now = Instant::now();
    let rows = [
        (
            "a public address",
            Ipv4Addr::new(1, 1, 1, 1),
            allow(None, Ipv4Addr::new(1, 1, 1, 1), 80),
        ),
        (
            "a private address",
            Ipv4Addr::new(192, 168, 1, 1),
            refuse("192.168.1.1", 80, RefusalReason::LocalAddress),
        ),
        (
            "the host alias",
            Ipv4Addr::new(192, 168, 127, 254),
            refuse("localhost", 80, RefusalReason::NotAllowed),
        ),
    ];
    for (row, addr, expected) in rows {
        assert_eq!(
            admit(&rules, &names, &config(), SocketAddrV4::new(addr, 80), now),
            expected,
            "{row}"
        );
    }
}
