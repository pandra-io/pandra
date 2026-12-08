//! `pandra config secret set` without a source flag on a terminal: the question for the store.

use super::*;

/// A row of `secret_set_without_a_store_asks_for_it`.
struct AskRow<'a> {
    row: &'a str,
    /// What the fake keychain answers, or `None` for a context without a keychain.
    keychain: Option<ToolScenario>,
    answers: Vec<Answer>,
    hidden: &'a [&'a str],
    /// The rows of the first question.
    rows: &'a [&'a str],
    /// The table the file ends with, or `None` when the command is cancelled.
    table: Option<&'a str>,
    /// Whether the keychain is written.
    writes: bool,
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of five rows")]
fn secret_set_without_a_store_asks_for_it() {
    const FIND_TOK: &[&str] = &["find-generic-password", "-s", "pandra", "-a", "tok"];
    let not_found = || {
        ToolScenario::new([
            ToolAnswer::fail(FIND_TOK, KEYCHAIN_NOT_FOUND, 44),
            ToolAnswer::ok(&["-i"], ""),
        ])
    };
    let keychain_table = "[secrets.tok]\nkeychain = { service = \"pandra\", account = \"tok\" }\n";
    let env_table = "[secrets.tok]\nenv = \"TOK\"\n";
    let source_env = || vec![Answer::Selected(vec![4]), Answer::Text("TOK".to_owned())];
    let rows = [
        AskRow {
            row: "typed",
            keychain: Some(not_found()),
            answers: vec![Answer::Selected(vec![0])],
            hidden: &[CANARY],
            rows: &["Type or paste the value", "Give its source"],
            table: Some(keychain_table),
            writes: true,
        },
        AskRow {
            row: "source env",
            keychain: Some(not_found()),
            answers: [vec![Answer::Selected(vec![1])], source_env()].concat(),
            hidden: &[],
            rows: &["Type or paste the value", "Give its source"],
            table: Some(env_table),
            writes: false,
        },
        AskRow {
            row: "held",
            keychain: Some(ToolScenario::new([ToolAnswer::ok(FIND_TOK, "kept\n")])),
            answers: vec![Answer::Selected(vec![0])],
            hidden: &[],
            rows: &[
                "Use the value the OS keychain holds (pandra/tok)",
                "Give its source",
            ],
            table: Some(keychain_table),
            writes: false,
        },
        AskRow {
            row: "no keychain",
            keychain: None,
            answers: [vec![Answer::Selected(vec![0])], source_env()].concat(),
            hidden: &[],
            rows: &["Give its source"],
            table: Some(env_table),
            writes: false,
        },
        AskRow {
            row: "cancelled",
            keychain: Some(not_found()),
            answers: vec![Answer::Cancelled],
            hidden: &[],
            rows: &["Type or paste the value", "Give its source"],
            table: None,
            writes: false,
        },
    ];
    for AskRow {
        row,
        keychain,
        answers,
        hidden,
        rows,
        table,
        writes,
    } in rows
    {
        let inputs = Inputs::new(&ToolScenario::default());
        let setup = Setup::new(&inputs.config());
        let security = keychain.map(|scenario| security(&inputs, &scenario));
        let prompter = Arc::new(ScriptedPrompter::new(
            answers,
            hidden
                .iter()
                .map(|value| SecretValue::new((*value).to_owned()))
                .collect(),
        ));
        let path = inputs.bin().to_string_lossy().into_owned();
        let cx = setup
            .cx_with(
                &[("PATH", path.as_str())],
                ContextOptions {
                    interaction: Interaction::Terminal,
                    keychain_program: security.as_ref().map(|tool| tool.path.clone()),
                    ..ContextOptions::default()
                },
            )
            .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));
        let result = block_on(config_secret_set(
            &cx,
            SecretSetRequest {
                name: name("tok"),
                store: None,
                replace: Replace::No,
                input: SecretInput::Prompt,
            },
        ));
        let first_rows: Vec<String> = match prompter.asked().first() {
            Some(Question::Select { choices, .. }) => choices
                .iter()
                .map(|choice| choice.cells.join(" "))
                .collect(),
            other => panic!("{row}: not a list: {other:?}"),
        };
        assert_eq!(first_rows, rows, "{row}");
        assert_eq!(prompter.secret_messages().len(), hidden.len(), "{row}");
        if let Some(table) = table {
            result.unwrap_or_else(|error| panic!("{row}: {error:?}"));
            assert!(setup.text().ends_with(table), "{row}: {}", setup.text());
        } else {
            let error = result.expect_err("cancelled").to_error_object();
            assert_eq!(
                (error.code, error.message.as_str()),
                (ErrorCode::Interrupted, "no secret was registered"),
                "{row}"
            );
            assert_eq!(setup.text(), inputs.config(), "{row}");
        }
        let written: Vec<String> = security.as_ref().map_or_default(|tool| {
            tool.calls()
                .into_iter()
                .filter(|call| call.argv[1] == "-i")
                .map(|call| call.stdin)
                .collect()
        });
        let expected: Vec<String> = if writes {
            vec!["add-generic-password -s \"pandra\" -a \"tok\" -X 746f6b2d37663361\n".to_owned()]
        } else {
            vec![]
        };
        assert_eq!(written, expected, "{row}");
        assert_clean(&setup);
    }
}
