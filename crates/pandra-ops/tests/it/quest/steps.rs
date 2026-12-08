//! A quest's steps: each a run of its member with its expanded message, in order, following
//! each `next`, and how the quest ends.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_ops::session::ResumePrompt;
use pandra_ops::{
    EventSink, QuestEnded, QuestRequest, RemoveOnExit, WorkspaceChoice, quest_run_in,
};
use pandra_protocol::{
    ErrorCode, Event, IssueCode, Outcome, QuestNotice, QuestOutcome, RunId, RunResult,
    SessionStarted,
};
use pandra_state::Listed;
use pandra_test_support::{
    GitFixture, HarnessFixture, PROMPT_ACK, Reply, Scenario, Step, TempDir, one_step,
    one_step_with_prompt,
};
use serde_json::json;

use crate::common::guild::{GuildFixture, member};

use super::{
    Ran, commands, issues, place, quest, quest_fixture_playing, quest_interrupted_on, request,
};
use crate::detach::{Answer, TestDetacher};

/// A schema whose `route` decides the `next`.
pub(super) const ROUTE: &str = r#"{"type":"object","properties":{"route":{"type":"string"}}}"#;

/// A quest `two`: `plan` with the request, then `implement` with the plan as it is.
const TWO: &str = r#"[[steps]]
name = "plan"
member = "writer"
prompt = "Plan: ${{ quest.prompt }}"

[[steps]]
name = "implement"
member = "writer"
"#;

/// A quest `fix`: `triage` routes by its output, then `plan` and `implement`.
const FIX: &str = r#"[[steps]]
name = "triage"
member = "writer"
output-schema = "schemas/route.json"
prompt = "Triage: ${{ quest.prompt }}"
next = [
  { when = { output.route = "end" }, to = "end" },
  { when = { output.route = "fail" }, to = "fail" },
  { when = { output.route = "skip" }, to = "implement" },
]

[[steps]]
name = "plan"
member = "writer"
prompt = "Plan: ${{ steps.previous.output }}"

[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ steps.previous.output }}"
"#;

fn text(text: &str) -> Reply {
    Reply::Text(text.to_owned())
}

/// The quest's run of `name` with the request `prompt`.
fn asking(name: &str, prompt: &str) -> QuestRequest {
    QuestRequest {
        prompt: Some(ResumePrompt::Text(prompt.to_owned())),
        ..request(name)
    }
}

/// A locked guild whose quest `name` has the quest file `quest`, with the schema `route.json` in
/// its directory, and with the fake Claude Code playing `scenario`.
async fn fixture(scenario: &Scenario, name: &str, quest: &str) -> GuildFixture {
    let fixture = quest_fixture_playing(scenario).await;
    fixture.write_schema(name, "route.json", ROUTE);
    fixture.write_guild(&fixture.write_quest(name, quest));
    fixture.lock().await;
    fixture
}

/// The fixture of [`FIX`]: triage answers the route its request names.
async fn routes() -> GuildFixture {
    let route = |name: &str| {
        (
            format!("Triage: {name}"),
            Reply::Structured(json!({ "route": name })),
        )
    };
    let replies = [
        route("end"),
        route("fail"),
        route("skip"),
        route("other"),
        ("Triage: none".to_owned(), Reply::Structured(json!({}))),
        ("Plan: ".to_owned(), text("Planned.")),
        ("Implement: ".to_owned(), text("Implemented.")),
    ];
    let replies: Vec<(&str, Reply)> = replies
        .iter()
        .map(|(contains, reply)| (contains.as_str(), reply.clone()))
        .collect();
    fixture(&Scenario::choosing(&replies), "fix", FIX).await
}

/// Each event's kind, a run of the same kind told once: what the quest says, and each step's
/// own events by the step's name.
fn kinds(events: &[Event]) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    for event in events {
        let kind = match event {
            Event::Quest(QuestNotice::Started { .. }) => "started".to_owned(),
            Event::Quest(QuestNotice::RunStarted { step, .. }) => format!("run {step}"),
            Event::Quest(QuestNotice::Next { step, to }) => format!("{step} next {to}"),
            Event::Quest(QuestNotice::Ended(_)) => "ended".to_owned(),
            Event::Step { step, .. } => format!("in {step}"),
            Event::Answer(_) => "answer".to_owned(),
            Event::Error(_) => "error".to_owned(),
            _ => "other".to_owned(),
        };
        if kinds.last() != Some(&kind) {
            kinds.push(kind);
        }
    }
    kinds
}

