//! The `backend` keys and the `vm` tables, under headers and inline, and the values they refuse.

use std::path::{Path, PathBuf};

use pandra_config::{Configuration, Rule, VmTable};
use pandra_protocol::{Backend, MemorySize};

use super::{HOME, configuration, issues};

/// A value with its line.
type Lines<T> = Option<(T, u32)>;

/// What a `vm` table holds, each value with its line, for comparing whole tables.
type TableLines<'a> = (
    Lines<&'a str>,
    Lines<u32>,
    Lines<MemorySize>,
    Lines<&'a Path>,
    Lines<&'a Path>,
);

fn lines(table: &VmTable) -> TableLines<'_> {
    (
        table.image.as_ref().map(|v| (v.value.as_str(), v.at.line)),
        table.cpus.as_ref().map(|v| (v.value, v.at.line)),
        table.memory.as_ref().map(|v| (v.value, v.at.line)),
        table
            .kernel
            .as_ref()
            .map(|v| (v.value.as_path(), v.at.line)),
        table.guest.as_ref().map(|v| (v.value.as_path(), v.at.line)),
    )
}

fn size(text: &str) -> MemorySize {
    text.parse().expect("a size")
}

fn backends(config: &Configuration) -> (Lines<Backend>, Lines<Backend>) {
    let defaults = config.defaults.backend.as_ref();
    let agent = config
        .agent("reviewer")
        .and_then(|a| a.value.backend.as_ref());
    (
        defaults.map(|b| (b.value, b.at.line)),
        agent.map(|b| (b.value, b.at.line)),
    )
}

#[test]
fn vm_tables() {
    let (written, config) = configuration(
        "[defaults]\nbackend = \"vm\"\n\n[vm]\nimage = \"ghcr.io/acme/base:1\"\ncpus = 2\nmemory = \"8GiB\"\nkernel = \"~/vm/Image\"\nguest = \"bin/pandra\"\n\n[agents.\"reviewer\"]\nbackend = \"host\"\n\n[agents.\"reviewer\".vm]\nimage = \"ghcr.io/acme/other@sha256:0000000000000000000000000000000000000000000000000000000000000000\"\ncpus = 6\nmemory = \"1536MiB\"\n",
    );
    assert_eq!(
        backends(&config),
        (Some((Backend::Vm, 2)), Some((Backend::Host, 12)))
    );
    let guest = written.dir.path().join("bin/pandra");
    assert_eq!(
        lines(&config.vm),
        (
            Some(("ghcr.io/acme/base:1", 5)),
            Some((2, 6)),
            Some((size("8GiB"), 7)),
            Some((PathBuf::from(HOME).join("vm/Image").as_path(), 8)),
            Some((guest.as_path(), 9)),
        )
    );
    let agent = &config.agent("reviewer").expect("the agent").value.vm;
    assert_eq!(
        lines(agent),
        (
            Some((
                "ghcr.io/acme/other@sha256:0000000000000000000000000000000000000000000000000000000000000000",
                15
            )),
            Some((6, 16)),
            Some((size("1536MiB"), 17)),
            None,
            None,
        )
    );
}

#[test]
fn vm_tables_inline() {
    let (_written, config) = configuration(
        "defaults = { backend = \"vm\" }\nvm = { cpus = 3, memory = \"2GiB\", kernel = \"/k/Image\" }\nagents.\"reviewer\" = { backend = \"vm\", vm = { image = \"r.test/a:1\", memory = \"512MiB\" } }\n",
    );
    assert_eq!(
        backends(&config),
        (Some((Backend::Vm, 1)), Some((Backend::Vm, 3)))
    );
    assert_eq!(
        lines(&config.vm),
        (
            None,
            Some((3, 2)),
            Some((size("2GiB"), 2)),
            Some((Path::new("/k/Image"), 2)),
            None,
        )
    );
    let agent = &config.agent("reviewer").expect("the agent").value.vm;
    assert_eq!(
        lines(agent),
        (
            Some(("r.test/a:1", 3)),
            None,
            Some((size("512MiB"), 3)),
            None,
            None
        )
    );
}

#[test]
fn vm_bad_values() {
    let backend = Rule::InvalidValue {
        expected: "host or vm",
    };
    let cpus = Rule::InvalidValue {
        expected: "1 to 1000",
    };
    let cpus_shape = Rule::Shape {
        expected: "an integer from 1 to 1000",
    };
    let memory = Rule::InvalidValue {
        expected: "a size in MiB or GiB, such as \"512MiB\" or \"8GiB\"",
    };
    let rows: [(&str, &str, (&str, u32, Rule)); 8] = [
        (
            "backend docker",
            "[defaults]\nbackend = \"docker\"",
            ("defaults.backend", 2, backend.clone()),
        ),
        (
            "an agent's backend",
            "[agents.\"a\"]\nbackend = \"VM\"",
            ("agents.\"a\".backend", 2, backend),
        ),
        ("cpus 0", "[vm]\ncpus = 0", ("vm.cpus", 2, cpus.clone())),
        ("cpus 1001", "[vm]\ncpus = 1001", ("vm.cpus", 2, cpus)),
        (
            "cpus as a string",
            "[vm]\ncpus = \"4\"",
            ("vm.cpus", 2, cpus_shape),
        ),
        (
            "memory 8G",
            "[agents.\"a\".vm]\nmemory = \"8G\"",
            ("agents.\"a\".vm.memory", 2, memory),
        ),
        (
            "a typo",
            "[vm]\nimge = \"x:1\"",
            ("vm.imge", 2, Rule::UnknownKey),
        ),
        (
            "an agent's kernel",
            "[agents.\"a\".vm]\nkernel = \"/k\"",
            ("agents.\"a\".vm.kernel", 2, Rule::UnknownKey),
        ),
    ];
    for (name, text, (key, line, rule)) in rows {
        assert_eq!(issues(text), [(key.to_owned(), line, rule)], "{name}");
    }
}

