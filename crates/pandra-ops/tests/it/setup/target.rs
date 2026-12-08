//! The target question of `pandra config setup AGENT`: always asked, and `+ New target`, whose
//! harness, install offer, login, credential, and name continue the sequence, written in the
//! setup's one edit and installed after it.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Answer, Context, ContextOptions, Framing, Interaction, PartFraming, Question, SetupScope,
    ask_setup, check_setup, config_setup,
};
use pandra_protocol::IssueCode;
use pandra_secrets::SecretValue;
use pandra_test_support::{
    FakeRelease, FakeReleaseServer, FakeTool, HarnessFixture, Scenario, TempDir, ToolAnswer,
    ToolScenario, assert_secret_absent, hermetic_env, workspace_bin,
};

use super::{select, text};
use crate::common::command_with_env;
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

/// The typed value, which must never reach Pandra's files.
const CANARY: &str = "tok-7f3a";

/// The setup's answer to the server's question: skip it.
fn skip() -> Answer {
    select(1)
}

/// A setup of `notifier` with a `bin` directory as `PATH`, the fake keychain, and the fake release
/// server.
struct Terminal {
    fixture: Fixture,
    tools: TempDir,
    server: FakeReleaseServer,
}

impl Terminal {
    async fn new(config: &str) -> Self {
        let fixture = Fixture::new("").await;
        fixture.configure(config);
        let tools = TempDir::new();
        fs::create_dir(tools.path().join("bin")).expect("create bin");
        // The newest release, and an older one a pin can name.
        let server = FakeReleaseServer::start(
            "2.1.317",
            ["2.1.317", "2.1.300"]
                .map(|version| {
                    FakeRelease::everywhere(version, FakeReleaseServer::script_binary(version))
                })
                .into(),
        );
        Self {
            fixture,
            tools,
            server,
        }
    }

    fn bin(&self) -> PathBuf {
        self.tools.path().join("bin")
    }

    /// The fake `security`, which holds nothing and stores what it is given.
    fn keychain(&self) -> FakeTool {
        FakeTool::install(
            self.tools.path(),
            "security",
            &ToolScenario::new([
                ToolAnswer::fail(
                    &["find-generic-password"],
                    "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.",
                    44,
                ),
                ToolAnswer::ok(&["-i"], ""),
            ]),
        )
    }

    fn cx(&self, prompter: &Arc<ScriptedPrompter>, keychain: Option<&FakeTool>) -> Context {
        self.cx_on(prompter, keychain, NetworkMode::Online)
    }

    fn cx_on(
        &self,
        prompter: &Arc<ScriptedPrompter>,
        keychain: Option<&FakeTool>,
        network: NetworkMode,
    ) -> Context {
        ContextBuilder::new(self.fixture.project())
            .vars(hermetic_env(self.fixture.temp().path()))
            .var("PATH", self.bin())
            .var("SSL_CERT_FILE", self.server.ca_file())
            .options(ContextOptions {
                interaction: Interaction::Terminal,
                keychain_program: keychain.map(|tool| tool.path.clone()),
                harness_releases_base: Some(self.server.base_url()),
                network,
                ..ContextOptions::default()
            })
            .build()
            .expect("a context")
            .with_prompter(Arc::<ScriptedPrompter>::clone(prompter))
    }