/// The quest's own answer: its untagged `answer` event.
pub(super) fn answer(ran: &Ran) -> Option<&pandra_protocol::FinalAnswer> {
    ran.events.iter().find_map(|event| match event {
        Event::Answer(answer) => Some(answer),
        _ => None,
    })
}

/// The events of the run of `step`, unwrapped.
pub(super) fn of_step<'a>(ran: &'a Ran, name: &'a str) -> impl Iterator<Item = &'a Event> {
    ran.events.iter().filter_map(move |event| match event {
        Event::Step { step, event } if step == name => Some(&**event),
        _ => None,
    })
}

#[tokio::test]
async fn steps_run_in_order_with_their_messages() {
    let scenario = Scenario::choosing(&[
        ("Plan: ", text("Step one.")),
        ("Step one.", text("All done.")),
    ]);
    let fixture = fixture(&scenario, "two", TWO).await;

    let ran = quest(&fixture.context(), request("two")).await;

    assert_eq!(fixture.prompts(), ["Plan: Add a flag.", "Step one."]);
    assert_eq!(
        kinds(&ran.events),
        [
            "started",
            "other",
            "run plan",
            "in plan",
            "run implement",
            "in implement",
            "answer",
            "ended"
        ],
        "{:?}",
        ran.events
    );
    assert_eq!(
        answer(&ran).and_then(|answer| answer.text.as_deref()),
        Some("All done.")
    );
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Completed);
    assert_eq!(ran.outcome.exit_code(), 0);
    let usage = &ran.outcome.result.usage;
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(20), Some(10))
    );
}

#[tokio::test]
async fn each_step_s_session_event_names_its_run() {
    let scenario = Scenario::choosing(&[
        ("Plan: ", text("Step one.")),
        ("Step one.", text("All done.")),
    ]);
    let fixture = fixture(&scenario, "two", TWO).await;

    let ran = quest(&fixture.context(), request("two")).await;

    let sessions = fixture.open_sessions();
    let runs: Vec<RunId> = ran
        .events
        .iter()
        .filter_map(session_of)
        .map(|started| {
            let record = sessions
                .read(&started.session_id)
                .expect("a readable session")
                .expect("the step's session");
            let run = &record.runs.last().expect("the step's run").run_id;
            assert_eq!(
                started.run_id,
                Some(*run),
                "the run of {}",
                started.session_id
            );
            *run
        })
        .collect();
    assert_eq!(runs.len(), 2, "{:?}", ran.events);
    assert_ne!(runs[0], runs[1], "each step names its own run");
}

#[tokio::test]
async fn a_next_to_end_ends_with_the_step_s_output() {
    let fixture = routes().await;

    let ran = quest(&fixture.context(), asking("fix", "end")).await;

    assert_eq!(fixture.prompts(), ["Triage: end"]);
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert!(kinds(&ran.events).contains(&"triage next end".to_owned()));
    assert_eq!(
        answer(&ran).and_then(|answer| answer.data.clone()),
        Some(json!({ "route": "end" }))
    );
}

#[tokio::test]
async fn a_next_to_fail_fails_with_the_step_and_its_output() {
    let fixture = routes().await;

    let ran = quest(&fixture.context(), asking("fix", "fail")).await;

    assert_eq!(fixture.prompts(), ["Triage: fail"]);
    let error = ran.error().expect("the step failed the quest");
    assert_eq!(error.code, ErrorCode::QuestFailedByStep);
    assert_eq!(
        error.details,
        Some(json!({ "step": "triage", "output": { "route": "fail" } }))
    );
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_ne!(ran.outcome.exit_code(), 0);
    assert_eq!(kinds(&ran.events).last().map(String::as_str), Some("ended"));
}

