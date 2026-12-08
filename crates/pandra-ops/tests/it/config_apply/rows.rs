//! A check's diff of the parts, which the console's save pop-up draws instead of the file's
//! lines: a group for each part, agent, `Defaults`, or harness the list changes, and in it each
//! field's old and new value.

use std::fs;
use std::path::PathBuf;

use pandra_harness::managed::release_version;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    ApplyMode, ApplyRequest, ChangeGroup, ConfigChange, Context, ContextOptions, FieldChange,
    Force, Interaction, McpSetRequest, McpUseRequest, OperationLimits, PartKind, Scope, SetRequest,
    SetValue, TargetSetRequest, TargetUseRequest, UnsetRequest, UseRequest, config_apply,
};
use pandra_package::Limits;
use pandra_protocol::{ErrorCode, HarnessKind, Identity};
use pandra_state::FetchHolder;
use pandra_test_support::hermetic_env;

use super::{Fixture, name, secret_env, slack, work_target};
use crate::config_common::{block_on, hold_in};

/// A configuration `slack-work` that fits the agent's `slack`.
const SLACK_WORK: &str = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack-work]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T0123\"\n";

/// The record of `notifier`'s `slack` allowed to receive [`SLACK_WORK`].
const SLACK_RECORD: &str = "inputs = { tenant = { value = \"T0123\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n";

/// One row of the table: the file, the changes saved before, the list checked, and the groups
/// its preview gives.
struct Row {
    name: &'static str,
    file: String,
    setup: fn() -> Vec<ConfigChange>,
    list: fn() -> Vec<ConfigChange>,
    groups: fn() -> Vec<ChangeGroup>,
}

/// A group headed `kind name mark`, with `fields`.
pub(super) fn group(
    kind: &'static str,
    name: &str,
    mark: Option<&str>,
    fields: Vec<FieldChange>,
) -> ChangeGroup {
    ChangeGroup {
        kind,
        name: name.to_owned(),
        mark: mark.map(str::to_owned),
        fields,
    }
}

/// A field a save adds.
pub(super) fn added(field: &str, value: &str) -> FieldChange {
    FieldChange {
        field: field.to_owned(),
        old: None,
        new: Some(value.to_owned()),
    }
}

/// A field a save removes.
pub(super) fn removed(field: &str, value: &str) -> FieldChange {
    FieldChange {
        field: field.to_owned(),
        old: Some(value.to_owned()),
        new: None,
    }
}

/// A field a save changes.
fn changed(field: &str, old: &str, new: &str) -> FieldChange {
    FieldChange {
        field: field.to_owned(),
        old: Some(old.to_owned()),
        new: Some(new.to_owned()),
    }
}

/// `config mcp set slack-work --agent notifier --server slack` with `tenant` and the secret `tok`.
fn slack_work(tenant: &str) -> ConfigChange {
    ConfigChange::McpSet(McpSetRequest {
        secrets: vec![("token".to_owned(), name("tok"))],
        ..slack("slack-work", &[("tenant", tenant)])
    })
}

/// `config set KEY VALUE` from the root.
fn set_root(key: &str, value: &str) -> ConfigChange {
    ConfigChange::Set(SetRequest {
        scope: Scope::Root,
        key: key.to_owned(),
        value: SetValue::Text(value.to_owned()),
    })
}

/// `config unset KEY` from the root.
fn unset_root(key: &str) -> ConfigChange {
    ConfigChange::Unset(UnsetRequest {
        scope: Scope::Root,
        key: key.to_owned(),
    })
}

/// `config target set work --model MODEL`.
fn model(model: &str) -> ConfigChange {
    ConfigChange::TargetSet(TargetSetRequest {
        name: "work".to_owned(),
        model: Some(model.to_owned()),
        ..TargetSetRequest::default()
    })
}

