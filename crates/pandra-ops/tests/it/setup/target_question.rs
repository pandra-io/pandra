//! The target question at the end of `pandra config setup AGENT`: the targets listed, the one
//! the agent uses selected, and the one chosen written.

use std::sync::Arc;

use pandra_ops::{Answer, Question, config_setup};
use pandra_protocol::{ErrorCode, SetupTarget, ValueOriginKind};

use super::{SAVED, TWO_TARGETS, VARIABLE, select, text};
use crate::scripted_prompter::ScriptedPrompter;
use crate::setup_common::Fixture;

/// The rows and the starting row of the select question `question`.
fn rows_and_start(question: &Question) -> (Vec<String>, Vec<usize>) {
    match question {
        Question::Select {
            choices, checked, ..
        } => (
            choices
                .iter()
                .map(|choice| choice.cells.join(" "))
                .collect(),
            checked.clone(),
        ),
        other => panic!("a choice: {other:?}"),
    }
}

#[tokio::test]
async fn setup_asks_the_target_last_and_writes_the_one_chosen() {
    let fixture = Fixture::new(VARIABLE).await;
    fixture.configure(&format!("{SAVED}{TWO_TARGETS}"));
    // Skip the server, keep the variable, choose target b.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(2), text(""), select(2)],
        Vec::new(),
    ));

    let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let asked = prompter.asked();
    let Question::Select { message, kept, .. } = &asked[2] else {
        panic!("the target is asked last: {asked:?}");
    };
    assert_eq!(message, "Which target runs notifier?");
    // `+ New target`, the last row, leads to more questions.
    assert_eq!(*kept, 1);
    assert_eq!(
        rows_and_start(&asked[2]),
        (
            vec![
                "Use the default (a)".to_owned(),
                "a: claude-code".to_owned(),
                "b: codex, gpt-6.1-sol".to_owned(),
                "+ New target".to_owned(),
            ],
            vec![0],
        )
    );
    assert_eq!(document.servers_skipped, ["slack"]);
    assert_eq!(
        document.target,
        Some(SetupTarget {
            name: "b".to_owned(),
            origin: ValueOriginKind::Agent,
        })
    );
    assert!(document.next_steps.is_empty(), "{:?}", document.next_steps);
    let text = fixture.text();
    assert!(
        text.ends_with("[agents.\"notifier\"]\ntarget = \"b\"\n"),
        "{text}"
    );
}

// The agent's own target is selected at the start even when it names the default, and choosing
// the default removes it rather than copying the default's name.
#[tokio::test]
async fn choosing_the_default_removes_the_agents_own_target() {
    let fixture = Fixture::new("").await;
    fixture.configure(&format!(
        "{SAVED}{TWO_TARGETS}\n[agents.\"notifier\"]\ntarget = \"a\"\n"
    ));
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(2), select(0)],
        Vec::new(),
    ));

    let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    assert_eq!(rows_and_start(&prompter.asked()[1]).1, [1]);
    assert_eq!(
        document.target,
        Some(SetupTarget {
            name: "a".to_owned(),
            origin: ValueOriginKind::Defaults,
        })
    );
    assert_eq!(fixture.text(), format!("{SAVED}{TWO_TARGETS}"));
}

#[tokio::test]
async fn cancelling_the_target_question_writes_nothing() {
    let fixture = Fixture::new(VARIABLE).await;
    let configuration = format!("{SAVED}{TWO_TARGETS}");
    fixture.configure(&configuration);
    // Use the saved configuration, allow it, set the variable, then cancel the target.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(0), Answer::Yes, text("alerts"), Answer::Cancelled],
        Vec::new(),
    ));

    let error = config_setup(
        &fixture.terminal(&prompter, &[("SLACK_TOKEN", "tok")]),
        "notifier".to_owned(),
    )
    .await
    .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted, "{error:?}");
    assert_eq!(prompter.asked().len(), 4);
    assert_eq!(fixture.text(), configuration);
}

// With one target the question is still asked, `+ New target` last, and choosing the target writes
// it as the agent's own; no steps follow.
#[tokio::test]
async fn the_target_question_is_asked_with_one_target() {
    let fixture = Fixture::new("").await;
    fixture.configure(&format!(
        "{SAVED}\n[targets.a]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"a\"\n"
    ));
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![select(2), select(1)],
        Vec::new(),
    ));

    let document = config_setup(&fixture.terminal(&prompter, &[]), "notifier".to_owned())
        .await
        .expect("set up");

    let asked = prompter.asked();
    assert_eq!(
        rows_and_start(&asked[1]),
        (
            vec![
                "Use the default (a)".to_owned(),
                "a: claude-code".to_owned(),
                "+ New target".to_owned(),
            ],
            vec![0],
        )
    );
    assert_eq!(
        document.target,
        Some(SetupTarget {
            name: "a".to_owned(),
            origin: ValueOriginKind::Agent,
        })
    );
    assert!(document.next_steps.is_empty(), "{:?}", document.next_steps);
}
