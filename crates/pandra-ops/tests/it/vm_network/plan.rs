//! The rules a VM run's preflight builds, its refusals, and the dry run's `Network` section.

use pandra_ops::{ContextOptions, RunRequest, dry_run};
use pandra_protocol::{DryRunDocument, IssueCode, NetworkPreset, ValueOriginKind};
use pandra_test_support::TempDir;

use super::with_flags;
use crate::common::runs::RunFixture;
use crate::common::vm::{FAKE_VERSION, vm_request, with_guest};

/// A package with an `npx` server, a `uvx` server, and a remote one, which the configuration
/// replaces with a server at `mcp.internal.test:8443`.
const SERVERS: &str = r#"
[mcp-servers.files]
package = "npm"
name = "@acme/files"
version = "1.0.0"

[mcp-servers.fetch]
package = "pypi"
name = "acme-fetch"
version = "1.0.0"

[mcp-servers.remote]
url = "https://mcp.example.test/mcp"
"#;

/// A fixture with the test guest and the package of [`SERVERS`].
async fn fixture(guest: &TempDir) -> RunFixture {
    let f = RunFixture::builder()
        .runners(&["npx", "uvx"])
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await;
    f.define(SERVERS);
    f
}

/// The configuration: the harness's version, a target with a credential at `base` (none for
/// `None`), the replacement of the remote server, and `extra`.
fn config(f: &RunFixture, base: Option<&str>, extra: &str) -> String {
    let target = base.map_or_else(String::new, |base| {
        format!(
            "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\nenv.ANTHROPIC_BASE_URL = \"{base}\"\n\n[secrets.k]\ncommand = \"printf v\"\n\n"
        )
    });
    format!(
        "{target}[harnesses.claude-code]\nversion = \"{FAKE_VERSION}\"\nsecret-proxy = false\n\n[mcp.internal]\nurl = \"https://mcp.internal.test:8443/mcp\"\n\n{extra}[agents.\"{}\"]\nmcp.remote = \"internal\"\n",
        f.identity()
    )
}

async fn plan(f: &RunFixture, request: RunRequest) -> DryRunDocument {
    dry_run(&f.context(&[]), request).await.expect("planned")
}

/// Each destination with its source, as the document has them.
fn destinations(document: &DryRunDocument) -> Vec<(String, String)> {
    document
        .plan
        .network
        .as_ref()
        .expect("a VM plan's network")
        .destinations
        .iter()
        .map(|d| (d.destination.clone(), d.source.clone()))
        .collect()
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(d, s)| ((*d).to_owned(), (*s).to_owned()))
        .collect()
}

const MINIMAL: [(&str, &str); 5] = [
    ("api.anthropic.com:443", "model"),
    ("mcp.internal.test:8443", "mcp server remote"),
    ("registry.npmjs.org:443", "runner of files"),
    ("pypi.org:443", "runner of fetch"),
    ("files.pythonhosted.org:443", "runner of fetch"),
];

/// Each preset's destinations, in order, each once with its first source.
#[tokio::test]
async fn each_preset_gives_its_destinations() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    f.configure(&config(&f, Some("https://api.anthropic.com"), ""));

    let minimal = plan(&f, vm_request()).await;
    assert_eq!(destinations(&minimal), pairs(&MINIMAL), "minimal");
    assert_eq!(
        minimal.plan.network.as_ref().map(|n| n.preset),
        Some(NetworkPreset::Minimal)
    );
    let strict = plan(&f, with_flags(Some(NetworkPreset::Strict), &[], &[])).await;
    assert_eq!(destinations(&strict), pairs(&MINIMAL[..1]), "strict");
    let open = plan(&f, with_flags(Some(NetworkPreset::Open), &[], &[])).await;
    assert_eq!(destinations(&open), pairs(&MINIMAL), "open");
    let balanced =
        destinations(&plan(&f, with_flags(Some(NetworkPreset::Balanced), &[], &[])).await);
    assert_eq!(balanced[..5], pairs(&MINIMAL), "balanced starts as minimal");
    let rest: Vec<(String, String)> = pandra_net::balanced()
        .iter()
        .map(ToString::to_string)
        .filter(|d| {
            ![
                "registry.npmjs.org:443",
                "pypi.org:443",
                "files.pythonhosted.org:443",
            ]
            .contains(&d.as_str())
        })
        .map(|d| (d, "balanced".to_owned()))
        .collect();
    assert_eq!(
        balanced[5..],
        rest,
        "the balanced list after, without what minimal has"
    );
}

