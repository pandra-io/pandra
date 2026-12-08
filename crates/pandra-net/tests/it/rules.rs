//! Matching names, addresses, and the host's ports against a run's rules, and which addresses are
//! local.

use std::net::Ipv4Addr;

use pandra_net::{Destination, Rules, Scope, is_local};

fn destination(text: &str) -> Destination {
    text.parse().unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn listed() -> Rules {
    Rules::new(
        Scope::Listed,
        [
            "example.com",
            "*.example.org:8443",
            "10.0.0.5:8080",
            "localhost:5432",
        ]
        .into_iter()
        .map(destination)
        .collect(),
    )
}

#[test]
fn listed_rules_match_names_by_port_and_wildcard() {
    let rules = listed();
    let rows = [
        ("exact name on its port", "example.com", 443, true),
        ("exact name on another port", "example.com", 80, false),
        ("subdomain of an exact name", "a.example.com", 443, false),
        ("deep name under a wildcard", "a.b.example.org", 8443, true),
        ("a wildcard's apex", "example.org", 8443, false),
        (
            "a name that only ends like the suffix",
            "notexample.org",
            8443,
            false,
        ),
        (
            "a wildcard name on another port",
            "a.example.org",
            443,
            false,
        ),
        ("localhost is not a name rule", "localhost", 5432, false),
        ("an address is not a name rule", "10.0.0.5", 8080, false),
    ];
    for (row, name, port, expected) in rows {
        assert_eq!(rules.allows_name(name, port), expected, "{row}");
    }
}

#[test]
fn knows_name_ignores_the_port() {
    let rules = listed();
    assert!(rules.knows_name("a.example.org"), "a wildcard's name");
    assert!(rules.knows_name("example.com"), "an exact name");
    assert!(!rules.knows_name("other.test"), "a name no rule has");
    assert!(!rules.knows_name("localhost"), "localhost");
}

#[test]
fn addresses_and_host_ports_match_their_own_rules() {
    let rules = listed();
    assert!(rules.allows_ip(Ipv4Addr::new(10, 0, 0, 5), 8080));
    assert!(!rules.allows_ip(Ipv4Addr::new(10, 0, 0, 5), 80));
    assert!(!rules.allows_ip(Ipv4Addr::new(10, 0, 0, 6), 8080));
    assert!(rules.allows_host_port(5432));
    assert!(!rules.allows_host_port(5433));
    assert!(rules.allows_any_host_port());
    assert!(!Rules::new(Scope::Listed, vec![destination("example.com")]).allows_any_host_port());
}

#[test]
fn allow_adds_a_destination_at_run_time() {
    let rules = listed();
    assert!(!rules.allows_name("other.test", 443), "before");
    for round in ["first", "second"] {
        rules.allow(destination("other.test:443"));
        assert!(rules.allows_name("other.test", 443), "{round}");
        assert!(!rules.allows_name("other.test", 80), "{round}");
        assert!(rules.knows_name("other.test"), "{round}");
        assert!(
            rules.allows_name("example.com", 443),
            "{round}: the earlier rules stay"
        );
    }
}

#[test]
fn the_all_public_scope_allows_every_name_but_no_address_or_host_port() {
    let rules = Rules::new(Scope::AllPublic, vec![]);
    assert_eq!(rules.scope(), Scope::AllPublic);
    assert!(rules.allows_name("anything.test", 1234));
    assert!(rules.knows_name("anything.test"));
    assert!(!rules.allows_ip(Ipv4Addr::new(1, 1, 1, 1), 80));
    assert!(!rules.allows_host_port(80));
    assert!(!rules.allows_any_host_port());
}

#[test]
fn local_addresses_are_each_range_and_the_hosts_own() {
    let rows = [
        ("loopback", "127.0.0.1", true),
        ("10/8", "10.1.2.3", true),
        ("172.16/12", "172.16.0.1", true),
        ("past 172.16/12", "172.32.0.1", false),
        ("192.168/16", "192.168.1.1", true),
        ("link-local metadata", "169.254.169.254", true),
        ("carrier-grade nat", "100.64.0.1", true),
        ("past carrier-grade nat", "100.128.0.1", false),
        ("this network", "0.1.2.3", true),
        ("ietf protocol assignments", "192.0.0.5", true),
        ("test-net-1", "192.0.2.1", true),
        ("benchmarking", "198.18.0.1", true),
        ("past benchmarking", "198.20.0.1", false),
        ("test-net-2", "198.51.100.1", true),
        ("test-net-3", "203.0.113.1", true),
        ("multicast", "224.0.0.1", true),
        ("reserved", "240.0.0.1", true),
        ("broadcast", "255.255.255.255", true),
        ("azure metadata", "168.63.129.16", true),
        ("public", "8.8.8.8", false),
        ("public next to test-net-3", "203.0.114.7", false),
    ];
    for (row, addr, expected) in rows {
        let addr: Ipv4Addr = addr.parse().expect("a literal address");
        assert_eq!(is_local(addr, &[]), expected, "{row}");
    }
    let own = Ipv4Addr::new(203, 0, 114, 7);
    assert!(
        is_local(own, &[Ipv4Addr::new(198, 51, 101, 1), own]),
        "the host's own address"
    );
}

/// `replace` swaps the scope and the whole list in one step: a destination listed only before is
/// refused after, and `AllPublic` after `Listed` allows a public name while an address still
/// needs its own rule.
#[test]
fn replace_swaps_scope_and_list() {
    let rules = Rules::new(
        Scope::Listed,
        vec![destination("old.example.com"), destination("10.0.0.5:22")],
    );

    rules.replace(Scope::AllPublic, vec![destination("new.example.com:8443")]);

    assert_eq!(rules.scope(), Scope::AllPublic);
    assert!(rules.allows_name("anything.example.org", 443));
    assert!(!rules.allows_ip(Ipv4Addr::new(10, 0, 0, 5), 22));
    rules.replace(Scope::Listed, vec![destination("new.example.com:8443")]);
    assert!(!rules.allows_name("old.example.com", 443));
    assert!(rules.allows_name("new.example.com", 8443));
}
