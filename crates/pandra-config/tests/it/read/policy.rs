//! The `policy` tables and the `vm` tables' ports, under headers and inline, and the values they
//! refuse.

use pandra_config::{Configuration, Policy, Rule};
use pandra_protocol::NetworkPreset;

use super::{configuration, issues};

/// Values shown with their line.
type Shown = Vec<(String, u32)>;

/// A table's preset and destinations, each with its line, for comparing whole tables.
fn lines(policy: &Policy) -> (Option<(NetworkPreset, u32)>, Shown) {
    (
        policy.network.as_ref().map(|n| (n.value, n.at.line)),
        policy
            .allow_hosts
            .iter()
            .map(|host| (host.value.to_string(), host.at.line))
            .collect(),
    )
}

/// The ports of `[vm]` and of the agent `reviewer`'s table, each with its line.
fn ports(config: &Configuration) -> (Shown, Shown) {
    let shown = |ports: &[pandra_config::Located<pandra_protocol::PublishSpec>]| {
        ports
            .iter()
            .map(|port| (port.value.to_string(), port.at.line))
            .collect()
    };
    let agent = &config.agent("reviewer").expect("the agent").value.vm;
    (shown(&config.vm.ports), shown(&agent.ports))
}

#[test]
fn policy_tables() {
    let (_written, config) = configuration(
        "[vm]\nports = [\"3000\"]\n\n[policy]\nnetwork-preset = \"balanced\"\nallow-hosts = [\"a.test\", \"*.b.test:8443\"]\n\n[agents.\"reviewer\".vm]\nports = [\"8080:3000\"]\n\n[agents.\"reviewer\".policy]\nnetwork-preset = \"strict\"\nallow-hosts = [\"localhost:5432\", \"10.0.0.5:80\"]\n",
    );

    assert_eq!(
        lines(&config.policy),
        (
            Some((NetworkPreset::Balanced, 5)),
            vec![
                ("a.test:443".to_owned(), 6),
                ("*.b.test:8443".to_owned(), 6)
            ]
        )
    );
    let agent = &config.agent("reviewer").expect("the agent").value.policy;
    assert_eq!(
        lines(agent),
        (
            Some((NetworkPreset::Strict, 12)),
            vec![
                ("localhost:5432".to_owned(), 13),
                ("10.0.0.5:80".to_owned(), 13)
            ]
        )
    );
    assert_eq!(
        ports(&config),
        (
            vec![("3000:3000".to_owned(), 2)],
            vec![("8080:3000".to_owned(), 9)]
        )
    );
}

#[test]
fn policy_tables_inline() {
    let (_written, config) = configuration(
        "vm = { ports = [\"3000\"] }\npolicy = { network-preset = \"open\", allow-hosts = [\"a.test\"] }\nagents.\"reviewer\" = { policy = { network-preset = \"minimal\" }, vm = { ports = [\"1:2\"] } }\n",
    );

    assert_eq!(
        lines(&config.policy),
        (
            Some((NetworkPreset::Open, 2)),
            vec![("a.test:443".to_owned(), 2)]
        )
    );
    let agent = &config.agent("reviewer").expect("the agent").value.policy;
    assert_eq!(lines(agent), (Some((NetworkPreset::Minimal, 3)), vec![]));
    assert_eq!(
        ports(&config),
        (
            vec![("3000:3000".to_owned(), 1)],
            vec![("1:2".to_owned(), 3)]
        )
    );
}

#[test]
fn policy_bad_values() {
    let unparsed = |what: &'static str, reason: &str| Rule::Unparsed {
        what,
        reason: reason.to_owned(),
    };
    let rows: [(&str, &str, (&str, u32, Rule)); 10] = [
        (
            "a preset that is not one",
            "[policy]\nnetwork-preset = \"wide\"",
            (
                "policy.network-preset",
                2,
                Rule::InvalidValue {
                    expected: "strict, minimal, balanced, or open",
                },
            ),
        ),
        (
            "a wildcard over one label",
            "[policy]\n\nallow-hosts = [\"a.test\", \"*.com\"]",
            (
                "policy.allow-hosts",
                3,
                unparsed(
                    "destination",
                    "a wildcard needs at least two labels after `*.`",
                ),
            ),
        ),
        (
            "a URL in an agent's table",
            "[agents.\"a\".policy]\nallow-hosts = [\"http://x\"]",
            (
                "agents.\"a\".policy.allow-hosts",
                2,
                unparsed(
                    "destination",
                    "a destination is a host with an optional port, not a URL",
                ),
            ),
        ),
        (
            "port 0",
            "[vm]\nports = [\"0\"]",
            (
                "vm.ports",
                2,
                unparsed(
                    "published port",
                    "expected GUEST_PORT or HOST_PORT:GUEST_PORT, each from 1 to 65535",
                ),
            ),
        ),
        (
            "a port that is not a number",
            "[agents.\"a\".vm]\nports = [\"a:b\"]",
            (
                "agents.\"a\".vm.ports",
                2,
                unparsed(
                    "published port",
                    "expected GUEST_PORT or HOST_PORT:GUEST_PORT, each from 1 to 65535",
                ),
            ),
        ),
        (
            "network-preset in [vm]",
            "[vm]\nnetwork-preset = \"open\"",
            ("vm.network-preset", 2, Rule::UnknownKey),
        ),
        (
            "allow-hosts in [vm]",
            "[vm]\nallow-hosts = [\"a.test\"]",
            ("vm.allow-hosts", 2, Rule::UnknownKey),
        ),
        (
            "publish in [vm]",
            "[vm]\npublish = [\"80\"]",
            ("vm.publish", 2, Rule::UnknownKey),
        ),
        (
            "a [vm.policy] table",
            "[vm.policy]\nnetwork-preset = \"open\"",
            ("vm.policy", 1, Rule::UnknownKey),
        ),
        (
            "a typo in [policy]",
            "[policy]\nallow-host = [\"a.test\"]",
            ("policy.allow-host", 2, Rule::UnknownKey),
        ),
    ];
    for (name, text, (key, line, rule)) in rows {
        assert_eq!(issues(text), [(key.to_owned(), line, rule)], "{name}");
    }
}

/// A list of many bad entries under a long agent key is one issue, so the reader does not copy the
/// key for each entry.
#[test]
fn many_bad_entries_are_one_issue() {
    let identity = format!("ghcr.io/acme/{}", "a".repeat(2000));
    let entries = vec!["\"*.com\""; 200].join(", ");
    let text = format!("[agents.\"{identity}\".policy]\nallow-hosts = [{entries}]\n");

    let found = issues(&text);

    assert_eq!(found.len(), 1, "{:?}", found.first());
}