    /// The managed versions of Claude Code on disk.
    fn managed(&self) -> Vec<String> {
        let dir = self
            .fixture
            .temp()
            .path()
            .join("home/.local/share/pandra/harnesses/claude-code");
        fs::read_dir(dir).map_or_default(|entries| {
            entries
                .map(|entry| {
                    entry
                        .expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        })
    }
}

/// A fake Claude Code of 2.1.317 on `PATH`.
fn claude_on_path(terminal: &Terminal) -> HarnessFixture {
    HarnessFixture::install(
        &terminal.bin(),
        &Scenario {
            version: "2.1.317 (Claude Code)".to_owned(),
            ..Scenario::answer("ok")
        },
    )
}

/// The rows of every list asked, by its message.
fn lists(prompter: &ScriptedPrompter) -> Vec<(String, Vec<String>)> {
    prompter
        .asked()
        .into_iter()
        .filter_map(|question| match question {
            Question::Select {
                message, choices, ..
            } => Some((
                message,
                choices
                    .into_iter()
                    .map(|choice| choice.cells.join(" "))
                    .collect(),
            )),
            _ => None,
        })
        .collect()
}

/// The default of every typed question asked, by its message.
fn defaults(prompter: &ScriptedPrompter) -> Vec<(String, Option<String>)> {
    prompter
        .asked()
        .into_iter()
        .filter_map(|question| match question {
            Question::Text {
                message, default, ..
            } => Some((message, default)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_target_question_is_asked_without_targets() {
    let terminal = Terminal::new("").await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![skip(), select(0)], Vec::new()));

    config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    assert_eq!(
        lists(&prompter)[1],
        (
            "Which target runs notifier?".to_owned(),
            vec![
                "Use no target (Pandra picks the harness)".to_owned(),
                "+ New target".to_owned(),
            ]
        )
    );
    assert_eq!(terminal.fixture.text(), "");
}

/// The server skipped, then `+ New target`, Claude Code, and `anthropic api-key` typed, with
/// Enter at the target's name and at the secret's.
fn new_target_typed() -> Arc<ScriptedPrompter> {
    Arc::new(ScriptedPrompter::new(
        vec![
            skip(),
            // + New target, Claude Code, anthropic api-key, Type or paste the value.
            select(1),
            select(0),
            select(1),
            select(0),
            // Enter at the target's name and at the secret's.
            text(""),
            text(""),
        ],
        vec![SecretValue::new(CANARY.to_owned())],
    ))
}

#[tokio::test]
async fn a_new_targets_row_names_the_credential_the_setup_gives_it() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    let cx = terminal.cx(&new_target_typed(), Some(&keychain));

    let answers = ask_setup(&cx, "notifier".to_owned(), SetupScope::All)
        .await
        .expect("asked");
    let preview = check_setup(&cx, &answers)
        .await
        .expect("checked")
        .preview
        .expect("a check has a preview");

    assert_eq!(
        super::headed(&preview.changes),
        [
            ("Secret claude-code-api-key (new)".to_owned(), vec!["store"]),
            (
                "Target claude-code (new)".to_owned(),
                vec!["harness", "login"]
            ),
            ("Agent notifier".to_owned(), vec!["target"]),
        ]
    );
}

#[tokio::test]
async fn a_new_target_with_a_typed_credential_is_written_in_one_edit() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    let prompter = new_target_typed();

    let document = config_setup(
        &terminal.cx(&prompter, Some(&keychain)),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    let harnesses = &lists(&prompter)[2];
    assert_eq!(
        harnesses.1[0], "claude-code (2.1.317 on PATH)",
        "{harnesses:?}"
    );
    // The credential's questions stand under the login they are for.
    let login = Arc::new(PartFraming {
        label: "Login".to_owned(),
        name: "anthropic api-key (ANTHROPIC_API_KEY)".to_owned(),
        of: None,
        details: Vec::new(),
        rows: Vec::new(),
        server: None,
    });
    let framed = |question: &str| {
        Some(Framing {
            part: Some(Arc::clone(&login)),
            item: None,
            question: question.to_owned(),
            refused: None,
            allowance: None,
        })
    };
    // The target's name is no question about the login; the secret's name is.
    assert_eq!(
        prompter.framings()[4..8],
        [
            framed("How do you want to provide it?"),
            framed("Value to store in the OS keychain"),
            None,
            framed("Secret name"),
        ]
    );
    assert_eq!(
        terminal.fixture.text(),
        "[targets.claude-code]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"claude-code-api-key\" }\n\n\
         [secrets.claude-code-api-key]\nkeychain = { service = \"pandra\", account = \"claude-code-api-key\" }\n\n\
         [agents.\"notifier\"]\ntarget = \"claude-code\"\n"
    );
    let written: Vec<String> = keychain
        .calls()
        .into_iter()
        .filter(|call| call.argv[1] == "-i")
        .map(|call| call.stdin)
        .collect();
    assert_eq!(
        written,
        ["add-generic-password -s \"pandra\" -a \"claude-code-api-key\" -X 746f6b2d37663361\n"]
    );
    let steps: Vec<Option<&str>> = document
        .next_steps
        .iter()
        .map(|step| step.command.as_deref())
        .collect();
    assert_eq!(steps, [Some("pandra config target use claude-code")]);
    assert_secret_absent(terminal.fixture.temp().path(), CANARY);
}

#[tokio::test]
async fn a_taken_name_proposes_the_runs_next_name() {
    let terminal = Terminal::new("[targets.claude-code]\nharness = \"codex\"\n").await;
    let _claude = claude_on_path(&terminal);
    let prompter = Arc::new(ScriptedPrompter::new(
        // + New target (after the one target), Claude Code, its own login, Enter at the name.
        vec![skip(), select(2), select(0), select(0), text("")],
        Vec::new(),
    ));

    config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    assert_eq!(
        defaults(&prompter),
        [(
            "Target name".to_owned(),
            Some("claude-code-default".to_owned())
        )]
    );
    let text = terminal.fixture.text();
    assert!(
        text.contains("[targets.claude-code-default]\nharness = \"claude-code\"\n"),
        "{text}"
    );
}

#[tokio::test]
async fn back_from_the_install_question_goes_to_the_harness() {
    let terminal = Terminal::new("").await;
    let _codex =
        HarnessFixture::install_as(&terminal.bin(), "codex", &Scenario::codex_headless("ok"));
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            skip(),
            select(1),
            // Claude Code, not installed; Escape at the install question.
            select(0),
            Answer::Back,
            // Codex, on PATH; its own login; Enter at the name.
            select(1),
            select(0),
            text(""),
        ],
        Vec::new(),
    ));

