//! `config target set --login` without `--secret` on a terminal: the question for the
//! credential's secret, a new secret's name, and what is checked, stored, and written.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use pandra_ops::{
    Answer, Context, ContextOptions, Interaction, OpError, Question, SecretAnswer, SecretNames,
    TargetSetRequest, TextCheck, config_target_set,
};
use pandra_protocol::SecretName;
use pandra_protocol::{
    ErrorCode, ErrorObject, Event, HarnessKind, IssueCode, LoginMethod, TargetSetDocument,
};
use pandra_secrets::SecretValue;
use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario, assert_secret_absent};

use crate::common::Recorder;
use crate::config_common::{Setup, block_on};
use crate::scripted_prompter::ScriptedPrompter;

/// The line every question for target `t`'s API key starts with.
const LEAD: &str = "Target \"t\" logs in with anthropic api-key (ANTHROPIC_API_KEY)";

/// The typed value, which must never reach Pandra's files.
const CANARY: &str = "tok-7f3a";

/// [`CANARY`] as `security -i` takes it.
const CANARY_HEX: &str = "746f6b2d37663361";

/// What `security` answers to an account it already holds.
const EXISTS: &str = "security: SecKeychainItemCreateFromContent: The specified item already exists in the keychain.";

/// A command on a terminal, with what it asked and emitted.
struct Asking {
    cx: Context,
    prompter: Arc<ScriptedPrompter>,
    events: Arc<Recorder>,
}

impl Asking {
    /// A terminal answering `answers` and the hidden values `secrets`, with the fake `security`
    /// as the keychain when given, and `vars` beside `HOME`.
    fn new(
        setup: &Setup,
        keychain: Option<&FakeTool>,
        vars: &[(&str, &str)],
        answers: Vec<Answer>,
        secrets: &[&str],
    ) -> Self {
        let hidden = secrets
            .iter()
            .map(|value| SecretAnswer::Value(SecretValue::new((*value).to_owned())))
            .collect();
        Self::with(setup, keychain, vars, answers, hidden, None)
    }

