//! `config_apply`: a list of `config` changes applied in one edit, as a frontend saves what its
//! forms built. What one change writes, each command's own tests cover; these cover the list.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::common::command_with_env;
use crate::common::config::{CONFIG_REL, ConfigFixture};

use pandra_fs::EnvVars;
use pandra_ops::{
    ApplyMode, ApplyOutcome, ApplyRequest, ConfigChange, Context, ContextOptions, Interaction,
    McpSetRequest, McpUseRequest, OpError, PartKind, Preview, Replace, Reviewed, Scope,
    SecretInput, SecretSetRequest, SetRequest, SetValue, StoreChoice, TargetSetRequest,
    TargetUseRequest, UnsetRequest, UseRequest, config_apply,
};
use pandra_protocol::{CommandLine, ErrorCode, HarnessKind, LoginMethod, SecretName};
use pandra_secrets::SecretValue;
use pandra_test_support::{ToolAnswer, ToolScenario, hermetic_env, workspace_bin};

mod cancel;
mod removal;
mod root;
mod rows;
mod unset_input;

/// The agent's one server, `slack`: a remote with a secret `token` and a plain `tenant`.
const SERVERS: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
"#;

/// A value a test types, which must reach only the fake keychain.
const CANARY: &str = "tok-7f3a";

/// A project with [`SERVERS`] stored as `notifier`, a configuration file, and a fake keychain
/// that holds nothing and deletes only Pandra's item of `tok`.
struct Fixture {
    base: ConfigFixture,
}

impl Fixture {
    async fn new(config: &str) -> Self {
        Self::holding(config, &[]).await
    }

    /// [`Fixture::new`] with a fake keychain that holds an item for each of `held`.
    async fn holding(config: &str, held: &[&str]) -> Self {
        let base = ConfigFixture::with_keychain("reviewer", |root| {
            let finds = held.iter().map(|account| {
                ToolAnswer::ok(
                    &["find-generic-password", "-s", "pandra", "-a", account],
                    "",
                )
            });
            let mut scenario = ToolScenario::new(finds.chain([
                ToolAnswer::fail(&["find-generic-password"], "security: not found\n", 44),
                ToolAnswer::ok(&["-i"], ""),
                ToolAnswer::ok(
                    &["delete-generic-password", "-s", "pandra", "-a", "tok"],
                    "",
                ),
            ]));
            // What the file held when the keychain ran, so a test sees a deletion follow the save.
            scenario.observe = Some(root.join(CONFIG_REL));
            scenario
        });
        let fixture = Self { base };
        // A file `--config-file` names must exist before any command reads it.
        fixture.base.write_config("");
        let project = fixture.base.project();
        fixture
            .base
            .init_project(&fixture.cx_in(&project), SERVERS)
            .await;
        fixture.build_as("notifier").await;
        fixture.base.write_config(config);
        fixture
    }

    fn path(&self) -> &Path {
        self.base.path()
    }

    fn project(&self) -> PathBuf {
        self.base.project()
    }

    /// Stores the project as `name`, built from a copy of it in `temp/name` unless `name` is
    /// `notifier`, so each name holds the one package.
    async fn build_as(&self, name: &str) {
        let mut dir = self.base.project();
        if name != "notifier" {
            dir = self.path().join(name);
            fs::create_dir(&dir).expect("create the copy");
            for file in ["pandra.toml", "instructions.md"] {
                fs::copy(self.base.project().join(file), dir.join(file)).expect("copy the project");
            }
        }
        self.base.build_store(&self.cx_in(&dir), name).await;
    }

    fn file(&self) -> PathBuf {
        self.base.file()
    }

    fn text(&self) -> String {
        self.base.text()
    }

    fn cx_in(&self, dir: &Path) -> Context {
        self.cx_of(dir, self.file())
    }

    /// A context in `dir` whose configuration file is `file`.
    fn cx_of(&self, dir: &Path, file: PathBuf) -> Context {
        self.base.cx_in(
            dir,
            ContextOptions {
                interaction: Interaction::NonInteractive,
                keychain_program: Some(self.base.keychain().path.clone()),
                config_file: Some(file),
                ..ContextOptions::default()
            },
            &[],
            None,
        )
    }

    fn cx(&self) -> Context {
        self.cx_in(self.path())
    }

