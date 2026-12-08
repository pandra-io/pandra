//! What a run uses from the configuration and its flags, each with where it was set: the target,
//! the layers, and the removals here, and the other resolved settings in `settings`.

use std::path::Path;
use std::sync::Arc;

use pandra_config::{
    Configuration, ConfiguredVar, Credential, DroppedTarget, Location, Recorded, ResolveError,
    Resolved, RunInputs, RunSettings, SelectedBy, SetBy, ValueSpec, parse_text, resolve_run,
};
use pandra_protocol::{HarnessKind, HarnessRules, InstructionsMode, PermissionMode, SecretName};
use serde_json::json;

use crate::common::{CLAUDE_CREDENTIAL_METHODS, CLAUDE_RULES_BASE};

mod added;
mod policy;
mod profile;
mod settings;
mod vm;

const PATH: &str = "/home/user/.config/pandra/config.toml";

/// Environment variables removed from the harness when a target carries `auth`.
const CREDENTIAL_REMOVALS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
];

const RULES: &[HarnessRules] = &[HarnessRules {
    credential_methods: CLAUDE_CREDENTIAL_METHODS.split_at(2).0,
    credential_removals: CREDENTIAL_REMOVALS,
    ..CLAUDE_RULES_BASE
}];

fn config(text: &str) -> Configuration {
    parse_text(Path::new(PATH), text, Path::new("/home/user")).expect("a valid configuration")
}

fn at(line: u32) -> Location {
    Location {
        file: Arc::from(Path::new(PATH)),
        line,
    }
}

fn secret(name: &str) -> SecretName {
    SecretName::try_new(name).expect("a secret name")
}

fn inputs(identity: &str) -> RunInputs<'_> {
    RunInputs {
        identity,
        adapters: RULES,
        ..RunInputs::default()
    }
}

fn resolve(config: &Configuration, request: &RunInputs<'_>) -> RunSettings {
    resolve_run(Some(config), request).expect("resolves")
}

fn target_by(name: &str, line: u32) -> SetBy {
    SetBy::Target {
        name: name.to_owned(),
        at: at(line),
    }
}

fn var(name: &str, value: ValueSpec, origin: SetBy) -> ConfiguredVar {
    ConfiguredVar {
        name: name.to_owned(),
        value: Resolved { value, origin },
    }
}

fn literal(text: &str) -> ValueSpec {
    ValueSpec::Literal(text.to_owned())
}

const SELECTION: &str = r#"[defaults]
target = "d"

[targets.d]
harness = "claude-code"

[targets.w]
harness = "claude-code"
model = "wm"
env.CLAUDE_CODE_OAUTH_TOKEN = { secret = "t" }

[targets.c]
harness = "codex"

[agents."a"]
target = "w"

[secrets.t]
env = "T"
"#;

