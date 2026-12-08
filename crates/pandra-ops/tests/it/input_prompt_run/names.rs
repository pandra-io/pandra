//! A run's missing inputs, named, looked up in the keychain, gone back through, and read once.

use std::fs;

use pandra_ops::{Answer, Question};
use pandra_protocol::Outcome;
use pandra_test_support::{FakeTool, ToolAnswer, ToolScenario, slack_server};

use super::{Fixture, ScriptedPrompter, TOKEN, error, select, text};

/// Adds the local server `pair`, whose secret inputs `a` and `b` go to its environment as `A`
/// and `B`, with a runner for it.
fn add_pair(f: &Fixture) {
    use std::os::unix::fs::PermissionsExt as _;

    f.append("\n[mcp-servers.pair]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.0\"\nenv.A = \"{a}\"\nenv.B = \"{b}\"\n\n[mcp-servers.pair.inputs.a]\nsecret = true\nrequired = true\n\n[mcp-servers.pair.inputs.b]\nsecret = true\nrequired = true\n");
    let npx = f.path().join("bin/npx");
    fs::write(&npx, "#!/bin/sh\nexit 0\n").expect("a runner");
    fs::set_permissions(&npx, fs::Permissions::from_mode(0o755)).expect("executable");
}

/// The value the harness got for the variable `var` of the server `pair`: its `mcp.json` names a
/// variable of the harness's environment.
fn pair_value(f: &Fixture, var: &str) -> String {
    let indirection = f.mcp_json()["mcpServers"]["pair"]["env"][var]
        .as_str()
        .unwrap_or_else(|| panic!("{var} of pair: {}", f.mcp_json()))
        .to_owned();
    let name = indirection
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or_else(|| panic!("an indirection: {indirection}"))
        .to_owned();
    let invocation = f
        .harness
        .invocations()
        .into_iter()
        .find(|invocation| invocation.env.contains_key(&name))
        .unwrap_or_else(|| panic!("a run with {name}"));
    invocation.env[&name].clone()
}

/// The message of every question asked, in order.
fn messages(prompter: &ScriptedPrompter) -> Vec<String> {
    prompter
        .asked()
        .into_iter()
        .map(|question| match question {
            Question::Select { message, .. }
            | Question::Text { message, .. }
            | Question::Confirm { message, .. } => message,
        })
        .collect()
}

/// The fake `security` in `f`'s `bin`, holding the items of `held` and no other.
fn install_keychain(f: &mut Fixture, held: &[&str]) -> FakeTool {
    let answers = held
        .iter()
        .map(|account| {
            ToolAnswer::ok(
                &["find-generic-password", "-s", "pandra", "-a", account],
                "",
            )
        })
        .chain([
            ToolAnswer::fail(&["find-generic-password"], "security: not found\n", 44),
            ToolAnswer::ok(&["-i"], ""),
        ]);
    let dir = f.path().join("keychain");
    fs::create_dir_all(&dir).expect("the keychain's directory");
    let tool = FakeTool::install(&dir, "security", &ToolScenario::new(answers));
    f.keychain = Some(tool.path.clone());
    tool
}

#[tokio::test]
async fn a_typed_value_says_where_it_goes() {
    // With a configuration and a keychain: saving is offered, in the keychain.
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    install_keychain(&mut f, &[]);
    let (outcome, prompter, events) = f
        .run_asking(
            vec![text("T0123"), select(0), select(0), select(0), select(0)],
            vec![TOKEN],
            &[],
        )
        .await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(prompter.secret_messages(), ["token: Value"]);
    let Some(Question::Select {
        message, choices, ..
    }) = prompter.asked().last().cloned()
    else {
        panic!("the last question is Keep it?");
    };
    assert_eq!(message, "token: Keep it?");
    let rows: Vec<Vec<String>> = choices.into_iter().map(|choice| choice.cells).collect();
    assert_eq!(
        rows,
        [
            ["For this run only"],
            ["Save in the OS keychain for next time"]
        ]
    );

    // Without a configuration: for this run only, and no Keep it?.
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    f.no_config = true;
    let (outcome, prompter, events) = f
        .run_asking(vec![text("T0123"), select(0), select(0)], vec![TOKEN], &[])
        .await;
    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        prompter.secret_messages(),
        ["token: Value for this run only"]
    );
    assert!(
        messages(&prompter)
            .iter()
            .all(|message| !message.ends_with("Keep it?")),
        "{:?}",
        messages(&prompter)
    );
}