/// The configuration's destinations come after the preset's, the agent's after `[policy]`'s,
/// then the flags', under `strict` too, each with where it was written.
#[tokio::test]
async fn configured_and_flagged_destinations_follow() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    let identity = f.identity();
    f.configure(&config(
        &f,
        Some("https://api.anthropic.com"),
        &format!(
            "[policy]\nallow-hosts = [\"a.test\"]\n\n[agents.\"{identity}\".policy]\nallow-hosts = [\"b.test:8443\"]\n\n"
        ),
    ));

    let document = plan(
        &f,
        with_flags(Some(NetworkPreset::Strict), &["c.test"], &[]),
    )
    .await;

    assert_eq!(
        destinations(&document),
        pairs(&[
            ("api.anthropic.com:443", "model"),
            ("a.test:443", "config"),
            ("b.test:8443", "config"),
            ("c.test:443", "--allow-host"),
        ])
    );
    let origins: Vec<(ValueOriginKind, Option<String>)> =
        document.plan.network.expect("a network").destinations[1..3]
            .iter()
            .map(|d| {
                let origin = d.origin.clone().expect("an origin");
                (origin.kind, origin.key)
            })
            .collect();
    assert_eq!(
        origins,
        [
            (ValueOriginKind::File, Some("policy.allow-hosts".to_owned())),
            (
                ValueOriginKind::Agent,
                Some(format!("agents.\"{identity}\".policy.allow-hosts"))
            ),
        ]
    );
}

/// A changed base URL moves the model's destination, and a run without a target credential has
/// the host login's in its place.
#[tokio::test]
async fn the_model_destination_follows_the_target() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    f.configure(&config(&f, Some("https://gw.example.test:8443/v1"), ""));
    let moved = plan(&f, with_flags(Some(NetworkPreset::Strict), &[], &[])).await;
    assert_eq!(
        destinations(&moved),
        pairs(&[("gw.example.test:8443", "model")])
    );

    // Without one, the host's login takes the model's place.
    f.configure(&config(&f, None, ""));
    let none = plan(&f, with_flags(Some(NetworkPreset::Strict), &[], &[])).await;
    assert_eq!(
        destinations(&none),
        pairs(&[("api.anthropic.com:443", "login")])
    );
}

fn problems(document: &DryRunDocument) -> Vec<IssueCode> {
    document
        .problems
        .iter()
        .map(|problem| problem.issue.code)
        .filter(|code| matches!(code, IssueCode::NotSupportedYet | IssueCode::ValueInvalid))
        .collect()
}

