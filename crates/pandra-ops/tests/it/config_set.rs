//! `pandra config set` and `unset` on the specification's example.

use crate::config_common;

use config_common::{EXAMPLE, Setup, block_on, example_with};
use pandra_ops::{
    Context, ContextOptions, Interaction, OpError, Scope, SetRequest, SetValue, UnsetRequest,
    config_set, config_unset,
};
use std::fs;
use std::sync::Arc;

use pandra_ops::{BuildOutput, BuildRequest, LockfileMode, build};
use pandra_protocol::{
    ConfigWriteDocument, ErrorCode, Identity, IssueCode, LocalName, SecretName, WriteAction,
};
use pandra_test_support::TempDir;

use crate::scripted_prompter::ScriptedPrompter;
use serde_json::json;

pub(crate) fn set(
    cx: &Context,
    scope: Scope,
    key: &str,
    value: &str,
) -> Result<ConfigWriteDocument, OpError> {
    block_on(config_set(
        cx,
        SetRequest {
            scope,
            key: key.to_owned(),
            value: SetValue::Text(value.to_owned()),
        },
    ))
}

fn set_secret(
    cx: &Context,
    scope: Scope,
    key: &str,
    secret: &str,
) -> Result<ConfigWriteDocument, OpError> {
    block_on(config_set(
        cx,
        SetRequest {
            scope,
            key: key.to_owned(),
            value: SetValue::Secret(SecretName::try_new(secret).expect("a name")),
        },
    ))
}

pub(crate) fn unset(cx: &Context, scope: Scope, key: &str) -> Result<ConfigWriteDocument, OpError> {
    block_on(config_unset(
        cx,
        UnsetRequest {
            scope,
            key: key.to_owned(),
        },
    ))
}

/// One write of a row.
type Write = Box<dyn Fn(&Context) -> Result<ConfigWriteDocument, OpError>>;

/// One writing command, whatever its document.
pub(crate) type Writer = Box<dyn Fn(&Context) -> Result<(), OpError>>;

pub(crate) fn notifier() -> Scope {
    Scope::Agent("ghcr.io/acme/notifier".to_owned())
}

/// `notifier()`'s identity, for a store that holds it.
pub(crate) fn notifier_identity() -> Identity {
    Identity::Oci("ghcr.io/acme/notifier".to_owned())
}

