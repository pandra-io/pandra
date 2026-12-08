//! `quest resume`: a quest carried out again under its ID, as its next attempt, from where it
//! stopped, and refused, changing nothing, when it runs, completed, changed, or lost its workspace.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars};
use pandra_ops::{
    Context, ContextOptions, EventSink, QuestEnded, QuestRemoveRequest, QuestRequest,
    QuestResumeRequest, QuestStopRequest, QuestWaitRequest, quest_resume_in, quest_rm_in,
    quest_run_in, quest_stop_in, quest_wait,
};
use pandra_protocol::{
    ErrorCode, Event, IssueCode, QuestEvent, QuestId, QuestNotice, QuestOutcome,
};
use pandra_state::{Force, ListedQuest, LockAttempt, QuestRecord, Sessions};
use pandra_test_support::{CHILD_ENV, ChildTest, TempDir, one_command_step};
use serde_json::Value;

use super::commands::with_bash;
use super::record::{quest_dir, sessions_of};
use crate::common::guild::{GuildFixture, config_file_at, context_builder_at, profile};

use super::{Ran, quest_fixture, request};
use crate::common::Recorder;
use crate::owners::ROOT;

/// Writes the quest files below, whose scripts wait with the `sleep` of the test's own `PATH`,
/// since only `bash` is on the quest's, and returns the guild file's tables that name them, then
/// the guild's profiles.
pub(super) fn quests(fixture: &GuildFixture) -> String {
    let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    let wait = format!("while [ ! -e gate ]; do '{}' 0.05; done", sleep.display());
    let quests = fixture.write_quests(&[
        (
            "resumable",
            &format!(
                r#"[[steps]]
name = "first"
run = "echo once >> first.log; echo first-out"

[[steps]]
name = "wait"
run = "{wait}"

[[steps]]
name = "note"
member = "writer"
prompt = "NOTE ${{{{ steps.first.output }}}} ${{{{ quest.prompt }}}}"
"#
            ),
        ),
        (
            "schemed",
            &format!(
                r#"[[steps]]
name = "wait"
run = "{wait}; echo '{{}}'"
output-schema = "schemas/out.json"
"#
            ),
        ),
        (
            "noted",
            &format!(
                r#"[[steps]]
name = "plan"
member = "writer"
prompt = "PLAN"

[[steps]]
name = "wait"
run = "{wait}"
"#
            ),
        ),
        (
            "remote",
            &format!(
                r#"[[steps]]
name = "wait"
run = "{wait}; echo '{{}}'"
output-schema = "schemas/out.json"

[[steps]]
name = "look"
member = "reviewer"
"#
            ),
        ),
        ("passes", &one_command_step("check", "test -e pass")),
        ("quick", &one_command_step("say", "echo said")),
        (
            "profiled",
            &format!(
                r#"[[steps]]
name = "wait"
run = "{wait}"

[[steps]]
name = "note"
member = "writer"
prompt = "NOTE"
"#
            ),
        ),
        (
            "copied",
            r#"[[steps]]
name = "first"
run = "echo first-out"

[[steps]]
name = "wait"
run = "echo wait-out"

[[steps]]
name = "copy"
run = '''
json=$(<"$PANDRA_QUEST_INPUT_FILE")
printf '%s' "$json" > copy.json
printf '%s' "${PANDRA_QUEST_INPUT_FILE##*/}" > copy.name
printf '%s %s %s' "$PANDRA_QUEST_ID" "$PANDRA_QUEST_STEP" "$PANDRA_QUEST_ATTEMPT"
'''
"#,
        ),
    ]);
    format!("{quests}\n{}", profiles())
}

/// The profiles of the guild: `deep` and `other` each give `writer` a model of its own.
fn profiles() -> String {
    format!(
        "{}\n{}",
        deep_profile(),
        profile(
            "other",
            "writer",
            &[("harness", "claude-code"), ("model", "other-model")],
        )
    )
}