    config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let messages: Vec<String> = lists(&prompter)
        .into_iter()
        .map(|(message, _)| message)
        .collect();
    assert_eq!(
        messages[2..],
        [
            "Which harness does it use?",
            "Which harness does it use?",
            "How does it log in?",
        ]
    );
    assert_eq!(terminal.managed(), Vec::<String>::new());
    let text = terminal.fixture.text();
    assert!(
        text.contains("[targets.codex]\nharness = \"codex\"\n"),
        "{text}"
    );
}

#[tokio::test]
async fn escape_from_the_harness_goes_back_to_the_target_question() {
    let terminal = Terminal::new("").await;
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![skip(), select(1), Answer::Back, select(0)],
        Vec::new(),
    ));

    config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect("set up");

    let messages: Vec<String> = lists(&prompter)
        .into_iter()
        .map(|(message, _)| message)
        .collect();
    assert_eq!(
        messages[1..],
        [
            "Which target runs notifier?",
            "Which harness does it use?",
            "Which target runs notifier?",
        ]
    );
    assert_eq!(terminal.fixture.text(), "");
}

#[tokio::test]
async fn a_cancelled_new_target_writes_nothing() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![
            skip(),
            select(1),
            select(0),
            select(1),
            select(0),
            text(""),
            // Cancelled at the secret's name.
            Answer::Cancelled,
        ],
        vec![SecretValue::new(CANARY.to_owned())],
    ));

    config_setup(
        &terminal.cx(&prompter, Some(&keychain)),
        "notifier".to_owned(),
    )
    .await
    .expect_err("cancelled");

    assert!(
        keychain.calls().iter().all(|call| call.argv[1] != "-i"),
        "the keychain was written"
    );
    assert_eq!(terminal.fixture.text(), "");
}

#[tokio::test]
async fn a_failed_install_keeps_the_settings() {
    let terminal = Terminal::new("").await;
    for platform in [
        "darwin-arm64",
        "darwin-x64",
        "linux-x64",
        "linux-arm64",
        "linux-x64-musl",
        "linux-arm64-musl",
    ] {
        terminal.server.corrupt_binary(platform);
    }
    let prompter = Arc::new(ScriptedPrompter::new(
        // + New target, Claude Code, install after the setup, its own login, Enter at the name.
        vec![
            skip(),
            select(1),
            select(0),
            Answer::Yes,
            select(0),
            text(""),
        ],
        Vec::new(),
    ));

    let error = config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect_err("the install fails")
        .to_error_object();

    assert!(
        error.message.starts_with("the settings were saved; "),
        "{}",
        error.message
    );
    let steps: Vec<Option<&str>> = error
        .remediation
        .iter()
        .map(|step| step.command.as_deref())
        .collect();
    assert_eq!(steps, [Some("pandra harness install claude-code")]);
    assert_eq!(
        terminal.fixture.text(),
        "[targets.claude-code]\nharness = \"claude-code\"\n\n[agents.\"notifier\"]\ntarget = \"claude-code\"\n"
    );
}