    fn with(
        setup: &Setup,
        keychain: Option<&FakeTool>,
        vars: &[(&str, &str)],
        answers: Vec<Answer>,
        hidden: Vec<SecretAnswer>,
        config_file: Option<&Path>,
    ) -> Self {
        let prompter = Arc::new(ScriptedPrompter::with_hidden(answers, hidden));
        let events = Arc::new(Recorder::default());
        let cx = setup
            .cx_with(
                vars,
                ContextOptions {
                    interaction: Interaction::Terminal,
                    keychain_program: keychain.map(|tool| tool.path.clone()),
                    config_file: config_file.map(Path::to_path_buf),
                    ..ContextOptions::default()
                },
            )
            .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter))
            .with_events(Arc::<Recorder>::clone(&events));
        Self {
            cx,
            prompter,
            events,
        }
    }

    fn set(&self, request: TargetSetRequest) -> Result<TargetSetDocument, ErrorObject> {
        block_on(config_target_set(&self.cx, request))
            .map_err(|error: OpError| error.to_error_object())
    }

    /// The message of every question asked, in order, a typed question's default after it in
    /// parentheses.
    fn messages(&self) -> Vec<String> {
        self.prompter
            .asked()
            .into_iter()
            .map(|question| match question {
                Question::Text {
                    message,
                    default: Some(default),
                    ..
                } => format!("{message} ({default})"),
                Question::Select { message, .. } | Question::Text { message, .. } => message,
                other @ Question::Confirm { .. } => panic!("an unexpected question: {other:?}"),
            })
            .collect()
    }

    /// The rows of question `index`, a list.
    fn rows(&self, index: usize) -> Vec<String> {
        match &self.prompter.asked()[index] {
            Question::Select { choices, .. } => choices
                .iter()
                .map(|choice| choice.cells.join(" "))
                .collect(),
            other => panic!("not a list: {other:?}"),
        }
    }

    /// The lines of every notice emitted.
    fn notices(&self) -> Vec<String> {
        self.events
            .events()
            .into_iter()
            .filter_map(|event| match event {
                Event::Notice(lines) => Some(lines),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

/// `target set t --login api-key` without `--secret`, of `harness`.
fn login(harness: Option<HarnessKind>) -> TargetSetRequest {
    TargetSetRequest {
        name: "t".to_owned(),
        harness,
        login: Some(LoginMethod::ApiKey),
        ..TargetSetRequest::default()
    }
}

fn select(index: usize) -> Answer {
    Answer::Selected(vec![index])
}

fn text(value: &str) -> Answer {
    Answer::Text(value.to_owned())
}

/// The fake `security` in a directory of its own, holding the items of `held` and no other: it
/// finds each of them, and answers exit 45 to an `add` of one and 0 to any other.
fn keychain(dir: &TempDir, held: &[&str]) -> FakeTool {
    let finds = held.iter().map(|account| {
        ToolAnswer::ok(
            &["find-generic-password", "-s", "pandra", "-a", account],
            "",
        )
    });
    let adds = held.iter().map(|account| {
        ToolAnswer::fail(&["-i"], EXISTS, 45).when_stdin_contains(&format!("-a \"{account}\" "))
    });
    let answers = finds.chain(adds).chain([
        ToolAnswer::fail(&["find-generic-password"], "security: not found\n", 44),
        ToolAnswer::ok(&["-i"], ""),
    ]);
    FakeTool::install(dir.path(), "security", &ToolScenario::new(answers))
}

/// The standard input of every `security -i` call, the keychain's writes, in order.
fn keychain_lines(security: &FakeTool) -> Vec<String> {
    security
        .calls()
        .into_iter()
        .filter(|call| call.argv.iter().any(|arg| arg == "-i"))
        .map(|call| call.stdin)
        .collect()
}

/// The line that adds the canary under `account`, never replacing an item.
fn add(account: &str) -> String {
    format!("add-generic-password -s \"pandra\" -a \"{account}\" -X {CANARY_HEX}\n")
}

#[test]
fn the_question_offers_the_ways_and_writes_a_saved_secret() {
    let secrets = "[secrets.a]\ncommand = \"exit 3\"\n\n[secrets.b]\nenv = \"B\"\n";
    let setup = Setup::new(secrets);
    let asking = Asking::new(&setup, None, &[], vec![select(0), select(0)], &[]);

    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect("written without reading the secret");

    assert_eq!(
        asking.messages(),
        [
            format!("{LEAD}\nHow do you want to provide it?"),
            "Which saved secret?".to_owned(),
        ]
    );
    assert_eq!(asking.rows(0), ["Use a saved secret", "Give its source"]);
    assert_eq!(asking.rows(1), ["a (command exit 3)", "b (env B)"]);
    assert_eq!(
        setup.text(),
        format!(
            "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"a\" }}\n\n{secrets}"
        )
    );
    assert_eq!(asking.notices(), Vec::<String>::new());

    // Without a secret in the file and without a keychain, a source is the only way.
    let setup = Setup::new("");
    let asking = Asking::new(&setup, None, &[], vec![select(0), Answer::Cancelled], &[]);
    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("cancelled at the source's kind");
    assert_eq!(asking.rows(0), ["Give its source"]);
}

#[test]
fn a_typed_value_goes_to_the_keychain_under_the_default_name() {
    let tools = TempDir::new();
    let security = keychain(&tools, &[]);
    let defined = "[secrets.t-api-key]\nenv = \"X\"\n";
    let setup = Setup::new(defined);
    let asking = Asking::new(
        &setup,
        Some(&security),
        &[],
        vec![select(0), select(1), text("")],
        &["", CANARY],
    );

    asking.set(login(None)).expect("stored and written");

    let messages = asking.messages();
    assert_eq!(
        messages[1..],
        [
            format!("{LEAD}\nHow do you want to provide it?"),
            "Secret name (t-api-key-2)".to_owned(),
        ]
    );
    assert!(messages[0].starts_with("Which harness"), "{messages:?}");
    let Question::Text { default, check, .. } = &asking.prompter.asked()[2] else {
        panic!("the name question is typed");
    };
    assert_eq!(default.as_deref(), Some("t-api-key-2"));
    let names = SecretNames::new([SecretName::try_new("t-api-key").expect("a name")]);
    assert_eq!(*check, TextCheck::SecretName { names, own: 0 });
    assert_eq!(
        asking.prompter.secret_messages(),
        [
            "Value to store in the OS keychain",
            "Value to store in the OS keychain"
        ]
    );
    assert_eq!(keychain_lines(&security), [add("t-api-key-2")]);
    assert_eq!(
        setup.text(),
        format!(
            "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"t-api-key-2\" }}\n\n{defined}\n[secrets.t-api-key-2]\nkeychain = {{ service = \"pandra\", account = \"t-api-key-2\" }}\n"
        )
    );
    assert_eq!(
        asking.notices(),
        ["registered secret t-api-key-2 (keychain pandra/t-api-key-2)"]
    );
    assert_secret_absent(
        setup
            .file()
            .parent()
            .expect("the configuration's directory"),
        CANARY,
    );
}

#[test]
fn going_back_from_the_name_asks_the_value_again() {
    let tools = TempDir::new();
    let security = keychain(&tools, &[]);
    let setup = Setup::new("");
    let value = |text: &str| SecretAnswer::Value(SecretValue::new(text.to_owned()));
    let asking = Asking::with(
        &setup,
        Some(&security),
        &[],
        vec![select(0), Answer::Back, text("")],
        vec![value("v1"), value(CANARY)],
        None,
    );

    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect("stored and written");

    assert_eq!(
        asking.prompter.secret_messages(),
        [
            "Value to store in the OS keychain",
            "Value to store in the OS keychain"
        ]
    );
    assert_eq!(keychain_lines(&security), [add("t-api-key")]);
}

#[test]
fn a_name_the_keychain_holds_is_asked_again() {
    struct Row {
        name: &'static str,
        held: &'static [&'static str],
        names: &'static [&'static str],
        messages: Vec<String>,
        stored: &'static str,
    }
    let rows = [
        Row {
            name: "the default held",
            held: &["t-api-key-2"],
            names: &["", ""],
            messages: vec![
                "Secret name (t-api-key-2)".to_owned(),
                format!(
                    "{LEAD}\nThe keychain already holds pandra/t-api-key-2\nSecret name (t-api-key-3)"
                ),
            ],
            stored: "t-api-key-3",
        },
        Row {
            name: "two defaults held",
            held: &["t-api-key-2", "t-api-key-3"],
            names: &["", "", ""],
            messages: vec![
                "Secret name (t-api-key-2)".to_owned(),
                format!(
                    "{LEAD}\nThe keychain already holds pandra/t-api-key-2\nSecret name (t-api-key-3)"
                ),
                format!(
                    "{LEAD}\nThe keychain already holds pandra/t-api-key-3\nSecret name (t-api-key-4)"
                ),
            ],
            stored: "t-api-key-4",
        },
        Row {
            name: "a typed name held",
            held: &["mine"],
            names: &["mine", "other"],
            messages: vec![
                "Secret name (t-api-key-2)".to_owned(),
                format!(
                    "{LEAD}\nThe keychain already holds pandra/mine\nSecret name (t-api-key-2)"
                ),
            ],
            stored: "other",
        },
    ];
    let defined = "[secrets.t-api-key]\nenv = \"X\"\n";
    for row in rows {
        let tools = TempDir::new();
        let security = keychain(&tools, row.held);
        let setup = Setup::new(defined);
        let answers = std::iter::once(select(1))
            .chain(row.names.iter().map(|name| text(name)))
            .collect();
        let asking = Asking::new(&setup, Some(&security), &[], answers, &[CANARY]);

        asking
            .set(login(Some(HarnessKind::ClaudeCode)))
            .unwrap_or_else(|error| panic!("{}: {error:?}", row.name));

        let expected: Vec<String> =
            std::iter::once(format!("{LEAD}\nHow do you want to provide it?"))
                .chain(row.messages.iter().cloned())
                .collect();
        assert_eq!(asking.messages(), expected, "{}", row.name);
        // The held names are only looked up: the one write is of the free name.
        assert_eq!(keychain_lines(&security), [add(row.stored)], "{}", row.name);
        assert!(
            setup.text().contains(&format!(
                "[secrets.{0}]\nkeychain = {{ service = \"pandra\", account = \"{0}\" }}\n",
                row.stored
            )),
            "{}: {}",
            row.name,
            setup.text()
        );
    }

    // Cancelling the name asked again writes nothing.
    let tools = TempDir::new();
    let security = keychain(&tools, &["mine"]);
    let setup = Setup::new(defined);
    let asking = Asking::new(
        &setup,
        Some(&security),
        &[],
        vec![select(1), text("mine"), Answer::Cancelled],
        &[CANARY],
    );
    let error = asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("cancelled");
    assert_eq!(
        (error.code, error.message.as_str()),
        (ErrorCode::Interrupted, "no secret was chosen")
    );
    assert_eq!(setup.text(), defined);
}

#[test]
fn a_name_given_again_is_checked_before_the_keychain() {
    // The edit with `mine` ends exactly at the 4 MiB a file may hold, so the edit with the
    // longer name given once the keychain is found to hold `mine` is too large.
    let tools = TempDir::new();
    let security = keychain(&tools, &["mine"]);
    let head = "# head of the padding\n";
    let tail = "# tail\n";
    let edit_with_mine = PADDED_EDIT_WITH_MINE;
    let fill = 4 * 1024 * 1024 - head.len() - tail.len() - edit_with_mine;
    let padded = format!("{head}#{}\n{tail}", "x".repeat(fill - 2));
    let setup = Setup::new(&padded);
    let asking = Asking::new(
        &setup,
        Some(&security),
        &[],
        vec![select(0), text("mine"), text("a-longer-name")],
        &[CANARY],
    );

    let error = asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("the second name does not fit");

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    assert_eq!(keychain_lines(&security), Vec::<String>::new());
    assert_eq!(setup.text(), padded);
}

/// The bytes the edit with the secret `mine` in the keychain adds to a file without targets or
/// secrets.
const PADDED_EDIT_WITH_MINE: usize = 148;

#[test]
fn a_new_source_is_registered_as_config_secret_set_registers_it() {
    struct Row {
        name: &'static str,
        vars: &'static [(&'static str, &'static str)],
        warnings: &'static [(IssueCode, &'static str)],
    }
    let rows = [
        Row {
            name: "set",
            vars: &[("S2", "v")],
            warnings: &[],
        },
        Row {
            name: "unset",
            vars: &[],
            warnings: &[(
                IssueCode::SecretMissing,
                "S2 is not set here; the secret can be read where it is",
            )],
        },
    ];
    for row in rows {
        let name = row.name;
        let setup = Setup::new("");
        let asking = Asking::new(
            &setup,
            None,
            row.vars,
            vec![select(0), select(4), text("S2"), text("mine")],
            &[],
        );

        let document = asking
            .set(login(Some(HarnessKind::ClaudeCode)))
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));

        assert_eq!(
            setup.text(),
            "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"mine\" }\n\n[secrets.mine]\nenv = \"S2\"\n",
            "{name}"
        );
        assert_eq!(
            asking.notices(),
            ["registered secret mine (env S2)"],
            "{name}"
        );
        let warnings: Vec<(IssueCode, &str)> = document
            .warnings
            .iter()
            .map(|issue| (issue.code, issue.message.as_str()))
            .collect();
        assert_eq!(warnings, row.warnings, "{name}");
    }

    // A command is read once.
    let dir = TempDir::new();
    let count = dir.path().join("COUNT");
    let command = format!("echo run >> '{}'; printf v", count.display());
    let setup = Setup::new("");
    let asking = Asking::new(
        &setup,
        None,
        &[],
        vec![select(0), select(3), text(&command), text("mine")],
        &[],
    );
    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect("registered");
    assert_eq!(fs::read_to_string(&count).expect("the count"), "run\n");
    assert!(
        setup
            .text()
            .ends_with(&format!("[secrets.mine]\ncommand = \"{command}\"\n")),
        "{}",
        setup.text()
    );

    // A command that fails stops the command with nothing written.
    let setup = Setup::new("");
    let asking = Asking::new(
        &setup,
        None,
        &[],
        vec![select(0), select(3), text("exit 3"), text("mine")],
        &[],
    );
    let error = asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("the read failed");
    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(setup.text(), "");
}