/// Checks each of `rows`: its list against its file, the preview's groups compared whole.
async fn check_rows(rows: Vec<Row>) {
    for row in rows {
        let f = Fixture::new(&row.file).await;
        f.save((row.setup)()).await.expect(row.name);

        let preview = f.check((row.list)()).await;

        assert_eq!(preview.changes, (row.groups)(), "{}", row.name);
    }
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn a_preview_is_a_diff_of_the_parts() {
    check_rows(vec![
        Row {
            name: "new_target",
            file: String::new(),
            setup: Vec::new,
            list: || vec![secret_env("tok", "TOK"), work_target("tok")],
            groups: || {
                vec![
                    group("Secret", "tok", Some("(new)"), vec![added("store", "env TOK")]),
                    group(
                        "Target",
                        "work",
                        Some("(new)"),
                        vec![
                            added("harness", "claude-code"),
                            added("login", "api-key, secret tok"),
                        ],
                    ),
                ]
            },
        },
        Row {
            name: "model_change",
            file: "[targets.work]\nharness = \"claude-code\"\n".to_owned(),
            setup: || vec![model("a")],
            list: || vec![model("b")],
            groups: || vec![group("Target", "work", None, vec![changed("model", "a", "b")])],
        },
        Row {
            name: "copy",
            file: "[targets.work]\nharness = \"claude-code\"\n".to_owned(),
            setup: Vec::new,
            list: || {
                vec![ConfigChange::Copy {
                    part: PartKind::Target,
                    from: "work".to_owned(),
                    to: "work-2".to_owned(),
                }]
            },
            groups: || vec![group("Target", "work-2", Some("(copy of work)"), Vec::new())],
        },
        Row {
            name: "input_named_method",
            file: "[mcp.x]\nmethod = \"npm\"\ninputs.method = \"a\"\n".to_owned(),
            setup: Vec::new,
            list: || vec![set_root("mcp.x.inputs.method", "b")],
            groups: || {
                vec![group(
                    "MCP configuration",
                    "x",
                    None,
                    vec![changed("inputs.method", "\"a\"", "\"b\"")],
                )]
            },
        },
        Row {
            name: "inputs_named_as_keys",
            file: "[mcp.y]\ninputs = { method = \"a\", \"inputs.method\" = \"b\" }\n".to_owned(),
            setup: Vec::new,
            list: || vec![unset_root("mcp.y")],
            groups: || {
                vec![group(
                    "MCP configuration",
                    "y",
                    Some("(removed)"),
                    vec![
                        removed("inputs.\"inputs.method\"", "\"b\""),
                        removed("inputs.method", "\"a\""),
                    ],
                )]
            },
        },
        Row {
            name: "copy_beside_a_secret_of_its_name",
            file: "[targets.work]\nharness = \"claude-code\"\n".to_owned(),
            setup: Vec::new,
            list: || {
                vec![
                    secret_env("work-2", "W2"),
                    ConfigChange::Copy {
                        part: PartKind::Target,
                        from: "work".to_owned(),
                        to: "work-2".to_owned(),
                    },
                ]
            },
            groups: || {
                vec![
                    group("Secret", "work-2", Some("(new)"), vec![added("store", "env W2")]),
                    group("Target", "work-2", Some("(copy of work)"), Vec::new()),
                ]
            },
        },
        Row {
            name: "default_target",
            file: "[targets.work]\nharness = \"claude-code\"\n".to_owned(),
            setup: Vec::new,
            list: || {
                vec![ConfigChange::TargetUse(TargetUseRequest {
                    name: "work".to_owned(),
                    agent: None,
                })]
            },
            groups: || vec![group("Defaults", "", None, vec![added("target", "work")])],
        },
        Row {
            name: "harness_pin",
            file: String::new(),
            setup: Vec::new,
            list: || {
                vec![ConfigChange::HarnessUse(UseRequest::Version {
                    harness: HarnessKind::ClaudeCode,
                    version: release_version("2.1.1").expect("a release"),
                })]
            },
            groups: || vec![group("Harness", "claude-code", None, vec![added("pinned", "2.1.1")])],
        },
        Row {
            name: "harness_path",
            file: String::new(),
            setup: Vec::new,
            list: || {
                vec![ConfigChange::HarnessUse(UseRequest::Path {
                    harness: HarnessKind::Codex,
                    path: PathBuf::from("/opt/codex"),
                })]
            },
            groups: || vec![group("Harness", "codex", None, vec![added("pinned", "/opt/codex")])],
        },
        Row {
            name: "empty_configuration",
            file: "[mcp.empty]\n".to_owned(),
            setup: Vec::new,
            list: || vec![ConfigChange::McpRemove("empty".to_owned(), Force::No)],
            groups: || vec![group("MCP configuration", "empty", Some("(removed)"), Vec::new())],
        },
        Row {
            name: "inline_and_header",
            file: "[targets]\nwork = { harness = \"claude-code\", model = \"a\" }\n".to_owned(),
            setup: Vec::new,
            list: || vec![model("a")],
            groups: Vec::new,
        },
        Row {
            name: "variable_set",
            file: String::new(),
            setup: Vec::new,
            list: || {
                vec![ConfigChange::Set(SetRequest {
                    scope: Scope::Agent("notifier".to_owned()),
                    key: "env.SLACK_CHANNEL".to_owned(),
                    value: SetValue::Text("#ops".to_owned()),
                })]
            },
            groups: || {
                vec![group(
                    "Agent",
                    "notifier",
                    None,
                    vec![added("variable SLACK_CHANNEL", "\"#ops\"")],
                )]
            },
        },
        Row {
            name: "secret_remove",
            file: "[secrets.tok]\nenv = \"TOK\"\n".to_owned(),
            setup: Vec::new,
            list: || vec![ConfigChange::SecretRemove(name("tok"), Force::No)],
            groups: || {
                vec![group(
                    "Secret",
                    "tok",
                    Some("(removed)"),
                    vec![removed("store", "env TOK")],
                )]
            },
        },
        Row {
            name: "one_password_remove",
            file: "[secrets.slack]\n1password = \"op://Work/Slack Bot/token\"\n".to_owned(),
            setup: Vec::new,
            list: || vec![ConfigChange::SecretRemove(name("slack"), Force::No)],
            groups: || {
                vec![group(
                    "Secret",
                    "slack",
                    Some("(removed)"),
                    vec![removed("store", "1Password op://Work/Slack Bot/token")],
                )]
            },
        },
        Row {
            name: "agent_removal_with_vm",
            file: "[secrets.gh-token]\nenv = \"GH\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[agents.\"notifier\"]\ntarget = \"work\"\nvm.cpus = 4\npolicy.network-preset = \"strict\"\n\n[agents.\"notifier\".vm.tokens.gh]\nsecret = \"gh-token\"\nhosts = [\"api.github.com\"]\nenv = \"GH_TOKEN\"\n".to_owned(),
            setup: Vec::new,
            list: || vec![unset_root("agents.\"notifier\"")],
            groups: || {
                vec![group(
                    "Agent",
                    "notifier",
                    None,
                    vec![
                        removed("policy.network-preset", "strict"),
                        removed("target", "work"),
                        removed("vm.cpus", "4"),
                        removed("vm.tokens.gh.env", "GH_TOKEN"),
                        removed("vm.tokens.gh.hosts", "api.github.com"),
                        removed("vm.tokens.gh.secret", "gh-token"),
                    ],
                )]
            },
        },
    ])
    .await;
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
async fn allowed_follows_the_runs_decision_on_each_side() {
    check_rows(vec![
        Row {
            name: "mcp_remove_in_use",
            file: "[secrets.tok]\nenv = \"TOK\"\n".to_owned(),
            setup: || vec![slack_work("T0123")],
            list: || vec![ConfigChange::McpRemove("slack-work".to_owned(), Force::Yes)],
            groups: || {
                vec![
                    group(
                        "MCP configuration",
                        "slack-work",
                        Some("(removed)"),
                        vec![removed("tenant", "\"T0123\""), removed("token", "secret tok")],
                    ),
                    group(
                        "Agent",
                        "notifier",
                        None,
                        vec![removed("MCP server slack", "uses slack-work, allowed")],
                    ),
                ]
            },
        },
        Row {
            name: "input_of_used_configuration",
            file: "[secrets.tok]\nenv = \"TOK\"\n".to_owned(),
            setup: || vec![slack_work("T0123")],
            list: || vec![slack_work("T0456")],
            groups: || {
                vec![group(
                    "MCP configuration",
                    "slack-work",
                    None,
                    vec![changed("tenant", "\"T0123\"", "\"T0456\"")],
                )]
            },
        },
        // The settings a removed agent left: the store holds no `gone`, so its server has no
        // allowance of its own and the check goes on.
        Row {
            name: "agent_not_in_the_store",
            file: format!("{SLACK_WORK}\n[agents.\"gone\"]\nmcp.slack = \"slack-work\"\n"),
            setup: Vec::new,
            list: || vec![set_root("mcp.slack-work.inputs.tenant", "T0456")],
            groups: || {
                vec![group(
                    "MCP configuration",
                    "slack-work",
                    None,
                    vec![changed("tenant", "\"T0123\"", "\"T0456\"")],
                )]
            },
        },
        Row {
            name: "allowance_only_record",
            file: format!("{SLACK_WORK}\n[allowed-servers.\"notifier\".slack]\n{SLACK_RECORD}"),
            setup: Vec::new,
            list: || vec![unset_root("allowed-servers.\"notifier\".slack")],
            groups: || {
                vec![group(
                    "Agent",
                    "notifier",
                    None,
                    vec![removed("MCP server slack", "allowed")],
                )]
            },
        },
        Row {
            name: "allowed_again",
            file: "[secrets.tok]\nenv = \"TOK\"\n".to_owned(),
            setup: || {
                vec![
                    slack_work("T0123"),
                    set_root("mcp.slack-work.inputs.tenant", "T0456"),
                ]
            },
            list: || {
                vec![ConfigChange::McpUse(McpUseRequest {
                    name: "slack-work".to_owned(),
                    agent: "notifier".to_owned(),
                    server: "slack".to_owned(),
                })]
            },
            groups: || {
                vec![group(
                    "Agent",
                    "notifier",
                    None,
                    vec![changed(
                        "MCP server slack",
                        "uses slack-work",
                        "uses slack-work, allowed",
                    )],
                )]
            },
        },
        Row {
            name: "stale_assignment",
            file: format!(
                "{SLACK_WORK}\n[agents.\"notifier\"]\nmcp.gone = \"slack-work\"\n\n[allowed-servers.\"notifier\".gone]\n{SLACK_RECORD}"
            ),
            setup: || {
                vec![ConfigChange::McpUse(McpUseRequest {
                    name: "slack-work".to_owned(),
                    agent: "notifier".to_owned(),
                    server: "slack".to_owned(),
                })]
            },
            list: || vec![ConfigChange::McpRemove("slack-work".to_owned(), Force::Yes)],
            groups: || {
                vec![
                    group(
                        "MCP configuration",
                        "slack-work",
                        Some("(removed)"),
                        vec![removed("tenant", "\"T0123\""), removed("token", "secret tok")],
                    ),
                    group(
                        "Agent",
                        "notifier",
                        None,
                        vec![
                            removed("MCP server gone", "uses slack-work, allowed"),
                            removed("MCP server slack", "uses slack-work, allowed"),
                        ],
                    ),
                ]
            },
        },
    ])
    .await;
}

#[tokio::test]
async fn the_preview_names_the_file_from_home() {
    let f = Fixture::new("").await;
    // A backslash, which an escaped path doubles, so the path must arrive raw.
    let file = f.path().join("home/back\\slash/config.toml");
    fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
    fs::write(&file, "").expect("write the configuration");

    let preview = config_apply(
        &f.cx_of(f.path(), file),
        ApplyRequest {
            changes: vec![secret_env("tok", "TOK")],
            mode: ApplyMode::Check,
            expected: None,
        },
    )
    .await
    .expect("checked")
    .preview
    .expect("a check has a preview");

    assert_eq!(preview.file, "~/back\\slash/config.toml");
}

/// A list of changes a row of a table checks.
type Changes = fn() -> Vec<ConfigChange>;

/// The bytes the instructions of each agent of [`allowances_share_one_budget`] are padded to.
const PADDED: u64 = 64 << 10;

/// The context of `f` whose reads share a budget of `bytes` bytes and any number of entries.
fn read_bound(f: &Fixture, bytes: u64) -> Context {
    ContextBuilder::new(f.path())
        .vars(hermetic_env(f.path()))
        .options(ContextOptions {
            interaction: Interaction::NonInteractive,
            keychain_program: Some(f.base.keychain().path.clone()),
            config_file: Some(f.file()),
            limits: OperationLimits {
                read: Limits {
                    max_entries: usize::MAX,
                    max_bytes: bytes,
                },
                ..OperationLimits::default()
            },
            ..ContextOptions::default()
        })
        .build()
        .expect("a context")
}

/// A check reads the packages of every agent whose server a change reaches within one budget:
/// two packages of a little over [`PADDED`] bytes each pass a bound of one and a half of them
/// apart and are refused together, naming the second agent read, and pass a bound above both. An
/// edit that only moves the configuration's lines reaches no server, so it reads no package.
#[tokio::test]
async fn allowances_share_one_budget() {
    let tenant = || vec![set_root("mcp.slack-work.inputs.tenant", "T0456")];
    // A new secret's table goes above `[mcp.slack-work]`, which moves its lines and nothing else.
    let moved = || vec![secret_env("new", "NEW")];
    let rows: [(&str, u64, Changes, bool); 3] = [
        ("between one package and two", PADDED * 3 / 2, tenant, false),
        ("above both packages", PADDED * 4, tenant, true),
        (
            "an edit that only moves the lines",
            PADDED * 3 / 2,
            moved,
            true,
        ),
    ];
    for (label, bytes, changes, passes) in rows {
        let f = Fixture::new("").await;
        fs::write(
            f.project().join("instructions.md"),
            "x".repeat(usize::try_from(PADDED).expect("a size")),
        )
        .expect("pad the instructions");
        f.build_as("notifier").await;
        f.build_as("reporter").await;
        fs::write(
            f.file(),
            format!(
                "{SLACK_WORK}\n[agents.\"notifier\"]\nmcp.slack = \"slack-work\"\n\n[agents.\"reporter\"]\nmcp.slack = \"slack-work\"\n"
            ),
        )
        .expect("write the configuration");

        let result = config_apply(
            &read_bound(&f, bytes),
            ApplyRequest {
                changes: changes(),
                mode: ApplyMode::Check,
                expected: None,
            },
        )
        .await;

        match (passes, result) {
            (true, Ok(outcome)) => assert!(outcome.preview.is_some(), "{label}"),
            (false, Err(error)) => {
                assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{label}");
                assert!(error.to_string().contains("reporter"), "{label}: {error}");
            }
            (_, result) => panic!("{label}: {result:?}"),
        }
    }
}

/// The settings a removed local agent left, beside two installed agents whose short name is that
/// name: the check reads neither agent's package for them, so the name is not ambiguous and the
/// check goes on.
#[test]
fn a_removed_local_name_reads_no_short_name() {
    let f = block_on(Fixture::new(&format!(
        "{SLACK_WORK}\n[agents.\"held\"]\nmcp.slack = \"slack-work\"\n"
    )));
    let cx = f.cx_in(f.path());
    for identity in ["ghcr.io/acme/one", "ghcr.io/acme/two"] {
        hold_in(
            &cx,
            &Identity::Oci(identity.to_owned()),
            None,
            FetchHolder::Installed,
        );
    }

    let preview = block_on(config_apply(
        &cx,
        ApplyRequest {
            changes: vec![set_root("mcp.slack-work.inputs.tenant", "T0456")],
            mode: ApplyMode::Check,
            expected: None,
        },
    ))
    .expect("checked")
    .preview
    .expect("a check has a preview");

    assert_eq!(
        preview.changes,
        [group(
            "MCP configuration",
            "slack-work",
            None,
            vec![changed("tenant", "\"T0123\"", "\"T0456\"")],
        )]
    );
}