#[tokio::test]
async fn a_login_asks_for_what_its_target_needs() {
    // Each row: the answers after `+ New target`, then the keys the new target gets.
    let rows: [(&str, Vec<Answer>, &[&str]); 2] = [
        (
            "a gateway's base URL",
            // Claude Code, anthropic gateway, its URL, an environment variable, Enter at both names.
            vec![
                select(0),
                select(3),
                text("https://gw.example"),
                select(0),
                select(4),
                text("GW_TOKEN"),
                text(""),
                text(""),
            ],
            &[
                "env.ANTHROPIC_AUTH_TOKEN = { secret = \"claude-code-gateway\" }",
                "env.ANTHROPIC_BASE_URL = \"https://gw.example\"",
            ],
        ),
        (
            "a model Pi needs with a credential",
            // Pi, anthropic api-key, its model, an environment variable, Enter at both names.
            vec![
                select(2),
                select(1),
                text("claude-opus-5-5"),
                select(0),
                select(4),
                text("PI_KEY"),
                text(""),
                text(""),
            ],
            &[
                "model = \"claude-opus-5-5\"",
                "env.ANTHROPIC_API_KEY = { secret = \"pi-api-key\" }",
            ],
        ),
    ];
    for (row, answers, keys) in rows {
        let terminal = Terminal::new("").await;
        let _claude = claude_on_path(&terminal);
        let prompter = Arc::new(ScriptedPrompter::new(
            [vec![skip(), select(1)], answers].concat(),
            Vec::new(),
        ));

        let document = config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        let text = terminal.fixture.text();
        for key in keys {
            assert!(text.contains(key), "{row}: {key}\n{text}");
        }
        // The variable is not set here, so the setup says so.
        let warned: Vec<IssueCode> = document.warnings.iter().map(|issue| issue.code).collect();
        assert_eq!(warned, [IssueCode::SecretMissing], "{row}");
    }
}

/// The answers that give `notifier`'s server new values with a typed token, allow it, and pick
/// `+ New target`, Claude Code, and `anthropic api-key` typed: what precedes the new target's
/// name questions.
fn typed_token_and_typed_credential() -> Vec<Answer> {
    vec![
        // New values, tenant-id, Type or paste the value, sent as it is, the name's default.
        select(0),
        text("T0123"),
        select(0),
        select(0),
        text(""),
        Answer::Yes,
        // + New target, Claude Code, anthropic api-key, Type or paste the value.
        select(1),
        select(0),
        select(1),
        select(0),
    ]
}

#[tokio::test]
async fn a_cancel_at_the_credentials_name_stores_nothing() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    // The keychain already holds the credential's name, and nothing else.
    let keychain = FakeTool::install(
        terminal.tools.path(),
        "security",
        &ToolScenario::new([
            ToolAnswer::ok(
                &[
                    "find-generic-password",
                    "-s",
                    "pandra",
                    "-a",
                    "claude-code-api-key",
                ],
                "held\n",
            ),
            ToolAnswer::fail(
                &["find-generic-password"],
                "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.",
                44,
            ),
            ToolAnswer::ok(&["-i"], ""),
        ]),
    );
    let prompter = Arc::new(ScriptedPrompter::new(
        [
            typed_token_and_typed_credential(),
            // Enter at the target's name and the secret's, then cancel when it is asked again.
            vec![text(""), text(""), Answer::Cancelled],
        ]
        .concat(),
        vec![
            SecretValue::new("token-canary-1".to_owned()),
            SecretValue::new(CANARY.to_owned()),
        ],
    ));

    let error = config_setup(
        &terminal.cx(&prompter, Some(&keychain)),
        "notifier".to_owned(),
    )
    .await
    .expect_err("cancelled at the name asked again");

    assert_eq!(
        error.code(),
        pandra_protocol::ErrorCode::Interrupted,
        "{error:?}"
    );
    let reasked = defaults(&prompter).last().cloned();
    assert_eq!(
        reasked,
        Some((
            "The keychain already holds pandra/claude-code-api-key\nSecret name".to_owned(),
            Some("claude-code-api-key-2".to_owned())
        ))
    );
    assert!(
        keychain.calls().iter().all(|call| call.argv[1] != "-i"),
        "the keychain was written"
    );
    assert_eq!(terminal.fixture.text(), "");
}