/// The profile `deep` of [`profiles`].
pub(super) fn deep_profile() -> String {
    profile(
        "deep",
        "writer",
        &[("harness", "claude-code"), ("model", "deep-model")],
    )
}

/// The schema of `schemed`'s step.
pub(super) const OUT: &str = r#"{"type":"object"}"#;

/// A fixture with the quests above, `bash` on the quest's `PATH`, the schema of `schemed` and
/// `remote` in each one's directory, and its members locked.
pub(super) async fn fixture() -> GuildFixture {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&quests(&fixture));
    fixture.write_schema("schemed", "out.json", OUT);
    fixture.write_schema("remote", "out.json", OUT);
    fixture.lock().await;
    fixture
}

/// A sink that keeps every event and cancels `token` at the first event `when` matches.
struct CancelWhen {
    token: CancelToken,
    when: Box<dyn Fn(&Event) -> bool + Send + Sync>,
    events: Mutex<Vec<Event>>,
}

impl std::fmt::Debug for CancelWhen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CancelWhen")
    }
}

impl EventSink for CancelWhen {
    fn emit(&self, event: Event) {
        if (self.when)(&event) {
            self.token.cancel();
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

/// Carries out the quest `request` names until an event `when` matches, which interrupts it, and
/// returns its events.
pub(super) async fn interrupted_when(
    fixture: &GuildFixture,
    request: QuestRequest,
    when: impl Fn(&Event) -> bool + Send + Sync + 'static,
) -> Vec<Event> {
    let sink = Arc::new(CancelWhen {
        token: CancelToken::new(),
        when: Box::new(when),
        events: Mutex::default(),
    });
    let cx = fixture
        .context()
        .with_cancel(sink.token.clone())
        .with_events(Arc::<CancelWhen>::clone(&sink));
    let sockets = TempDir::new();
    let outcome = quest_run_in(&cx, request, sockets.path()).await;
    let events = sink.events.lock().expect("not poisoned").clone();
    assert_eq!(
        outcome.result.outcome,
        QuestOutcome::Interrupted,
        "{events:?}"
    );
    events
}

/// Whether `event` starts the turn `turn` of the step or check `name`.
pub(super) fn starts(event: &Event, name: &str, turn: u32) -> bool {
    matches!(event, Event::Quest(QuestNotice::RunStarted { step, turn: at, .. }) if step == name && *at == turn)
}

/// Carries out the quest `request` names until the step `step` starts, which interrupts it, and
/// returns the quest's ID and workspace.
pub(super) async fn interrupted_at(
    fixture: &GuildFixture,
    request: QuestRequest,
    step: &str,
) -> (QuestId, PathBuf) {
    let step = step.to_owned();
    let events = interrupted_when(fixture, request, move |event| starts(event, &step, 1)).await;
    identified(&events)
}

/// The ID and the workspace of the quest whose events are `events`.
pub(super) fn identified(events: &[Event]) -> (QuestId, PathBuf) {
    events
        .iter()
        .find_map(|event| match event {
            Event::Quest(QuestNotice::Identified(started)) => {
                Some((started.id, PathBuf::from(&started.workspace)))
            }
            _ => None,
        })
        .expect("the quest got its ID")
}

/// Resumes the quest `id` with `cx`, recording its events.
pub(super) async fn resumed(cx: &Context, id: QuestId) -> Ran {
    let events = Arc::new(Recorder::default());
    let sockets = TempDir::new();
    let outcome = quest_resume_in(
        &cx.clone().with_events(Arc::<Recorder>::clone(&events)),
        QuestResumeRequest {
            quest: id.to_string(),
            prompt: None,
        },
        sockets.path(),
    )
    .await;
    Ran {
        outcome,
        events: events.events(),
    }
}

/// The bytes of the quest `id`'s record, events, and lines.
pub(super) fn files(fixture: &GuildFixture, id: QuestId) -> Vec<Vec<u8>> {
    ["quest.json", "events.jsonl", "lines.log"]
        .iter()
        .map(|file| fs::read(quest_dir(fixture, id).join(file)).expect("the quest's file"))
        .collect()
}

pub(super) fn record(fixture: &GuildFixture, id: QuestId) -> QuestRecord {
    sessions(fixture)
        .read_quest(&id)
        .expect("readable")
        .expect("a record")
}

fn sessions(fixture: &GuildFixture) -> Sessions {
    fixture.open_sessions()
}

/// The attempt of each `quest` event of the quest `id`'s output.
pub(super) fn attempts(fixture: &GuildFixture, id: QuestId) -> Vec<u32> {
    sessions(fixture)
        .quest_events(&id)
        .expect("the events")
        .into_iter()
        .filter_map(|event| match event.event {
            QuestEvent::Quest { attempt, .. } => Some(attempt),
            _ => None,
        })
        .collect()
}

/// Rewrites the field `field` of the quest `id`'s record to `value`.
fn set_in_record(fixture: &GuildFixture, id: QuestId, field: &str, value: Value) {
    let path = quest_dir(fixture, id).join("quest.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&path).expect("the record")).expect("JSON");
    fields[field] = value;
    fs::write(&path, fields.to_string()).expect("the record");
}

/// The code of the error the refused resume `ran` reported, after checking that it reported it
/// as the quest `id`'s, and started nothing.
pub(super) fn refused(ran: &Ran, id: QuestId) -> ErrorCode {
    assert_eq!(ran.outcome.result.quest_id, Some(id), "{:?}", ran.events);
    assert!(!ran.started(), "{:?}", ran.events);
    assert_eq!(ran.outcome.work, None, "a refused resume names no work");
    ran.error().expect("the refusal").code
}

#[tokio::test]
async fn an_interrupted_quest_goes_on_from_its_step() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    // The first attempt ran in the test's process too, so its record names another, as the
    // record of an owner that died does.
    set_in_record(&fixture, id, "owner_pid", Value::from(1));
    let before = record(&fixture, id);
    fs::write(workspace.join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        fs::read_to_string(workspace.join("first.log")).expect("first's log"),
        "once\n",
        "the finished step did not run again"
    );
    assert_eq!(
        fixture.prompts(),
        ["NOTE first-out Add a flag."],
        "the first attempt's output and request"
    );
    assert_eq!(attempts(&fixture, id), [1, 2]);
    let after = record(&fixture, id);
    assert_eq!(after.started_at, before.started_at);
    assert_ne!(after.control, before.control, "the resume's owner");
    assert_eq!(after.owner_pid, std::process::id(), "the resume's process");
    let labels = fixture.labels();
    let [(Some(session), runs)] = labels.as_slice() else {
        panic!("the note's session: {labels:?}");
    };
    let quest = session.quest.as_ref().expect("the session's quest");
    assert_eq!((quest.attempt, quest.step.as_str()), (2, "note"));
    let [Some(run)] = runs.as_slice() else {
        panic!("one run: {runs:?}");
    };
    let quest = run.quest.as_ref().expect("the run's quest");
    assert_eq!((quest.quest.attempt, quest.turn), (2, 1));
    let at = |wanted: fn(&Event) -> bool| ran.events.iter().position(wanted);
    let identified = at(|event| matches!(event, Event::Quest(QuestNotice::Identified(_))));
    let continues = ran.events.iter().position(|event| {
        *event
            == Event::Quest(QuestNotice::Resumed {
                attempt: 2,
                step: "wait".to_owned(),
            })
    });
    let first_run = at(|event| matches!(event, Event::Quest(QuestNotice::RunStarted { .. })));
    assert!(
        identified < continues && continues < first_run && identified.is_some(),
        "{:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_resumed_attempt_keeps_each_event_with_the_context_s_time() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let kept = sessions(&fixture).quest_events(&id).expect("the events");
    let second = kept
        .iter()
        .position(|kept| matches!(kept.event, QuestEvent::Quest { attempt: 2, .. }))
        .expect("the second attempt's quest event");
    // The fixture's clock stands still at 2026-11-10T12:00:00Z.
    let times: Vec<String> = kept[second..]
        .iter()
        .map(|kept| kept.recorded_at.to_string())
        .collect();
    assert_eq!(times, vec!["2026-11-10T12:00:00Z"; kept.len() - second]);
}

#[tokio::test]
async fn a_kept_event_without_its_time_refuses_the_resume() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    let events = quest_dir(&fixture, id).join("events.jsonl");
    let text = fs::read_to_string(&events).expect("the events");
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let (kept, time) = lines[1]
        .rsplit_once(r#","recorded_at":"#)
        .expect("the second line has its time");
    assert!(time.ends_with("Z\"}"), "{time}");
    lines[1] = format!("{kept}}}");
    fs::write(&events, format!("{}\n", lines.join("\n"))).expect("the events");
    let before = files(&fixture, id);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::RecordInvalid);
    let message = &ran.error().expect("the refusal").message;
    assert!(message.contains("line 2"), "{message}");
    assert_eq!(files(&fixture, id), before);
}

/// The variable that names the child's fallback directory for control sockets: a directory of
/// its own under the temporary directory, since one under the fixture's root is too long for a
/// socket's path on macOS.
const SOCKETS: &str = "PANDRA_TEST_SOCKETS";

/// Tells the child half of [`a_dead_owner_s_quest_is_resumed`] once `wait` starts.
#[derive(Debug)]
struct Waiting(tokio::sync::mpsc::UnboundedSender<()>);

impl EventSink for Waiting {
    fn emit(&self, event: Event) {
        if matches!(&event, Event::Quest(QuestNotice::RunStarted { step, .. }) if step == "wait") {
            // The test waits for it; an ended test needs nothing.
            let _ = self.0.send(());
        }
    }
}

/// The child half of [`a_dead_owner_s_quest_is_resumed`]: carries out `resumable` in the
/// fixture at the directory the parent names, says `waiting` once `wait` starts, and waits to be
/// killed.
#[tokio::test]
#[ignore = "runs only as a child of the test whose quest's owner is killed"]
async fn owner_role() {
    if std::env::var(CHILD_ENV).as_deref() != Ok("quest-owner") {
        return;
    }
    let root = PathBuf::from(std::env::var_os(ROOT).expect("the parent names the directory"));
    let (sender, mut waiting) = tokio::sync::mpsc::unbounded_channel();
    // The context of the fixture's own, which names its configuration file.
    let cx = context_builder_at(&root, &root.join("app"), "home")
        .options(ContextOptions {
            config_file: Some(config_file_at(&root)),
            ..ContextOptions::default()
        })
        .build()
        .expect("a context")
        .with_events(Arc::new(Waiting(sender)));
    let sockets = PathBuf::from(std::env::var_os(SOCKETS).expect("the parent names the sockets"));
    let says = async {
        waiting.recv().await;
        println!("waiting");
    };
    tokio::join!(quest_run_in(&cx, request("resumable"), &sockets), says);
    panic!("the quest should have been killed while it waited");
}

#[tokio::test]
async fn a_dead_owner_s_quest_is_resumed() {
    let fixture = fixture().await;
    let sockets = TempDir::new();
    let mut owner = ChildTest::spawn(
        "quest::resume::owner_role",
        "quest-owner",
        &[
            (ROOT, fixture.root.path().as_os_str()),
            (SOCKETS, sockets.path().as_os_str()),
        ],
    );
    owner.wait_line("waiting");
    owner.kill();
    let listed = sessions(&fixture).list_quests().expect("listed");
    let [ListedQuest::Record(record)] = listed.as_slice() else {
        panic!("the killed owner's quest: {listed:?}");
    };
    let id = record.id;
    // The killed owner's lock can still be held a moment after the owner was reaped, and the
    // resume refuses a quest whose lock is held.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match sessions(&fixture)
            .try_lock_quest(&id)
            .expect("the quest's lock")
        {
            LockAttempt::Acquired(_) => break,
            LockAttempt::Busy => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the killed owner's lock is released"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            LockAttempt::Gone => panic!("the killed owner's quest is gone"),
        }
    }
    // As an owner killed while it wrote an event leaves its output.
    OpenOptions::new()
        .append(true)
        .open(quest_dir(&fixture, id).join("events.jsonl"))
        .expect("the events")
        .write_all(br#"{"type":"step""#)
        .expect("half an event");
    fs::write(Path::new(&record.workspace.path).join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    drop(ran.outcome.hold);
    let waited = quest_wait(
        &fixture.context(),
        QuestWaitRequest {
            quest: id.to_string(),
            timeout: None,
            history: false,
        },
    )
    .await
    .expect("waited");
    assert_eq!(waited.document.outcome, Some(QuestOutcome::Completed));
}

#[tokio::test]
async fn a_quest_whose_output_is_at_the_cap_resumes() {
    const CAP: usize = 64 * 1024 * 1024;
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    let path = quest_dir(&fixture, id).join("events.jsonl");
    let mut events = fs::read(&path).expect("the events");
    // An event its owner did not finish writing fills the output to the cap: the resume reads the
    // whole file before its preflight, again under the lock, and back from its end to cut it.
    let partial = br#"{"type":"answer","step":"wait","text":""#;
    events.extend_from_slice(partial);
    events.resize(CAP, b'x');
    fs::write(&path, events).expect("the grown events");
    fs::write(workspace.join("gate"), "").expect("open the gate");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.error());
    assert_eq!(attempts(&fixture, id), [1, 2]);
}

#[tokio::test]
async fn running_and_completed_quests_are_refused() {
    let fixture = fixture().await;
    let (running, _) = interrupted_at(&fixture, request("resumable"), "wait").await;
    let held = match sessions(&fixture).try_lock_quest(&running) {
        Ok(LockAttempt::Acquired(lock)) => lock,
        other => panic!("the quest's lock: {other:?}"),
    };
    let before = files(&fixture, running);
    let ran = resumed(&fixture.context(), running).await;
    assert_eq!(refused(&ran, running), ErrorCode::QuestBusy);
    assert_eq!(files(&fixture, running), before, "a running quest");
    drop(held);

    let mut done = super::quest(&fixture.context(), request("quick")).await;
    assert_eq!(done.outcome.exit_code(), 0, "{:?}", done.events);
    drop(done.outcome.hold.take());
    let (completed, _) = identified(&done.events);
    let before = files(&fixture, completed);
    let ran = resumed(&fixture.context(), completed).await;
    assert_eq!(refused(&ran, completed), ErrorCode::QuestCompleted);
    assert_eq!(files(&fixture, completed), before, "a completed quest");
    assert!(
        !ran.events
            .iter()
            .any(|event| matches!(event, Event::Quest(QuestNotice::Members(_)))),
        "refused before its preflight: {:?}",
        ran.events
    );
}

#[tokio::test]
async fn a_completed_quest_whose_log_goes_on_with_a_broken_event_is_refused_as_invalid() {
    let fixture = fixture().await;
    // A completed quest's `result`, then an event that starts or ends an attempt without what it
    // must carry: the log is broken, not a completed quest's.
    let rows = [
        (
            "a quest event without its attempt",
            r#"{"type":"quest","recorded_at":"2026-11-10T12:00:00Z"}"#,
        ),
        (
            "a result event without its outcome",
            r#"{"type":"result","recorded_at":"2026-11-10T12:00:00Z"}"#,
        ),
    ];
    for (name, line) in rows {
        let mut done = super::quest(&fixture.context(), request("quick")).await;
        assert_eq!(done.outcome.exit_code(), 0, "{name}: {:?}", done.events);
        drop(done.outcome.hold.take());
        let (id, _) = identified(&done.events);
        OpenOptions::new()
            .append(true)
            .open(quest_dir(&fixture, id).join("events.jsonl"))
            .expect("the events")
            .write_all(format!("{line}\n").as_bytes())
            .expect("the broken event");
        let before = files(&fixture, id);

        let ran = resumed(&fixture.context(), id).await;

        assert_eq!(refused(&ran, id), ErrorCode::RecordInvalid, "{name}");
        assert_eq!(files(&fixture, id), before, "{name}");
    }
}

#[tokio::test]
async fn a_quest_failing_its_preflight_stays_as_it_was() {
    let fixture = fixture().await;
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    fs::remove_dir_all(&workspace).expect("remove the quest's workspace");
    let before = files(&fixture, id);

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::WorkspaceMissing);
    assert_eq!(files(&fixture, id), before);
}

#[tokio::test]
async fn a_quest_whose_take_over_fails_stays_as_it_was() {
    let fixture = fixture().await;
    let (id, _) = interrupted_at(&fixture, request("resumable"), "wait").await;
    // The preflight passes; the take-over cannot use the quest's lines.
    fs::remove_file(quest_dir(&fixture, id).join("lines.log")).expect("remove the lines");
    let before: Vec<Vec<u8>> = ["quest.json", "events.jsonl"]
        .iter()
        .map(|file| fs::read(quest_dir(&fixture, id).join(file)).expect("the quest's file"))
        .collect();

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(refused(&ran, id), ErrorCode::IoError);
    let after: Vec<Vec<u8>> = ["quest.json", "events.jsonl"]
        .iter()
        .map(|file| fs::read(quest_dir(&fixture, id).join(file)).expect("the quest's file"))
        .collect();
    assert_eq!(after, before);
}

/// `noted`, interrupted at `wait` once `plan`'s session exists, as an owner killed then leaves
/// it with `--rm`: its record says `--rm` and its output lacks the session's `session` line.
async fn noted_with_rm(fixture: &GuildFixture) -> (QuestId, PathBuf) {
    let (id, workspace) = interrupted_at(fixture, request("noted"), "wait").await;
    set_in_record(fixture, id, "remove", Value::Bool(true));
    let events = quest_dir(fixture, id).join("events.jsonl");
    let text = fs::read_to_string(&events).expect("the events");
    let mut without = String::new();
    for line in text.lines() {
        if !line.starts_with(r#"{"type":"session""#) {
            without.push_str(line);
            without.push('\n');
        }
    }
    assert_ne!(without, text, "the session's line is cut");
    fs::write(&events, without).expect("the events");
    fs::write(workspace.join("gate"), "").expect("open the gate");
    (id, workspace)
}

#[tokio::test]
async fn a_quest_started_with_rm_removes_every_attempt_s_sessions() {
    let fixture = fixture().await;
    let (id, _) = noted_with_rm(&fixture).await;
    assert_eq!(sessions_of(&fixture, id).len(), 1, "plan's session stays");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());

    // A record that cannot be used may be one of the quest's: it stays, and so does the quest's.
    let (id, _) = noted_with_rm(&fixture).await;
    let bad = fixture
        .data()
        .join("sessions")
        .join("0123456789abcdef0123456789abcdef");
    fs::create_dir_all(&bad).expect("the bad session's directory");
    fs::write(bad.join("session.json"), "not JSON").expect("a record that is not JSON");

    let ran = resumed(&fixture.context(), id).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    let warned: Vec<_> = ran
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::RecordInvalid => {
                Some(issue.message.clone())
            }
            _ => None,
        })
        .collect();
    assert!(
        warned
            .iter()
            .any(|message| message.contains(bad.join("session.json").to_str().expect("UTF-8"))),
        "{warned:?}"
    );
    assert!(quest_dir(&fixture, id).is_dir(), "the quest's record stays");
}

