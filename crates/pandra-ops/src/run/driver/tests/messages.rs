//! Messages sent to the run while its prompt's turns run, through the owner's control socket to
//! the fake harness: one turn when the agent reads the message, another when it does not, the
//! order of the prompt and the messages, one message at a time, the commitment at the start of
//! the write, and what a failed or stopped turn leaves.

use pandra_test_support::claude_steps::{
    assistant_text, expect_message, init, lifecycle, named_result,
};
use pandra_test_support::{MESSAGE_ACK, Steer};

use super::*;
use crate::ControlClient;
use crate::ControlError;
use crate::run::children::Children;
use crate::run::message::PENDING_MESSAGES;

mod turns;
mod wait;

/// The fake harness's acknowledgement of a second message.
const SECOND_ACK: &str = "second.ack";

/// A ready controller whose turns take the run's messages; `commands` are the commands the
/// harness would read in a message.
async fn steering(f: &mut Fixture, commands: &[&str]) -> Controller {
    let mut controller = f.ready(limits()).await;
    controller.commands = commands
        .iter()
        .map(|command| (*command).to_owned())
        .collect();
    take_messages(f, &mut controller);
    controller
}

/// Gives the run's inbox to `controller`, which refuses a message the harness would read as one
/// of its commands, and returns the run's detached children.
pub(super) fn take_messages(f: &mut Fixture, controller: &mut Controller) -> Arc<Children> {
    let inbox = f.run.take_inbox().expect("a headless run has an inbox");
    let children = Arc::clone(inbox.children());
    controller.set_inbox(inbox, LiteralPrompts::RefuseListedCommands);
    children
}

/// Where messages to the fixture's run go: its owner's socket.
#[derive(Clone)]
struct Sender {
    socket: PathBuf,
    run: RunId,
}

impl Sender {
    fn of(f: &Fixture) -> Self {
        Self {
            socket: f.owner.socket_path().to_owned(),
            run: *f.run.id(),
        }
    }

    /// Sends `text` from `from_run`, on a task of its own.
    fn send(
        &self,
        text: &str,
        from_run: Option<RunId>,
    ) -> tokio::task::JoinHandle<Result<(), ControlError>> {
        let Sender { socket, run } = self.clone();
        let text = text.to_owned();
        tokio::spawn(async move {
            let mut client = ControlClient::connect(&socket).await.expect("connect");
            client.send(&run, &text, from_run).await
        })
    }
}

/// The permits of the fixture's run, one for each message that waits in it.
fn permits(f: &Fixture) -> Arc<tokio::sync::Semaphore> {
    Arc::clone(&f.run.control().messages().expect("a headless run").permits)
}