#[tokio::test]
async fn the_credentials_name_cannot_take_an_inputs() {
    let terminal = Terminal::new("").await;
    let _claude = claude_on_path(&terminal);
    let keychain = terminal.keychain();
    let prompter = Arc::new(ScriptedPrompter::new(
        [
            typed_token_and_typed_credential(),
            // Enter at the target's name; the token's name at the secret's, then its default.
            vec![text(""), text("notifier-slack-token"), text("")],
        ]
        .concat(),
        vec![
            SecretValue::new("token-canary-1".to_owned()),
            SecretValue::new(CANARY.to_owned()),
        ],
    ));

    config_setup(
        &terminal.cx(&prompter, Some(&keychain)),
        "notifier".to_owned(),
    )
    .await
    .expect("set up");

    let asked = defaults(&prompter);
    assert_eq!(
        asked[asked.len() - 2..],
        [
            (
                "Secret name".to_owned(),
                Some("claude-code-api-key".to_owned())
            ),
            (
                "another input of this command uses secret notifier-slack-token\nSecret name"
                    .to_owned(),
                Some("claude-code-api-key".to_owned())
            ),
        ]
    );
    let text = terminal.fixture.text();
    assert!(
        text.contains("env.ANTHROPIC_API_KEY = { secret = \"claude-code-api-key\" }"),
        "{text}"
    );
}

#[tokio::test]
async fn the_harness_row_shows_the_installation_runs_use() {
    // Each row: the configuration, a managed version, the version on PATH, and the harness's row.
    let rows = [
        (
            "PATH before a newer managed version, which harness list lists first",
            "",
            Some("2.1.317"),
            "2.1.311",
            "claude-code (2.1.311 on PATH)",
        ),
        (
            "a pinned version that is missing",
            "[harnesses.claude-code]\nversion = \"2.1.300\"\n",
            None,
            "2.1.311",
            "claude-code (not installed)",
        ),
    ];
    for (row, config, managed, on_path, expected) in rows {
        let terminal = Terminal::new(config).await;
        let scenario = |version: &str| Scenario {
            version: format!("{version} (Claude Code)"),
            ..Scenario::answer("ok")
        };
        let _managed = managed.map(|version| {
            let dir = terminal
                .fixture
                .temp()
                .path()
                .join("home/.local/share/pandra/harnesses/claude-code")
                .join(version);
            fs::create_dir_all(&dir).expect("create the version directory");
            HarnessFixture::install_managed(&dir, &scenario(version))
        });
        let _on_path = HarnessFixture::install(&terminal.bin(), &scenario(on_path));
        let prompter = Arc::new(ScriptedPrompter::new(
            vec![skip(), select(1), Answer::Back, select(0)],
            Vec::new(),
        ));

        config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        assert_eq!(lists(&prompter)[2].1[0], expected, "{row}");
    }
}

/// A row of `the_install_offer_follows_the_download_policy`: its name, the configuration, the
/// network, the answer to the install question, the managed versions, and the closing steps.
type PolicyRow<'a> = (
    &'a str,
    &'a str,
    NetworkMode,
    Option<Answer>,
    &'a [&'a str],
    &'a [&'a str],
);

#[tokio::test]
async fn the_install_offer_follows_the_download_policy() {
    // Each row: the configuration, the network, the answer to the install question (`None` when
    // none is asked), the managed versions afterwards, and the closing steps.
    let use_it = "pandra config target use claude-code";
    let install = "pandra harness install claude-code";
    let rows: [PolicyRow<'_>; 3] = [
        (
            "installed after the setup",
            "",
            NetworkMode::Online,
            Some(Answer::Yes),
            &["2.1.317"],
            &[use_it],
        ),
        (
            "offline",
            "",
            NetworkMode::Offline,
            None,
            &[],
            &[use_it, install],
        ),
        (
            "manual downloads",
            "[harnesses]\ndownloads = \"manual\"\n",
            NetworkMode::Online,
            None,
            &[],
            &[use_it, install],
        ),
    ];
    for (row, config, network, offer, managed, steps) in rows {
        let terminal = Terminal::new(config).await;
        let asks_install = offer.is_some();
        // + New target, Claude Code, which is not installed, its own login, Enter at the name.
        let answers = [
            vec![skip(), select(1), select(0)],
            Vec::from_iter(offer),
            vec![select(0), text("")],
        ]
        .concat();
        let prompter = Arc::new(ScriptedPrompter::new(answers, Vec::new()));

        let document = config_setup(
            &terminal.cx_on(&prompter, None, network),
            "notifier".to_owned(),
        )
        .await
        .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        let asked = prompter
            .asked()
            .iter()
            .any(|question| matches!(question, Question::Confirm { .. }));
        assert_eq!(asked, asks_install, "{row}");
        assert_eq!(terminal.managed(), managed, "{row}");
        let found: Vec<&str> = document
            .next_steps
            .iter()
            .filter_map(|step| step.command.as_deref())
            .collect();
        assert_eq!(found, steps, "{row}");
    }
}