    async fn save(&self, changes: Vec<ConfigChange>) -> Result<ApplyOutcome, OpError> {
        self.apply(changes, ApplyMode::Save, None).await
    }

    async fn apply(
        &self,
        changes: Vec<ConfigChange>,
        mode: ApplyMode,
        expected: Option<Reviewed>,
    ) -> Result<ApplyOutcome, OpError> {
        config_apply(
            &self.cx(),
            ApplyRequest {
                changes,
                mode,
                expected,
            },
        )
        .await
    }

    /// The preview of a check of `changes`.
    async fn check(&self, changes: Vec<ConfigChange>) -> Preview {
        self.apply(changes, ApplyMode::Check, None)
            .await
            .expect("checked")
            .preview
            .expect("a check has a preview")
    }

    /// Runs each of `commands` through the `pandra` binary, as the user would, each exiting 0.
    fn run(&self, commands: &[CommandLine]) {
        for command in commands {
            let (program, args) = command.args().split_first().expect("a command");
            assert_eq!(program, "pandra", "a step of the pandra binary");
            let env = EnvVars::from_vars(hermetic_env(self.path()));
            let output = command_with_env(workspace_bin("pandra"), &env)
                .args(args)
                .current_dir(self.path())
                .stdin(Stdio::null())
                .output()
                .expect("run pandra");
            assert!(
                output.status.success(),
                "{}: {}",
                command.render(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    /// The text the commands of a check of `changes` write, and the text its save writes, each
    /// from the file as it is.
    async fn commands_and_save(&self, changes: impl Fn() -> Vec<ConfigChange>) -> (String, String) {
        let before = self.text();
        let preview = self.check(changes()).await;
        self.run(&preview.commands);
        let by_commands = self.text();
        fs::write(self.file(), &before).expect("restore the configuration");
        self.save(changes()).await.expect("saved");
        (by_commands, self.text())
    }

    /// Every path below the data directory.
    fn data_listing(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut dirs = vec![self.path().join("home/.local")];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    dirs.push(path.clone());
                }
                paths.push(path);
            }
        }
        paths.sort();
        paths
    }

    /// The keychain's writes, the standard input of each `security -i`.
    fn keychain_writes(&self) -> Vec<String> {
        self.base
            .keychain()
            .calls()
            .into_iter()
            .filter(|call| call.argv.iter().any(|arg| arg == "-i"))
            .map(|call| call.stdin)
            .collect()
    }
}

fn name(text: &str) -> SecretName {
    SecretName::try_new(text).expect("a secret name")
}

/// `config secret set NAME --env VAR`.
fn secret_env(secret: &str, var: &str) -> ConfigChange {
    ConfigChange::SecretSet(SecretSetRequest {
        name: name(secret),
        store: Some(StoreChoice::Env {
            var: var.to_owned(),
        }),
        replace: Replace::No,
        input: SecretInput::Prompt,
    })
}

/// `config target set work --harness claude-code --login api-key --secret SECRET`.
fn work_target(secret: &str) -> ConfigChange {
    ConfigChange::TargetSet(TargetSetRequest {
        name: "work".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        login: Some(LoginMethod::ApiKey),
        secret: Some(name(secret)),
        ..TargetSetRequest::default()
    })
}

/// `config target use TARGET --agent notifier`.
fn use_target(target: &str) -> ConfigChange {
    ConfigChange::TargetUse(TargetUseRequest {
        name: target.to_owned(),
        agent: Some("notifier".to_owned()),
    })
}

/// `config mcp set NAME --agent notifier --server slack` with `values`.
fn slack(configuration: &str, values: &[(&str, &str)]) -> McpSetRequest {
    McpSetRequest {
        name: configuration.to_owned(),
        agent: "notifier".to_owned(),
        server: "slack".to_owned(),
        secrets: Vec::new(),
        formats: Vec::new(),
        values: values
            .iter()
            .map(|(input, value)| ((*input).to_owned(), (*value).to_owned()))
            .collect(),
        change: None,
    }
}

#[tokio::test]
async fn a_list_writes_its_changes_in_one_edit() {
    let f = Fixture::new("").await;

    f.save(vec![
        secret_env("tok", "TOK"),
        work_target("tok"),
        use_target("work"),
    ])
    .await
    .expect("saved");

    assert_eq!(
        f.text(),
        "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[secrets.tok]\nenv = \"TOK\"\n\n[agents.\"notifier\"]\ntarget = \"work\"\n"
    );
}

#[tokio::test]
async fn an_mcp_configuration_can_use_a_secret_of_the_same_list() {
    let f = Fixture::new("").await;

    f.save(vec![
        secret_env("tok", "TOK"),
        ConfigChange::McpSet(McpSetRequest {
            secrets: vec![("token".to_owned(), name("tok"))],
            ..slack("slack-work", &[("tenant", "T0123")])
        }),
    ])
    .await
    .expect("saved");

    let text = f.text();
    assert!(
        text.contains(
            "[mcp.slack-work]\ninputs.tenant = \"T0123\"\ninputs.token = { secret = \"tok\" }\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("inputs.token = { secret = \"tok\" }\n")
            && text.contains("[allowed-servers.\"notifier\".slack]"),
        "{text}"
    );
    let record = text
        .split("[allowed-servers.\"notifier\".slack]")
        .nth(1)
        .expect("the record");
    assert!(record.contains("secret = \"tok\""), "{text}");
}

#[tokio::test]
async fn a_refused_change_writes_none() {
    let before = "# kept as it is\n[secrets.other]\nenv = \"OTHER\"\n";
    let f = Fixture::new(before).await;
    let typed = ConfigChange::SecretSet(SecretSetRequest {
        name: name("tok"),
        store: Some(StoreChoice::Keychain),
        replace: Replace::No,
        input: SecretInput::Given(SecretValue::new(CANARY.to_owned())),
    });

    let error = f
        .save(vec![typed, work_target("tok"), use_target("missing")])
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::TargetNotFound);
    assert_eq!(f.text(), before);
    assert_eq!(f.keychain_writes(), Vec::<String>::new());
}

#[tokio::test]
async fn copying_a_part_keeps_every_key() {
    let corp = "[mcp.corp]\n# the bot's token\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.SLACK_TOKEN = \"{token}\"\nenv.TENANT = \"{tenant}\"\n";
    let before = format!("[secrets.tok]\nenv = \"TOK\"\n\n{corp}");
    let f = Fixture::new(&before).await;

    f.save(vec![
        ConfigChange::Copy {
            part: PartKind::Mcp {
                agent: "notifier".to_owned(),
                server: "slack".to_owned(),
            },
            from: "corp".to_owned(),
            to: "corp-2".to_owned(),
        },
        ConfigChange::McpSet(slack("corp-2", &[("tenant", "T2")])),
    ])
    .await
    .expect("saved");

    let text = f.text();
    assert!(text.starts_with(&before), "the source is unchanged: {text}");
    assert!(
        text.contains("[mcp.corp-2]\n# the bot's token\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.SLACK_TOKEN = \"{token}\"\nenv.TENANT = \"{tenant}\"\n"),
        "{text}"
    );
}

/// The values of the document `text`, without its formatting or comments.
fn values(text: &str) -> serde_json::Value {
    toml_edit::de::from_str(text).expect("TOML")
}

/// A list of three changes: a secret, a target using it, and assigning that target.
fn first_list() -> Vec<ConfigChange> {
    vec![
        secret_env("tok", "TOK"),
        work_target("tok"),
        use_target("work"),
    ]
}

#[tokio::test]
async fn checking_a_list_returns_its_commands() {
    let f = Fixture::new("").await;
    let listing = f.data_listing();

    let preview = f.check(first_list()).await;

    let file = f.file().display().to_string();
    let commands: Vec<String> = preview.commands.iter().map(CommandLine::render).collect();
    assert_eq!(
        commands,
        [
            format!("pandra --config-file {file} config secret set tok --env TOK"),
            format!(
                "pandra --config-file {file} config target set work --harness claude-code --login api-key --secret tok"
            ),
            format!("pandra --config-file {file} config target use work --agent notifier"),
        ]
    );
    assert_eq!(f.text(), "");
    assert_eq!(f.data_listing(), listing);
    let (by_commands, saved) = f.commands_and_save(first_list).await;
    assert_eq!(by_commands, saved);
}

#[tokio::test]
async fn checking_reads_no_secret() {
    let f = Fixture::new("").await;
    let marker = f.path().join("marker");
    let list = || {
        vec![ConfigChange::SecretSet(SecretSetRequest {
            name: name("tok"),
            store: Some(StoreChoice::Command {
                command: format!("echo read >> '{}'; printf v", marker.display()),
            }),
            replace: Replace::No,
            input: SecretInput::Prompt,
        })]
    };

    f.check(list()).await;
    assert!(!marker.exists(), "a check ran the command");
    f.save(list()).await.expect("saved");

    assert_eq!(fs::read_to_string(&marker).expect("the marker"), "read\n");
}

#[tokio::test]
async fn a_save_over_a_changed_file_writes_nothing() {
    let f = Fixture::new("").await;
    let reviewed = f.check(first_list()).await.reviewed;
    let appended = "[nested]\nmax-depth = 2\n";
    fs::write(f.file(), appended).expect("change the file");

    let error = f
        .apply(first_list(), ApplyMode::Save, Some(reviewed))
        .await
        .expect_err("refused");

    assert_eq!(
        (error.code(), error.to_error_object().message.as_str()),
        (
            ErrorCode::ConfigurationChanged,
            "the configuration file changed since its preview"
        )
    );
    assert_eq!(f.text(), appended);
}

/// The file's configuration `slack-work`, with every input of the server.
const SLACK_WORK: &str = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack-work]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n";

