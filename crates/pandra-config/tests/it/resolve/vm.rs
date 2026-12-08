//! The backend a run uses, and the settings of its VM merged from `[vm]` and the agent's table.

use std::path::Path;

use pandra_config::{Resolved, RunInputs, SetBy, VmSettings, resolve_backend, resolve_run};
use pandra_protocol::{Backend, MemorySize};

use super::{at, config, inputs};

const BACKENDS: &str = r#"[defaults]
backend = "vm"

[agents."a"]
backend = "host"
"#;

fn agent(identity: &str, line: u32) -> SetBy {
    SetBy::Agent {
        identity: identity.to_owned(),
        at: at(line),
    }
}

#[test]
fn backend_precedence() {
    let config = config(BACKENDS);
    let rows: [(&str, &str, Option<Backend>, Resolved<Backend>); 4] = [
        (
            "the flag over the agent",
            "a",
            Some(Backend::Vm),
            Resolved {
                value: Backend::Vm,
                origin: SetBy::Flag("--backend"),
            },
        ),
        (
            "the agent over the defaults",
            "a",
            None,
            Resolved {
                value: Backend::Host,
                origin: agent("a", 5),
            },
        ),
        (
            "the defaults",
            "b",
            None,
            Resolved {
                value: Backend::Vm,
                origin: SetBy::Defaults(at(2)),
            },
        ),
        (
            "the flag over the defaults",
            "b",
            Some(Backend::Host),
            Resolved {
                value: Backend::Host,
                origin: SetBy::Flag("--backend"),
            },
        ),
    ];
    for (name, identity, flag, expected) in rows {
        assert_eq!(
            resolve_backend(Some(&config), identity, flag),
            expected,
            "{name}"
        );
        let request = RunInputs {
            backend: flag,
            ..inputs(identity)
        };
        let settings = resolve_run(Some(&config), &request).expect("resolves");
        assert_eq!(settings.backend, expected, "{name}, through the run");
    }
    assert_eq!(
        resolve_backend(Some(&super::config("[vm]\ncpus = 2\n")), "a", None),
        Resolved {
            value: Backend::Host,
            origin: SetBy::Default
        },
        "a file without a backend"
    );
    assert_eq!(
        resolve_backend(None, "a", None),
        Resolved {
            value: Backend::Host,
            origin: SetBy::Default
        },
        "nothing"
    );

    // A resume keeps the session's backend over the flag and the configuration.
    let request = RunInputs {
        backend: Some(Backend::Vm),
        recorded_backend: Some(Backend::Host),
        ..inputs("b")
    };
    let resumed = Resolved {
        value: Backend::Host,
        origin: SetBy::Session,
    };
    assert_eq!(
        resolve_run(Some(&config), &request)
            .expect("resolves")
            .backend,
        resumed
    );
}

const VMS: &str = r#"[vm]
image = "r.test/base:1"
cpus = 2
memory = "2GiB"
kernel = "/k/Image"
guest = "/g/pandra"

[agents."a".vm]
cpus = 6
memory = "8GiB"

[agents."b".vm]
image = "r.test/b:1"
"#;

fn size(text: &str) -> MemorySize {
    text.parse().expect("a size")
}

#[test]
fn vm_merge() {
    let config = config(VMS);
    let file = |line| SetBy::File(at(line));
    let resolved = |identity| {
        resolve_run(Some(&config), &inputs(identity))
            .expect("resolves")
            .vm
    };
    let a = resolved("a");
    assert_eq!(
        (a.image, a.cpus, a.memory),
        (
            Some(Resolved {
                value: "r.test/base:1".to_owned(),
                origin: file(2)
            }),
            Some(Resolved {
                value: 6,
                origin: agent("a", 9)
            }),
            Some(Resolved {
                value: size("8GiB"),
                origin: agent("a", 10)
            }),
        )
    );
    let located = |located: Option<pandra_config::Located<std::path::PathBuf>>| {
        located.map(|path| (path.value, path.at.line))
    };
    assert_eq!(
        (located(a.kernel), located(a.guest)),
        (
            Some((Path::new("/k/Image").to_owned(), 5)),
            Some((Path::new("/g/pandra").to_owned(), 6))
        )
    );
    let b = resolved("b");
    assert_eq!(
        (b.image, b.cpus, b.memory),
        (
            Some(Resolved {
                value: "r.test/b:1".to_owned(),
                origin: agent("b", 13)
            }),
            Some(Resolved {
                value: 2,
                origin: file(3)
            }),
            Some(Resolved {
                value: size("2GiB"),
                origin: file(4)
            }),
        )
    );
    let c = resolved("c");
    assert_eq!(
        (c.image.map(|i| i.origin), c.cpus.map(|c| c.origin)),
        (Some(file(2)), Some(file(3))),
        "an agent without a vm table"
    );
    assert_eq!(
        resolve_run(None, &inputs("a")).expect("resolves").vm,
        VmSettings::default()
    );
}

const TOKENS: &str = r#"[secrets.gh]
env = "GH_VALUE"

[secrets.lab]
env = "LAB_VALUE"

[secrets.mine]
env = "MINE_VALUE"

[vm.tokens.github]
secret = "gh"
hosts = ["github.com"]

[vm.tokens.lab]
secret = "lab"
hosts = ["git.lab.test"]

[agents."a".vm.tokens.lab]
secret = "mine"
hosts = ["git.mine.test"]
"#;

/// The agent's tokens add to `[vm]`'s, a name in both is the agent's, and only a VM run reads
/// their secrets.
#[test]
fn tokens_merge_by_name_and_a_vm_run_reads_them() {
    let config = config(TOKENS);
    let run = |backend| {
        resolve_run(
            Some(&config),
            &RunInputs {
                backend: Some(backend),
                ..inputs("a")
            },
        )
        .expect("resolves")
    };

    let vm = run(Backend::Vm);
    let host = run(Backend::Host);

    let tokens: Vec<(&str, &str, Vec<&str>)> = vm
        .vm
        .tokens
        .iter()
        .map(|(name, token)| {
            (
                name.as_str(),
                token.secret.value.as_str(),
                token.hosts.iter().map(|host| host.value.as_str()).collect(),
            )
        })
        .collect();
    assert_eq!(
        tokens,
        [
            ("github", "gh", vec!["github.com"]),
            ("lab", "mine", vec!["git.mine.test"]),
        ]
    );
    let names = |settings: &pandra_config::RunSettings| -> Vec<String> {
        settings
            .secrets_needed
            .iter()
            .map(|name| name.as_str().to_owned())
            .collect()
    };
    assert_eq!(names(&vm), ["gh", "mine"]);
    assert_eq!(
        names(&host),
        Vec::<String>::new(),
        "a host run reads no token"
    );
}