#[test]
fn sets_typed_values_and_env_strings() {
    let rows: Vec<(&str, Write, String)> = vec![
        (
            "an integer in a new section, before the secrets",
            Box::new(|cx| set(cx, Scope::Root, "nested.max-depth", "2")),
            EXAMPLE.replacen("[secrets.slack-token]", "[nested]\nmax-depth = 2\n\n[secrets.slack-token]", 1),
        ),
        (
            "an agent's variable is a string",
            Box::new(|cx| set(cx, notifier(), "env.DEBUG", "true")),
            example_with(
                "env.SLACK_CHANNEL = \"alerts\"\n",
                "env.SLACK_CHANNEL = \"alerts\"\nenv.DEBUG = \"true\"\n",
            ),
        ),
        (
            "a target's variable",
            Box::new(|cx| {
                set(
                    cx,
                    Scope::Target("claude-work".to_owned()),
                    "env.ANTHROPIC_BASE_URL",
                    "https://g",
                )
            }),
            example_with(
                "env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\n",
                "env.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\nenv.ANTHROPIC_BASE_URL = \"https://g\"\n",
            ),
        ),
        (
            "a secret",
            Box::new(|cx| set_secret(cx, notifier(), "env.SENTRY", "slack-token")),
            example_with(
                "env.SLACK_CHANNEL = \"alerts\"\n",
                "env.SLACK_CHANNEL = \"alerts\"\nenv.SENTRY = { secret = \"slack-token\" }\n",
            ),
        ),
        (
            "a value in place",
            Box::new(|cx| set(cx, Scope::Root, "targets.claude-work.model", "m2")),
            example_with("model = \"claude-opus-5-5\"", "model = \"m2\""),
        ),
        (
            "a path made absolute",
            Box::new(|cx| set(cx, Scope::Root, "fnox.path", "./fnox")),
            EXAMPLE.replacen("[secrets.slack-token]", "[fnox]\npath = \"/work/fnox\"\n\n[secrets.slack-token]", 1),
        ),
        (
            "a reference with a tag writes the tag-less table",
            Box::new(|cx| {
                set(
                    cx,
                    Scope::Agent("ghcr.io/acme/notifier:1.0.0".to_owned()),
                    "env.X",
                    "y",
                )
            }),
            example_with(
                "env.SLACK_CHANNEL = \"alerts\"\n",
                "env.SLACK_CHANNEL = \"alerts\"\nenv.X = \"y\"\n",
            ),
        ),
        (
            "a Git agent's table is keyed as Pandra shows its identity",
            Box::new(|cx| {
                set(
                    cx,
                    Scope::Agent("github.com/acme/agents//reviewer".to_owned()),
                    "env.A",
                    "1",
                )
            }),
            EXAMPLE.replacen("# Written by Pandra", "[agents.\"github.com/acme/agents/reviewer\"]\nenv.A = \"1\"\n\n# Written by Pandra", 1),
        ),
    ];
    for (row, write, expected) in rows {
        let setup = Setup::new(EXAMPLE);
        let reviewer = Identity::Git("github.com/acme/agents//reviewer".to_owned());
        setup.hold(&[notifier_identity(), reviewer]);
        let document = write(&setup.cx()).expect(row);
        assert_eq!(setup.text(), expected, "{row}");
        assert_eq!(document.action, WriteAction::Set, "{row}");
    }

    let setup = Setup::new(EXAMPLE);
    let document = set(&setup.cx(), Scope::Root, "nested.max-depth", "2").expect("set");
    assert_eq!((document.previous, document.value), (None, Some(json!(2))));
    let again = set(&setup.cx(), Scope::Root, "nested.max-depth", "2").expect("set again");
    assert_eq!(again.action, WriteAction::Unchanged);
    assert_eq!(again.previous, Some(json!(2)));

    // A leading `~/` is the home directory, not a directory below the current one.
    let setup = Setup::new(EXAMPLE);
    set(&setup.cx(), Scope::Root, "fnox.path", "~/fnox").expect("set");
    let home = setup.temp.path().join("home/fnox");
    assert!(
        setup
            .text()
            .contains(&format!("[fnox]\npath = \"{}\"\n", home.display())),
        "{}",
        setup.text()
    );
}

/// A list key takes the whole list, which replaces the file's list, in the root, an agent's
/// table, and a target's; `[]` is written as an empty list rather than removing the key.
#[test]
fn a_list_key_takes_the_whole_list() {
    let setup = Setup::new(EXAMPLE);
    setup.hold(&[notifier_identity()]);
    let cx = setup.cx();

    let first = set(
        &cx,
        Scope::Root,
        "defaults.instruction-sources",
        r#"["home", "pandra"]"#,
    )
    .expect("the first list");
    assert_eq!(
        (first.action, first.previous, first.value),
        (WriteAction::Set, None, Some(json!(["home", "pandra"])))
    );
    let second = set(
        &cx,
        Scope::Root,
        "defaults.instruction-sources",
        r#"["repo"]"#,
    )
    .expect("the second list");
    assert_eq!(
        (second.previous, second.value),
        (Some(json!(["home", "pandra"])), Some(json!(["repo"])))
    );
    let empty = set(&cx, notifier(), "skill-sources", "[]").expect("an empty list");
    assert_eq!(empty.value, Some(json!([])));
    let preloads = set(
        &cx,
        Scope::Root,
        "defaults.preload-skills",
        r#"["review", "acme:simplify"]"#,
    )
    .expect("the defaults' preloads");
    assert_eq!(preloads.value, Some(json!(["review", "acme:simplify"])));
    let agent_preloads =
        set(&cx, notifier(), "preload-skills", r#"["pandra"]"#).expect("an agent's preloads");
    assert_eq!(agent_preloads.value, Some(json!(["pandra"])));
    let args = set(
        &cx,
        Scope::Target("claude-work".to_owned()),
        "args",
        r#"["--add-dir", "/srv/shared"]"#,
    )
    .expect("a target's list");
    assert_eq!(args.value, Some(json!(["--add-dir", "/srv/shared"])));

    let text = setup.text();
    for line in [
        "[defaults]\ntarget = \"claude\"\ninstruction-sources = [\"repo\"]\npreload-skills = [\"review\", \"acme:simplify\"]\n",
        "[agents.\"ghcr.io/acme/notifier\"]\ntarget = \"claude-work\"\nenv.SLACK_CHANNEL = \"alerts\"\nmcp.slack = \"slack-work\"\nskill-sources = []\npreload-skills = [\"pandra\"]\n",
        "[targets.claude-work]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5\"\nenv.CLAUDE_CODE_OAUTH_TOKEN = { secret = \"claude-work-token\" }\nargs = [\"--add-dir\", \"/srv/shared\"]\n",
    ] {
        assert!(text.contains(line), "{line:?} in:\n{text}");
    }
}

#[test]
fn secret_on_a_literal_key_names_the_keys_that_take_one() {
    let setup = Setup::new(EXAMPLE);

    let error = set_secret(&setup.cx(), Scope::Root, "defaults.env.FOO", "slack-token")
        .expect_err("a literal key")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::UsageError);
    assert_eq!(
        error.message,
        "--secret applies to env.* keys of a target or an agent"
    );
    assert_eq!(setup.text(), EXAMPLE);
}