/// What the preflight refuses of a VM run's network, and what it lets through.
#[tokio::test]
async fn the_preflight_refuses_what_a_vm_cannot_reach() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    let secret_base = |proxy: &str| {
        format!(
            "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\nenv.ANTHROPIC_BASE_URL = {{ secret = \"k\" }}\n\n[secrets.k]\ncommand = \"printf v\"\n\n[harnesses.claude-code]\nversion = \"{FAKE_VERSION}\"\nsecret-proxy = {proxy}\n"
        )
    };
    let hosts = |count: usize| {
        let list: Vec<String> = (0..count).map(|i| format!("\"h{i}.test\"")).collect();
        format!("[policy]\nallow-hosts = [{}]\n\n", list.join(", "))
    };
    let tokens = |count: usize| {
        let list: Vec<String> = (0..count).map(|i| format!("\"t{i}.test\"")).collect();
        format!(
            "[secrets.gh]\ncommand = \"printf v\"\n\n[vm.tokens.t]\nsecret = \"gh\"\nhosts = [{}]\n\n",
            list.join(", ")
        )
    };
    let ports = |count: usize| {
        let list: Vec<String> = (0..count).map(|i| format!("\"{}\"", 10_000 + i)).collect();
        format!("[vm]\nports = [{}]\n\n", list.join(", "))
    };
    // Every row publishes one port by flag, beside the configuration's.
    let rows: Vec<(&str, String, Vec<&str>, Vec<IssueCode>)> = vec![
        (
            "a base URL from a secret",
            secret_base("false"),
            vec![],
            vec![IssueCode::NotSupportedYet],
        ),
        (
            "a model on localhost",
            config(&f, Some("http://localhost:11434"), ""),
            vec![],
            vec![IssueCode::NotSupportedYet],
        ),
        (
            "a model at an IPv6 address",
            config(&f, Some("http://[fd00::5]:8080"), ""),
            vec![],
            vec![IssueCode::ValueInvalid],
        ),
        (
            "a model on 127.0.0.1",
            config(&f, Some("http://127.0.0.1:11434"), ""),
            vec![],
            vec![IssueCode::NotSupportedYet],
        ),
        (
            "1,025 added destinations",
            config(&f, None, &hosts(1024)),
            vec!["one.test"],
            vec![IssueCode::ValueInvalid],
        ),
        (
            "1,025 added destinations, two of a token",
            config(&f, None, &format!("{}{}", hosts(1022), tokens(2))),
            vec!["one.test"],
            vec![IssueCode::ValueInvalid],
        ),
        (
            "1,024 added destinations, one of a token",
            config(&f, None, &format!("{}{}", hosts(1022), tokens(1))),
            vec!["one.test"],
            vec![],
        ),
        (
            "1,024 added destinations",
            config(&f, None, &hosts(1023)),
            vec!["one.test"],
            vec![],
        ),
        (
            "257 published ports (256 configured and one flag)",
            config(&f, None, &ports(256)),
            vec![],
            vec![IssueCode::ValueInvalid],
        ),
        (
            "256 published ports (255 configured and one flag)",
            config(&f, None, &ports(255)),
            vec![],
            vec![],
        ),
    ];
    for (name, text, flags, expected) in rows {
        f.configure(&text);

        let document = plan(&f, with_flags(None, &flags, &["20000:80"])).await;

        assert_eq!(
            problems(&document),
            expected,
            "{name}: {:#?}",
            document.problems
        );
    }
    // The host does not plan a network: a secret base URL is no problem there.
    f.configure(&secret_base("false"));
    let host = dry_run(&f.context(&[]), crate::common::runs::request())
        .await
        .expect("planned");
    assert_eq!(problems(&host), Vec::new(), "the host");
    assert_eq!(host.plan.network, None, "the host has no network");
}

/// A remote server whose URL has no host name a rule can allow is `value_invalid`, and two
/// published ports on one host port are a usage error.
#[tokio::test]
async fn unplannable_servers_and_ports_are_refused() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    f.define("\n[mcp-servers.v6]\nurl = \"https://[2001:db8::1]:8443/mcp\"\n");
    f.configure(&config(&f, None, ""));

    let document = plan(&f, vm_request()).await;
    let error = dry_run(
        &f.context(&[]),
        with_flags(None, &[], &["3000:1", "3000:2"]),
    )
    .await
    .expect_err("refused")
    .to_error_object();

    assert_eq!(
        problems(&document),
        [IssueCode::ValueInvalid],
        "{:#?}",
        document.problems
    );
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            pandra_protocol::ErrorCode::UsageError,
            "host port 3000 is published to two guest ports; publish each host port once"
        )
    );
}

/// A package's server on the host's loopback is `not_supported_yet`, and one on another local
/// address is not a destination of the run, so the guest reaches it only when the user names it.
#[tokio::test]
async fn a_servers_local_address_is_not_allowed() {
    let rows = [
        (
            "localhost",
            "http://localhost:8080/mcp",
            vec![IssueCode::NotSupportedYet],
        ),
        (
            "127.0.0.1",
            "https://127.0.0.1:8443/mcp",
            vec![IssueCode::NotSupportedYet],
        ),
        ("a private address", "https://10.0.0.5:8443/mcp", vec![]),
        ("the metadata address", "http://169.254.169.254/mcp", vec![]),
    ];
    for (name, url, expected) in rows {
        let guest = TempDir::new();
        let f = fixture(&guest).await;
        f.define(&format!("\n[mcp-servers.near]\nurl = \"{url}\"\n"));
        f.configure(&config(&f, None, ""));

        let document = plan(&f, with_flags(Some(NetworkPreset::Open), &[], &[])).await;

        assert_eq!(
            problems(&document),
            expected,
            "{name}: {:#?}",
            document.problems
        );
        assert!(
            destinations(&document)
                .iter()
                .all(|(_, source)| source != "mcp server near"),
            "{name}: {:?}",
            destinations(&document)
        );
    }
}