#[tokio::test]
async fn a_save_whose_server_changed_writes_nothing() {
    let f = Fixture::new(SLACK_WORK).await;
    let project = f.project().display().to_string();
    let list = || {
        vec![ConfigChange::McpUse(McpUseRequest {
            name: "slack-work".to_owned(),
            agent: project.clone(),
            server: "slack".to_owned(),
        })]
    };
    let reviewed = f.check(list()).await.reviewed;
    let definition = f.project().join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("https://mcp.slack.com/mcp", "https://elsewhere.example/mcp"),
    )
    .expect("change the server");

    let error = f
        .apply(list(), ApplyMode::Save, Some(reviewed))
        .await
        .expect_err("refused");

    assert_eq!(
        (error.code(), error.to_error_object().message.as_str()),
        (
            ErrorCode::ConfigurationChanged,
            "what an MCP server would receive changed since its preview"
        )
    );
    assert_eq!(f.text(), SLACK_WORK);
}

#[tokio::test]
async fn a_change_a_summary_hides_still_counts() {
    let f = Fixture::new("[secrets.tok]\nenv = \"TOK\"\n").await;
    let tenant = "t".repeat(300);
    let changed = format!("{}u", &tenant[..299]);
    let list = |tenant: &str| {
        vec![ConfigChange::McpSet(McpSetRequest {
            secrets: vec![("token".to_owned(), name("tok"))],
            ..slack("slack-work", &[("tenant", tenant)])
        })]
    };
    let reviewed = f.check(list(&tenant)).await.reviewed;
    let other = f.check(list(&changed)).await.reviewed;
    assert_eq!(
        other.servers, reviewed.servers,
        "the summary cuts the value"
    );
    let before = f.text();

    let error = f
        .apply(list(&changed), ApplyMode::Save, Some(reviewed))
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::ConfigurationChanged);
    assert_eq!(f.text(), before);
}