/// Waits until `count` messages took a place among the run's pending messages.
async fn pending(permits: &tokio::sync::Semaphore, count: usize) {
    bounded(async {
        while PENDING_MESSAGES - permits.available_permits() < count {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
}

/// The texts of the user lines the fake harness read, in order, and whether each was synthetic.
pub(super) fn user_lines(harness: &HarnessFixture) -> Vec<(String, bool)> {
    let invocations = harness.invocations();
    invocations[0]
        .stdin
        .iter()
        .filter_map(|line| {
            let line: Value = serde_json::from_str(line).expect("JSON lines");
            (line["type"] == "user").then(|| {
                let text = line["message"]["content"].as_str().unwrap_or_default();
                (text.to_owned(), line["isSynthetic"] == true)
            })
        })
        .collect()
}

fn texts(lines: &[(String, bool)]) -> Vec<&str> {
    lines.iter().map(|(text, _)| text.as_str()).collect()
}

#[tokio::test]
async fn a_message_read_in_the_turn_gives_one_turn() {
    let (mut f, harness) = Fixture::new(&Scenario::reading_message()).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("sent")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "{sent:?}");
    let turn = turn.expect("the turn completed");
    assert_eq!(turn.answer.as_deref(), Some("Read both."));
    assert_eq!(
        texts(&user_lines(&harness)),
        ["Review the diff.", "Use v2."],
        "the message as sent, after the prompt"
    );
}

#[tokio::test]
async fn a_message_sent_before_the_prompt_follows_it() {
    let (mut f, harness) = Fixture::new(&Scenario::reading_message()).await;
    let mut controller = steering(&mut f, &[]).await;
    let sent = Sender::of(&f).send("Use v2.", None);
    pending(&permits(&f), 1).await;
    let turn = bounded(f.submit(&mut controller)).await;
    assert_eq!(
        turn.expect("completed").answer.as_deref(),
        Some("Read both.")
    );
    assert!(bounded(sent).await.expect("sent").is_ok());
    assert_eq!(
        texts(&user_lines(&harness)),
        ["Review the diff.", "Use v2."]
    );
}

#[tokio::test]
async fn a_message_waiting_as_the_turn_ends_gets_a_turn_of_its_own() {
    let scenario = Scenario::claude_taking([
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("message", None),
        lifecycle("${message}", "queued"),
        lifecycle("${message}", "started"),
        init(),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(named_result("Second.", &["${message}"])),
    ]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sent = Sender::of(&f).send("Use v2.", None);
    pending(&permits(&f), 1).await;
    let turn = bounded(f.submit(&mut controller)).await;
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Second."));
    assert!(bounded(sent).await.expect("sent").is_ok());
}

#[tokio::test]
async fn a_second_message_waits_until_the_harness_answers_the_first() {
    // The harness answers nothing until it read both: a run that writes the second only once
    // the first is answered never gets there.
    let scenario = Scenario::claude_taking([
        expect_message("first", Some(MESSAGE_ACK)),
        Step::Expect {
            pattern: json!({"type": "user"}),
            bind: BTreeMap::new(),
            ack: Some(SECOND_ACK.to_owned()),
        },
        lifecycle("${first}", "queued"),
    ]);
    // The first message must be taken over within the wait, so it has a second; the second
    // is never taken over.
    let waits = MessageWaits {
        send: Duration::from_secs(1),
        answer: LIMIT,
    };
    let (mut f, harness) = Fixture::start(
        &scenario,
        Start {
            waits,
            ..Start::default()
        },
    )
    .await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let hard = f.hard.clone();
    let messages = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let first = sender.send("first", None);
        acknowledged(harness.path_dir().join(MESSAGE_ACK)).await;
        let second = sender.send("second", None).await.expect("answered");
        hard.cancel();
        (first.await.expect("answered"), second)
    };
    let (_, (first, second)) =
        bounded(async { tokio::join!(f.submit(&mut controller), messages) }).await;
    assert!(
        matches!(second, Err(ControlError::NotTaken)),
        "the second waited: {second:?}"
    );
    assert!(
        matches!(first, Err(ControlError::Unconfirmed)),
        "the first was written: {first:?}"
    );
    assert!(!harness.path_dir().join(SECOND_ACK).exists());
}

#[tokio::test]
async fn a_write_the_harness_stops_reading_is_unconfirmed() {
    // The harness reads the prompt and nothing more, and the message is longer than a pipe
    // holds: the write stalls after part of it reached the harness.
    let scenario = Scenario::claude_taking([Step::WaitSignal, Step::Exit(0)]);
    let waits = MessageWaits {
        send: Duration::from_secs(2),
        answer: SHORT,
    };
    let (mut f, harness) = Fixture::start(
        &scenario,
        Start {
            waits,
            ..Start::default()
        },
    )
    .await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let (stop, hard) = (f.cancel.clone(), f.hard.clone());
    let message = "a".repeat(100 * 1024);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let sent = sender.send(&message, None).await.expect("answered");
        stop.cancel();
        hard.cancel();
        sent
    };
    let (_, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(
        matches!(sent, Err(ControlError::Unconfirmed)),
        "the write began, so the message cannot be withdrawn: {sent:?}"
    );
}

/// Waits until the run reported the agent's message `text`: the driver reports it only after it
/// handled every line the harness wrote before it.
pub(super) async fn reported(events: &Recorded, text: &str) {
    let seen = || {
        events.0.lock().expect("not poisoned").iter().any(|event| {
            matches!(event, Event::Activity(ConversationUpdate::AgentMessage { text: said }) if said == text)
        })
    };
    bounded(async {
        while !seen() {
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
}

/// The harness's question whose answer the driver writes at once.
fn permission_ask() -> Step {
    Step::Emit(json!({
        "type": "control_request",
        "request_id": "perm-1",
        "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}},
    }))
}

#[tokio::test]
async fn a_message_after_the_input_closed_is_not_taken_and_the_turn_ends() {
    // The harness closes its input and asks twice, so the answers' writes fail before it reports
    // `Asked.`; the message comes after, and the harness stays until the turn's end is read.
    let scenario = Scenario::claude_taking([
        Step::CloseStdin,
        permission_ask(),
        permission_ask(),
        Step::Emit(assistant_text("Asked.")),
        Step::WaitFile("release".to_owned()),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let (sender, held, events) = (Sender::of(&f), permits(&f), Arc::clone(&f.events));
    let sent = async {
        reported(&events, "Asked.").await;
        let sent = sender.send("Use v2.", None);
        pending(&held, 1).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        sent.await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Done."));
    assert!(
        matches!(sent, Err(ControlError::RunNotFound)),
        "never written, the run ended without it: {sent:?}"
    );
}

#[tokio::test]
async fn a_message_whose_write_fails_is_unconfirmed_and_the_turn_ends() {
    // The harness closes its input before it reports `Closed.`, so the message's write fails.
    let scenario = Scenario::claude_taking([
        Step::CloseStdin,
        Step::Emit(assistant_text("Closed.")),
        Step::WaitFile("release".to_owned()),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ]);
    let waits = MessageWaits {
        send: LIMIT,
        answer: SHORT,
    };
    let (mut f, harness) = Fixture::start(
        &scenario,
        Start {
            waits,
            ..Start::default()
        },
    )
    .await;
    let mut controller = steering(&mut f, &[]).await;
    let (sender, events) = (Sender::of(&f), Arc::clone(&f.events));
    let sent = async {
        reported(&events, "Closed.").await;
        let sent = sender.send("Use v2.", None).await.expect("answered");
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        sent
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Done."));
    assert!(
        matches!(sent, Err(ControlError::Unconfirmed)),
        "the write began: {sent:?}"
    );
}

#[tokio::test]
async fn a_message_the_harness_reads_as_a_command_is_refused_and_the_run_goes_on() {
    let scenario = Scenario::claude_taking([
        expect_message("message", None),
        lifecycle("${message}", "queued"),
        lifecycle("${message}", "started"),
        Step::Emit(assistant_text("Done.")),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &["mcp"]).await;
    let sender = Sender::of(&f);
    let other = allocate_run_id().expect("a run ID");
    let messages = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let command = sender.send("/mcp list", None).await.expect("answered");
        // Marked, the text no longer starts with the command.
        let marked = sender
            .send("/mcp list", Some(other))
            .await
            .expect("answered");
        (command, marked)
    };
    let (turn, (command, marked)) =
        bounded(async { tokio::join!(f.submit(&mut controller), messages) }).await;
    assert!(
        matches!(&command, Err(ControlError::PromptIsCommand(text)) if text.contains("/mcp")),
        "{command:?}"
    );
    assert!(marked.is_ok(), "{marked:?}");
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Done."));
    let lines = user_lines(&harness);
    assert_eq!(
        lines[1],
        (
            format!(
                "[Pandra] This message was sent by the agent of run {other}, not by the user.\n\n/mcp list"
            ),
            true
        ),
        "only the marked message reached the harness, as another agent's: {lines:?}"
    );
    assert_eq!(lines.len(), 2, "{lines:?}");
}

#[tokio::test]
async fn a_failed_turn_ends_the_run_and_stops_the_harness_before_a_message_turn() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "the model failed",
            "user_message_uuid": "${prompt}",
            "user_message_uuids": ["${prompt}"],
        })),
        // A harness given the close grace would start the message's turn here.
        lifecycle("${message}", "started"),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert_eq!(turn.expect("a failed turn").outcome, Outcome::Failed);
    assert_eq!(controller.unread(), 1, "the accepted message was not read");
    let end = bounded(controller.close(&f.cx)).await.expect("closed");
    assert!(
        end.exit.signalled_by_pandra,
        "stopped at once, not left to exit: {:?}",
        end.exit
    );
}

#[tokio::test]
async fn calls_left_when_the_turn_fails_are_dropped_and_only_accepted_ones_count() {
    // The first message is written and never answered; the second waits behind it.
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "result": "the model failed",
            "user_message_uuid": "${prompt}",
            "user_message_uuids": ["${prompt}"],
        })),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let first = sender.send("first", None);
    pending(&permits(&f), 1).await;
    let second = sender.send("second", None);
    pending(&permits(&f), 2).await;
    let turn = bounded(f.submit(&mut controller)).await;
    assert_eq!(turn.expect("a failed turn").outcome, Outcome::Failed);
    // Answered before the harness is closed.
    let second = bounded(second).await.expect("answered");
    assert!(
        matches!(second, Err(ControlError::RunNotFound)),
        "never written: {second:?}"
    );
    let first = bounded(first).await.expect("answered");
    assert!(
        matches!(first, Err(ControlError::Unconfirmed)),
        "written, never answered: {first:?}"
    );
    assert_eq!(controller.unread(), 0, "the harness accepted none");
    assert_eq!(texts(&user_lines(&harness)), ["Review the diff.", "first"]);
}

#[tokio::test]
async fn a_stop_while_a_message_waits_unread_counts_it() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::WaitSignal,
        Step::Exit(1),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            interrupt_grace: SHORT,
            ..limits()
        })
        .await;
    take_messages(&mut f, &mut controller);
    let sender = Sender::of(&f);
    let stop = f.cancel.clone();
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let sent = sender.send("Use v2.", None).await.expect("answered");
        stop.cancel();
        sent
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "{sent:?}");
    assert!(turn.is_err(), "the run was stopped");
    assert_eq!(controller.unread(), 1);
}