#[tokio::test]
async fn a_saved_value_is_named_by_the_user() {
    for (row, name, written) in [
        ("a name typed", "slack-bot", "slack-bot"),
        ("the default", "", "reviewer-slack-token"),
    ] {
        let f = Fixture::new(slack_server("1.0.0")).await;
        let (outcome, prompter, events) = f
            .run_asking(
                vec![
                    text("T0123"),
                    select(0),
                    select(1),
                    select(3),
                    text("printf x"),
                    select(0),
                    select(1),
                    text(name),
                ],
                Vec::new(),
                &[],
            )
            .await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{row}: {:?}",
            events.0
        );
        let Some(Question::Text {
            message, default, ..
        }) = prompter.asked().last().cloned()
        else {
            panic!("{row}: the last question is the name");
        };
        assert_eq!(
            (message.as_str(), default.as_deref()),
            ("token: Secret name", Some("reviewer-slack-token")),
            "{row}"
        );
        let config = f.config().expect("saved");
        assert!(
            config.contains(&format!("[secrets.{written}]\ncommand = \"printf x\"")),
            "{row}: {config}"
        );
        assert!(
            config.contains(&format!("inputs.token = {{ secret = \"{written}\" }}")),
            "{row}: {config}"
        );
    }
}

#[tokio::test]
async fn a_name_another_input_holds_is_refused() {
    // a saved as `x`; b refused `x` and a's proposed name, then takes its own.
    let f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let source = |command: &str| [select(1), select(3), text(command)];
    let mut answers = Vec::new();
    answers.extend(source("printf a"));
    answers.extend([select(1), text("x")]);
    answers.extend(source("printf b"));
    answers.extend([select(1), text("x"), text("reviewer-pair-a"), text("")]);
    answers.extend([text("T0123"), select(0), select(0), select(0)]);
    let (outcome, prompter, events) = f.run_asking(answers, vec![TOKEN], &[]).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let names: Vec<Question> = prompter
        .asked()
        .into_iter()
        .filter(|question| matches!(question, Question::Text { message, .. } if message.ends_with("b: Secret name")))
        .collect();
    let Some(Question::Text { check, .. }) = names.first() else {
        panic!("b's name question");
    };
    assert_eq!(
        check.check("x"),
        Err("another input of this command uses secret x".to_owned())
    );
    assert_eq!(
        check.check("reviewer-pair-a"),
        Err("another input of this command uses secret reviewer-pair-a".to_owned())
    );
    assert_eq!(names.len(), 3, "asked again after each refusal: {names:?}");
    let config = f.config().expect("saved");
    assert!(
        config.contains("[secrets.x]\ncommand = \"printf a\""),
        "{config}"
    );
    assert!(
        config.contains("[secrets.reviewer-pair-b]\ncommand = \"printf b\""),
        "{config}"
    );

    // a for this run only: its proposed name is still a's, and each input runs with its own value.
    let f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let mut answers = Vec::new();
    answers.extend(source("printf a"));
    answers.push(select(0));
    answers.extend(source("printf b"));
    answers.extend([select(1), text("reviewer-pair-a"), text("")]);
    answers.extend([text("T0123"), select(0), select(0), select(0)]);
    let (outcome, prompter, events) = f.run_asking(answers, vec![TOKEN], &[]).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert!(
        messages(&prompter).contains(
            &"another input of this command uses secret reviewer-pair-a\nb: Secret name".to_owned()
        ),
        "{:?}",
        messages(&prompter)
    );
    assert_eq!(
        (pair_value(&f, "A"), pair_value(&f, "B")),
        ("a".to_owned(), "b".to_owned())
    );
}