/// An MCP configuration `corp` with an input, a secret, and a replacement, which two agents use.
const CORP: &str = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.corp]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.SLACK_TOKEN = \"{token}\"\nenv.TENANT = \"{tenant}\"\n\n[agents.\"notifier\"]\nmcp.slack = \"corp\"\n\n[agents.\"reporter\"]\nmcp.slack = \"corp\"\n";

/// `Copy` of the target `work` to `work-2`.
fn copy_work() -> ConfigChange {
    ConfigChange::Copy {
        part: PartKind::Target,
        from: "work".to_owned(),
        to: "work-2".to_owned(),
    }
}

/// `Copy` of `corp` to `corp-2`, for `agent`'s server `slack`.
fn copy_corp(agent: &str) -> ConfigChange {
    ConfigChange::Copy {
        part: PartKind::Mcp {
            agent: agent.to_owned(),
            server: "slack".to_owned(),
        },
        from: "corp".to_owned(),
        to: "corp-2".to_owned(),
    }
}

#[tokio::test]
async fn a_copy_shows_commands_that_rebuild_it() {
    struct Row {
        name: &'static str,
        file: &'static str,
        changes: fn() -> Vec<ConfigChange>,
        /// The `config mcp set` commands the check shows: one at most for a part, so no command
        /// allows values between.
        mcp_sets: usize,
    }
    let rows = [
        Row {
            name: "target",
            file: "[targets.work]\n# the gateway\nharness = \"claude-code\"\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\nharness-features = [\"other-sessions\"]\n",
            changes: || vec![copy_work()],
            mcp_sets: 0,
        },
        Row {
            name: "gateway target",
            file: "[secrets.gw]\nenv = \"GW\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"gw\" }\nenv.ANTHROPIC_BASE_URL = \"https://gw.example\"\n",
            changes: || vec![copy_work()],
            mcp_sets: 0,
        },
        Row {
            name: "gateway whose URL is a secret",
            file: "[secrets.gw]\nenv = \"GW\"\n\n[secrets.gw-url]\nenv = \"GW_URL\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"gw\" }\nenv.ANTHROPIC_BASE_URL = { secret = \"gw-url\" }\n",
            changes: || vec![copy_work()],
            mcp_sets: 0,
        },
        Row {
            name: "mcp",
            file: CORP,
            changes: || {
                vec![
                    copy_corp("notifier"),
                    ConfigChange::McpUse(McpUseRequest {
                        name: "corp-2".to_owned(),
                        agent: "notifier".to_owned(),
                        server: "slack".to_owned(),
                    }),
                ]
            },
            mcp_sets: 1,
        },
        Row {
            name: "mcp edited",
            file: CORP,
            changes: || {
                vec![
                    copy_corp("notifier"),
                    ConfigChange::McpSet(slack("corp-2", &[("tenant", "T2")])),
                ]
            },
            mcp_sets: 1,
        },
        Row {
            name: "mcp used before it is edited",
            file: CORP,
            changes: || {
                vec![
                    copy_corp("reporter"),
                    ConfigChange::McpUse(McpUseRequest {
                        name: "corp-2".to_owned(),
                        agent: "reporter".to_owned(),
                        server: "slack".to_owned(),
                    }),
                    ConfigChange::McpSet(slack("corp-2", &[("tenant", "T2")])),
                ]
            },
            mcp_sets: 2,
        },
    ];
    for row in rows {
        let f = Fixture::new(row.file).await;
        f.build_as("reporter").await;

        let shown = f.check((row.changes)()).await.commands;
        let (by_commands, saved) = f.commands_and_save(row.changes).await;

        let mcp_sets = shown
            .iter()
            .filter(|command| command.render().contains(" config mcp set "))
            .count();
        assert_eq!(mcp_sets, row.mcp_sets, "{}", row.name);

        assert_eq!(values(&by_commands), values(&saved), "{}", row.name);
        assert_ne!(values(&saved), values(row.file), "{}", row.name);
    }
}

