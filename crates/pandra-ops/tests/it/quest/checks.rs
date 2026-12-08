//! A step's checks, each with its verdict: one that asks for changes sends the step back to its
//! own session, and the next round runs the checks that asked, those that never ran, and those
//! with `rerun = "always"`.

use pandra_ops::{OperationLimits, QuestRequest, QuestWaitRequest, RemoveOnExit, quest_wait};
use pandra_protocol::{
    ErrorCode, Event, GuildLabel, IssueCode, Outcome, QuestNotice, QuestOutcome, Verdict,
};
use pandra_test_support::{Reply, Scenario};
use serde_json::{Value, json};

use crate::common::guild::GuildFixture;

use super::{Ran, SENT_BACK, checks_fixture, issues, place, quest, quest_fixture_playing, request};

mod needs;

/// A quest `change`: `implement`, checked by `style`, `security`, and `tests` in that order,
/// then `ship`.
const CHANGE: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "style"
member = "writer"
prompt = "Style: ${{ steps.previous.output }}"

[[steps.checks]]
name = "security"
member = "writer"
prompt = "Security: ${{ steps.implement.output }}"

[[steps.checks]]
name = "tests"
member = "writer"
prompt = "Tests: ${{ steps.previous.output }}"

[[steps]]
name = "ship"
member = "writer"
prompt = "Ship: ${{ steps.previous.output }}"
"#;

fn approved(findings: &Value) -> Reply {
    Reply::Structured(json!({ "approved": true, "findings": findings, "notes": "" }))
}

fn refused(message: &str) -> Reply {
    Reply::Structured(json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": message }],
        "notes": "",
    }))
}

fn text(text: &str) -> Reply {
    Reply::Text(text.to_owned())
}

/// Each `RunStarted` notice: the step or check, and its turn.
pub(super) fn runs(ran: &Ran) -> Vec<(String, u32)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::RunStarted { step, turn, .. }) => Some((step.clone(), *turn)),
            _ => None,
        })
        .collect()
}

/// Each verdict the quest reported: the check and its verdict.
fn verdicts(ran: &Ran) -> Vec<(String, Verdict)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::Verdict { check, verdict, .. }) => {
                Some((check.clone(), verdict.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Each `SentBack` notice: how many times, of how many.
fn sent_back(ran: &Ran) -> Vec<(u32, u32)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::SentBack { count, max, .. }) => Some((*count, *max)),
            _ => None,
        })
        .collect()
}

/// The result event of the run of `name`.
fn result_of(ran: &Ran, name: &str) -> Option<pandra_protocol::RunResult> {
    ran.events.iter().find_map(|event| match event {
        Event::Step { step, event } if step == name => match &**event {
            Event::Result(result) => Some(result.clone()),
            _ => None,
        },
        _ => None,
    })
}