#[tokio::test]
async fn a_next_to_a_later_step_skips_the_ones_between() {
    let fixture = routes().await;

    let ran = quest(&fixture.context(), asking("fix", "skip")).await;

    assert_eq!(
        fixture.prompts(),
        ["Triage: skip", r#"Implement: {"route":"skip"}"#]
    );
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert!(kinds(&ran.events).contains(&"triage next implement".to_owned()));
}

#[tokio::test]
async fn a_next_without_a_match_goes_on() {
    let fixture = routes().await;

    let ran = quest(&fixture.context(), asking("fix", "other")).await;

    assert_eq!(
        fixture.prompts(),
        [
            "Triage: other",
            r#"Plan: {"route":"other"}"#,
            "Implement: Planned."
        ]
    );
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert!(
        !kinds(&ran.events)
            .iter()
            .any(|kind| kind.starts_with("triage next")),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_field_a_case_names_must_be_in_the_output() {
    let fixture = routes().await;

    let ran = quest(&fixture.context(), asking("fix", "none")).await;

    assert_eq!(fixture.prompts(), ["Triage: none"]);
    let error = ran.error().expect("no route");
    assert_eq!(error.code, ErrorCode::QuestFieldMissing, "{error:?}");
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
}

#[tokio::test]
async fn a_field_a_template_names_must_be_in_the_output() {
    let scenario = Scenario::choosing(&[
        ("Triage: ", Reply::Structured(json!({ "route": "x" }))),
        ("Plan: ", text("Planned.")),
    ]);
    let fixture = fixture(
        &scenario,
        "size",
        r#"[[steps]]
name = "triage"
member = "writer"
output-schema = "schemas/route.json"
prompt = "Triage: ${{ quest.prompt }}"

[[steps]]
name = "plan"
member = "writer"
prompt = "Plan: ${{ steps.triage.output.size }}"
"#,
    )
    .await;

    let ran = quest(&fixture.context(), request("size")).await;

    assert_eq!(fixture.prompts(), ["Triage: Add a flag."]);
    let error = ran.error().expect("no size");
    assert_eq!(error.code, ErrorCode::QuestFieldMissing, "{error:?}");
    assert_eq!(
        error.details.as_ref().map(|d| &d["step"]),
        Some(&json!("plan"))
    );
}

#[tokio::test]
async fn invalid_messages_fail_before_their_run() {
    // 17 times 1 MiB is past the 16 MiB a message may have.
    let big = "x".repeat(1024 * 1024);
    let rows = [
        (
            "empty message",
            "echo",
            one_step("echo", "writer"),
            QuestRequest {
                prompt: None,
                ..request("echo")
            },
            IssueCode::PromptMissing,
        ),
        (
            "message past its bound",
            "loud",
            one_step_with_prompt("loud", "writer", &"${{ steps.previous.output }}".repeat(17)),
            asking("loud", &big),
            IssueCode::PromptInputInvalid,
        ),
    ];
    for (row, name, quest_toml, req, issue) in rows {
        let fixture = fixture(&Scenario::answer("Done."), name, &quest_toml).await;
        let ran = quest(&fixture.context(), req).await;

        assert_eq!(fixture.prompts(), Vec::<String>::new(), "{row}");
        let error = ran.error().expect(row);
        assert_eq!(error.code, ErrorCode::PreflightFailed, "{row}: {error:?}");
        assert_eq!(issues(error), [(issue, None)], "{row}");
        assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed, "{row}");
    }
}

#[tokio::test]
async fn a_failing_step_ends_the_quest_with_its_exit_code() {
    // A rejected model, whose error offers a `pandra run` step outside a quest.
    let text = "There's an issue with the selected model (claude-nonexistent-9).";
    let mut scenario = Scenario::choosing(&[(
        "Plan: ",
        Reply::Fail {
            subtype: "success".to_owned(),
            text: text.to_owned(),
            exit: 1,
        },
    )]);
    let Some(Step::Choose { branches }) = scenario.steps.last_mut() else {
        panic!("a choosing scenario ends with its choice");
    };
    let result = branches[0]
        .steps
        .iter()
        .position(|step| matches!(step, Step::Emit(line) if line["type"] == "result"))
        .expect("the branch ends the turn");
    branches[0].steps.insert(
        result,
        Step::Emit(json!({
            "type": "assistant",
            "error": "model_not_found",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        })),
    );
    let fixture = fixture(&scenario, "two", TWO).await;

    let ran = quest(&fixture.context(), request("two")).await;

    assert_eq!(fixture.prompts(), ["Plan: Add a flag."]);
    let run = of_step(&ran, "plan")
        .find_map(|event| match event {
            Event::Result(result) => Some(result.clone()),
            _ => None,
        })
        .expect("the step's result");
    assert_ne!(run.exit_code, 0);
    assert_eq!(ran.outcome.result.exit_code, run.exit_code);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::from(run.outcome));
    let error = of_step(&ran, "plan")
        .find_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
        .expect("the step's error");
    assert_eq!(error.code, ErrorCode::HarnessModelNotFound, "{error:?}");
    let steps = commands(error);
    // Global options such as `--config-file` may come between `pandra` and its command.
    assert!(
        steps.iter().all(|step| !step.starts_with("env ")
            && !step
                .split_whitespace()
                .any(|word| word == "run" || word == "resume")),
        "{steps:?}"
    );
    assert!(ran.error().is_none(), "the run reported its own error");
    assert!(
        !kinds(&ran.events).contains(&"run implement".to_owned()),
        "{:?}",
        ran.events
    );
    // The generated workspace's full path.
    let work = ran.outcome.work.expect("the work stays");
    assert!(work.path.is_absolute(), "{work:?}");
    assert_eq!(
        place(Some(&work)),
        fixture.workspace().map(|path| (path, true))
    );
}

#[tokio::test]
async fn an_answer_off_its_schema_fails_the_quest() {
    let scenario = Scenario::choosing(&[("Triage: ", text("Not JSON."))]);
    let fixture = fixture(&scenario, "fix", FIX).await;

    let ran = quest(&fixture.context(), request("fix")).await;

    let error = of_step(&ran, "triage")
        .find_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
        .expect("the step's error");
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch);
    assert_eq!(ran.outcome.exit_code(), 1);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(fixture.prompts(), ["Triage: Add a flag."]);

    // With --rm, which removes every session, no work stays.
    let removed = quest(
        &fixture.context(),
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("fix")
        },
    )
    .await;

    assert_eq!(removed.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(
        fixture.sessions(),
        1,
        "the second quest's session is removed"
    );
    assert_eq!(removed.outcome.work, None);
}

