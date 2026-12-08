//! The approval question as an operation: the run's own text, and an approval bound to the
//! package the text describes.

use std::sync::Arc;

use pandra_ops::{Answer, Question, TrustRequest, agent_trust, approval_question};
use pandra_protocol::ErrorCode;

use crate::scripted_prompter::ScriptedPrompter;

use super::{bridge_versions, context, home, pull_in, run, serving, terminal};

#[tokio::test]
async fn the_question_is_the_runs() {
    let [first, second] = bridge_versions().await;
    let (registry, x) = serving(&first);
    let reference = format!("{x}:1.2.0");
    let (home, _harness) = home();
    pull_in(&home, &reference).await;
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: reference.clone(),
        },
    )
    .await
    .expect("approved");
    // A later revision whose server changed, so the question lists what changed too.
    registry
        .registry
        .put_package("acme/x", Some("1.2.0"), &second);
    pull_in(&home, &reference).await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    let (cx, _) = context(&home, terminal(), &[], Some(Arc::clone(&prompter)));
    run(&cx, &home, &reference).await;
    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one question: {asked:?}");
    };

    let question = approval_question(&cx, reference.clone())
        .await
        .expect("the question");

    let (shown, last) = message.rsplit_once('\n').expect("several lines");
    assert_eq!(last, "Approve this agent?");
    assert_eq!(question.message, shown);
    assert!(question.needed);
    assert_eq!(question.pinned, format!("{x}@{}", second.digest()));
}

#[tokio::test]
async fn trusting_the_pinned_reference_approves_only_what_was_shown() {
    let [first, second] = bridge_versions().await;
    let (registry, x) = serving(&first);
    let reference = format!("{x}:1.2.0");
    let (home, _harness) = home();
    pull_in(&home, &reference).await;
    let shown = approval_question(&home.context(), reference.clone())
        .await
        .expect("the question");
    // The tag moves to a revision with a changed server before the user answers.
    registry
        .registry
        .put_package("acme/x", Some("1.2.0"), &second);
    pull_in(&home, &reference).await;

    // The shown package left the store with the tag, so its pinned reference approves nothing,
    // and never the revision the tag names now.
    let error = agent_trust(
        &home.context(),
        TrustRequest {
            reference: shown.pinned,
        },
    )
    .await
    .expect_err("the shown package is gone");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    let now = approval_question(&home.context(), reference)
        .await
        .expect("the question");
    assert!(now.needed, "{}", now.message);
}