/// A token as the rows compare it: its name, then its secret, hosts, and variable, each with
/// its line.
type TokenLines<'a> = (&'a str, (&'a str, u32), Vec<(&'a str, u32)>, Lines<&'a str>);

/// Each token of a `vm` table.
fn tokens(table: &VmTable) -> Vec<TokenLines<'_>> {
    table
        .tokens
        .iter()
        .map(|(name, token)| {
            (
                name.as_str(),
                (token.secret.value.as_str(), token.secret.at.line),
                token
                    .hosts
                    .iter()
                    .map(|host| (host.value.as_str(), host.at.line))
                    .collect(),
                token
                    .env
                    .as_ref()
                    .map(|env| (env.value.as_str(), env.at.line)),
            )
        })
        .collect()
}

/// The specification's token under a header, and an agent's written inline; a host is kept as
/// the network's rules read it, in lower case and without a trailing dot.
#[test]
fn tokens_under_a_header_and_inline() {
    let (_written, config) = configuration(
        "[secrets.gh]\nenv = \"GH_VALUE\"\n\n[vm.tokens.github]\nsecret = \"gh\"\nhosts = [\"github.com\", \"API.GitHub.com.\"]\nenv = \"GH_TOKEN\"\n\n[agents.\"reviewer\"]\nvm = { tokens = { lab = { secret = \"gh\", hosts = [\"git.lab.test\"] } } }\n",
    );

    assert_eq!(
        tokens(&config.vm),
        [(
            "github",
            ("gh", 5),
            vec![("github.com", 6), ("api.github.com", 6)],
            Some(("GH_TOKEN", 7)),
        )]
    );
    let agent = &config.agent("reviewer").expect("the agent").value.vm;
    assert_eq!(
        tokens(agent),
        [("lab", ("gh", 10), vec![("git.lab.test", 10)], None)]
    );
}

/// The issues a row expects, each a key, a line, and a rule.
type Issues<'a> = Vec<(&'a str, u32, Rule)>;

/// What a token refuses, each at its key and line.
#[test]
fn token_bad_values() {
    let host = Rule::Unparsed {
        what: "token host",
        reason: "a token's host is a host name without a port".to_owned(),
    };
    let token = |body: &str| format!("[secrets.gh]\nenv = \"V\"\n\n[vm.tokens.t]\n{body}");
    let rows: [(&str, String, Issues<'_>); 8] = [
        (
            "no hosts",
            token("secret = \"gh\""),
            vec![("vm.tokens.t.hosts", 4, Rule::MissingKey)],
        ),
        (
            "no secret",
            token("hosts = [\"github.com\"]"),
            vec![("vm.tokens.t.secret", 4, Rule::MissingKey)],
        ),
        (
            "an empty list of hosts",
            token("secret = \"gh\"\nhosts = []"),
            vec![(
                "vm.tokens.t.hosts",
                6,
                Rule::InvalidValue {
                    expected: "a list of at least one host name",
                },
            )],
        ),
        (
            "a wildcard",
            token("secret = \"gh\"\nhosts = [\"github.com\", \"*.github.com\"]"),
            vec![("vm.tokens.t.hosts", 6, host.clone())],
        ),
        (
            "a port",
            token("secret = \"gh\"\nhosts = [\"github.com:8443\"]"),
            vec![("vm.tokens.t.hosts", 6, host.clone())],
        ),
        (
            "an address",
            token("secret = \"gh\"\nhosts = [\"10.0.0.1\"]"),
            vec![("vm.tokens.t.hosts", 6, host)],
        ),
        (
            "an undefined secret",
            token("secret = \"other\"\nhosts = [\"github.com\"]"),
            vec![(
                "vm.tokens.t.secret",
                5,
                Rule::UndefinedReference {
                    kind: "secret",
                    name: "other".to_owned(),
                },
            )],
        ),
        (
            "an agent's undefined secret",
            "[agents.\"a\".vm.tokens.t]\nsecret = \"other\"\nhosts = [\"github.com\"]".to_owned(),
            vec![(
                "agents.\"a\".vm.tokens.t.secret",
                2,
                Rule::UndefinedReference {
                    kind: "secret",
                    name: "other".to_owned(),
                },
            )],
        ),
    ];
    for (name, text, expected) in rows {
        let expected: Vec<(String, u32, Rule)> = expected
            .into_iter()
            .map(|(key, line, rule)| (key.to_owned(), line, rule))
            .collect();
        assert_eq!(issues(&text), expected, "{name}");
    }
}