#[test]
#[expect(clippy::too_many_lines, reason = "one block per selection branch")]
fn target_selection_rows() {
    let config = config(SELECTION);

    let agent_target = resolve(&config, &inputs("a"));
    assert_eq!(
        agent_target.target,
        Some(Resolved {
            value: "w".to_owned(),
            origin: SetBy::Agent {
                identity: "a".to_owned(),
                at: at(16)
            },
        })
    );
    assert_eq!(agent_target.harness(), Some(HarnessKind::ClaudeCode));
    assert_eq!(agent_target.harness_origin(), Some(&target_by("w", 8)));
    assert_eq!(agent_target.harness_selected_by(), SelectedBy::Target);
    assert_eq!(
        agent_target.model,
        Some(Resolved {
            value: "wm".to_owned(),
            origin: target_by("w", 9)
        })
    );
    assert_eq!(
        agent_target.credential,
        Some(Credential {
            variable: "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
            secret: secret("t"),
            at: at(10)
        })
    );

    let defaults_target = resolve(&config, &inputs("b"));
    assert_eq!(
        defaults_target.target,
        Some(Resolved {
            value: "d".to_owned(),
            origin: SetBy::Defaults(at(2))
        })
    );

    let flagged = resolve(
        &config,
        &RunInputs {
            target: Some("w"),
            model: Some("x"),
            ..inputs("b")
        },
    );
    assert_eq!(
        flagged.target.map(|t| (t.value, t.origin)),
        Some(("w".to_owned(), SetBy::Flag("--target")))
    );
    assert_eq!(
        flagged.model,
        Some(Resolved {
            value: "x".to_owned(),
            origin: SetBy::Flag("--model")
        })
    );

    assert_eq!(
        resolve_run(
            Some(&config),
            &RunInputs {
                target: Some("nope"),
                ..inputs("b")
            }
        ),
        Err(ResolveError::TargetNotFound {
            name: "nope".to_owned()
        })
    );

    let dropped = resolve(
        &config,
        &RunInputs {
            harness: Some(HarnessKind::Codex),
            ..inputs("a")
        },
    );
    assert_eq!(dropped.target, None);
    assert_eq!(
        dropped.dropped_target,
        Some(DroppedTarget {
            name: "w".to_owned(),
            at: at(16),
            by: SetBy::Flag("--harness"),
        })
    );
    assert_eq!(dropped.harness(), Some(HarnessKind::Codex));
    assert_eq!(dropped.harness_selected_by(), SelectedBy::Flag);
    assert_eq!(dropped.credential, None);
    assert_eq!(dropped.model, None);

    let own_provider = resolve(
        &config,
        &RunInputs {
            provider: Some("anthropic"),
            ..inputs("a")
        },
    );
    assert_eq!(own_provider.target.map(|t| t.value), Some("w".to_owned()));
    assert_eq!(own_provider.dropped_target, None);

    let other_provider = resolve(
        &config,
        &RunInputs {
            provider: Some("openai"),
            ..inputs("a")
        },
    );
    assert_eq!(other_provider.target, None);
    assert_eq!(
        other_provider.dropped_target.map(|d| d.by),
        Some(SetBy::Flag("--provider"))
    );

    assert_eq!(
        resolve_run(
            Some(&config),
            &RunInputs {
                target: Some("w"),
                harness: Some(HarnessKind::Codex),
                ..inputs("b")
            }
        ),
        Err(ResolveError::TargetConflict {
            target: "w".to_owned(),
            flag: "--harness",
            flag_value: "codex".to_owned(),
            target_value: "claude-code".to_owned(),
        })
    );

    assert_eq!(
        resolve_run(
            Some(&config),
            &RunInputs {
                target: Some("w"),
                provider: Some("openai"),
                ..inputs("b")
            }
        ),
        Err(ResolveError::TargetConflict {
            target: "w".to_owned(),
            flag: "--provider",
            flag_value: "openai".to_owned(),
            target_value: "anthropic".to_owned(),
        })
    );

    let resume = |target, harness| RunInputs {
        resume: Some(Recorded {
            target,
            harness,
            instructions_mode: InstructionsMode::Append,
        }),
        implicit_harness: Some(HarnessKind::ClaudeCode),
        ..inputs("b")
    };
    let recorded = resolve(&config, &resume(Some("w"), HarnessKind::ClaudeCode));
    assert_eq!(recorded.target.map(|t| t.value), Some("w".to_owned()));
    // defaults.target is "d", but a session created without a target never adopts one later.
    let untargeted = resolve(&config, &resume(None, HarnessKind::ClaudeCode));
    assert_eq!(untargeted.target, None);
    assert_eq!(untargeted.harness(), Some(HarnessKind::ClaudeCode));
    // A session recorded on another harness keeps it, whatever the caller's implicit one.
    let codex = resolve(&config, &resume(None, HarnessKind::Codex));
    assert_eq!(codex.harness(), Some(HarnessKind::Codex));
    assert_eq!(
        resolve_run(
            Some(&config),
            &resume(Some("gone"), HarnessKind::ClaudeCode)
        ),
        Err(ResolveError::RecordedTargetMissing {
            name: "gone".to_owned()
        })
    );
    assert_eq!(
        resolve_run(Some(&config), &resume(Some("c"), HarnessKind::ClaudeCode)),
        Err(ResolveError::RecordedHarnessMismatch {
            name: "c".to_owned(),
            recorded: HarnessKind::ClaudeCode,
            now: HarnessKind::Codex,
        })
    );

    let no_config = resolve_run(
        None,
        &RunInputs {
            harness: Some(HarnessKind::ClaudeCode),
            ..inputs("b")
        },
    )
    .expect("resolves");
    assert_eq!(no_config.harness_origin(), Some(&SetBy::Flag("--harness")));
    assert_eq!(
        no_config.permission,
        Resolved {
            value: PermissionMode::Auto,
            origin: SetBy::Default
        }
    );
    assert_eq!(no_config.environment, []);

    let empty = self::config("[targets.w]\nharness = \"claude-code\"\n");
    let implicit = resolve(
        &empty,
        &RunInputs {
            implicit_harness: Some(HarnessKind::ClaudeCode),
            ..inputs("b")
        },
    );
    assert_eq!(implicit.harness(), Some(HarnessKind::ClaudeCode));
    assert_eq!(implicit.harness_origin(), Some(&SetBy::Default));
    assert_eq!(implicit.harness_selected_by(), SelectedBy::None);
    let nothing = resolve(&empty, &inputs("b"));
    assert_eq!(nothing.harness(), None);
    assert_eq!(nothing.harness_selected_by(), SelectedBy::None);
}

