//! Which submission's turn a turn end is when the harness does not name it, and a message still
//! waiting when the last turn completes.

use super::*;

/// A completed turn's `result` that answers `text` and names no prompt, as a Claude Code that
/// does not say whose turn it ended writes it.
fn unnamed_result(text: &str) -> Value {
    let mut result = named_result(text, &[]);
    let fields = result.as_object_mut().expect("an object");
    fields.remove("user_message_uuid");
    fields.remove("user_message_uuids");
    result
}

#[tokio::test]
async fn an_unnamed_turn_after_the_prompt_s_ends_the_message_s_turn() {
    // No `system/init` before the second turn: after one, a turn the message did not start is
    // Claude Code's own.
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(unnamed_result("Second.")),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Second."));
}

#[tokio::test]
async fn an_unnamed_failed_turn_is_the_prompt_s_and_leaves_the_message_unread() {
    let mut scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "the model failed",
        })),
    ]);
    // Without its `started`, the prompt's turn is not the active one: the result ends the
    // oldest submission's turn without naming it.
    scenario
        .steps
        .retain(|step| *step != lifecycle("${prompt}", "started"));
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert_eq!(turn.expect("a turn ended").outcome, Outcome::Failed);
    assert_eq!(controller.unread(), 1, "the message's turn never ran");
}

#[tokio::test]
async fn a_message_waiting_when_the_last_turn_completes_gets_a_turn_of_its_own() {
    // The second message waits until the harness answers the first, which it does only in the
    // result that ends the prompt's turn.
    let scenario = Scenario::claude_taking([
        expect_message("first", Some(MESSAGE_ACK)),
        Step::WaitFile("release".to_owned()),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}", "${first}"])),
        expect_message("second", None),
        lifecycle("${second}", "queued"),
        lifecycle("${second}", "started"),
        init(),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(named_result("Second.", &["${second}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let held = permits(&f);
    let messages = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let first = sender.send("first", None);
        acknowledged(harness.path_dir().join(MESSAGE_ACK)).await;
        let second = sender.send("second", None);
        pending(&held, 2).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        (
            first.await.expect("answered"),
            second.await.expect("answered"),
        )
    };
    let (turn, (first, second)) =
        bounded(async { tokio::join!(f.submit(&mut controller), messages) }).await;
    assert!(first.is_ok(), "read in the prompt's turn: {first:?}");
    assert!(second.is_ok(), "{second:?}");
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Second."));
}