#[test]
fn a_key_of_an_undefined_target_is_refused() {
    let before = "[targets.codex]\nharness = \"codex\"\n";
    let setup = Setup::new(before);

    let error = set(
        &setup.cx(),
        Scope::Target("cdoex".to_owned()),
        "env.FOO",
        "bar",
    )
    .expect_err("no such target")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::TargetNotFound, "{error:?}");
    assert_eq!(setup.text(), before);
}

#[test]
fn a_refused_write_names_no_line_for_its_own_key() {
    // Each row: the file before, the write, and the descriptions of the steps it gives.
    let rows: Vec<(&str, &str, Write, &[&str])> = vec![
        (
            "a rule of the file's own validation",
            "[secrets.other]\nenv = \"OTHER\"\n",
            Box::new(|cx| set_secret(cx, notifier(), "env.GITHUB_TOKEN", "gh")),
            &["register where the secret's value is; on a terminal the command asks"],
        ),
        (
            "an adapter's rule, replacing a value the file holds",
            "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"k\" }\n\n[secrets.k]\nenv = \"K\"\n",
            Box::new(|cx| {
                set(
                    cx,
                    Scope::Target("work".to_owned()),
                    "env.ANTHROPIC_API_KEY",
                    "dummy",
                )
            }),
            &["store it", "use it"],
        ),
    ];
    for (row, before, write, steps) in rows {
        let setup = Setup::new(before);
        setup.hold(&[notifier_identity()]);

        let error = write(&setup.cx()).expect_err(row).to_error_object();

        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{row}");
        let messages: Vec<&str> = std::iter::once(error.message.as_str())
            .chain(error.issues.iter().map(|issue| issue.message.as_str()))
            .collect();
        assert!(
            messages
                .iter()
                .all(|message| !message.contains("config.toml:")
                    && !message.contains("remove this line")),
            "{row}: {messages:?}"
        );
        let lines: Vec<&serde_json::Value> = error
            .issues
            .iter()
            .map(|issue| &issue.details.as_ref().expect("details")["line"])
            .collect();
        assert!(
            !lines.is_empty() && lines.iter().all(|line| line.is_null()),
            "{row}: {lines:?}"
        );
        let descriptions: Vec<&str> = error
            .remediation
            .iter()
            .map(|step| step.description.as_str())
            .collect();
        assert_eq!(descriptions, steps, "{row}");
        assert_eq!(setup.text(), before, "{row}");
    }
}