#[tokio::test]
async fn a_withdrawn_call_left_at_the_turn_end_ends_the_run_with_that_turn() {
    let scenario = Scenario::claude_taking([
        Step::Emit(assistant_text("Done.")),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ]);
    let waits = MessageWaits {
        send: SHORT,
        answer: LIMIT,
    };
    let (mut f, harness) = Fixture::start(
        &scenario,
        Start {
            waits,
            ..Start::default()
        },
    )
    .await;
    let mut controller = steering(&mut f, &[]).await;
    let sent = bounded(Sender::of(&f).send("late", None))
        .await
        .expect("answered");
    assert!(matches!(sent, Err(ControlError::NotTaken)), "{sent:?}");
    let turn = bounded(f.submit(&mut controller)).await;
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Done."));
    assert_eq!(texts(&user_lines(&harness)), ["Review the diff."]);
}

/// Launches the fake harness as Codex's app server, for the fixture's new session, and waits for
/// its readiness report.
async fn codex_ready(f: &mut Fixture) -> Controller {
    let home = f.root.join("harness-home");
    let home = home.to_str().expect("UTF-8");
    let spec = f.spec_with_env(&["-p"], &[("CODEX_HOME", home)]);
    let process = launch(&spec).expect("launched");
    let codec = Box::new(pandra_harness_codex::CodexCodec::new(
        pandra_harness_codex::CodecStart::new(
            pandra_harness::ConversationStart::New { session: f.session },
            PermissionMode::Auto,
        ),
    ));
    let (mut controller, _) = bounded(Controller::open(&f.cx, &f.run, process, codec, limits()))
        .await
        .expect("ready");
    take_messages(f, &mut controller);
    controller
}