#[tokio::test]
async fn a_copy_refuses_a_taken_name_and_a_missing_part() {
    let before =
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n";
    let f = Fixture::new(before).await;
    let copy = |from: &str, to: &str| ConfigChange::Copy {
        part: PartKind::Target,
        from: from.to_owned(),
        to: to.to_owned(),
    };

    let taken = f.save(vec![copy("work", "home")]).await.expect_err("taken");
    let missing = f
        .save(vec![copy("gone", "new")])
        .await
        .expect_err("missing");

    assert_eq!(
        (taken.code(), taken.to_error_object().message.as_str()),
        (ErrorCode::UsageError, "target \"home\" is already defined")
    );
    assert_eq!(missing.code(), ErrorCode::TargetNotFound);
    assert_eq!(f.text(), before);
}

#[tokio::test]
async fn a_file_the_list_leaves_invalid_writes_neither_the_keychain_nor_the_file() {
    let f = Fixture::new("").await;
    let typed = ConfigChange::SecretSet(SecretSetRequest {
        name: name("tok"),
        store: Some(StoreChoice::Keychain),
        replace: Replace::No,
        input: SecretInput::Given(SecretValue::new(CANARY.to_owned())),
    });
    // Every edit succeeds; only the whole file's check refuses a feature the harness lacks.
    let target = ConfigChange::TargetSet(TargetSetRequest {
        name: "work".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        harness_features: Some(vec!["no-such-feature".to_owned()]),
        ..TargetSetRequest::default()
    });

    let error = f.save(vec![typed, target]).await.expect_err("refused");

    assert_eq!(error.code(), ErrorCode::ConfigurationInvalid);
    assert_eq!(f.text(), "");
    assert_eq!(f.keychain_writes(), Vec::<String>::new());
}