const LAYERS: &str = r#"[defaults.env]
A = "1"
B = "1"

[harnesses.claude-code]
secret-proxy = false

[harnesses.claude-code.env]
B = "2"
C = "2"

[harnesses.claude-code.settings]
theme = "dark"

[targets.t]
harness = "claude-code"
env.C = "3"
env.D = { secret = "s" }

[agents."a"]
env.D = "4"
env.E = { secret = "s2" }

[secrets.s]
keychain = { service = "pandra", account = "s" }

[secrets.s2]
file = "/run/s2"
"#;

/// A resume keeps the target and the harness the session was created with, so both are set by
/// the session; what the target writes keeps the target's origin.
#[test]
fn resume_keeps_the_target_and_harness() {
    let config = config(SELECTION);
    let resume = |target| RunInputs {
        resume: Some(Recorded {
            target,
            harness: HarnessKind::ClaudeCode,
            instructions_mode: InstructionsMode::Append,
        }),
        implicit_harness: Some(HarnessKind::ClaudeCode),
        ..inputs("b")
    };

    let targeted = resolve(&config, &resume(Some("w")));
    assert_eq!(
        targeted
            .target
            .as_ref()
            .map(|target| (target.value.as_str(), &target.origin)),
        Some(("w", &SetBy::Session))
    );
    assert_eq!(targeted.harness_origin(), Some(&SetBy::Session));
    assert_eq!(
        targeted.model.map(|model| model.origin),
        Some(target_by("w", 9)),
        "the model the target writes"
    );

    let untargeted = resolve(&config, &resume(None));
    assert_eq!(untargeted.target, None);
    assert_eq!(untargeted.harness_origin(), Some(&SetBy::Session));
}

/// A variable a run sets itself, such as with `--env`, drops the configured one and the secret
/// only it needed; a secret another variable still needs stays.
#[test]
fn replaced_variables_drop_their_secrets() {
    let config = config(LAYERS);
    let rows: [(&[&str], &[&str], Vec<SecretName>); 2] = [
        (&["A"], &["B", "C", "D", "E"], vec![secret("s2")]),
        (&["E", "B"], &["A", "C", "D"], Vec::new()),
    ];
    for (replaced, kept, needed) in rows {
        let mut settings = resolve(
            &config,
            &RunInputs {
                target: Some("t"),
                ..inputs("a")
            },
        );

        settings.replace_variables(replaced);

        let names: Vec<&str> = settings
            .environment
            .iter()
            .map(|var| var.name.as_str())
            .collect();
        assert_eq!(
            (names.as_slice(), settings.secrets_needed),
            (kept, needed),
            "{replaced:?}"
        );
    }
}

#[test]
fn layers_merge_narrowest_last() {
    let config = config(LAYERS);
    let agent = |line| SetBy::Agent {
        identity: "a".to_owned(),
        at: at(line),
    };
    let harness = |line| SetBy::Harness {
        kind: HarnessKind::ClaudeCode,
        at: at(line),
    };

    let settings = resolve(
        &config,
        &RunInputs {
            target: Some("t"),
            ..inputs("a")
        },
    );
    assert_eq!(
        settings.environment,
        [
            var("A", literal("1"), SetBy::Defaults(at(2))),
            var("B", literal("2"), harness(9)),
            var("C", literal("3"), target_by("t", 17)),
            var("D", literal("4"), agent(21)),
            var(
                "E",
                ValueSpec::Secret {
                    name: secret("s2"),
                    format: None,
                },
                agent(22)
            ),
        ]
    );
    // The agent's literal D replaces the target's secret s, so only s2 is read.
    assert_eq!(settings.secrets_needed, [secret("s2")]);

    let implicit = resolve(
        &config,
        &RunInputs {
            implicit_harness: Some(HarnessKind::ClaudeCode),
            ..inputs("b")
        },
    );
    assert_eq!(
        implicit.environment,
        [
            var("A", literal("1"), SetBy::Defaults(at(2))),
            var("B", literal("2"), harness(9)),
            var("C", literal("2"), harness(10)),
        ]
    );
    assert_eq!(
        implicit.harness_settings.get("theme").map(|v| &v.value),
        Some(&json!("dark"))
    );
    assert_eq!(
        implicit.secret_proxy,
        Resolved {
            value: false,
            origin: harness(6)
        }
    );

    let no_harness = resolve(&config, &inputs("b"));
    assert_eq!(
        no_harness.environment,
        [
            var("A", literal("1"), SetBy::Defaults(at(2))),
            var("B", literal("1"), SetBy::Defaults(at(3))),
        ]
    );
}