#[tokio::test]
async fn a_failed_turn_start_for_a_message_codex_refused_keeps_the_answer() {
    // Codex refuses the steer as too late and completes the turn, before or after the refusal,
    // with its input closed, so the `turn/start` that would carry the message cannot be written.
    for steer in [
        Steer::TooLateWithTheInputClosed,
        Steer::TooLateAfterTheTurnWithTheInputClosed,
    ] {
        let (mut f, harness) = Fixture::new(&Scenario::codex_message(steer)).await;
        let mut controller = codex_ready(&mut f).await;
        let sender = Sender::of(&f);
        let sent = async {
            acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
            sender.send("Use v2.", None).await.expect("answered")
        };
        let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
        let turn = turn.unwrap_or_else(|error| panic!("{steer:?} did not complete: {error:?}"));
        assert_eq!(turn.answer.as_deref(), Some("Done."), "{steer:?}");
        assert!(
            matches!(sent, Err(ControlError::Unconfirmed)),
            "{steer:?}: Codex read the steer but never got the turn: {sent:?}"
        );
    }
}

/// Launches the fake harness as Pi in RPC mode, for the fixture's new session, and waits for its
/// readiness report.
pub(super) async fn pi_ready(f: &mut Fixture) -> Controller {
    let session_file = f
        .root
        .join(format!("{}.jsonl", f.session.as_uuid()))
        .to_str()
        .expect("UTF-8")
        .to_owned();
    let spec = f.spec_with(&["-p", "--mode", "rpc", "--session", session_file.as_str()]);
    let process = launch(&spec).expect("launched");
    let codec = Box::new(pandra_harness_pi::PiCodec::new(
        pandra_harness_pi::CodecStart::new(pandra_harness::ConversationStart::New {
            session: f.session,
        }),
    ));
    let (mut controller, _) = bounded(Controller::open(&f.cx, &f.run, process, codec, limits()))
        .await
        .expect("ready");
    take_messages(f, &mut controller);
    controller
}