#[test]
fn a_name_is_asked_again_until_it_is_free_and_valid() {
    let defined = "[secrets.a]\nenv = \"A\"\n";
    let setup = Setup::new(defined);
    let asking = Asking::new(
        &setup,
        None,
        &[("S2", "v")],
        vec![
            select(1),
            select(4),
            text("S2"),
            text("Bad Name"),
            text("a"),
            text("fresh"),
        ],
        &[],
    );

    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect("written under the free name");

    assert_eq!(
        asking.messages()[3..],
        [
            "Secret name (t-api-key)",
            "a secret name is 1 to 64 characters of a-z, 0-9, and -, starting with a letter or digit\nSecret name (t-api-key)",
            "the file already defines secret a\nSecret name (t-api-key)",
        ]
    );
    assert_eq!(
        setup.text(),
        format!(
            "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = {{ secret = \"fresh\" }}\n\n{defined}\n[secrets.fresh]\nenv = \"S2\"\n"
        )
    );
}

#[test]
fn a_cancelled_question_writes_nothing() {
    let rows: [(&str, Vec<Answer>, &[&str]); 2] = [
        ("at the way", vec![Answer::Cancelled], &[]),
        ("at the name", vec![select(0), Answer::Cancelled], &[CANARY]),
    ];
    for (name, answers, secrets) in rows {
        let tools = TempDir::new();
        let security = keychain(&tools, &[]);
        let setup = Setup::new("");
        let asking = Asking::new(&setup, Some(&security), &[], answers, secrets);

        let error = asking
            .set(login(Some(HarnessKind::ClaudeCode)))
            .expect_err(name);

        assert_eq!(
            (error.code, error.message.as_str()),
            (ErrorCode::Interrupted, "no secret was chosen"),
            "{name}"
        );
        assert_eq!(setup.text(), "", "{name}");
        assert_eq!(keychain_lines(&security), Vec::<String>::new(), "{name}");
    }
}

