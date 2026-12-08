use pandra_net::{NetConfig, Scope};
use pandra_protocol::NetworkPreset;

use super::{NetworkPlan, guest_network_files};

fn plan(preset: NetworkPreset) -> NetworkPlan {
    NetworkPlan {
        preset,
        destinations: Vec::new(),
        publish: Vec::new(),
    }
}

/// `open` allows every public destination; every other preset only its list.
#[test]
fn the_scope_follows_the_preset() {
    let rows = [
        (NetworkPreset::Strict, Scope::Listed),
        (NetworkPreset::Minimal, Scope::Listed),
        (NetworkPreset::Balanced, Scope::Listed),
        (NetworkPreset::Open, Scope::AllPublic),
    ];
    for (preset, scope) in rows {
        assert_eq!(plan(preset).to_rules(&[]).scope(), scope, "{preset}");
    }
}

/// The resolver is the gateway, and the host's alias is not in `/etc/hosts`.
#[test]
fn the_guest_network_files() {
    let files: Vec<(String, u32, String)> = guest_network_files(&NetConfig::default(), "pandra")
        .into_iter()
        .map(|file| (file.path.display().to_string(), file.mode, file.contents))
        .collect();

    assert_eq!(
        files,
        [
            (
                "/etc/resolv.conf".to_owned(),
                0o644,
                "nameserver 192.168.127.1\n".to_owned()
            ),
            (
                "/etc/hosts".to_owned(),
                0o644,
                "127.0.0.1 localhost UNKNOWN\n127.0.1.1 pandra\n".to_owned()
            ),
        ]
    );
}

/// The command that allows each refusal, by its reason: a name or an address with its port
/// unless 443 or unknown, `localhost` always with its port, the local address a name resolved
/// to, `localhost:PORT` for the host's alias at lookup, and none where allowing would not help.
#[test]
fn allow_command_per_reason() {
    use pandra_net::{Refusal, RefusalReason};
    use pandra_protocol::CommandLine;

    let prefix = CommandLine::new(["pandra", "policy", "allow", "host", "s1"]);
    let refusal = |host: &str, port: Option<u16>, reason| Refusal {
        host: host.to_owned(),
        port,
        reason,
    };
    let rows = [
        (
            "a name at lookup",
            refusal("forbidden.test", None, RefusalReason::NameNotAllowed),
            Some("forbidden.test"),
        ),
        (
            "port 8443",
            refusal("api.test", Some(8443), RefusalReason::NotAllowed),
            Some("api.test:8443"),
        ),
        (
            "port 443",
            refusal("api.test", Some(443), RefusalReason::ServerNameNotAllowed),
            Some("api.test"),
        ),
        (
            "an address not resolved",
            refusal("93.184.216.34", Some(443), RefusalReason::NotResolved),
            Some("93.184.216.34"),
        ),
        (
            "localhost",
            refusal("localhost", Some(443), RefusalReason::NotAllowed),
            Some("localhost:443"),
        ),
        (
            "a name that resolves to a local address",
            refusal(
                "intranet.test",
                Some(443),
                RefusalReason::ResolvesToLocal([10, 0, 0, 7].into()),
            ),
            Some("10.0.0.7:443"),
        ),
        (
            "the host's alias at lookup",
            refusal("host.pandra.internal", None, RefusalReason::NameNotAllowed),
            Some("localhost:PORT"),
        ),
        (
            "a local address",
            refusal("10.0.0.7", Some(80), RefusalReason::LocalAddress),
            Some("10.0.0.7:80"),
        ),
        (
            "the gateway",
            refusal("192.168.127.1", Some(80), RefusalReason::LocalAddress),
            None,
        ),
        (
            "not TLS",
            refusal("93.184.216.34", Some(443), RefusalReason::NotTls),
            None,
        ),
        (
            "no server name",
            refusal("93.184.216.34", Some(443), RefusalReason::NoServerName),
            None,
        ),
    ];
    for (name, refusal, destination) in rows {
        let command = super::allow_command(&prefix, &refusal).map(|command| command.render());
        assert_eq!(
            command,
            destination.map(|destination| format!("pandra policy allow host s1 {destination}")),
            "{name}"
        );
    }
}

/// The launch's rules keep a server's name and public address, and drop a server's local
/// address and one the host took after the plan, while an address the user named stays.
#[test]
fn the_launch_drops_a_servers_local_address() {
    use std::net::Ipv4Addr;

    use super::{DestinationSource, PlannedDestination};

    let server = || DestinationSource::McpServer("near".to_owned());
    let rows = [
        ("a server's name", "mcp.example.test:443", server(), true),
        (
            "a server's public address",
            "198.51.99.1:443",
            server(),
            true,
        ),
        (
            "a server's private address",
            "10.0.0.5:443",
            server(),
            false,
        ),
        (
            "a server's address the host took at launch",
            "203.0.114.7:443",
            server(),
            false,
        ),
        (
            "the host's address the user named",
            "203.0.114.8:443",
            DestinationSource::Flag,
            true,
        ),
    ];
    let plan = NetworkPlan {
        preset: NetworkPreset::Minimal,
        destinations: rows
            .iter()
            .map(|(_, text, source, _)| PlannedDestination {
                destination: text.parse().expect("a destination"),
                source: source.clone(),
            })
            .collect(),
        publish: Vec::new(),
    };

    let rules = plan.to_rules(&[Ipv4Addr::new(203, 0, 114, 7), Ipv4Addr::new(203, 0, 114, 8)]);

    for (name, text, _, allowed) in rows {
        let (host, port) = text.rsplit_once(':').expect("a port");
        let port: u16 = port.parse().expect("a port");
        let found = match host.parse::<Ipv4Addr>() {
            Ok(addr) => rules.allows_ip(addr, port),
            Err(_) => rules.allows_name(host, port),
        };
        assert_eq!(found, allowed, "{name}");
    }
}