/// The messages the fake Pi read, as the `message` of each prompt sent with a streaming
/// behavior.
fn steered(harness: &HarnessFixture) -> Vec<String> {
    harness.invocations()[0]
        .stdin
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["streamingBehavior"] == "steer")
        .map(|line| line["message"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn a_message_pi_leaves_queued_ends_the_run_and_keeps_the_next_unwritten() {
    let (mut f, harness) = Fixture::new(&Scenario::pi_message(
        pandra_test_support::Queued::LeftAtSettle,
    ))
    .await;
    let mut controller = pi_ready(&mut f).await;
    let sender = Sender::of(&f);
    let held = permits(&f);
    let messages = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let first = sender.send("Use v2.", None).await.expect("answered");
        let second = sender.send("And v3.", None);
        // The second waits behind the first, which stays in Pi's queue.
        pending(&held, 2).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        (first, second.await.expect("answered"))
    };
    let (turn, (first, second)) =
        bounded(async { tokio::join!(f.submit(&mut controller), messages) }).await;
    assert!(first.is_ok(), "Pi queued it: {first:?}");
    assert!(
        matches!(second, Err(ControlError::RunNotFound)),
        "never written, also after Pi settled: {second:?}"
    );
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Settled."));
    assert_eq!(controller.unread(), 1, "the first stayed in Pi's queue");
    assert_eq!(
        steered(&harness),
        ["Use v2."],
        "nothing written after the first"
    );
}

#[tokio::test]
async fn a_pi_message_waits_until_pi_started_the_prompt_s_run() {
    let waits = MessageWaits {
        send: SHORT,
        answer: LIMIT,
    };
    let (mut f, harness) = Fixture::start(
        &Scenario::pi_prompt_held(),
        Start {
            waits,
            ..Start::default()
        },
    )
    .await;
    let mut controller = pi_ready(&mut f).await;
    let sender = Sender::of(&f);
    let hard = f.hard.clone();
    let messages = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let sent = sender.send("Use v2.", None).await.expect("answered");
        fs::write(harness.path_dir().join("started"), "").expect("let Pi start");
        hard.cancel();
        sent
    };
    let (_, sent) = bounded(async { tokio::join!(f.submit(&mut controller), messages) }).await;
    assert!(
        matches!(sent, Err(ControlError::NotTaken)),
        "a message could start a turn before the prompt's: {sent:?}"
    );
    assert!(steered(&harness).is_empty(), "{:?}", steered(&harness));
}

#[tokio::test]
async fn a_refusal_after_the_last_turn_ends_the_run_with_that_turn() {
    let (mut f, harness) = Fixture::new(&Scenario::pi_message_refused_after_settle()).await;
    let mut controller = pi_ready(&mut f).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(
        matches!(&sent, Err(ControlError::HarnessRefused(reason)) if reason == "Pi is compacting"),
        "{sent:?}"
    );
    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Settled."));
}

#[tokio::test]
async fn a_harness_that_stops_writing_with_a_message_held_is_stopped_at_once() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::CloseStdout,
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender.send("Use v2.", None).await.expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "accepted: {sent:?}");
    assert!(turn.is_err(), "the harness's output ended");
    assert_eq!(controller.unread(), 1);
    let end = bounded(controller.close(&f.cx)).await.expect("closed");
    assert!(
        end.exit.signalled_by_pandra,
        "stopped at once, not given the close grace: {:?}",
        end.exit
    );
}

