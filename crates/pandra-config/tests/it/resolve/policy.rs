//! The policy of a run merged from `[policy]` and the agent's table, the ports from the `vm`
//! tables, and whether a policy is configured.

use pandra_config::{SetBy, resolve_run};
use pandra_protocol::NetworkPreset;

use super::{at, config, inputs};

const POLICIES: &str = r#"[vm]
ports = ["3000", "3001:4001"]

[policy]
network-preset = "balanced"
allow-hosts = ["a.test", "b.test:8443"]

[agents."a".vm]
ports = ["5000:5001", "6000"]

[agents."a".policy]
network-preset = "strict"
allow-hosts = ["c.test", "d.test"]
"#;

fn agent(line: u32) -> SetBy {
    SetBy::Agent {
        identity: "a".to_owned(),
        at: at(line),
    }
}

#[test]
fn policy_merge() {
    let config = config(POLICIES);
    let resolved = |identity| resolve_run(Some(&config), &inputs(identity)).expect("resolves");

    let a = resolved("a");
    assert_eq!(
        a.policy.network.map(|n| (n.value, n.origin)),
        Some((NetworkPreset::Strict, agent(12)))
    );
    let hosts: Vec<(String, SetBy)> = a
        .policy
        .allow_hosts
        .iter()
        .map(|host| (host.value.to_string(), host.origin.clone()))
        .collect();
    assert_eq!(
        hosts,
        [
            ("a.test:443".to_owned(), SetBy::File(at(6))),
            ("b.test:8443".to_owned(), SetBy::File(at(6))),
            ("c.test:443".to_owned(), agent(13)),
            ("d.test:443".to_owned(), agent(13)),
        ]
    );
    let ports: Vec<(String, u32)> =
        a.vm.ports
            .iter()
            .map(|port| (port.value.to_string(), port.at.line))
            .collect();
    assert_eq!(
        ports,
        [
            ("3000:3000".to_owned(), 2),
            ("3001:4001".to_owned(), 2),
            ("5000:5001".to_owned(), 9),
            ("6000:6000".to_owned(), 9),
        ]
    );

    let b = resolved("b");
    assert_eq!(
        b.policy.network.map(|n| (n.value, n.origin)),
        Some((NetworkPreset::Balanced, SetBy::File(at(5)))),
        "an agent without a policy table"
    );
    assert_eq!(b.policy.allow_hosts.len(), 2);
    assert_eq!(b.vm.ports.len(), 2);
}

#[test]
fn a_policy_is_configured() {
    let rows = [
        (
            "a preset alone",
            "[policy]\nnetwork-preset = \"minimal\"\n",
            true,
        ),
        (
            "a destination alone",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            true,
        ),
        (
            "the agent's own table",
            "[agents.\"a\".policy]\nallow-hosts = [\"a.test\"]\n",
            true,
        ),
        ("an empty table", "[policy]\nallow-hosts = []\n", false),
        (
            "another agent's table",
            "[agents.\"b\".policy]\nnetwork-preset = \"open\"\n",
            false,
        ),
        ("no table", "", false),
    ];
    for (name, text, configured) in rows {
        let config = config(text);
        let settings = resolve_run(Some(&config), &inputs("a")).expect("resolves");
        assert_eq!(settings.policy.is_configured(), configured, "{name}");
    }
}