#[tokio::test]
async fn checking_refuses_a_value_the_keychain_item_holds_without_reading_it() {
    let f = Fixture::holding("", &["tok"]).await;
    let given = ConfigChange::SecretSet(SecretSetRequest {
        name: name("tok"),
        store: Some(StoreChoice::Keychain),
        replace: Replace::No,
        input: SecretInput::Given(SecretValue::new(CANARY.to_owned())),
    });

    let error = f
        .apply(vec![given], ApplyMode::Check, None)
        .await
        .expect_err("refused")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::UsageError);
    let steps: Vec<&str> = error
        .remediation
        .iter()
        .filter_map(|step| step.command.as_deref())
        .collect();
    assert_eq!(
        steps,
        [format!(
            "pandra --config-file {} config secret set tok --keychain --replace",
            f.file().display()
        )]
    );
    let calls: Vec<Vec<String>> = f
        .base
        .keychain()
        .calls()
        .into_iter()
        .map(|call| call.argv[1..].to_vec())
        .collect();
    assert_eq!(
        calls,
        [["find-generic-password", "-s", "pandra", "-a", "tok"].map(str::to_owned)]
    );
}

#[tokio::test]
async fn a_check_shows_no_credential_written_as_text() {
    let target = format!(
        "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = \"{CANARY}\"\n"
    );
    let unset = |scope: Scope, key: &str| {
        ConfigChange::Unset(UnsetRequest {
            scope,
            key: key.to_owned(),
        })
    };
    let rows = [
        ("the credential alone", target.clone(), false),
        // A second rule the file breaks, which the same list repairs.
        (
            "beside a missing default target",
            format!("[defaults]\ntarget = \"missing\"\n\n{target}"),
            true,
        ),
    ];
    for (row, before, default) in rows {
        let f = Fixture::new(&before).await;
        let mut changes = vec![unset(
            Scope::Target("work".to_owned()),
            "env.ANTHROPIC_API_KEY",
        )];
        if default {
            changes.push(unset(Scope::Root, "defaults.target"));
        }

        let error = f
            .apply(changes, ApplyMode::Check, None)
            .await
            .expect_err(row);

        assert_eq!(error.code(), ErrorCode::ConfigurationInvalid, "{row}");
        let shown = serde_json::to_string(&error.to_error_object()).expect("JSON");
        assert!(!shown.contains(CANARY), "{row}: {shown}");
        assert_eq!(f.text(), before, "{row}");
    }
}

#[tokio::test]
async fn a_listed_credential_takes_the_harness_an_earlier_change_sets() {
    let f = Fixture::new("").await;
    let created = ConfigChange::TargetSet(TargetSetRequest {
        name: "work".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        ..TargetSetRequest::default()
    });
    let credential = ConfigChange::TargetSet(TargetSetRequest {
        name: "work".to_owned(),
        login: Some(LoginMethod::ApiKey),
        secret: Some(name("tok")),
        ..TargetSetRequest::default()
    });

    f.save(vec![secret_env("tok", "TOK"), created, credential])
        .await
        .expect("saved");

    assert!(
        f.text()
            .contains("[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n"),
        "{}",
        f.text()
    );
}

#[tokio::test]
async fn a_save_that_would_write_other_text_than_its_preview_writes_nothing() {
    let f = Fixture::new("").await;
    // A path key is written absolute against the current directory, which differs between the
    // check and the save here, as a replacement's newest version can between a check and a save.
    let list = || {
        vec![ConfigChange::Set(SetRequest {
            scope: Scope::Root,
            key: "fnox.path".to_owned(),
            value: SetValue::Text("fnox.toml".to_owned()),
        })]
    };
    let checked = config_apply(
        &f.cx_in(&f.project()),
        ApplyRequest {
            changes: list(),
            mode: ApplyMode::Check,
            expected: None,
        },
    )
    .await
    .expect("checked")
    .preview
    .expect("a preview");

    let error = f
        .apply(list(), ApplyMode::Save, Some(checked.reviewed))
        .await
        .expect_err("refused");

    assert_eq!(
        (error.code(), error.to_error_object().message.as_str()),
        (
            ErrorCode::ConfigurationChanged,
            "what the save would write changed since its preview"
        )
    );
    assert_eq!(f.text(), "");
}

