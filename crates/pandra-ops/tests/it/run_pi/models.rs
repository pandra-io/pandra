//! The model a Pi run asks for, as Pi reports it running.

use pandra_protocol::{ErrorCode, Outcome};
use pandra_test_support::Scenario;

use super::{ANSWER, after, fixture, request};

/// A model already written as `provider/id` with the run's provider, as a guild profile writes a
/// Pi model, reaches Pi as written, and Pi running it passes the check of the model.
#[tokio::test]
async fn a_model_written_with_its_provider_is_the_model_pi_runs() {
    let f = fixture(&Scenario::pi_answer_on(
        "openai-codex",
        "gpt-6.1-sol",
        ANSWER,
    ))
    .await;

    let outcome = f
        .run({
            let mut request = request("Review it.");
            request.provider = Some("openai-codex".to_owned());
            request.options.model = Some("openai-codex/gpt-6.1-sol".to_owned());
            request
        })
        .await;

    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    let [start] = f.conversations().try_into().expect("one conversation");
    assert_eq!(
        after(&start.argv, "--model"),
        Some("openai-codex/gpt-6.1-sol")
    );
}

/// A model named by its ID alone with the run's provider is that provider's: Pi running another
/// provider's model of the same ID fails the check of the model instead of answering.
#[tokio::test]
async fn another_provider_s_model_of_the_same_id_is_not_the_one_asked_for() {
    let f = fixture(&Scenario::pi_answer_on("openai", "gpt-6.1-sol", ANSWER)).await;

    let outcome = f
        .run({
            let mut request = request("Review it.");
            request.provider = Some("openai-codex".to_owned());
            request.options.model = Some("gpt-6.1-sol".to_owned());
            request
        })
        .await;

    assert_eq!(outcome.result.outcome, Outcome::Failed, "{:?}", f.errors());
    let error = f.errors().pop().expect("an error");
    assert_eq!(error.code, ErrorCode::HarnessModelNotFound, "{error:?}");
    assert!(
        error.message.contains("openai-codex/gpt-6.1-sol"),
        "{}",
        error.message
    );
}