#[test]
fn refuses_the_settings_permission_decides_and_keeps_the_users_rules() {
    // Each row: the key written, the value, and the reserved-key message it must contain.
    let permission = |named: &str| {
        format!(
            "{named} is reserved: set by Pandra from permission-mode; set permission-mode to auto, bypass, or read-only"
        )
    };
    let reserved = [
        (
            "harnesses.codex.settings.sandbox_mode",
            "x",
            permission("harnesses.codex.settings.sandbox_mode"),
        ),
        (
            "harnesses.codex.settings.permissions.x.network",
            "x",
            permission("harnesses.codex.settings.permissions"),
        ),
        (
            "harnesses.claude-code.settings.permissions.defaultMode",
            "x",
            permission("harnesses.claude-code.settings.permissions.defaultMode"),
        ),
        // Codex's home holds only the agent's hooks, so a hook in its settings is refused, not dropped.
        (
            "harnesses.codex.settings.hooks.Stop",
            "[]",
            "harnesses.codex.settings.hooks is reserved: set by Pandra from the agent's hooks; \
             declare the hook in the agent's pandra.toml with `pandra add --hook`"
                .to_owned(),
        ),
    ];
    for (key, value, expected) in reserved {
        let setup = Setup::new(EXAMPLE);
        let error = set(&setup.cx(), Scope::Root, key, value)
            .expect_err(key)
            .to_error_object();
        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{key}");
        assert_eq!(
            error.issues.first().map(|issue| issue.code),
            Some(IssueCode::ValueInvalid),
            "{key}"
        );
        assert!(
            error.message.contains(&expected),
            "{key}: {}",
            error.message
        );
        assert_eq!(setup.text(), EXAMPLE, "{key}");
    }
    let setup = Setup::new(EXAMPLE);
    set(
        &setup.cx(),
        Scope::Root,
        "harnesses.claude-code.settings.permissions.allow",
        "[\"Bash(ls)\"]",
    )
    .expect("permissions.allow is the user's");
}

#[test]
fn refuses_server_records_lists_unknown_and_reserved_keys() {
    let rows: Vec<(&str, Write, ErrorCode, Option<IssueCode>, &str)> = vec![
        (
            "server records",
            Box::new(|cx| set(cx, Scope::Root, "allowed-servers.\"x\".s.url", "u")),
            ErrorCode::UsageError,
            None,
            "allowed-servers is written only by Pandra",
        ),
        (
            "a single value for a list",
            Box::new(|cx| set(cx, Scope::Root, "targets.claude-work.args", "x")),
            ErrorCode::ConfigurationInvalid,
            Some(IssueCode::ValueInvalid),
            "must be a TOML list of strings",
        ),
        (
            "unknown keys",
            Box::new(|cx| set(cx, Scope::Root, "defaults.permision", "bypass")),
            ErrorCode::ConfigurationInvalid,
            Some(IssueCode::KeyUnknown),
            "unknown key",
        ),
        (
            "reserved names, from the adapter rules",
            Box::new(|cx| set(cx, Scope::Root, "defaults.env.PANDRA_X", "1")),
            ErrorCode::ConfigurationInvalid,
            Some(IssueCode::EnvReserved),
            "reserved name",
        ),
        (
            "undefined secrets, from validation",
            Box::new(|cx| set_secret(cx, notifier(), "env.X", "nope")),
            ErrorCode::ConfigurationInvalid,
            Some(IssueCode::ValueInvalid),
            "not defined",
        ),
        (
            "a value of the wrong kind",
            Box::new(|cx| set(cx, Scope::Root, "defaults.permission-mode", "root")),
            ErrorCode::ConfigurationInvalid,
            Some(IssueCode::ValueInvalid),
            "one of auto, bypass, read-only",
        ),
    ];
    for (row, write, code, issue, text) in rows {
        let setup = Setup::new(EXAMPLE);
        setup.hold(&[notifier_identity()]);
        let error = write(&setup.cx()).expect_err(row).to_error_object();
        assert_eq!(error.code, code, "{row}: {}", error.message);
        assert_eq!(
            error.issues.first().map(|issue| issue.code),
            issue,
            "{row}: {:?}",
            error.issues
        );
        assert!(error.message.contains(text), "{row}: {}", error.message);
        assert_eq!(setup.text(), EXAMPLE, "{row}");
    }

    let temp = TempDir::new();
    let missing = temp.path().join("missing/config.toml");
    let setup = Setup::new("");
    let options = ContextOptions {
        config_file: Some(missing.clone()),
        ..ContextOptions::default()
    };
    let error = set(
        &setup.cx_with(&[], options),
        Scope::Root,
        "nested.max-depth",
        "2",
    )
    .expect_err("the directory is missing")
    .to_error_object();
    assert_eq!(error.code, ErrorCode::IoError);
    assert_eq!(
        error.message,
        format!("the directory of {} does not exist", missing.display())
    );
    assert!(!missing.parent().expect("a directory").exists());
}