#[tokio::test]
async fn a_listing_that_fails_refuses_only_an_rm_resume() {
    let fixture = fixture().await;
    // An unrelated session that says it is active, whose lock file cannot be opened.
    let (other, workspace) = interrupted_at(&fixture, request("noted"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    let [session] = sessions_of(&fixture, other)
        .try_into()
        .expect("one session");
    let record = fixture
        .data()
        .join("sessions")
        .join(&session)
        .join("session.json");
    let mut fields: Value =
        serde_json::from_slice(&fs::read(&record).expect("the record")).expect("JSON");
    fields["state"] = "active".into();
    fs::write(&record, fields.to_string()).expect("the record");
    let lock = fixture
        .data()
        .join("locks")
        .join(format!("session-{session}.lock"));
    fs::remove_file(&lock).ok();
    fs::create_dir(&lock).expect("a directory at the lock's path");

    for (remove, resumes) in [(true, false), (false, true)] {
        let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
        set_in_record(&fixture, id, "remove", Value::Bool(remove));
        fs::write(workspace.join("gate"), "").expect("open the gate");
        let before = files(&fixture, id);

        let ran = resumed(&fixture.context(), id).await;

        if resumes {
            assert_eq!(ran.outcome.exit_code(), 0, "without --rm: {:?}", ran.events);
            assert_eq!(attempts(&fixture, id), [1, 2]);
        } else {
            assert_eq!(refused(&ran, id), ErrorCode::IoError, "with --rm");
            assert_eq!(files(&fixture, id), before, "with --rm");
        }
    }
}

/// Whether an event is the one a test acts at.
pub(super) type Picks = fn(&Event) -> bool;

/// A sink that keeps every event and, at the first event `when` picks, says so on `paused` and
/// waits on `go`.
#[derive(Debug)]
pub(super) struct PauseAt {
    pub(super) when: Picks,
    pub(super) paused: SyncSender<()>,
    pub(super) go: Mutex<Receiver<()>>,
    pub(super) events: Mutex<Vec<Event>>,
}

/// Whether `event` is the quest's `Members` notice, which a resume gives once its preflight
/// passed.
pub(super) fn members(event: &Event) -> bool {
    matches!(event, Event::Quest(QuestNotice::Members(_)))
}

impl EventSink for PauseAt {
    fn emit(&self, event: Event) {
        if (self.when)(&event) {
            self.paused.send(()).expect("the test waits");
            self.go
                .lock()
                .expect("not poisoned")
                .recv_timeout(Duration::from_secs(30))
                .expect("the test lets it go");
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

/// What another command does to the quest while a resume of it is past its preflight.
#[derive(Clone, Copy, Debug)]
enum Meanwhile {
    /// Another resume carried an attempt that failed.
    Failed,
    /// Another resume carried an attempt that completed.
    Completed,
    /// `quest remove` removed the quest.
    Removed,
}

#[tokio::test]
async fn a_quest_changed_hands_during_the_preflight() {
    let fixture = fixture().await;
    let rows = [
        (Meanwhile::Failed, ErrorCode::QuestBusy, Some(2)),
        (Meanwhile::Completed, ErrorCode::QuestCompleted, Some(2)),
        (Meanwhile::Removed, ErrorCode::QuestIdNotFound, None),
    ];
    for (meanwhile, expected, attempts_after) in rows {
        let _ = fs::remove_file(fixture.app().join("pass"));
        let ran = super::quest(&fixture.context(), super::commands::here("passes")).await;
        assert_eq!(
            ran.outcome.result.outcome,
            QuestOutcome::Failed,
            "{meanwhile:?}"
        );
        let (id, _) = identified(&ran.events);
        drop(ran);
        let (paused_sender, paused) = sync_channel(1);
        let (go, go_receiver) = sync_channel(1);
        let sink = Arc::new(PauseAt {
            when: members,
            paused: paused_sender,
            go: Mutex::new(go_receiver),
            events: Mutex::default(),
        });
        let cx = fixture.context().with_events(Arc::<PauseAt>::clone(&sink));
        // On a thread of its own, so the test can act while the sink holds it.
        let first = std::thread::spawn(move || {
            let sockets = TempDir::new();
            let request = QuestResumeRequest {
                quest: id.to_string(),
                prompt: None,
            };
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime")
                .block_on(quest_resume_in(&cx, request, sockets.path()))
        });
        paused
            .recv_timeout(Duration::from_secs(30))
            .expect("the first resume passed its preflight");
        match meanwhile {
            Meanwhile::Failed => {
                let other = resumed(&fixture.context(), id).await;
                assert_eq!(other.outcome.result.outcome, QuestOutcome::Failed);
            }
            Meanwhile::Completed => {
                fs::write(fixture.app().join("pass"), "").expect("pass");
                let other = resumed(&fixture.context(), id).await;
                assert_eq!(other.outcome.exit_code(), 0, "{:?}", other.events);
            }
            Meanwhile::Removed => {
                quest_rm_in(
                    &fixture.yes(),
                    QuestRemoveRequest {
                        quests: vec![id.to_string()],
                        force: Force::No,
                    },
                    Path::new("/nonexistent"),
                )
                .await
                .expect("removed");
            }
        }
        go.send(()).expect("the first resume waits");
        let first = Ran {
            outcome: first.join().expect("the first resume"),
            events: sink.events.lock().expect("not poisoned").clone(),
        };
        assert_eq!(refused(&first, id), expected, "{meanwhile:?}");
        if let Some(count) = attempts_after {
            assert_eq!(attempts(&fixture, id).len(), count, "{meanwhile:?}");
        }
    }
}

#[tokio::test]
async fn a_resumed_quest_can_be_stopped() {
    let fixture = fixture().await;
    let (id, _) = interrupted_at(&fixture, request("resumable"), "wait").await;
    let events = Arc::new(Recorder::default());
    let sockets = TempDir::new();
    let cx = fixture
        .context()
        .with_events(Arc::<Recorder>::clone(&events));
    let resume = async {
        let mut outcome: QuestEnded = quest_resume_in(
            &cx,
            QuestResumeRequest {
                quest: id.to_string(),
                prompt: None,
            },
            sockets.path(),
        )
        .await;
        outcome.hold = None;
        outcome
    };
    let stop = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !events.events().iter().any(|event| {
            matches!(event, Event::Quest(QuestNotice::RunStarted { step, .. }) if step == "wait")
        }) {
            assert!(tokio::time::Instant::now() < deadline, "the step did not start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        quest_stop_in(
            &fixture.context(),
            QuestStopRequest {
                quests: vec![id.to_string()],
            },
            sockets.path(),
        )
        .await
        .expect("stopped")
    };

    let (outcome, stopped) = tokio::join!(resume, stop);

    assert!(
        stopped.stopped.iter().all(|quest| quest.running),
        "{stopped:?}"
    );
    assert_eq!(outcome.result.outcome, QuestOutcome::Interrupted);
}

#[tokio::test]
async fn a_resume_runs_only_in_the_quest_s_guild() {
    let fixture = fixture().await;
    let root = fixture.root.path();
    // Another guild, which finds its own guild file.
    let other = root.join("other");
    fs::create_dir(&other).expect("another guild's directory");
    fs::copy(
        fixture.app().join("pandra-guild.toml"),
        other.join("pandra-guild.toml"),
    )
    .expect("another guild file");
    let (id, workspace) = interrupted_at(&fixture, request("resumable"), "wait").await;
    fs::write(workspace.join("gate"), "").expect("open the gate");
    let before = files(&fixture, id);

    let elsewhere = resumed(
        &fixture.context_in(&other, ContextOptions::default(), &[]),
        id,
    )
    .await;

    assert_eq!(refused(&elsewhere, id), ErrorCode::GuildNotFound);
    let message = &elsewhere.error().expect("the refusal").message;
    let app = fs::canonicalize(fixture.app()).expect("the guild's directory");
    assert!(
        message.contains(app.to_str().expect("UTF-8")),
        "names the guild's directory: {message}"
    );
    assert_eq!(files(&fixture, id), before, "a refusal changes nothing");

    // A directory below the quest's guild finds it.
    let below = fixture.app().join("below");
    fs::create_dir(&below).expect("a directory below the guild");
    let ran = resumed(
        &fixture.context_in(&below, ContextOptions::default(), &[]),
        id,
    )
    .await;
    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
}