#[test]
fn a_refused_file_writes_neither_the_keychain_nor_the_file() {
    struct Row<'a> {
        name: &'a str,
        file: &'a str,
        answers: Vec<Answer>,
        secrets: &'a [&'a str],
        step: &'a str,
    }
    let request = TargetSetRequest {
        name: "p".to_owned(),
        harness: Some(HarnessKind::Pi),
        provider: Some("openai".to_owned()),
        login: Some(LoginMethod::ApiKey),
        ..TargetSetRequest::default()
    };
    let dir = TempDir::new();
    let marker = dir.path().join("MARKER");
    let command = format!("printf x > '{}'", marker.display());
    let new_secret_step =
        "pandra config target set p --harness pi --provider openai --login api-key --model MODEL";
    let rows = [
        Row {
            name: "a typed value",
            file: "",
            answers: vec![select(0), text("")],
            secrets: &[CANARY],
            step: new_secret_step,
        },
        Row {
            name: "a command",
            file: "",
            answers: vec![select(1), select(3), text(&command), text("")],
            secrets: &[],
            step: new_secret_step,
        },
        Row {
            name: "a saved secret",
            file: "[secrets.s]\nenv = \"S\"\n",
            answers: vec![select(0), select(0)],
            secrets: &[],
            step: "pandra config target set p --harness pi --provider openai --login api-key --secret s --model MODEL",
        },
    ];
    for row in rows {
        let name = row.name;
        let tools = TempDir::new();
        let security = keychain(&tools, &[]);
        let setup = Setup::new(row.file);
        let asking = Asking::new(&setup, Some(&security), &[], row.answers, row.secrets);

        let error = asking.set(request.clone()).expect_err(name);

        assert_eq!(error.code, ErrorCode::ConfigurationInvalid, "{name}");
        let steps: Vec<Option<&str>> = error
            .remediation
            .iter()
            .map(|step| step.command.as_deref())
            .collect();
        assert_eq!(steps, [Some(row.step)], "{name}");
        assert_eq!(keychain_lines(&security), Vec::<String>::new(), "{name}");
        assert_eq!(setup.text(), row.file, "{name}");
        assert!(!asking.cx.dirs().data_dir().exists(), "{name}");
        assert!(!marker.exists(), "{name}");
    }
}