#[tokio::test]
async fn a_message_the_harness_holds_unread_keeps_its_place() {
    let scenario = Scenario::claude_taking([
        expect_message("message", Some(MESSAGE_ACK)),
        lifecycle("${message}", "queued"),
        Step::WaitSignal,
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let held = permits(&f);
    let hard = f.hard.clone();
    let checked = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let sent = sender.send("Use v2.", None).await.expect("answered");
        // Accepted and not read: it still counts among the run's waiting messages.
        let free = held.available_permits();
        hard.cancel();
        (sent, free)
    };
    let (_, (sent, free)) =
        bounded(async { tokio::join!(f.submit(&mut controller), checked) }).await;
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(free, 15, "the accepted message holds one of the 16 places");
}

#[tokio::test]
async fn a_message_from_the_parent_run_is_the_user_s() {
    let parent = allocate_run_id().expect("a run ID");
    let (mut f, harness) = Fixture::start(
        &Scenario::reading_message(),
        Start {
            parent_run: Some(parent),
            ..Start::default()
        },
    )
    .await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let sent = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        sender
            .send("Use v2.", Some(parent))
            .await
            .expect("answered")
    };
    let (turn, sent) = bounded(async { tokio::join!(f.submit(&mut controller), sent) }).await;
    assert!(sent.is_ok(), "{sent:?}");
    turn.expect("completed");
    assert_eq!(
        user_lines(&harness)[1],
        ("Use v2.".to_owned(), false),
        "unmarked and not synthetic"
    );
}

#[tokio::test]
async fn a_failed_turn_of_the_harness_s_own_that_read_a_message_writes_no_next_one() {
    // The prompt's turn ends with the first message unread; Claude Code's own turn reads it and
    // fails in one result, while the second waits behind the first.
    let scenario = Scenario::claude_taking([
        expect_message("first", Some(MESSAGE_ACK)),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        init(),
        Step::Emit(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "num_turns": 1,
            "origin": {"kind": "task-notification"},
            "user_message_uuid": "${first}",
            "user_message_uuids": ["${first}"],
        })),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let sender = Sender::of(&f);
    let first = sender.send("first", None);
    pending(&permits(&f), 1).await;
    let second = sender.send("second", None);
    pending(&permits(&f), 2).await;

    let turn = bounded(f.submit(&mut controller)).await;

    assert_eq!(turn.expect("a failed turn").outcome, Outcome::Failed);
    assert!(bounded(first).await.expect("answered").is_ok(), "read");
    let second = bounded(second).await.expect("answered");
    assert!(
        matches!(second, Err(ControlError::RunNotFound)),
        "never written: {second:?}"
    );
    assert_eq!(texts(&user_lines(&harness)), ["Review the diff.", "first"]);
}

#[tokio::test]
async fn a_turn_of_the_harness_s_own_that_read_the_last_message_is_the_last_turn() {
    // Claude Code's own turn reads the message and completes in one result: nothing is left to
    // wait for, so the turns end with that turn, the one that read the message.
    let scenario = Scenario::claude_taking([
        expect_message("first", Some(MESSAGE_ACK)),
        Step::Emit(assistant_text("First.")),
        Step::Emit(named_result("First.", &["${prompt}"])),
        init(),
        Step::Emit(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "Noted.",
            "num_turns": 1,
            "origin": {"kind": "task-notification"},
            "user_message_uuid": "${first}",
            "user_message_uuids": ["${first}"],
            "usage": {"input_tokens": 10, "output_tokens": 5},
        })),
    ]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = steering(&mut f, &[]).await;
    let first = Sender::of(&f).send("first", None);
    pending(&permits(&f), 1).await;

    let turn = bounded(f.submit(&mut controller)).await;

    let turn = turn.expect("the turns ended");
    assert_eq!(
        (turn.outcome, turn.answer.as_deref()),
        (Outcome::Completed, Some("Noted."))
    );
    assert_eq!(
        (turn.usage.input_tokens, turn.usage.output_tokens),
        (Some(20), Some(10)),
        "both turns' usage"
    );
    assert!(bounded(first).await.expect("answered").is_ok(), "read");
}