#[tokio::test]
async fn a_replacement_is_held_to_the_source_the_file_has_when_it_saves() {
    let item = "[secrets.api]\nkeychain = { service = \"pandra\", account = \"api\" }\n";
    let moved = "[secrets.api]\nenv = \"API\"\n";
    let f = Fixture::holding(item, &["api"]).await;
    let replace = || {
        ConfigChange::SecretSet(SecretSetRequest {
            name: name("api"),
            store: Some(StoreChoice::Keychain),
            replace: Replace::ItemRead,
            input: SecretInput::Given(SecretValue::new(CANARY.to_owned())),
        })
    };
    let checked = f
        .apply(vec![replace()], ApplyMode::Check, None)
        .await
        .expect("the file reads the item");
    let reviewed = checked.preview.expect("a preview").reviewed;
    // A command moves the secret to a variable between the preview and Enter.
    fs::write(f.file(), moved).expect("move the secret");

    let held = f
        .apply(vec![replace()], ApplyMode::Save, Some(reviewed))
        .await
        .expect_err("the file changed");
    let rechecked = f
        .apply(vec![replace()], ApplyMode::Check, None)
        .await
        .expect_err("the item is no longer read");
    let saved = f.save(vec![replace()]).await.expect_err("refused");

    for (row, error) in [("held", held), ("rechecked", rechecked), ("saved", saved)] {
        assert_eq!(error.code(), ErrorCode::ConfigurationChanged, "{row}");
    }
    assert_eq!(f.text(), moved);
    assert_eq!(f.keychain_writes(), Vec::<String>::new());
}

#[tokio::test]
async fn a_harness_pin_keeps_its_table_and_shows_its_harness_command() {
    struct Row {
        name: &'static str,
        before: &'static str,
        change: fn() -> ConfigChange,
        command: &'static [&'static str],
        after: &'static str,
    }
    let use_path = || {
        ConfigChange::HarnessUse(UseRequest::Path {
            harness: HarnessKind::ClaudeCode,
            path: PathBuf::from("/opt/claude"),
        })
    };
    let unuse = || ConfigChange::HarnessUnuse(HarnessKind::ClaudeCode);
    let rows = [
        Row {
            name: "a version pin switched to a path under its comment",
            before: "# pin for the team\n[harnesses.claude-code]\nversion = \"2.1.1\"\n",
            change: use_path,
            command: &["harness", "use", "claude-code", "--path", "/opt/claude"],
            after: "# pin for the team\n[harnesses.claude-code]\npath = \"/opt/claude\"\n",
        },
        Row {
            name: "an inline pin",
            before: "[harnesses]\nclaude-code = { version = \"2.1.1\" }\n",
            change: use_path,
            command: &["harness", "use", "claude-code", "--path", "/opt/claude"],
            after: "[harnesses]\nclaude-code = { path = \"/opt/claude\" }\n",
        },
        Row {
            name: "a pin removed",
            before: "# pin for the team\n[harnesses.claude-code]\nversion = \"2.1.1\"\n",
            change: unuse,
            command: &["harness", "unuse", "claude-code"],
            after: "",
        },
    ];
    for row in rows {
        let f = Fixture::new(row.before).await;
        let commands: Vec<Vec<String>> = f
            .check(vec![(row.change)()])
            .await
            .commands
            .iter()
            .map(|command| command.args().to_vec())
            .collect();
        // The commands, run as printed, write what the save writes.
        let (by_commands, saved) = f.commands_and_save(|| vec![(row.change)()]).await;

        assert_eq!(by_commands, saved, "{}", row.name);
        // Its words, so a path that a shell would quote compares as it is.
        let file = f.file().display().to_string();
        let expected: Vec<String> = ["pandra", "--config-file", file.as_str()]
            .into_iter()
            .chain(row.command.iter().copied())
            .map(str::to_owned)
            .collect();
        assert_eq!(commands, [expected], "{}", row.name);
        assert_eq!(f.text(), row.after, "{}", row.name);
    }
}