#[tokio::test]
async fn a_name_the_keychain_holds_is_asked_again_before_any_write() {
    // a and b typed and saved, the keychain holding b's default; slack's token for this run.
    let script = |collision: Answer| {
        let typed = [select(0), select(1), text("")];
        let mut answers = Vec::new();
        answers.extend(typed.clone());
        answers.extend(typed);
        answers.extend([
            text("T0123"),
            select(0),
            select(0),
            select(0),
            select(0),
            collision,
        ]);
        answers
    };

    let mut f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let security = install_keychain(&mut f, &["reviewer-pair-b"]);
    let (outcome, prompter, events) = f
        .run_asking(script(text("")), vec!["va", "vb", TOKEN], &[])
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let Some(Question::Text {
        message, default, ..
    }) = prompter.asked().last().cloned()
    else {
        panic!("the last question is the name asked again");
    };
    assert_eq!(
        (message.as_str(), default.as_deref()),
        (
            "The keychain already holds pandra/reviewer-pair-b\nb: Secret name",
            Some("reviewer-pair-b-2")
        )
    );
    let calls: Vec<String> = security
        .calls()
        .into_iter()
        .map(|call| match call.argv.get(1).map(String::as_str) {
            Some("-i") => format!("add {}", call.stdin.split('"').nth(3).unwrap_or_default()),
            _ => format!("find {}", call.argv.last().cloned().unwrap_or_default()),
        })
        .collect();
    assert_eq!(
        calls,
        [
            "find reviewer-pair-a",
            "find reviewer-pair-b",
            "find reviewer-pair-b-2",
            "add reviewer-pair-a",
            "add reviewer-pair-b-2",
        ]
    );

    // Cancelled there: nothing is written anywhere.
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let security = install_keychain(&mut f, &["reviewer-pair-b"]);
    f.write_config("# kept\n");
    let (outcome, _, events) = f
        .run_asking(script(Answer::Cancelled), vec!["va", "vb", TOKEN], &[])
        .await;

    assert_ne!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(
        error(&events).message,
        "cancelled; no input value was saved"
    );
    assert!(
        security
            .calls()
            .iter()
            .all(|call| call.argv.get(1).map(String::as_str) != Some("-i")),
        "nothing was added"
    );
    assert_eq!(f.config().as_deref(), Some("# kept\n"));
    assert!(!f.started());
}

#[tokio::test]
async fn going_back_crosses_inputs() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let (outcome, prompter, events) = f
        .run_asking(
            vec![
                text("T1"),
                select(1),
                Answer::Back,
                Answer::Back,
                text("T2"),
                select(1),
                select(1),
                select(3),
                text("printf x"),
                select(0),
                select(1),
                text(""),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let asked: Vec<String> = messages(&prompter)
        .into_iter()
        .map(|message| message.lines().last().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        asked,
        [
            "tenant-id: Value",
            "tenant-id: Keep it?",
            "token: How do you want to provide it?",
            "tenant-id: Keep it?",
            "tenant-id: Value",
            "tenant-id: Keep it?",
            "token: How do you want to provide it?",
            "token: Where is the value?",
            "token: Command that prints the value (e.g. pass show api-key)",
            "token: How is it sent?",
            "token: Keep it?",
            "token: Secret name",
        ]
    );
    let Some(Question::Text { initial, .. }) = prompter.asked().get(4).cloned() else {
        panic!("tenant-id's value asked again");
    };
    assert_eq!(initial, "T1");
    let config = f.config().expect("saved");
    assert!(config.contains("inputs.tenant-id = \"T2\""), "{config}");
}

#[tokio::test]
async fn a_source_is_read_once_across_going_back() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    let marker = f.path().join("read-count");
    let command = format!("echo read >> '{}'; printf x", marker.display());
    let (outcome, _, events) = f
        .run_asking(
            vec![
                text("T0123"),
                select(0),
                select(1),
                select(3),
                text(&command),
                select(0),
                Answer::Back,
                select(0),
                select(0),
            ],
            Vec::new(),
            &[],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        fs::read_to_string(&marker).expect("the command ran"),
        "read\n",
        "the command ran once"
    );
}