#[tokio::test]
async fn checks_that_approve_let_the_quest_go_on() {
    let findings = json!([{ "priority": 3, "message": "A shorter name reads better." }]);
    let fixture = checks_fixture(
        &[
            ("Style: ", approved(&findings)),
            ("Security: ", approved(&json!([]))),
            ("Tests: ", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let mut prompts = fixture.prompts();
    prompts[1..4].sort();
    assert_eq!(
        prompts,
        [
            "Implement: Add a flag.",
            "Security: Draft.",
            "Style: Draft.",
            "Tests: Draft.",
            "Ship: Draft."
        ]
    );
    // The approving check's findings are reported, and nothing is sent back.
    let style = verdicts(&ran)
        .into_iter()
        .find(|(check, _)| check == "style")
        .expect("style's verdict");
    assert_eq!(serde_json::to_value(&style.1.findings).ok(), Some(findings));
    assert_eq!(sent_back(&ran), Vec::<(u32, u32)>::new());
}

#[tokio::test]
async fn a_check_that_asks_for_changes_sends_the_step_back() {
    let fixture = checks_fixture(
        &[
            ("Style: Draft.", refused("Rename x.")),
            ("Security: Draft.", refused("Escape the path.")),
            ("Tests: Draft.", approved(&json!([]))),
            ("Style: Fixed.", approved(&json!([]))),
            ("Security: Fixed.", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let prompts = fixture.prompts();
    // The blocks follow the order the checks are written in, not the order they ended in.
    let message = format!(
        "{SENT_BACK}\n\n## style\n{}\n\n## security\n{}",
        r#"{"approved":false,"findings":[{"message":"Rename x.","priority":1}],"notes":""}"#,
        r#"{"approved":false,"findings":[{"message":"Escape the path.","priority":1}],"notes":""}"#,
    );
    assert_eq!(prompts[4], message);
    let mut again = prompts[5..].to_vec();
    again.sort();
    assert_eq!(
        again,
        ["Security: Fixed.", "Ship: Fixed.", "Style: Fixed."],
        "only the checks that asked run again, on the step's new output"
    );
    assert_eq!(prompts.len(), 8, "tests is not asked again: {prompts:?}");
    assert_eq!(sent_back(&ran), [(1, 3)]);
    let mut turns = runs(&ran);
    turns.sort();
    assert_eq!(
        turns,
        [
            ("implement".to_owned(), 1),
            ("implement".to_owned(), 2),
            ("security".to_owned(), 1),
            ("security".to_owned(), 2),
            ("ship".to_owned(), 1),
            ("style".to_owned(), 1),
            ("style".to_owned(), 2),
            ("tests".to_owned(), 1),
        ]
    );
    // A send-back and a check that runs again resume their own sessions.
    assert_eq!(fixture.sessions(), 5);

    // The quest got its ID once its members were known, before its first run.
    let position = |found: fn(&Event) -> bool| ran.events.iter().position(found);
    let identified = position(|event| matches!(event, Event::Quest(QuestNotice::Identified(_))));
    let members = position(|event| matches!(event, Event::Quest(QuestNotice::Members(_))));
    let first_run = position(|event| matches!(event, Event::Quest(QuestNotice::RunStarted { .. })));
    assert!(
        members < identified && identified < first_run,
        "{:?}",
        ran.events
    );
    let Some(Event::Quest(QuestNotice::Identified(started))) = identified.map(|at| &ran.events[at])
    else {
        panic!("no Identified notice: {:?}", ran.events);
    };
    assert_eq!((started.name.as_str(), started.attempt), ("change", 1));
    assert_eq!(ran.outcome.result.quest_id, Some(started.id));
    // Every session and run of the quest records the guild, the member, the quest's ID and
    // attempt, and its step; each run, its turn.
    let mut labeled = Vec::new();
    for (session, runs) in fixture.labels() {
        let session = session.expect("a session label");
        for run in runs {
            let run = run.expect("a run label");
            assert_eq!(GuildLabel::from(&run), session);
            let quest = run.quest.expect("a quest label");
            labeled.push((
                quest.quest.step.to_string(),
                quest.quest.check_of.as_ref().map(ToString::to_string),
                quest.turn,
            ));
        }
        assert_eq!(session.guild.file, fixture.guild_file());
        assert_eq!(session.guild.member.as_str(), "writer");
        let quest = session.quest.expect("a quest label");
        assert_eq!(
            (quest.name.as_str(), quest.id, quest.attempt),
            ("change", started.id, 1)
        );
    }
    labeled.sort();
    let of = |step: &str, check_of: Option<&str>, turn| {
        (step.to_owned(), check_of.map(str::to_owned), turn)
    };
    assert_eq!(
        labeled,
        [
            of("implement", None, 1),
            of("implement", None, 2),
            of("security", Some("implement"), 1),
            of("security", Some("implement"), 2),
            of("ship", None, 1),
            of("style", Some("implement"), 1),
            of("style", Some("implement"), 2),
            of("tests", Some("implement"), 1),
        ]
    );
}

#[tokio::test]
async fn a_step_is_sent_back_at_most_max_retries_times() {
    let fixture = checks_fixture(
        &[
            ("Style: ", refused("Rename x.")),
            ("Security: ", approved(&json!([]))),
            ("Tests: ", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(sent_back(&ran), [(1, 3), (2, 3), (3, 3)]);
    let error = ran.error().expect("the checks failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(
        error.details,
        Some(json!({
            "checks": [{
                "name": "style",
                "output": {
                    "approved": false,
                    "findings": [{ "priority": 1, "message": "Rename x." }],
                    "notes": "",
                },
            }],
            "not_started": [],
        }))
    );
    assert_eq!(ran.outcome.exit_code(), 1);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    let prompts = fixture.prompts();
    assert_eq!(
        prompts
            .iter()
            .filter(|prompt| prompt.starts_with(SENT_BACK))
            .count(),
        3
    );
    assert!(!prompts.iter().any(|prompt| prompt.starts_with("Ship: ")));
}

/// A quest `change`: `implement`, checked by `review`, sent back at most twice.
const TWICE: &str = r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 2
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#;

/// A guild whose quest is [`TWICE`], where `review` refuses `Draft.` and the step's answer to
/// the first send-back, and gives `last` on its answer to the second.
async fn twice(last: Reply) -> GuildFixture {
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        ("Rename x.", text("Fixed x.")),
        ("Rename y.", text("Fixed y.")),
        ("Implement: ", text("Draft.")),
        ("Review: Draft.", refused("Rename x.")),
        ("Review: Fixed x.", refused("Rename y.")),
        ("Review: Fixed y.", last),
    ]))
    .await;
    fixture.write_guild(&fixture.write_quest("change", TWICE));
    fixture.lock().await;
    fixture
}

#[tokio::test]
async fn the_last_send_back_s_fix_is_checked_again() {
    let fixture = twice(approved(&json!([]))).await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(sent_back(&ran), [(1, 2), (2, 2)]);
    assert_eq!(
        fixture.prompts().last().map(String::as_str),
        Some("Review: Fixed y.")
    );
    // The quest's usage sums every run, also those that resume a session: three runs of the
    // step and three of its check, in two sessions, each of 10 input and 5 output tokens.
    assert_eq!(fixture.sessions(), 2);
    let usage = &ran.outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(60), Some(30))
    );
}

#[tokio::test]
async fn a_refusal_after_the_last_send_back_fails_the_quest() {
    let fixture = twice(refused("Rename z.")).await;

    let ran = quest(&fixture.context(), request("change")).await;

    let error = ran.error().expect("the check failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(
        error.details,
        Some(json!({
            "checks": [{
                "name": "review",
                "output": {
                    "approved": false,
                    "findings": [{ "priority": 1, "message": "Rename z." }],
                    "notes": "",
                },
            }],
            "not_started": [],
        }))
    );
    assert_eq!(sent_back(&ran), [(1, 2), (2, 2)]);
    assert_eq!(
        fixture.prompts().last().map(String::as_str),
        Some("Review: Fixed y.")
    );
    assert_eq!(
        place(ran.outcome.work.as_ref()),
        fixture.workspace().map(|path| (path, true)),
        "the work stays"
    );
}

#[tokio::test]
async fn max_retries_0_fails_at_once() {
    let fixture = checks_fixture(
        &[("Review: ", refused("Rename x."))],
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "writer"
prompt = "Review: ${{ steps.previous.output }}"
"#,
        &[],
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    let error = ran.error().expect("the check failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(sent_back(&ran), Vec::<(u32, u32)>::new());
    assert_eq!(
        fixture.prompts(),
        ["Implement: Add a flag.", "Review: Draft."]
    );
}

#[tokio::test]
async fn a_failing_check_interrupts_the_others() {
    // `style` comes first and never ends on its own, so checks run one after another would
    // never reach `security`.
    let fixture = checks_fixture(
        &[
            ("Style: ", Reply::UntilInterrupt),
            (
                "Security: ",
                Reply::Fail {
                    subtype: "error_during_execution".to_owned(),
                    text: "Broken.".to_owned(),
                    exit: 3,
                },
            ),
            ("Tests: ", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await;

    let ran = quest(
        &fixture.context(),
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("change")
        },
    )
    .await;

    let failed = result_of(&ran, "security").expect("security's result");
    assert_eq!(failed.outcome, Outcome::Failed);
    assert_eq!(
        result_of(&ran, "style").map(|result| result.outcome),
        Some(Outcome::Interrupted),
        "{:?}",
        ran.events
    );
    assert_eq!(ran.outcome.result.exit_code, failed.exit_code);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert!(ran.error().is_none(), "the run reported its own error");
    assert_eq!(sent_back(&ran), Vec::<(u32, u32)>::new());
    assert!(!runs(&ran).iter().any(|(step, _)| step == "ship"));
    // The checks' runs are the quest's too: `--rm` removes them, and their usage counts.
    assert_eq!(fixture.sessions(), 0);
    assert_ne!(ran.outcome.result.usage.input_tokens, Some(10));
}

#[tokio::test]
async fn quest_wait_reports_the_failing_check_not_those_it_interrupted() {
    let fixture = checks_fixture(
        &[
            ("Style: ", Reply::UntilInterrupt),
            (
                "Security: ",
                Reply::Fail {
                    subtype: "error_during_execution".to_owned(),
                    text: "Broken.".to_owned(),
                    exit: 3,
                },
            ),
            ("Tests: ", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await;
    let mut ran = quest(&fixture.context(), request("change")).await;
    let id = ran.outcome.result.quest_id.expect("the quest's ID");
    drop(ran.outcome.hold.take());

    let wait = quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            quest: id.to_string(),
            timeout: None,
            history: false,
        },
    )
    .await
    .expect("the quest");

    let error = wait
        .document
        .error
        .expect("the error that failed the quest");
    assert_ne!(error.code, ErrorCode::Interrupted, "{error:?}");
    let failed = wait.failed_run.expect("the run that failed the quest");
    assert_eq!(
        (failed.step.as_str(), failed.check_of.as_deref()),
        ("security", Some("implement"))
    );
    assert!(failed.session.is_some());
    assert_eq!(wait.work, ran.outcome.work);
}

#[tokio::test]
async fn a_send_back_resumes_the_step_only_within_its_byte_limit() {
    // The first line and the three check blocks add 393 bytes to their notes. Each check fits
    // alone, and the assembled message is 1,025 bytes, one byte over the first limit.
    let with_notes = |message: &str, notes_bytes| {
        Reply::Structured(json!({
            "approved": false,
            "findings": [{ "priority": 1, "message": message }],
            "notes": "x".repeat(notes_bytes),
        }))
    };
    let fixture = checks_fixture(
        &[
            ("Style: Draft.", with_notes("Rename x.", 240)),
            ("Security: Draft.", with_notes("Escape the path.", 240)),
            ("Tests: Draft.", with_notes("Add a test.", 152)),
            ("Style: Fixed.", approved(&json!([]))),
            ("Security: Fixed.", approved(&json!([]))),
            ("Tests: Fixed.", approved(&json!([]))),
        ],
        "change",
        CHANGE,
        &[],
    )
    .await
    .with_limits(OperationLimits {
        message_bytes: 1 << 10,
        ..OperationLimits::default()
    });

    let ran = quest(&fixture.context(), request("change")).await;

    let error = ran.error().expect("too large");
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(issues(error), [(IssueCode::PromptInputInvalid, None)]);
    assert_eq!(
        error.issues[0].message,
        "the message of step implement would be larger than the 1 KiB allowed"
    );
    assert_eq!(
        error.issues[0].details,
        Some(json!({"step": "implement", "max_bytes": 1024}))
    );
    assert_eq!(sent_back(&ran), Vec::<(u32, u32)>::new());
    assert!(
        !fixture
            .prompts()
            .iter()
            .any(|prompt| prompt.starts_with(SENT_BACK))
    );
    drop(ran);

    let fixture = fixture.with_limits(OperationLimits {
        message_bytes: 1_025,
        ..OperationLimits::default()
    });
    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(sent_back(&ran), [(1, 3)]);
    let lengths: Vec<usize> = fixture
        .prompts()
        .iter()
        .filter(|prompt| prompt.starts_with(SENT_BACK))
        .map(String::len)
        .collect();
    assert_eq!(lengths, [1_025]);
}