#[tokio::test]
async fn every_step_works_in_the_quest_s_workspace() {
    // Each step leaves a file, so the workspace is one worth a notice.
    let mut scenario = Scenario::answer("Done.");
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    let fixture = fixture(&scenario, "two", TWO).await;

    let kept = quest(&fixture.context(), request("two")).await;

    let cwds = fixture.cwds();
    assert_eq!(cwds.len(), 2);
    assert_eq!(cwds[0], cwds[1], "one workspace");
    assert_ne!(cwds[0], fixture.app());
    assert!(kept.outcome.workspace_notice.is_some());
    assert_eq!(
        kept.outcome.work, None,
        "a completed quest says nothing of its work"
    );
    assert_eq!(fixture.sessions(), 2);

    let removed = quest(
        &fixture.context(),
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("two")
        },
    )
    .await;

    assert_eq!(removed.outcome.exit_code(), 0, "{:?}", removed.events);
    let cwds = fixture.cwds();
    assert_eq!(cwds[2], cwds[3], "one workspace");
    assert!(!cwds[2].exists(), "the workspace is removed");
    assert_eq!(fixture.sessions(), 2, "the quest's sessions are removed");
    assert_eq!(removed.outcome.workspace_notice, None);
    assert_eq!(removed.outcome.work, None);
}

/// TWO, whose `plan` writes a file and answers, and whose `implement` fails.
pub(super) async fn plan_then_fail() -> GuildFixture {
    let mut scenario = Scenario::choosing(&[
        ("Plan: ", text("Planned.")),
        (
            "Planned.",
            Reply::Fail {
                subtype: "error_during_execution".to_owned(),
                text: "Broken.".to_owned(),
                exit: 3,
            },
        ),
    ]);
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    fixture(&scenario, "two", TWO).await
}