#[tokio::test]
async fn a_missing_pinned_version_gets_the_runs_step() {
    let pin = "[harnesses.claude-code]\nversion = \"2.1.300\"\n";
    // Each row: the configuration; neither asks to install the newest release.
    let rows = [
        ("automatic downloads", pin.to_owned()),
        (
            "manual downloads",
            format!("[harnesses]\ndownloads = \"manual\"\n\n{pin}"),
        ),
    ];
    for (row, config) in rows {
        let terminal = Terminal::new(&config).await;
        // + New target, Claude Code, whose pinned version is missing, its own login, Enter at
        // the name.
        let prompter = Arc::new(ScriptedPrompter::new(
            vec![skip(), select(1), select(0), select(0), text("")],
            Vec::new(),
        ));
        let cx = terminal.cx(&prompter, None);

        let document = config_setup(&cx, "notifier".to_owned())
            .await
            .unwrap_or_else(|error| panic!("{row}: {error:?}"));

        assert!(
            prompter
                .asked()
                .iter()
                .all(|question| !matches!(question, Question::Confirm { .. })),
            "{row}: the newest release was offered"
        );
        let steps: Vec<&str> = document
            .next_steps
            .iter()
            .filter_map(|step| step.command.as_deref())
            .collect();
        assert_eq!(
            steps,
            [
                "pandra config target use claude-code",
                "pandra harness install claude-code@2.1.300"
            ],
            "{row}"
        );
        // The step, run as printed, installs the version the pin names.
        let args: Vec<&str> = steps[1].split(' ').skip(1).collect();
        let output = command_with_env(workspace_bin("pandra"), cx.env_vars())
            .args(&args)
            .env("PANDRA_TEST_HARNESS_RELEASES", terminal.server.base_url())
            .current_dir(cx.current_dir())
            .output()
            .expect("run pandra");
        assert!(
            output.status.success(),
            "{row}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(terminal.managed(), ["2.1.300"], "{row}");
    }
}

#[tokio::test]
async fn a_pin_no_run_can_use_is_refused() {
    let config = "[harnesses.claude-code]\nversion = \"2.1\"\n";
    let terminal = Terminal::new(config).await;
    // + New target, then Claude Code, whose pin is not an exact version.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![skip(), select(1), select(0)],
        Vec::new(),
    ));

    let error = config_setup(&terminal.cx(&prompter, None), "notifier".to_owned())
        .await
        .expect_err("the pin is refused");

    assert_eq!(
        error.code(),
        pandra_protocol::ErrorCode::ConfigurationInvalid,
        "{error:?}"
    );
    assert!(
        prompter
            .asked()
            .iter()
            .all(|question| !matches!(question, Question::Confirm { .. })),
        "an install was offered"
    );
    assert_eq!(terminal.fixture.text(), config);
}

#[tokio::test]
async fn a_missing_pinned_path_gets_the_runs_step() {
    let terminal = Terminal::new("[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n").await;
    // + New target, Claude Code, whose pinned program is missing, its own login, Enter at the
    // name.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![skip(), select(1), select(0), select(0), text("")],
        Vec::new(),
    ));
    let cx = terminal.cx(&prompter, None);

    let document = config_setup(&cx, "notifier".to_owned())
        .await
        .expect("set up");

    assert!(
        prompter
            .asked()
            .iter()
            .all(|question| !matches!(question, Question::Confirm { .. })),
        "the newest release was offered"
    );
    let steps: Vec<&str> = document
        .next_steps
        .iter()
        .filter_map(|step| step.command.as_deref())
        .collect();
    assert_eq!(
        steps,
        [
            "pandra config target use claude-code",
            "pandra harness use claude-code --path PATH"
        ]
    );
    // The step, run as printed with a program of Claude Code in place of PATH.
    let claude = claude_on_path(&terminal);
    let program = claude.path_dir().join("claude");
    let args: Vec<String> = steps[1]
        .split(' ')
        .skip(1)
        .map(|word| {
            if word == "PATH" {
                program.to_string_lossy().into_owned()
            } else {
                word.to_owned()
            }
        })
        .collect();
    let output = command_with_env(workspace_bin("pandra"), cx.env_vars())
        .args(&args)
        .current_dir(cx.current_dir())
        .output()
        .expect("run pandra");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = terminal.fixture.text();
    assert!(
        text.contains(&format!("path = \"{}\"", program.display())),
        "{text}"
    );
}