#[test]
fn a_named_file_that_does_not_exist_is_created() {
    let setup = Setup::new("");
    let dir = TempDir::new();
    let file = dir.path().join("config.toml");
    let asking = Asking::with(
        &setup,
        None,
        &[("S2", "v")],
        vec![select(0), select(0), select(4), text("S2"), text("")],
        Vec::new(),
        Some(&file),
    );

    asking.set(login(None)).expect("created");

    assert_eq!(
        fs::read_to_string(&file).expect("the file"),
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"t-api-key\" }\n\n[secrets.t-api-key]\nenv = \"S2\"\n"
    );
}

#[test]
fn the_gateway_without_its_url_asks_no_secret() {
    let rows: [(&str, Option<HarnessKind>, Vec<Answer>); 2] = [
        ("an existing harness", Some(HarnessKind::ClaudeCode), vec![]),
        ("a new target", None, vec![select(0)]),
    ];
    for (name, harness, answers) in rows {
        let setup = Setup::new("");
        let asking = Asking::new(&setup, None, &[], answers, &[]);

        let error = asking
            .set(TargetSetRequest {
                login: Some(LoginMethod::Gateway),
                ..login(harness)
            })
            .expect_err(name);

        assert_eq!(
            (error.code, error.message.as_str()),
            (
                ErrorCode::UsageError,
                "anthropic gateway on claude-code needs --base-url, the gateway's URL"
            ),
            "{name}"
        );
        assert_eq!(setup.text(), "", "{name}");
    }
}