#[tokio::test]
async fn a_member_first_quests_worktree_is_on_the_quests_branch() {
    let fixture = fixture(&Scenario::answer("Done."), "two", TWO).await;
    let repo = GitFixture::open(&fixture.app());
    repo.commit_all("the guild");

    let ran = quest(
        &fixture.context(),
        QuestRequest {
            workspace: WorkspaceChoice::Worktree,
            ..request("two")
        },
    )
    .await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        ran.events
    );
    let short = ran.outcome.result.quest_id.expect("an ID").short();
    let worktree = fixture.data().join("workspaces").join(&short);
    assert_eq!(fixture.cwds(), [worktree.clone(), worktree.clone()]);
    assert_eq!(
        GitFixture::open(&worktree)
            .git(&["symbolic-ref", "HEAD"])
            .trim(),
        format!("refs/heads/pandra/{short}")
    );
}

#[tokio::test]
async fn rm_keeps_a_worktree_that_holds_work() {
    let fixture = plan_then_fail().await;
    GitFixture::open(&fixture.app()).commit_all("the guild");

    let ran = quest(
        &fixture.context(),
        QuestRequest {
            workspace: WorkspaceChoice::Worktree,
            remove: RemoveOnExit::Remove,
            ..request("two")
        },
    )
    .await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Failed,
        "{:?}",
        ran.events
    );
    let warnings: Vec<IssueCode> = ran
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.code),
            _ => None,
        })
        .collect();
    assert_eq!(warnings, [IssueCode::WorkspaceProtected]);
    assert_eq!(fixture.sessions(), 1, "the later session is removed");
    let worktree = fixture.workspace().expect("a run");
    assert_ne!(worktree, fixture.app());
    assert_eq!(place(ran.outcome.work.as_ref()), Some((worktree, true)));
}

/// A sink that keeps every event and, when the run after the first is announced, overwrites the
/// first session's record, as an agent could while its quest runs.
#[derive(Debug)]
struct BreakTheFirstRecord {
    sessions: PathBuf,
    events: Mutex<Vec<Event>>,
}

impl EventSink for BreakTheFirstRecord {
    fn emit(&self, event: Event) {
        let mut events = self.events.lock().expect("not poisoned");
        if let Event::Quest(QuestNotice::RunStarted { .. }) = &event
            && let Some(first) = events.iter().find_map(session_of)
        {
            let record = self
                .sessions
                .join(first.session_id.to_string())
                .join("session.json");
            fs::write(record, "not a record").expect("overwrite the record");
        }
        events.push(event);
    }
}

/// The session a run's event announces.
fn session_of(event: &Event) -> Option<&SessionStarted> {
    match event {
        Event::Step { event, .. } => match &**event {
            Event::Session { started, .. } => Some(started),
            _ => None,
        },
        _ => None,
    }
}

#[tokio::test]
async fn the_work_comes_from_the_quest_not_a_session_s_record() {
    let fixture = plan_then_fail().await;
    let sink = Arc::new(BreakTheFirstRecord {
        sessions: fixture.data().join("sessions"),
        events: Mutex::default(),
    });
    let cx = fixture
        .context()
        .with_events(Arc::<BreakTheFirstRecord>::clone(&sink));
    let sockets = TempDir::new();

    let outcome = quest_run_in(&cx, request("two"), sockets.path()).await;

    let events = sink.events.lock().expect("not poisoned").clone();
    assert_eq!(outcome.result.outcome, QuestOutcome::Failed, "{events:?}");
    assert_eq!(
        fixture.prompts().len(),
        2,
        "the next step works in the quest's workspace without the record"
    );
    let session = events
        .iter()
        .find_map(session_of)
        .expect("a session")
        .clone();
    let record = fixture.open_sessions().read(&session.session_id);
    assert!(record.is_err(), "the record is still invalid: {record:?}");
    assert_eq!(
        place(outcome.work.as_ref()),
        Some((PathBuf::from(session.workspace), true))
    );
}

