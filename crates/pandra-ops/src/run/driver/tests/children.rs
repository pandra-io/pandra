//! The outcomes of a run's detached children, through the owner's control socket to the fake
//! harness: one marked message while a turn runs, the text the parent cuts, the outcomes that
//! wait while a message is outstanding, and what a failed write or turn leaves.

use pandra_protocol::SessionName;
use pandra_test_support::claude_steps::{
    assistant_text, expect_message, init, lifecycle, named_result,
};
use pandra_test_support::{MESSAGE_ACK, background_tasks, local_agent};

use super::messages::{reported, take_messages, user_lines};
use super::*;
use crate::ControlClient;
use crate::ControlError;
use crate::run::background::wait_for_background;
use crate::run::children::ChildEnding;
use crate::run::report::Report;

/// The first line of every outcome message, and the blank line after it.
const HEADER: &str = "[Pandra] Detached runs that you started have ended. `pandra session wait SESSION` prints a run's whole answer.\n\n";

/// Where the children of the fixture's run reach it: its owner's socket.
#[derive(Clone)]
struct Parent {
    socket: PathBuf,
    run: RunId,
}

impl Parent {
    fn of(f: &Fixture) -> Self {
        Self {
            socket: f.owner.socket_path().to_owned(),
            run: *f.run.id(),
        }
    }
}

/// A child of the fixture's run, played over the owner's socket as a child's owner would.
struct Child {
    client: ControlClient,
    session: SessionId,
}

impl Child {
    /// A child that reserved a place and bound a session that has no record.
    async fn bound(parent: &Parent, name: Option<&str>) -> Self {
        let mut client = ControlClient::connect(&parent.socket)
            .await
            .expect("connect");
        let child = allocate_run_id().expect("a run ID");
        client.reserve(&parent.run, &child).await.expect("reserved");
        let session = allocate_session_id().expect("a session ID");
        let name: Option<SessionName> = name.map(|name| name.parse().expect("a name"));
        client.bind(&session, name.as_ref()).await.expect("bound");
        Self { client, session }
    }

    /// Reports that the child completed with `text`, and returns once the owner kept it.
    async fn completed(mut self, text: &str, text_bytes: u64) {
        let ending = ChildEnding {
            outcome: Outcome::Completed,
            exit_code: Some(0),
            text: Some(text.to_owned()),
            text_bytes,
        };
        self.client.keep_outcome(&ending).await.expect("kept");
    }
}

/// The outcome lines the harness read: the synthetic user lines after the prompt.
fn outcome_lines(harness: &HarnessFixture) -> Vec<String> {
    user_lines(harness)
        .into_iter()
        .filter(|(_, synthetic)| *synthetic)
        .map(|(text, _)| text)
        .collect()
}