#[test]
fn without_login_nothing_is_asked() {
    let setup = Setup::new("");
    let asking = Asking::new(&setup, None, &[], vec![], &[]);

    let document = asking
        .set(TargetSetRequest {
            name: "t".to_owned(),
            harness: Some(HarnessKind::ClaudeCode),
            model: Some("m".to_owned()),
            ..TargetSetRequest::default()
        })
        .expect("written without a credential");

    assert!(!document.wrote_credential);
}

#[test]
fn a_keychain_that_fails_the_write_stops_the_command() {
    let tools = TempDir::new();
    let security = FakeTool::install(
        tools.path(),
        "security",
        &ToolScenario::new([ToolAnswer::fail(&["-i"], "security: write failed", 1)]),
    );
    let setup = Setup::new("");
    let asking = Asking::new(
        &setup,
        Some(&security),
        &[],
        vec![select(0), text("")],
        &[CANARY],
    );

    let error = asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("the keychain refused");

    assert_eq!(error.code, ErrorCode::SecretUnreadable);
    assert_eq!(asking.messages().len(), 2, "the name is not asked again");
    assert_eq!(setup.text(), "");
}

#[test]
fn a_secret_defined_while_asking_is_not_replaced() {
    // The source's command defines the secret in the file between the check and the write.
    let setup = Setup::new("");
    let defines = format!(
        "printf '[secrets.mine]\\nenv = \"OTHER\"\\n' >> '{}'; printf v",
        setup.file().display()
    );
    let asking = Asking::new(
        &setup,
        None,
        &[],
        vec![select(0), select(3), text(&defines), text("mine")],
        &[],
    );

    let error = asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect_err("defined meanwhile");

    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::UsageError,
            "secret \"mine\" was defined while the command asked; run it again"
        )
    );
    assert_eq!(setup.text(), "[secrets.mine]\nenv = \"OTHER\"\n");
}