/// A sink that keeps every event and, once the run of `step` has given its answer, puts a
/// directory where each run record is, so that run's record cannot be written when it ends.
#[derive(Debug)]
struct BlockTheRunRecords {
    step: &'static str,
    runs: PathBuf,
    events: Mutex<Vec<Event>>,
}

impl BlockTheRunRecords {
    /// The quest `name` run with this sink, and the events it saw.
    async fn quest(
        fixture: &GuildFixture,
        step: &'static str,
        name: &str,
    ) -> (QuestEnded, Vec<Event>) {
        let sink = Arc::new(Self {
            step,
            runs: fixture.data().join("run"),
            events: Mutex::default(),
        });
        let cx = fixture.context().with_events(Arc::<Self>::clone(&sink));
        let sockets = TempDir::new();
        let outcome = quest_run_in(&cx, request(name), sockets.path()).await;
        let events = sink.events.lock().expect("not poisoned").clone();
        (outcome, events)
    }
}

impl EventSink for BlockTheRunRecords {
    fn emit(&self, event: Event) {
        if let Event::Step { step, event: inner } = &event
            && step == self.step
            && matches!(**inner, Event::Answer(_))
        {
            for entry in fs::read_dir(&self.runs).expect("the run records") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    continue;
                }
                fs::remove_file(&path).expect("remove the record");
                fs::create_dir_all(path.join("blocked")).expect("a directory in its place");
            }
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

/// The result of the run of `step`.
fn run_result(events: &[Event], name: &str) -> Option<RunResult> {
    events.iter().find_map(|event| match event {
        Event::Step { step, event } if step == name => match &**event {
            Event::Result(result) => Some(result.clone()),
            _ => None,
        },
        _ => None,
    })
}

#[tokio::test]
async fn a_run_that_completed_and_failed_afterward_fails_the_quest() {
    let fixture = fixture(&Scenario::answer("Planned."), "two", TWO).await;

    let (outcome, events) = BlockTheRunRecords::quest(&fixture, "plan", "two").await;

    let run = run_result(&events, "plan").expect("the run's result");
    assert_eq!(
        (run.outcome, run.exit_code),
        (Outcome::Completed, 1),
        "{events:?}"
    );
    assert_eq!(outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(fixture.prompts().len(), 1, "the next step never starts");
}

/// A quest `checked`: `implement`, checked by `style`.
const CHECKED: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "style"
member = "writer"
prompt = "Style: ${{ steps.previous.output }}"
"#;

#[tokio::test]
async fn a_check_whose_run_failed_afterward_stops_the_quest_with_its_result() {
    let approved = json!({ "approved": true, "findings": [], "notes": "" });
    let scenario = Scenario::choosing(&[
        ("Implement: ", text("Draft.")),
        ("Style: ", Reply::Structured(approved)),
    ]);
    let fixture = fixture(&scenario, "checked", CHECKED).await;

    let (outcome, events) = BlockTheRunRecords::quest(&fixture, "style", "checked").await;

    let run = run_result(&events, "style").expect("the check's result");
    assert_eq!(
        (run.outcome, run.exit_code),
        (Outcome::Completed, 1),
        "{events:?}"
    );
    assert_eq!(outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(outcome.exit_code(), 1);
    let quest_errors: Vec<ErrorCode> = events
        .iter()
        .filter_map(|event| match event {
            Event::Error(error) => Some(error.code),
            _ => None,
        })
        .collect();
    assert_eq!(quest_errors, [], "the quest makes up no error of its own");
}

#[tokio::test]
async fn usage_is_null_where_a_run_lacks_it() {
    let fixture = fixture(&Scenario::answer("Planned."), "two", TWO).await;
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("Implemented."),
    );
    fixture.write_agent("coder", "Code.\n");
    fixture.write_config(&format!(
        "[targets.x]\nharness = \"codex\"\n\n[targets.c]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"x\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("coder"),
        fixture.member_dir("writer")
    ));
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            fixture.reviewer_member("1.2.0"),
            member("coder", &[("path", "agents/coder")])
        ),
        &fixture.write_quest(
            "two",
            &TWO.replace(
                "name = \"implement\"\nmember = \"writer\"",
                "name = \"implement\"\nmember = \"coder\"",
            ),
        ),
    );