#[tokio::test]
async fn an_outcome_during_a_turn_reaches_the_agent_as_one_marked_message() {
    let scenario = Scenario::claude_taking([
        expect_message("outcome", Some(MESSAGE_ACK)),
        lifecycle("${outcome}", "queued"),
        lifecycle("${outcome}", "started"),
        Step::Emit(assistant_text("Read.")),
        Step::Emit(named_result("Read.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let child = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let child = Child::bound(&parent, Some("rev")).await;
        let session = child.session;
        child.completed("LGTM", 4).await;
        session
    };

    let (turn, session) = bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Read."));
    assert_eq!(
        user_lines(&harness),
        [
            ("Review the diff.".to_owned(), false),
            (
                format!("{HEADER}- {session} (rev): completed, exit code 0\n  > LGTM"),
                true
            ),
        ]
    );
}

#[tokio::test]
async fn a_link_that_ends_after_its_bind_is_reported_interrupted() {
    let scenario = Scenario::claude_taking([
        expect_message("outcome", Some(MESSAGE_ACK)),
        lifecycle("${outcome}", "queued"),
        lifecycle("${outcome}", "started"),
        Step::Emit(named_result("Read.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let child = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let child = Child::bound(&parent, None).await;
        child.session
    };

    let (turn, session) = bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    turn.expect("completed");
    assert_eq!(
        outcome_lines(&harness),
        [format!("{HEADER}- {session}: interrupted, no exit code")]
    );
}

#[tokio::test]
async fn the_parent_cuts_the_text_a_link_sends() {
    let scenario = Scenario::claude_taking([
        expect_message("outcome", Some(MESSAGE_ACK)),
        lifecycle("${outcome}", "queued"),
        lifecycle("${outcome}", "started"),
        Step::Emit(named_result("Read.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let long = "a".repeat(3000);
    let child = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let child = Child::bound(&parent, None).await;
        let session = child.session;
        // A child that understates its text's length.
        child.completed(&long, 10).await;
        session
    };

    let (turn, session) = bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    turn.expect("completed");
    let quoted = "a".repeat(2000);
    assert_eq!(
        outcome_lines(&harness),
        [format!(
            "{HEADER}- {session}: completed, exit code 0\n  > {quoted}\n  > [cut after 2000 of 3000 bytes]"
        )]
    );
}

#[tokio::test]
async fn outcomes_kept_while_a_message_is_outstanding_go_together() {
    // The harness answers the first outcome only once the test lets it, after two more children
    // ended.
    let scenario = Scenario::claude_taking([
        expect_message("first", Some(MESSAGE_ACK)),
        Step::WaitFile("release".to_owned()),
        lifecycle("${first}", "queued"),
        expect_message("second", None),
        lifecycle("${second}", "queued"),
        lifecycle("${first}", "started"),
        lifecycle("${second}", "started"),
        Step::Emit(named_result("Read.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let children = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let first = Child::bound(&parent, None).await;
        let (second, third) = (
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
        );
        let sessions = [first.session, second.session, third.session];
        first.completed("one", 3).await;
        acknowledged(harness.path_dir().join(MESSAGE_ACK)).await;
        second.completed("two", 3).await;
        third.completed("three", 5).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        sessions
    };

    let (turn, [first, second, third]) =
        bounded(async { tokio::join!(f.submit(&mut controller), children) }).await;

    turn.expect("completed");
    assert_eq!(
        outcome_lines(&harness),
        [
            format!("{HEADER}- {first}: completed, exit code 0\n  > one"),
            format!(
                "{HEADER}- {second}: completed, exit code 0\n  > two\n- {third}: completed, exit code 0\n  > three"
            ),
        ]
    );
}

#[tokio::test]
async fn a_failed_write_drops_an_unanswered_outcome_message() {
    // The harness closes its input before it reports `Closed.`, so the outcome's write fails.
    let scenario = Scenario::claude_taking([
        Step::CloseStdin,
        Step::Emit(assistant_text("Closed.")),
        Step::WaitFile("release".to_owned()),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let events = Arc::clone(&f.events);
    let child = async {
        reported(&events, "Closed.").await;
        // Three more places held, so the fourth frees only once the outcome's write ended.
        let held = [
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
        ];
        Child::bound(&parent, None).await.completed("done", 4).await;
        written(&parent).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        // Held past the turn, so no link ends during it.
        held
    };

    let (turn, _held) = bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    assert_eq!(turn.expect("completed").answer.as_deref(), Some("Done."));
}

/// Waits until the run has a free place among its four, as once the write of an outcome ended.
async fn written(parent: &Parent) {
    loop {
        let mut client = ControlClient::connect(&parent.socket)
            .await
            .expect("connect");
        let child = allocate_run_id().expect("a run ID");
        match client.reserve(&parent.run, &child).await {
            Ok(()) => return,
            Err(ControlError::LimitReached) => tokio::time::sleep(POLL).await,
            Err(error) => panic!("not a reservation: {error}"),
        }
    }
}

#[tokio::test]
async fn an_outcome_left_unread_is_not_counted_as_a_message() {
    let scenario = Scenario::claude_taking([
        expect_message("outcome", Some(MESSAGE_ACK)),
        lifecycle("${outcome}", "queued"),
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
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let child = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        Child::bound(&parent, None).await.completed("done", 4).await;
    };

    let (turn, ()) = bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    assert_eq!(turn.expect("a failed turn").outcome, Outcome::Failed);
    assert_eq!(controller.unread(), 0, "an outcome is not a message");
}

impl Child {
    /// Waits until the run's owner closes the link.
    async fn ended(&mut self) {
        self.client.closed().await;
    }
}

/// Waits for the background work and the children after the completed turn `first`, as a
/// headless run does, and gives the last turn and what the run reports.
async fn wait(
    f: &mut Fixture,
    controller: &mut Controller,
    first: TurnEnd,
) -> (Result<TurnEnd, DriveError>, Report) {
    let mut report = Report::new();
    let waited = wait_for_background(
        &f.cx,
        controller,
        &mut f.run,
        &f.session,
        None,
        first,
        &mut report,
    )
    .await;
    (waited, report)
}

#[tokio::test]
async fn a_turn_that_ends_while_a_child_counts_waits_past_the_limit() {
    let scenario = Scenario::claude_taking([
        Step::Emit(named_result("First.", &["${prompt}"])),
        expect_message("outcome", None),
        lifecycle("${outcome}", "queued"),
        lifecycle("${outcome}", "started"),
        init(),
        Step::Emit(assistant_text("Second.")),
        Step::Emit(named_result("Second.", &["${outcome}"])),
    ]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            background_idle: Duration::from_millis(50),
            ..limits()
        })
        .await;
    take_messages(&mut f, &mut controller);
    let child = Child::bound(&Parent::of(&f), None).await;
    let first = bounded(f.submit(&mut controller)).await.expect("completed");
    let release = async {
        // Only the withheld outcome's wait runs on paused time: well past the limit counted from
        // the first turn's end, so a limit that ran fires before the outcome comes.
        tokio::time::pause();
        tokio::time::sleep(Duration::from_millis(200)).await;
        tokio::time::resume();
        child.completed("done", 4).await;
    };

    let ((waited, report), ()) = tokio::join!(wait(&mut f, &mut controller, first), release);

    assert_eq!(
        waited.expect("waited").answer.as_deref(),
        Some("Second."),
        "the outcome's turn is the last"
    );
    assert_eq!(report.warnings, [], "no background_work_stopped");
}

#[tokio::test]
async fn a_child_admitted_as_the_limit_passes_keeps_the_run_waiting() {
    let scenario = Scenario::background(
        &[background_tasks(&[local_agent("a")])],
        "First.",
        vec![
            expect_message("outcome", None),
            lifecycle("${outcome}", "queued"),
            lifecycle("${outcome}", "started"),
            init(),
            Step::Emit(background_tasks(&[])),
            Step::Emit(assistant_text("Second.")),
            Step::Emit(named_result("Second.", &["${outcome}"])),
        ],
    );
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f
        .ready(DriverLimits {
            background_idle: LONG,
            follow_settle: Duration::from_millis(20),
            ..limits()
        })
        .await;
    let children = take_messages(&mut f, &mut controller);
    let first = bounded(f.submit(&mut controller)).await.expect("completed");
    let events = Arc::clone(&f.events);
    let admit = async {
        while !events
            .0
            .lock()
            .expect("not poisoned")
            .contains(&Event::BackgroundWait)
        {
            tokio::task::yield_now().await;
        }
        // The wait runs its limit, since no child counted when it began. A child comes in, and
        // the limit passes before the run looks again, so it finds both at once.
        let mut reservation = children
            .reserve(allocate_run_id().expect("a run ID"))
            .expect("a place");
        tokio::time::pause();
        tokio::time::advance(LONG * 2).await;
        tokio::time::resume();
        reservation.bind(allocate_session_id().expect("a session ID"), None);
        reservation.commit(ChildEnding {
            outcome: Outcome::Completed,
            exit_code: Some(0),
            text: Some("done".to_owned()),
            text_bytes: 4,
        });
    };

    let ((waited, report), ()) = tokio::join!(wait(&mut f, &mut controller, first), admit);

    assert_eq!(
        waited.expect("waited").answer.as_deref(),
        Some("Second."),
        "the turn of the child's outcome is the last"
    );
    assert_eq!(report.warnings, [], "no background_work_stopped");
}

#[tokio::test]
async fn a_failed_turn_closes_the_links_of_its_children() {
    let scenario = Scenario::claude_taking([Step::Emit(json!({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": true,
        "result": "the model failed",
        "user_message_uuid": "${prompt}",
        "user_message_uuids": ["${prompt}"],
    }))]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let mut child = Child::bound(&Parent::of(&f), None).await;

    let turn = bounded(f.submit(&mut controller)).await;

    assert_eq!(turn.expect("a failed turn").outcome, Outcome::Failed);
    // The fixture still holds the run, so only the failure closed the link.
    bounded(child.ended()).await;
}

#[tokio::test]
async fn a_harness_that_exits_while_children_run_closes_their_links() {
    let scenario = Scenario::claude_taking([
        Step::Emit(named_result("First.", &["${prompt}"])),
        Step::Exit(0),
    ]);
    let (mut f, _harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let mut child = Child::bound(&Parent::of(&f), None).await;
    let first = bounded(f.submit(&mut controller)).await.expect("completed");

    let (waited, _) =
        tokio::time::timeout(Duration::from_secs(5), wait(&mut f, &mut controller, first))
            .await
            .expect("the wait ends at the exit");

    assert_eq!(waited.expect("waited").answer.as_deref(), Some("First."));
    // Before the turn loop settles and while the fixture holds the run.
    bounded(child.ended()).await;
}

#[tokio::test]
async fn a_queue_pi_leaves_ends_a_waiting_parent_and_closes_its_links() {
    let (mut f, harness) = Fixture::new(&Scenario::pi_message(
        pandra_test_support::Queued::LeftAtSettle,
    ))
    .await;
    let mut controller = super::messages::pi_ready(&mut f).await;
    let parent = Parent::of(&f);
    let left = Child::bound(&parent, None).await;
    let mut other = Child::bound(&parent, None).await;
    let children = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        left.completed("done", 4).await;
        acknowledged(harness.path_dir().join(MESSAGE_ACK)).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
    };
    let (turn, ()) = bounded(async { tokio::join!(f.submit(&mut controller), children) }).await;
    let first = turn.expect("completed");

    let (waited, _) = bounded(wait(&mut f, &mut controller, first)).await;

    assert_eq!(waited.expect("waited").answer.as_deref(), Some("Settled."));
    bounded(other.ended()).await;
}

#[tokio::test]
async fn an_outcome_s_place_frees_once_the_harness_took_it() {
    // The harness reads the outcome's line and says so, takes it into its queue only once the
    // test lets it and says so, and reads it at the end.
    let scenario = Scenario::claude_taking([
        expect_message("outcome", Some(MESSAGE_ACK)),
        Step::Emit(assistant_text("Got it.")),
        Step::WaitFile("take".to_owned()),
        lifecycle("${outcome}", "queued"),
        Step::Emit(assistant_text("Queued.")),
        Step::WaitFile("release".to_owned()),
        lifecycle("${outcome}", "started"),
        Step::Emit(named_result("Read.", &["${prompt}"])),
    ]);
    let (mut f, harness) = Fixture::new(&scenario).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let events = Arc::clone(&f.events);
    let child = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let held = [
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
        ];
        Child::bound(&parent, None).await.completed("done", 4).await;
        // The run handled a line after the outcome's, so the write has ended.
        reported(&events, "Got it.").await;
        let written = reserve(&parent).await;
        fs::write(harness.path_dir().join("take"), "").expect("let the harness take it");
        reported(&events, "Queued.").await;
        let taken = reserve(&parent).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        // Held past the turn, so no link ends during it.
        (written, taken, held)
    };

    let (turn, (written, taken, _held)) =
        bounded(async { tokio::join!(f.submit(&mut controller), child) }).await;

    turn.expect("completed");
    assert!(
        matches!(written, Err(ControlError::LimitReached)),
        "a written outcome counts until the harness takes it: {written:?}"
    );
    assert!(
        taken.is_ok(),
        "a replacement child comes in once the harness took the outcome, unread: {taken:?}"
    );
}

/// Tries to reserve a place among the run's children.
async fn reserve(parent: &Parent) -> Result<(), ControlError> {
    let mut client = ControlClient::connect(&parent.socket)
        .await
        .expect("connect");
    let child = allocate_run_id().expect("a run ID");
    client.reserve(&parent.run, &child).await
}

#[tokio::test]
async fn a_fifth_outcome_message_waits_until_the_harness_reads_one_of_four() {
    // The harness takes four outcome messages into its queue, one after another, reads none of
    // them until the test lets it, then reads the first and takes one more.
    let mut steps = Vec::new();
    for n in 1..=4 {
        steps.extend([
            expect_message(&format!("m{n}"), Some(&format!("m{n}.ack"))),
            lifecycle(&format!("${{m{n}}}"), "queued"),
        ]);
    }
    steps.extend([
        Step::Emit(assistant_text("Four.")),
        Step::WaitFile("release".to_owned()),
        lifecycle("${m1}", "started"),
        expect_message("m5", None),
        lifecycle("${m5}", "queued"),
    ]);
    for n in 2..=5 {
        steps.push(lifecycle(&format!("${{m{n}}}"), "started"));
    }
    steps.push(Step::Emit(named_result("Read.", &["${prompt}"])));
    let (mut f, harness) = Fixture::new(&Scenario::claude_taking(steps)).await;
    let mut controller = f.ready(limits()).await;
    take_messages(&mut f, &mut controller);
    let parent = Parent::of(&f);
    let events = Arc::clone(&f.events);
    let children = async {
        acknowledged(harness.path_dir().join(PROMPT_ACK)).await;
        let mut sessions = Vec::new();
        let first: Vec<Child> = vec![
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
        ];
        // Each in its own message: the next ends once the harness read the one before.
        for (n, child) in (1..=4).zip(first) {
            sessions.push(child.session);
            child.completed(&format!("c{n}"), 2).await;
            acknowledged(harness.path_dir().join(format!("m{n}.ack"))).await;
        }
        // The run handled the harness's taking of all four, which freed their places.
        reported(&events, "Four.").await;
        let (fifth, sixth) = (
            Child::bound(&parent, None).await,
            Child::bound(&parent, None).await,
        );
        sessions.extend([fifth.session, sixth.session]);
        fifth.completed("c5", 2).await;
        sixth.completed("c6", 2).await;
        fs::write(harness.path_dir().join("release"), "").expect("release the harness");
        sessions
    };

    let (turn, sessions) =
        bounded(async { tokio::join!(f.submit(&mut controller), children) }).await;

    turn.expect("completed");
    let one = |n: usize| format!("- {}: completed, exit code 0\n  > c{}", sessions[n], n + 1);
    assert_eq!(
        outcome_lines(&harness),
        [
            format!("{HEADER}{}", one(0)),
            format!("{HEADER}{}", one(1)),
            format!("{HEADER}{}", one(2)),
            format!("{HEADER}{}", one(3)),
            format!("{HEADER}{}\n{}", one(4), one(5)),
        ],
        "four messages, then the two outcomes that waited, together"
    );
}