#[test]
fn a_new_secret_joins_inline_tables() {
    let inline = "secrets = { a = { env = \"A\" } }\ntargets = { t = { harness = \"claude-code\", model = \"m\" } }\n";
    let setup = Setup::new(inline);
    let asking = Asking::new(
        &setup,
        None,
        &[("S2", "v")],
        vec![select(1), select(4), text("S2"), text("mine")],
        &[],
    );

    asking
        .set(login(None))
        .expect("written beside the inline tables");

    assert_eq!(
        setup.text(),
        "secrets = { a = { env = \"A\" } , mine = { env = \"S2\" } }\ntargets = { t = { harness = \"claude-code\", model = \"m\" , env = { ANTHROPIC_API_KEY = { secret = \"mine\" } } } }\n"
    );
}

#[test]
fn a_blank_command_is_asked_again() {
    let setup = Setup::new("");
    let asking = Asking::new(
        &setup,
        None,
        &[],
        vec![select(0), select(3), text("  "), text("printf x"), text("")],
        &[],
    );

    asking
        .set(login(Some(HarnessKind::ClaudeCode)))
        .expect("written with the command");

    assert_eq!(
        asking.messages()[2..4],
        [
            "Command that prints the value (e.g. pass show api-key)",
            "a value is needed\nCommand that prints the value (e.g. pass show api-key)"
        ]
    );
    assert!(
        setup
            .text()
            .contains("[secrets.t-api-key]\ncommand = \"printf x\""),
        "{}",
        setup.text()
    );
}

/// `target set work --harness claude-code --login api-key --secret anthropic-work`.
fn with_secret(secret: &str) -> TargetSetRequest {
    TargetSetRequest {
        name: "work".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        login: Some(LoginMethod::ApiKey),
        secret: Some(SecretName::try_new(secret).expect("a name")),
        ..TargetSetRequest::default()
    }
}

#[test]
fn an_undefined_credential_secret_is_asked_for() {
    let tools = TempDir::new();
    let security = FakeTool::install(
        tools.path(),
        "security",
        &ToolScenario::new([
            ToolAnswer::fail(
                &[
                    "find-generic-password",
                    "-s",
                    "pandra",
                    "-a",
                    "anthropic-work",
                ],
                "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.",
                44,
            ),
            ToolAnswer::ok(&["-i"], ""),
        ]),
    );
    let setup = Setup::new("");
    let asking = Asking::new(&setup, Some(&security), &[], vec![select(0)], &[CANARY]);

    asking
        .set(with_secret("anthropic-work"))
        .expect("asked, stored, and written");

    assert_eq!(
        asking.notices(),
        [
            "Secret \"anthropic-work\" is not defined yet",
            "registered secret anthropic-work (keychain pandra/anthropic-work)",
        ]
    );
    assert_eq!(
        asking.rows(0),
        ["Type or paste the value", "Give its source"]
    );
    let written: Vec<String> = security
        .calls()
        .into_iter()
        .filter(|call| call.argv[1] == "-i")
        .map(|call| call.stdin)
        .collect();
    assert_eq!(written, [add("anthropic-work")]);
    assert_eq!(
        setup.text(),
        "[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"anthropic-work\" }\n\n\
         [secrets.anthropic-work]\nkeychain = { service = \"pandra\", account = \"anthropic-work\" }\n"
    );
    assert_secret_absent(setup.temp.path(), CANARY);
}

#[test]
fn an_undefined_credential_secret_off_a_terminal_names_the_command() {
    let setup = Setup::new("");

    let error = block_on(config_target_set(
        &setup.cx(),
        with_secret("anthropic-work"),
    ))
    .expect_err("refused")
    .to_error_object();

    assert_eq!(error.code, ErrorCode::ConfigurationInvalid);
    let steps: Vec<(Option<&str>, bool)> = error
        .remediation
        .iter()
        .map(|step| (step.command.as_deref(), step.needs_user))
        .collect();
    assert_eq!(
        steps,
        [(Some("pandra config secret set anthropic-work"), true)]
    );
    assert_eq!(setup.text(), "");
}