#[tokio::test]
async fn an_override_wins_over_the_memo() {
    let f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let file = f.path().join("value");
    fs::write(&file, "from-file").expect("the secret's file");
    f.write_config(&format!(
        "[secrets.s1]\nfile = \"{0}\"\n\n[secrets.s2]\nfile = \"{0}\"\n",
        file.display()
    ));
    // a: s1; b: s2, which the variable overrides; slack's tenant typed and its token s1.
    let saved = |row: usize| [select(0), select(row), select(0)];
    let mut answers = Vec::new();
    answers.extend(saved(0));
    answers.extend(saved(1));
    answers.extend([
        text("T0123"),
        select(0),
        select(0),
        select(0),
        select(0),
        select(0),
    ]);
    let (outcome, _, events) = f
        .run_asking(
            answers,
            Vec::new(),
            &[("PANDRA_SECRET_S2", "from-override")],
        )
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    assert_eq!(
        (pair_value(&f, "A"), pair_value(&f, "B")),
        ("from-file".to_owned(), "from-override".to_owned())
    );
}

#[tokio::test]
async fn a_name_settled_in_the_command_is_never_given_twice() {
    let script = |collision: Answer| {
        let typed = [select(0), select(1), text("")];
        let mut answers = Vec::new();
        answers.extend(typed.clone());
        answers.extend(typed);
        answers.extend([
            text("T0123"),
            select(0),
            select(0),
            select(0),
            select(0),
            collision,
        ]);
        answers
    };

    // The keychain holds both defaults: a takes a free name, which b may not take too.
    let mut f = Fixture::new(slack_server("1.0.0")).await;
    add_pair(&f);
    let security = install_keychain(&mut f, &["reviewer-pair-a", "reviewer-pair-b"]);
    let mut answers = script(text("foo"));
    answers.extend([text("foo"), text("")]);
    let (outcome, prompter, events) = f.run_asking(answers, vec!["va", "vb", TOKEN], &[]).await;

    assert_eq!(outcome.result.outcome, Outcome::Completed, "{:?}", events.0);
    let asked = messages(&prompter);
    assert_eq!(
        asked[asked.len() - 3..],
        [
            "The keychain already holds pandra/reviewer-pair-a\na: Secret name",
            "The keychain already holds pandra/reviewer-pair-b\nb: Secret name",
            "The keychain already holds pandra/reviewer-pair-b\nanother input of this command uses secret foo\nb: Secret name",
        ]
    );
    let added: Vec<String> = security
        .calls()
        .into_iter()
        .filter(|call| call.argv.get(1).map(String::as_str) == Some("-i"))
        .map(|call| call.stdin.split('"').nth(3).unwrap_or_default().to_owned())
        .collect();
    assert_eq!(added, ["foo", "reviewer-pair-b-2"]);

    // b took the name a's retry would default to, for a typed value or a saved source: a's retry
    // defaults past it.
    let typed = [select(0), select(1), text("reviewer-pair-a-2")];
    let source = [
        select(1),
        select(3),
        text("printf b"),
        select(1),
        text("reviewer-pair-a-2"),
    ];
    for (row, b, hidden) in [
        ("typed", &typed[..], vec!["va", "vb", TOKEN]),
        ("a source", &source[..], vec!["va", TOKEN]),
    ] {
        let mut f = Fixture::new(slack_server("1.0.0")).await;
        add_pair(&f);
        let _security = install_keychain(&mut f, &["reviewer-pair-a"]);
        let mut answers = vec![select(0), select(1), text("")];
        answers.extend(b.iter().cloned());
        answers.extend([
            text("T0123"),
            select(0),
            select(0),
            select(0),
            select(0),
            text(""),
        ]);
        let (outcome, prompter, events) = f.run_asking(answers, hidden, &[]).await;

        assert_eq!(
            outcome.result.outcome,
            Outcome::Completed,
            "{row}: {:?}",
            events.0
        );
        let Some(Question::Text {
            message, default, ..
        }) = prompter.asked().last().cloned()
        else {
            panic!("{row}: a's name asked again");
        };
        assert_eq!(
            (message.as_str(), default.as_deref()),
            (
                "The keychain already holds pandra/reviewer-pair-a\na: Secret name",
                Some("reviewer-pair-a-3")
            ),
            "{row}"
        );
    }
}