/// A server's public address is a destination of the server, which `--allow-host` takes over, so
/// the launch keeps it even when it became one of the host's addresses.
#[tokio::test]
async fn a_named_address_takes_over_a_servers() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    f.define("\n[mcp-servers.near]\nurl = \"https://198.51.99.1/mcp\"\n");
    f.configure(&config(&f, None, ""));
    let near = |document: &DryRunDocument| -> Vec<(String, String)> {
        destinations(document)
            .into_iter()
            .filter(|(destination, _)| destination == "198.51.99.1:443")
            .collect()
    };

    let planned = plan(&f, vm_request()).await;
    let named = plan(&f, with_flags(None, &["198.51.99.1"], &[])).await;

    assert_eq!(
        near(&planned),
        pairs(&[("198.51.99.1:443", "mcp server near")])
    );
    assert_eq!(near(&named), pairs(&[("198.51.99.1:443", "--allow-host")]));
}

/// A host port the configuration publishes to two guest ports, across its tables or beside a
/// flag, is `value_invalid` naming the configuration's file and the line of the entry that
/// publishes it again, or of the configured entry beside the flag.
#[tokio::test]
async fn a_configured_port_conflict_names_its_entry() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    let identity = f.identity();
    let file = f.context(&[]).dirs().config_dir().join("config.toml");
    // The tables start at line 8, after the harness's and the server's.
    let rows: [(&str, String, &[&str], u64); 2] = [
        (
            "across the tables",
            format!(
                "[vm]\nports = [\"3000:1\"]\n\n[agents.\"{identity}\".vm]\nports = [\"3000:2\"]\n\n"
            ),
            &[],
            12,
        ),
        (
            "beside a flag",
            "\n[vm]\nports = [\"3000:1\"]\n\n".to_owned(),
            &["3000:2"],
            10,
        ),
    ];
    for (name, ports, flags, line) in rows {
        f.configure(&config(&f, None, &ports));

        let document = plan(&f, with_flags(None, &[], flags)).await;

        let conflicts: Vec<_> = document
            .problems
            .iter()
            .filter(|problem| problem.issue.message.starts_with("host port 3000"))
            .map(|problem| {
                (
                    problem.issue.code,
                    problem.issue.message.clone(),
                    problem.issue.details.clone(),
                )
            })
            .collect();
        assert_eq!(
            conflicts,
            [(
                IssueCode::ValueInvalid,
                format!(
                    "host port 3000 is published to two guest ports; the ports of {} line {line} publish it",
                    file.display()
                ),
                Some(serde_json::json!({
                    "host_port": 3000,
                    "file": file.to_string_lossy(),
                    "line": line,
                })),
            )],
            "{name}: {:#?}",
            document.problems
        );
    }
}

/// A bundled server adds the hosts its runtime installs from: the Python package index's for `uv`, which installs the
/// locked dependencies when the server starts, and none for `node` or `binary`, whose code
/// carries what it loads.
#[tokio::test]
async fn a_bundle_adds_its_runtime_s_hosts() {
    let model = ("api.anthropic.com:443", "model");
    let pypi = [
        ("pypi.org:443", "runner of notes"),
        ("files.pythonhosted.org:443", "runner of notes"),
    ];
    for (runtime, want) in [
        ("node", vec![model]),
        ("uv", [model].into_iter().chain(pypi).collect()),
        ("binary", vec![model]),
    ] {
        let guest = TempDir::new();
        let f = RunFixture::builder()
            .options(with_guest(guest.path(), ContextOptions::default()))
            .build()
            .await;
        f.define(&crate::common::bundle::notes(&f.project(), runtime));
        f.configure(&format!(
            "[defaults]\ntarget = \"w\"\n\n[targets.w]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"k\" }}\nenv.ANTHROPIC_BASE_URL = \"https://api.anthropic.com\"\n\n[secrets.k]\ncommand = \"printf v\"\n\n[harnesses.claude-code]\nversion = \"{FAKE_VERSION}\"\nsecret-proxy = false\n"
        ));

        let document = plan(&f, vm_request()).await;

        assert_eq!(destinations(&document), pairs(&want), "{runtime}");
    }
}
