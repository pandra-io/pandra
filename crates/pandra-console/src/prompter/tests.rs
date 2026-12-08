use std::fs;
use std::sync::Arc;

use pandra_fs::CancelToken;
use pandra_ops::{Answer, Question, TargetSetRequest, config_target_set};
use pandra_protocol::{HarnessKind, LoginMethod};

use crate::jobs::{Arrival, Job, Jobs, ScreenId};
use crate::prompter::{ConsolePrompter, Prompt};
use crate::testing::{PATIENCE, Sandbox};
use crate::widgets::question::{Asked, Reply};

/// The answer to `question` that picks the row `label`, or types `label`, or, for an empty
/// `label`, takes a typed question's default.
fn answer(question: &Question, label: &str) -> Answer {
    match question {
        Question::Select { choices, .. } => {
            let row = choices
                .iter()
                .position(|choice| choice.cells.first().is_some_and(|cell| cell == label))
                .unwrap_or_else(|| panic!("no row {label}: {choices:?}"));
            Answer::Selected(vec![row])
        }
        Question::Text {
            default: Some(default),
            ..
        } if label.is_empty() => Answer::Text(default.clone()),
        Question::Text { .. } => Answer::Text(label.to_owned()),
        Question::Confirm { .. } => panic!("an unexpected question: {question:?}"),
    }
}

#[test]
fn an_operation_asks_through_the_console() {
    let sandbox = Sandbox::new();
    let config = sandbox.config("");
    let (prompter, prompts) = ConsolePrompter::new();
    let cx = sandbox.context().with_prompter(Arc::new(prompter));
    let mut jobs = Jobs::new(cx, CancelToken::new());
    let request = TargetSetRequest {
        name: "t".to_owned(),
        harness: Some(HarnessKind::ClaudeCode),
        login: Some(LoginMethod::ApiKey),
        ..TargetSetRequest::default()
    };
    let job = Job::new(move |cx| async move { config_target_set(&cx, request).await });
    assert!(jobs.mutate(ScreenId(1), job), "the change starts");

    // This thread answers, as the console's does, while the operation's thread waits.
    let mut answers = ["Give its source", "Environment variable", "TOK", ""].into_iter();
    while let Ok(prompt) = prompts.recv_timeout(PATIENCE) {
        let Prompt::Ask { asked, reply, .. } = prompt else {
            continue;
        };
        let Asked::Question(question) = asked else {
            panic!("a hidden value was asked");
        };
        let Some(label) = answers.next() else {
            panic!("one question too many: {question:?}");
        };
        reply
            .send(Reply::Answer(answer(&question, label)))
            .expect("the operation waits");
        if answers.len() == 0 {
            break;
        }
    }
    assert_eq!(answers.len(), 0, "every answer was asked for");
    let Some(Arrival::Result(finished)) = jobs.receive(PATIENCE) else {
        panic!("the change finished");
    };
    finished.output.expect("the target is written");
    assert_eq!(
        fs::read_to_string(&config).expect("read the configuration"),
        "[targets.t]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"t-api-key\" }\n\n[secrets.t-api-key]\nenv = \"TOK\"\n"
    );
}