    let ran = quest(&fixture.context(), request("two")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let usage = &ran.outcome.result.usage;
    assert_eq!(usage.input_tokens, Some(20));
    assert_eq!(usage.cost_usd, None, "Codex reports no cost");
}

#[tokio::test]
async fn an_interrupted_quest_exits_130() {
    let fixture = fixture(&Scenario::slow_until_interrupt(), "two", TWO).await;
    let token = CancelToken::new();
    let cx = fixture.context().with_cancel(token.clone());
    let ack = fixture.root.path().join("bin").join(PROMPT_ACK);

    let (ran, ()) = tokio::join!(quest(&cx, request("two")), async {
        while !ack.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        token.cancel();
    });

    assert_eq!(ran.outcome.exit_code(), 130, "{:?}", ran.events);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Interrupted);
    assert_eq!(fixture.prompts().len(), 1);
    assert_eq!(
        place(ran.outcome.work.as_ref()),
        fixture.workspace().map(|path| (path, true)),
        "the work stays"
    );
    assert_eq!(kinds(&ran.events).last().map(String::as_str), Some("ended"));
}

#[tokio::test]
async fn an_interrupt_between_steps_starts_no_other() {
    let fixture = fixture(&Scenario::answer("Done."), "two", TWO).await;

    let ran = quest_interrupted_on(
        &fixture,
        "two",
        |event| matches!(event, Event::Step { event, .. } if matches!(**event, Event::Result(_))),
    )
    .await;

    assert_eq!(ran.outcome.exit_code(), 130, "{:?}", ran.events);
    assert_eq!(fixture.prompts(), ["Plan: Add a flag."]);
    assert!(
        !kinds(&ran.events).contains(&"run implement".to_owned()),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_quest_s_runs_never_hand_over() {
    let fixture = fixture(&Scenario::choosing(&[("", text("Done."))]), "two", TWO).await;
    let detacher = TestDetacher::new(Answer::Detached);

    let ran = quest(
        &fixture
            .context()
            .with_detacher(Arc::<TestDetacher>::clone(&detacher)),
        request("two"),
    )
    .await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        ran.events
    );
    assert_eq!(detacher.count(), 0, "a quest's runs never detach");
}

/// The quest's planning and a step's new session of its member take the member's
/// `preload-skills`: under the user's `instructions-mode = "replace"`, they are the only
/// instructions of a member whose package has none, so a planning without them refuses the quest.
#[tokio::test]
async fn a_quest_step_preloads_its_members_skills() {
    let fixture = quest_fixture_playing(&Scenario::answer("Done.")).await;
    let project = fixture.app().join("agents/writer");
    fs::write(
        project.join("pandra.toml"),
        "name = \"writer\"\n\n[skills.review]\npath = \"skills/review\"\n",
    )
    .expect("pandra.toml");
    fixture.write_config(&format!(
        "[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
        fixture.member_dir("writer")
    ));
    fs::create_dir_all(project.join("skills/review")).expect("the skill");
    fs::write(
        project.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: d\n---\nReview.\n",
    )
    .expect("SKILL.md");
    let quest_table = fixture.write_quest(
        "one",
        &one_step_with_prompt("write", "writer", "Write: ${{ quest.prompt }}"),
    );
    fixture.write_guild_file(&format!(
        "{}preload-skills = [\"review\"]\n\n{quest_table}",
        member("writer", &[("path", "agents/writer")])
    ));
    fixture.lock().await;

    let ran = quest(&fixture.context(), asking("one", "go")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let preloads: Vec<Vec<String>> = fixture
        .open_sessions()
        .list()
        .expect("list the sessions")
        .into_iter()
        .map(|listed| match listed {
            Listed::Record(record) => record.preload.map_or_default(|preload| {
                preload.skills.into_iter().map(|skill| skill.name).collect()
            }),
            Listed::Invalid { problem, .. } => panic!("an invalid session: {problem}"),
        })
        .collect();
    assert_eq!(preloads, [vec!["review".to_owned()]]);
}