#[test]
fn an_ambiguous_digest_gives_a_write_per_reference() {
    let setup = Setup::new(EXAMPLE);
    let mut digest = String::new();
    // One project in two directories, so the two names share its digest.
    for name in ["reviewer", "rev"] {
        let project = setup.temp.path().join(name);
        fs::create_dir(&project).expect("mkdir");
        fs::write(
            project.join("pandra.toml"),
            "name = \"reviewer\"\n\n[[instructions]]\ntext = \"Review.\"\n",
        )
        .expect("write");
        let builder = setup.cx_in(&project, &[], ContextOptions::default());
        let built = block_on(build(
            &builder,
            BuildRequest {
                project: None,
                output: BuildOutput::Store {
                    name: Some(LocalName::try_new(name).expect("a name")),
                },
                lockfile: LockfileMode::Frozen,
            },
        ))
        .expect("build");
        digest = built.package.package_digest.to_string();
    }
    let file = setup.file();
    let cx = setup.cx_with(
        &[],
        ContextOptions {
            config_file: Some(file.clone()),
            ..ContextOptions::default()
        },
    );

    let error = set(&cx, Scope::Agent(digest.clone()), "env.X", "1").expect_err("ambiguous");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::AmbiguousDigest);
    let mut commands: Vec<Option<String>> = object
        .remediation
        .iter()
        .map(|step| step.command.clone())
        .collect();
    commands.sort();
    let pandra = format!("pandra --config-file {}", file.display());
    assert_eq!(
        commands,
        [Some(format!("{pandra} config set --agent AGENT env.X 1"))]
    );
    assert_eq!(
        object
            .details
            .as_ref()
            .map(|details| &details["references"]),
        Some(&serde_json::json!([
            format!("rev@{digest}"),
            format!("reviewer@{digest}")
        ]))
    );
}

/// A secret whose source reads one variable may set another, as `GH_TOKEN` sets `GITHUB_TOKEN`.
#[test]
fn a_secret_from_env_sets_another_variable() {
    let setup = Setup::new("[secrets.gh]\nenv = \"GH_TOKEN\"\n");
    setup.hold(&[notifier_identity()]);
    let cx = setup.cx();

    let document = set_secret(&cx, notifier(), "env.GITHUB_TOKEN", "gh").expect("written");

    assert_eq!(document.action, WriteAction::Set);
    assert!(
        setup.text().contains("GITHUB_TOKEN = { secret = \"gh\" }"),
        "{}",
        setup.text()
    );
}

#[test]
fn an_undefined_secret_names_the_command_and_asks_nothing() {
    let setup = Setup::new(EXAMPLE);
    let prompter = Arc::new(ScriptedPrompter::default());
    let cx = setup
        .cx_with(
            &[],
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
        )
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let error = set_secret(&cx, Scope::Target("claude".to_owned()), "env.TOKEN", "nope")
        .expect_err("refused")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let steps: Vec<(Option<&str>, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref(), step.needs_user))
        .collect();
    assert_eq!(steps, [(Some("pandra config secret set nope"), true)]);
    assert_eq!(prompter.asked(), Vec::new());
    assert_eq!(setup.text(), EXAMPLE);
}

#[test]
fn unsetting_the_last_input_keeps_the_configuration() {
    // An assigned configuration, and one no agent uses, which only `config mcp remove` removes.
    for (row, rest) in [
        (
            "assigned",
            "\n[agents.\"notes\"]\nmcp.slack = \"a-slack\"\n",
        ),
        ("unused", ""),
    ] {
        let setup = Setup::new(&format!(
            "[mcp.a-slack]\ninputs.tenant-id = \"T0123\"\n{rest}"
        ));
        let cx = setup.cx();

        unset(&cx, Scope::Root, "mcp.a-slack.inputs.tenant-id").expect("unset");

        let listed = block_on(pandra_ops::config_mcp_ls(&cx))
            .expect("list")
            .mcp_configurations;
        assert_eq!(
            listed
                .iter()
                .map(|shown| (shown.name.as_str(), shown.inputs.len()))
                .collect::<Vec<_>>(),
            [("a-slack", 0)],
            "{row}"
        );
        let text = setup.text();
        assert!(text.ends_with(rest), "{row}: {text}");
    }
}
