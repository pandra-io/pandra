use pandra_protocol::{ErrorCode, FinalAnswer, Outcome};
use pandra_test_support::{TempDir, hermetic_env};
use serde_json::json;

use super::*;
use crate::testing::ContextBuilder;

#[test]
fn a_child_s_ending_quotes_its_answer_or_its_failure() {
    let temp = TempDir::new();
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");
    let text = |text: &str| FinalAnswer {
        text: Some(text.to_owned()),
        data: None,
    };
    let failure = || OpError::new(ErrorCode::HarnessFailed, "the harness failed");
    let rows = [
        (
            "an answer kept by a run that failed after it",
            Some(text("LGTM")),
            Some(failure()),
            (Outcome::Failed, Some("LGTM")),
        ),
        (
            "a structured answer, as compact JSON",
            Some(FinalAnswer {
                text: None,
                data: Some(json!({"word": "done"})),
            }),
            None,
            (Outcome::Completed, Some(r#"{"word":"done"}"#)),
        ),
        (
            "a failure without an answer, as its error's message",
            None,
            Some(failure()),
            (Outcome::Failed, Some("the harness failed")),
        ),
    ];
    for (name, answer, error, (outcome, quoted)) in rows {
        let mut report = Report::new();
        report.answer = answer;
        if let Some(error) = error {
            report.fail(error);
        }

        let ending = report.ending_for_parent(&cx);

        assert_eq!(
            (ending.outcome, ending.text.as_deref()),
            (outcome, quoted),
            "{name}"
        );
    }
}

/// The result counts the refusals of destinations past the egress's record, and the outcome lists
/// the record, without commands once the session was removed.
#[test]
fn the_result_counts_the_refusals_past_the_record() {
    use std::sync::Arc;

    use pandra_fs::{EnvVars, NetworkMode};
    use pandra_net::{Egress, Refusal, RefusalReason};
    use pandra_proxy::{ProxyPlan, StreamProxy};

    #[derive(Debug)]
    struct NoEvents;
    impl pandra_proxy::ProxyEvents for NoEvents {
        fn connection_failed(&self, _: pandra_proxy::ConnectionFailure) {}
    }

    let temp = TempDir::new();
    let cx = ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .build()
        .expect("HOME is set");
    let id = "abcdef0123456789abcdef0123456789".parse().expect("an ID");
    let session = pandra_state::testing::session_record(cx.dirs().data_dir(), id);
    let policy = pandra_http::NetPolicy::from_env(&EnvVars::default(), NetworkMode::Online)
        .expect("a policy");
    let proxy =
        StreamProxy::try_new(ProxyPlan::default(), &policy, Arc::new(NoEvents)).expect("a proxy");
    let egress = Arc::new(crate::run::vm::egress::RunEgress::new(
        &cx,
        (policy, Arc::new(proxy)),
        &session,
    ));
    for index in 0..1003 {
        egress.refused(&Refusal {
            host: format!("h{index}.test"),
            port: Some(443),
            reason: RefusalReason::NotAllowed,
        });
    }
    let mut report = Report::new();
    report.egress = Some(Arc::clone(&egress));
    report.session_removed = true;

    let outcome = report.conclude(&cx);

    assert_eq!(outcome.result.refused_beyond_limit, 3);
    assert_eq!(outcome.refused.len(), 1000);
    assert!(
        outcome
            .refused
            .iter()
            .all(|refused| refused.allow_command.is_none())
    );
}