#[test]
fn a_store_credential_an_env_source_reads_stays() {
    let settings = resolve(
        &config(
            "[secrets.op]\n1password = \"op://Work/Slack/token\"\n\n\
             [secrets.op-token]\nenv = \"OP_SERVICE_ACCOUNT_TOKEN\"\n\n\
             [secrets.host]\nenv = \"PANDRA_HOST_X\"\n",
        ),
        &inputs("a"),
    );
    assert_eq!(
        settings.removals,
        ["OP_CONNECT_HOST", "OP_CONNECT_TOKEN", "OP_SESSION"]
    );
    // Pandra's own names are never kept.
    assert_eq!(settings.env_sources, ["OP_SERVICE_ACCOUNT_TOKEN"]);
}

const STORES: &str = r#"[targets.t]
harness = "claude-code"
env.ANTHROPIC_API_KEY = { secret = "k" }

[harnesses.claude-code.env]
CLAUDE_CODE_USE_BEDROCK = "1"

[defaults.env]
ANTHROPIC_AUTH_TOKEN = "x"
OP_SERVICE_ACCOUNT_TOKEN = "y"
KEPT = "z"

[secrets.k]
env = "HOST_KEY"

[secrets.other]
env = "CLAUDE_CODE_OAUTH_TOKEN"

[secrets.op]
1password = "op://Work/Slack/token"

[secrets.bw]
bitwarden = "Deploy/token"

[secrets.aws]
aws-secrets-manager = "arn:aws:secretsmanager:r:1:secret:n"
"#;

#[test]
fn removals_follow_the_stores_and_the_credential() {
    let stores = [
        "BW_CLIENTID",
        "BW_CLIENTSECRET",
        "BW_SESSION",
        "OP_CONNECT_HOST",
        "OP_CONNECT_TOKEN",
        "OP_SERVICE_ACCOUNT_TOKEN",
        "OP_SESSION",
    ];
    let with_auth = resolve(
        &config(STORES),
        &RunInputs {
            target: Some("t"),
            ..inputs("a")
        },
    );
    // The variable the credential's `env` source reads goes too, so the harness gets only the
    // placeholder.
    let mut expected: Vec<&str> = stores
        .iter()
        .chain(CREDENTIAL_REMOVALS)
        // No layer sets the credential's base URL, so an inherited one that would move it goes.
        .chain(&["ANTHROPIC_BASE_URL", "HOST_KEY"])
        .copied()
        .collect();
    expected.sort_unstable();
    assert_eq!(with_auth.removals, expected);
    // A competitor that another secret reads stays removed, so the credential is the only one;
    // only the variables nothing removes are kept.
    assert_eq!(with_auth.env_sources, Vec::<String>::new());
    // A removed name is dropped from the layers too, so the target's credential is the only one.
    assert_eq!(
        with_auth.environment,
        [var("KEPT", literal("z"), SetBy::Defaults(at(11)))]
    );

    let without_auth = config(&STORES.replace("env.ANTHROPIC_API_KEY = { secret = \"k\" }\n", ""));
    let without_auth = resolve(
        &without_auth,
        &RunInputs {
            target: Some("t"),
            ..inputs("a")
        },
    );
    assert_eq!(without_auth.removals, stores);

    // A base URL the configuration sets stays, in the removals' place and in the layers alike.
    let own_url = config(&STORES.replace(
        "env.ANTHROPIC_API_KEY = { secret = \"k\" }\n",
        "env.ANTHROPIC_API_KEY = { secret = \"k\" }\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n",
    ));
    let own_url = resolve(
        &own_url,
        &RunInputs {
            target: Some("t"),
            ..inputs("a")
        },
    );
    assert!(
        !own_url
            .removals
            .iter()
            .any(|name| name == "ANTHROPIC_BASE_URL")
    );
    assert!(
        own_url
            .target_environment
            .iter()
            .any(|var| var.name == "ANTHROPIC_BASE_URL")
    );
    let names: Vec<&str> = without_auth
        .configured_env()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        ["ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "KEPT"]
    );
}
