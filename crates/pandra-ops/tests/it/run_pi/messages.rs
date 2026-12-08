//! Messages sent to a Pi run during its turn, through the whole run: each queued in Pi's
//! steering queue and delivered. The codec's tests own when the next one is written.

use std::fs;

use pandra_protocol::IssueCode;
use pandra_test_support::{MESSAGE_ACK, PROMPT_ACK, Queued, Scenario};

use super::{fixture, request};
use crate::common::runs::{acknowledged, send_message};

#[tokio::test]
async fn messages_reach_pi_through_a_run() {
    let f = fixture(&Scenario::pi_message(Queued::Delivered)).await;
    let cx = f.context(&[]);
    let messages = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        let first = send_message(&cx, "Use v2.").await;
        acknowledged(f.harness(), MESSAGE_ACK).await;
        let second = tokio::spawn({
            let cx = f.context(&[]);
            async move { send_message(&cx, "And v3.").await }
        });
        fs::write(f.harness().path_dir().join("release"), "").expect("release Pi");
        (first, second.await.expect("answered"))
    };
    let (outcome, (first, second)) = tokio::join!(f.run(request("Review it.")), messages);
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
    assert_eq!(f.answer_texts(), ["Settled."]);
    let steered: Vec<String> = f.conversations()[0]
        .stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|line| line["streamingBehavior"] == "steer")
        .map(|line| line["message"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(steered, ["Use v2.", "And v3."]);
}

#[tokio::test]
async fn a_message_pi_leaves_queued_at_the_settle_is_reported_unread() {
    let f = fixture(&Scenario::pi_message(Queued::LeftAtSettle)).await;
    let cx = f.context(&[]);
    let message = async {
        acknowledged(f.harness(), PROMPT_ACK).await;
        let sent = send_message(&cx, "Use v2.").await;
        fs::write(f.harness().path_dir().join("release"), "").expect("release Pi");
        sent
    };
    let (outcome, sent) = tokio::join!(f.run_in(&cx, request("Review it.")), message);
    assert!(sent.is_ok(), "Pi queued it: {sent:?}");
    assert_eq!(outcome.exit_code(), 0, "{:?}", f.errors());
    let warnings: Vec<_> = f
        .warnings()
        .into_iter()
        .filter(|issue| issue.code == IssueCode::MessagesNotRead)
        .map(|issue| issue.message)
        .collect();
    assert_eq!(
        warnings,
        [
            "1 message(s) the harness took were not read: the harness left them queued when the turn ended; resume the session with them"
        ]
    );
}
