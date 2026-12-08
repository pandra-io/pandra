//! What a quest records: its record, from the point where it has its ID, its events, and the
//! lock its process holds until the quest has ended.

use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_ops::session::{PruneAnswer, session_prune, session_prune_outcome};
use pandra_ops::{
    Answer, Confirmations, ContextOptions, DetachError, Detacher, EventSink, Interaction,
    PromptError, Prompter, PruneRequest, QuestEnded, QuestRequest, Question, RemoveOnExit, Started,
    WorkspaceChoice, quest_run_in, system_prune_in,
};
use pandra_protocol::{
    ErrorCode, Event, EventDetail, Issue, IssueCode, QuestEvent, QuestId, QuestNotice,
    QuestStarted, SessionRemoveDocument,
};
use pandra_state::{Force, ListedQuest, LockAttempt, QuestRecord, Sessions, is_socket_path};
use pandra_test_support::{GitFixture, TempDir, skip_as_root};

use super::steps::plan_then_fail;
use crate::common::guild::GuildFixture;

use super::{quest_fixture, request};

/// A sink that keeps every event and, when it sees the quest's `result`, tries the quest's lock
/// and reads the quest's events file.
#[derive(Debug)]
struct Observed {
    /// The sessions of the data directory the quest runs in.
    sessions: Sessions,
    events: Mutex<Vec<Event>>,
    /// Whether the lock was busy when the `result` came; `None` before it came.
    busy_at_result: Mutex<Option<bool>>,
    /// Whether the events file ended with the `result` when the `result` came.
    recorded_at_result: Mutex<Option<bool>>,
}

impl Observed {
    fn new(fixture: &GuildFixture) -> Self {
        Self {
            sessions: fixture.open_sessions(),
            events: Mutex::default(),
            busy_at_result: Mutex::default(),
            recorded_at_result: Mutex::default(),
        }
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().expect("not poisoned").clone()
    }

    fn busy_at_result(&self) -> Option<bool> {
        *self.busy_at_result.lock().expect("not poisoned")
    }
}

impl EventSink for Observed {
    fn emit(&self, event: Event) {
        if let Event::Quest(QuestNotice::Ended(result)) = &event
            && let Some(id) = result.quest_id
        {
            let busy = matches!(
                self.sessions.try_lock_quest(&id).expect("try the lock"),
                LockAttempt::Busy
            );
            *self.busy_at_result.lock().expect("not poisoned") = Some(busy);
            let events = self.sessions.quest_events(&id).expect("the events");
            *self.recorded_at_result.lock().expect("not poisoned") = Some(matches!(
                events.last().map(|kept| &kept.event),
                Some(QuestEvent::Result(_))
            ));
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

/// A quest that ran, with what its test sink saw, the fallback socket directory it used, and the
/// sessions of its data directory.
pub(super) struct Recorded {
    pub(super) outcome: QuestEnded,
    observed: Arc<Observed>,
    sockets: TempDir,
}

impl Recorded {
    pub(super) fn id(&self) -> QuestId {
        self.outcome.result.quest_id.expect("an ID")
    }

    fn sessions(&self) -> &Sessions {
        &self.observed.sessions
    }

    /// Every event the quest emitted, in order.
    pub(super) fn events(&self) -> Vec<Event> {
        self.observed.events()
    }
}

pub(super) async fn recorded(fixture: &GuildFixture, request: QuestRequest) -> Recorded {
    let observed = Arc::new(Observed::new(fixture));
    let sockets = TempDir::new();
    let outcome = quest_run_in(
        &fixture
            .context()
            .with_events(Arc::<Observed>::clone(&observed)),
        request,
        sockets.path(),
    )
    .await;
    Recorded {
        outcome,
        observed,
        sockets,
    }
}

/// The lines `quest run --json` prints for `events` from the `quest` event on, without
/// `progress`.
fn stream_from_quest(events: &[Event]) -> Vec<QuestEvent> {
    events
        .iter()
        .skip_while(|event| !matches!(event, Event::Quest(QuestNotice::Identified(_))))
        .filter_map(|event| QuestEvent::project(event, EventDetail::Default))
        .filter(|line| !matches!(line, QuestEvent::Progress { .. }))
        .collect()
}

#[tokio::test]
async fn a_quest_records_itself_and_its_events() {
    let fixture = quest_fixture().await;
    fixture.approved().await;

    let ran = recorded(&fixture, request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.observed.events());
    let listed = ran.sessions().list_quests().expect("list");
    let [ListedQuest::Record(record)] = listed.as_slice() else {
        panic!("one quest: {listed:?}");
    };
    let QuestRecord {
        id,
        name,
        guild,
        owner_pid,
        socket,
        ..
    } = &**record;
    assert_eq!(*id, ran.id());
    assert_eq!(name.to_string(), "change");
    assert_eq!(*guild, fixture.guild_file());
    assert_eq!(*owner_pid, std::process::id());
    assert!(
        is_socket_path(&fixture.data(), ran.sockets.path(), Path::new(socket)),
        "{socket}"
    );
    assert_eq!(
        *ran.observed
            .recorded_at_result
            .lock()
            .expect("not poisoned"),
        Some(true),
        "the result is in the file before anyone sees it"
    );
    let kept = ran.sessions().quest_events(&ran.id()).expect("the events");
    // The fixture's clock stands still at 2026-11-10T12:00:00Z.
    let times: Vec<String> = kept
        .iter()
        .map(|kept| kept.recorded_at.to_string())
        .collect();
    assert_eq!(times, vec!["2026-11-10T12:00:00Z"; kept.len()]);
    let events: Vec<QuestEvent> = kept.into_iter().map(|kept| kept.event).collect();
    assert_eq!(events, stream_from_quest(&ran.observed.events()));
    assert!(
        matches!(events.first(), Some(QuestEvent::Quest { .. })),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(QuestEvent::Result(_))),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|line| matches!(line, QuestEvent::Progress { .. })),
        "{events:?}"
    );
}

/// What the quest's detacher writes to the file it is given.
const MARK: &[u8] = b"the owner's standard error\n";

/// A detacher that writes [`MARK`] to the file it is given and keeps, for each call, the quest it
/// was given and the events emitted before it.
#[derive(Debug)]
struct QuestDetacher {
    observed: Arc<Observed>,
    calls: Mutex<Vec<(QuestStarted, Vec<Event>)>>,
}

impl Detacher for QuestDetacher {
    fn detach(&self, started: Started<'_>, mut stderr: File) -> Result<(), DetachError> {
        // A run handed over fails the quest, which the test sees.
        let Started::Quest(started) = started else {
            return Err(DetachError::Failed(std::io::Error::other(
                "only the quest is handed over",
            )));
        };
        stderr.write_all(MARK)?;
        self.calls
            .lock()
            .expect("not poisoned")
            .push((started.clone(), self.observed.events()));
        Ok(())
    }
}

#[tokio::test]
async fn a_detached_quest_hands_over_once_right_after_its_id_with_its_lines_file() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let observed = Arc::new(Observed::new(&fixture));
    let detacher = Arc::new(QuestDetacher {
        observed: Arc::clone(&observed),
        calls: Mutex::default(),
    });
    let sockets = TempDir::new();

    let outcome = quest_run_in(
        &fixture
            .context()
            .with_events(Arc::<Observed>::clone(&observed))
            .with_detacher(Arc::<QuestDetacher>::clone(&detacher)),
        request("change"),
        sockets.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", observed.events());
    let id = outcome.result.quest_id.expect("an ID");
    let calls = detacher.calls.lock().expect("not poisoned").clone();
    let [(started, before)] = calls.as_slice() else {
        panic!("one hand-over, none by the quest's runs: {calls:?}");
    };
    assert_eq!(
        *started,
        QuestStarted {
            name: "change".to_owned(),
            id,
            attempt: 1,
            workspace: fixture
                .data()
                .join("workspaces")
                .join(&id.to_string()[..12])
                .display()
                .to_string(),
        }
    );
    assert!(
        matches!(
            before.last(),
            Some(Event::Quest(QuestNotice::Identified(_)))
        ),
        "{before:?}"
    );
    let lines = fs::read(
        observed
            .sessions
            .quest_lines_path(&id)
            .expect("the quest's directory")
            .expect("the lines file"),
    )
    .expect("the lines file");
    assert_eq!(lines, MARK);
}

/// Fails every hand-over, as an owner that cannot leave its command does.
#[derive(Debug)]
struct FailingDetacher;

impl Detacher for FailingDetacher {
    fn detach(&self, _: Started<'_>, _: File) -> Result<(), DetachError> {
        Err(DetachError::Failed(std::io::Error::other("no session")))
    }
}

#[tokio::test]
async fn a_quest_that_cannot_hand_over_fails_with_detach_failed_naming_it() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let observed = Arc::new(Observed::new(&fixture));
    let sockets = TempDir::new();

    let outcome = quest_run_in(
        &fixture
            .context()
            .with_events(Arc::<Observed>::clone(&observed))
            .with_detacher(Arc::new(FailingDetacher)),
        request("change"),
        sockets.path(),
    )
    .await;

    let id = outcome.result.quest_id.expect("an ID");
    let events = observed.events();
    let errors: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
        .collect();
    let [error] = errors.as_slice() else {
        panic!("one error: {events:?}");
    };
    assert_eq!(error.code, ErrorCode::DetachFailed, "{error:?}");
    assert_eq!(
        error.details,
        Some(serde_json::json!({ "quest_id": id })),
        "{error:?}"
    );
    assert_ne!(outcome.exit_code(), 0);
}

#[tokio::test]
async fn the_quest_s_lock_is_held_until_its_outcome_lets_it_go() {
    let fixture = quest_fixture().await;
    fixture.approved().await;

    let ran = recorded(&fixture, request("change")).await;

    assert_eq!(
        ran.observed.busy_at_result(),
        Some(true),
        "busy when the result is emitted"
    );
    let id = ran.id();
    assert!(matches!(
        ran.sessions().try_lock_quest(&id).expect("try"),
        LockAttempt::Busy
    ));
    drop(ran.outcome.hold);
    assert!(matches!(
        ran.observed.sessions.try_lock_quest(&id).expect("try"),
        LockAttempt::Acquired(_)
    ));
}

#[tokio::test]
async fn rm_removes_the_quest_s_record_with_its_sessions() {
    let fixture = quest_fixture().await;
    fixture.approved().await;

    let ran = recorded(
        &fixture,
        QuestRequest {
            remove: RemoveOnExit::Remove,
            ..request("change")
        },
    )
    .await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.observed.events());
    assert!(ran.outcome.hold.is_none());
    assert!(
        !fixture
            .data()
            .join("quests")
            .join(ran.id().to_string())
            .exists()
    );
    assert_eq!(
        ran.observed.busy_at_result(),
        Some(true),
        "the record stays until the result is emitted"
    );
}

#[tokio::test]
async fn rm_keeps_the_quest_s_record_while_a_session_stays() {
    let fixture = plan_then_fail().await;
    GitFixture::open(&fixture.app()).commit_all("the guild");

    let ran = recorded(
        &fixture,
        QuestRequest {
            workspace: WorkspaceChoice::Worktree,
            remove: RemoveOnExit::Remove,
            ..request("two")
        },
    )
    .await;

    assert_eq!(fixture.sessions(), 1, "a session stays");
    assert!(ran.outcome.hold.is_some());
    assert!(
        fixture
            .data()
            .join("quests")
            .join(ran.id().to_string())
            .is_dir()
    );
}

#[tokio::test]
async fn a_quest_that_fails_its_preflight_records_nothing() {
    let fixture = quest_fixture().await;
    fixture.approved().await;

    let ran = recorded(&fixture, request("missing")).await;

    assert_eq!(ran.outcome.result.quest_id, None);
    assert!(ran.outcome.hold.is_none());
    assert!(!fixture.data().join("quests").exists());
}

/// The directory of the quest `id` in `fixture`'s data directory.
pub(super) fn quest_dir(fixture: &GuildFixture, id: QuestId) -> PathBuf {
    fixture.quest_dir(id)
}

/// The IDs of the sessions of the quest `id`.
pub(super) fn sessions_of(fixture: &GuildFixture, id: QuestId) -> Vec<String> {
    fixture.quest_sessions(id)
}

async fn rm(fixture: &GuildFixture, session: &str) -> SessionRemoveDocument {
    fixture
        .session_rm(&[session.to_owned()], Force::No)
        .await
        .expect("removed")
}

/// Runs the quest `change` and removes its sessions with `session remove` while it still holds its
/// lock, so it ends with no session; its ID.
async fn ended_without_sessions(fixture: &GuildFixture) -> QuestId {
    let ran = recorded(fixture, request("change")).await;
    let id = ran.id();
    for session in sessions_of(fixture, id) {
        rm(fixture, &session).await;
    }
    assert!(
        quest_dir(fixture, id).is_dir(),
        "a running quest keeps its files"
    );
    id
}

/// The quest IDs that `warnings` say stay.
pub(super) fn kept(warnings: &[Issue]) -> Vec<String> {
    warnings
        .iter()
        .filter(|warning| warning.code == IssueCode::QuestKept)
        .map(|warning| warning.details.as_ref().expect("details")["quest_id"].to_string())
        .collect()
}

#[tokio::test]
async fn a_quest_s_files_go_with_its_last_session_and_only_then() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let without_sessions = ended_without_sessions(&fixture).await;

    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    let sessions = sessions_of(&fixture, id);
    let (last, others) = sessions.split_last().expect("a session");
    assert!(!others.is_empty(), "{sessions:?}");
    for session in others {
        rm(&fixture, session).await;
        assert!(quest_dir(&fixture, id).is_dir(), "a session stays");
    }
    let removed = rm(&fixture, last).await;

    assert_eq!(removed.warnings, []);
    assert!(!quest_dir(&fixture, id).exists());
    assert!(
        !fixture
            .data()
            .join(format!("locks/quest-{id}.lock"))
            .exists()
    );
    assert!(
        quest_dir(&fixture, without_sessions).is_dir(),
        "session remove leaves a quest none of whose sessions it removed"
    );
}

/// A quest record that cannot be read could name an ended quest, so a prune that removes the last
/// session of another ended quest keeps that quest.
#[tokio::test]
async fn prune_keeps_the_quest_of_a_removed_session_while_a_record_cannot_be_read() {
    if skip_as_root() {
        return;
    }
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let unreadable = ended_without_sessions(&fixture).await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    assert_ne!(sessions_of(&fixture, id), Vec::<String>::new());
    fs::set_permissions(
        quest_dir(&fixture, unreadable).join("quest.json"),
        fs::Permissions::from_mode(0o000),
    )
    .expect("take the read away");

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    assert!(quest_dir(&fixture, id).is_dir(), "the quest stays");
    let codes: Vec<IssueCode> = pruned.warnings.iter().map(|warning| warning.code).collect();
    assert_eq!(codes, [IssueCode::QuestKept], "{:?}", pruned.warnings);
}

/// Makes a file unreadable when it is asked, then answers yes.
#[derive(Debug)]
struct UnreadableOnAsk(PathBuf);

impl Prompter for UnreadableOnAsk {
    fn ask(&self, _: &Question) -> Result<Answer, PromptError> {
        fs::set_permissions(&self.0, fs::Permissions::from_mode(0o000))
            .expect("take the read away");
        Ok(Answer::Yes)
    }
}

/// A quest record that stops being readable while the prune's question is open keeps the ended
/// quest the question counted.
#[tokio::test]
async fn prune_keeps_a_counted_quest_when_a_record_cannot_be_read_after_the_question() {
    if skip_as_root() {
        return;
    }
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let counted = ended_without_sessions(&fixture).await;
    let unreadable = ended_without_sessions(&fixture).await;
    let options = ContextOptions {
        interaction: Interaction::Terminal,
        confirmations: Confirmations::Ask,
        ..ContextOptions::default()
    };
    let cx = fixture
        .context_with(options, &[])
        .with_prompter(Arc::new(UnreadableOnAsk(
            quest_dir(&fixture, unreadable).join("quest.json"),
        )));

    let outcome = session_prune_outcome(&cx).await.expect("pruned");

    assert!(quest_dir(&fixture, counted).is_dir(), "the quest stays");
    // The question counted two quests; the outcome counts the none removed.
    assert_eq!(outcome.answer, PruneAnswer::Accepted { quests: 0 });
    let pruned = outcome.document;
    let codes: Vec<IssueCode> = pruned.warnings.iter().map(|warning| warning.code).collect();
    assert_eq!(codes, [IssueCode::QuestKept], "{:?}", pruned.warnings);
}

/// Puts a link to `quests/` in its place when it is asked, then answers yes.
#[derive(Debug)]
struct LinkedOnAsk(PathBuf);

impl Prompter for LinkedOnAsk {
    fn ask(&self, _: &Question) -> Result<Answer, PromptError> {
        let moved = self.0.with_file_name("quests-moved");
        fs::rename(&self.0, &moved).expect("move quests/ away");
        std::os::unix::fs::symlink(&moved, &self.0).expect("link quests/ back");
        Ok(Answer::Yes)
    }
}

/// A `quests/` that becomes a link while the prune's question is open cannot be listed again, so
/// the prune warns that the ended quests stay, beside the counted quest's own warning.
#[tokio::test]
async fn prune_warns_that_the_quests_stay_when_they_cannot_be_listed_after_the_question() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let counted = ended_without_sessions(&fixture).await;
    let options = ContextOptions {
        interaction: Interaction::Terminal,
        confirmations: Confirmations::Ask,
        ..ContextOptions::default()
    };
    let cx = fixture
        .context_with(options, &[])
        .with_prompter(Arc::new(LinkedOnAsk(fixture.data().join("quests"))));

    let pruned = session_prune(&cx).await.expect("pruned");

    assert!(quest_dir(&fixture, counted).is_dir(), "the quest stays");
    let warnings: Vec<(IssueCode, Option<serde_json::Value>)> = pruned
        .warnings
        .iter()
        .map(|warning| (warning.code, warning.details.clone()))
        .collect();
    assert_eq!(
        warnings,
        [
            (IssueCode::QuestKept, None),
            (
                IssueCode::QuestKept,
                Some(serde_json::json!({ "quest_id": counted }))
            ),
        ],
        "{:?}",
        pruned.warnings
    );
}

#[tokio::test]
async fn prune_removes_the_ended_quests_no_session_names() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let without_sessions = ended_without_sessions(&fixture).await;
    let ended = recorded(&fixture, request("change")).await;
    let ended_id = ended.id();
    drop(ended.outcome.hold);
    let running = recorded(&fixture, request("change")).await;
    let running_id = running.id();

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert!(!quest_dir(&fixture, without_sessions).exists());
    assert!(!quest_dir(&fixture, ended_id).exists());
    // The sessions of a quest that runs are skipped as a running process's.
    let running_sessions = sessions_of(&fixture, running_id);
    assert_ne!(running_sessions.len(), 0);
    let skipped: Vec<(String, IssueCode)> = pruned
        .skipped
        .iter()
        .map(|skipped| (skipped.session_id.to_string(), skipped.reason))
        .collect();
    assert_eq!(
        skipped,
        running_sessions
            .iter()
            .map(|session| (session.clone(), IssueCode::SessionBusy))
            .collect::<Vec<_>>()
    );
    assert!(quest_dir(&fixture, running_id).is_dir(), "it still runs");

    drop(running.outcome.hold);
    let system = system_prune_in(
        &fixture.yes(),
        PruneRequest { sessions: true },
        running.sockets.path(),
    )
    .await
    .expect("pruned");

    assert!(!quest_dir(&fixture, running_id).exists());
    assert_eq!(system.sessions.expect("the sessions").warnings, []);
}

#[tokio::test]
async fn a_quest_whose_files_cannot_be_removed_is_a_warning() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    let ran = recorded(&fixture, request("change")).await;
    let id = ran.id();
    drop(ran.outcome.hold);
    // Its lock cannot be taken, so its files cannot be removed.
    let lock = fixture.data().join(format!("locks/quest-{id}.lock"));
    fs::remove_file(&lock).expect("remove the lock file");
    fs::create_dir(&lock).expect("a directory in its place");
    let sessions = sessions_of(&fixture, id);
    let mut warnings = Vec::new();
    for session in &sessions {
        warnings.extend(rm(&fixture, session).await.warnings);
    }

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    let shown = format!("\"{id}\"");
    assert_eq!(
        kept(&warnings),
        std::slice::from_ref(&shown),
        "{warnings:?}"
    );
    assert_eq!(kept(&pruned.warnings), [shown], "{:?}", pruned.warnings);
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn ended_quests_stay_while_a_session_record_cannot_be_read() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    // Two quests that would go, so a warning about them together is seen given once.
    let without_sessions = ended_without_sessions(&fixture).await;
    let other = ended_without_sessions(&fixture).await;
    let ran = recorded(&fixture, request("change")).await;
    let unreadable = sessions_of(&fixture, ran.id()).remove(0);
    drop(ran.outcome.hold);
    fs::write(
        fixture
            .data()
            .join(format!("sessions/{unreadable}/session.json")),
        "{",
    )
    .expect("break the record");

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    let left = pruned
        .warnings
        .iter()
        .filter(|warning| {
            warning.code == IssueCode::QuestKept && warning.message.contains("cannot be read")
        })
        .count();
    assert_eq!(left, 1, "{:?}", pruned.warnings);
    assert!(quest_dir(&fixture, without_sessions).is_dir());
    assert!(quest_dir(&fixture, other).is_dir());
}

/// A sink that reads the quest's record and request once the quest has its ID, before an `--rm`
/// at its end removes them.
#[derive(Debug)]
struct ReadAtStart {
    sessions: Sessions,
    read: Mutex<Option<(QuestRecord, String)>>,
}

impl EventSink for ReadAtStart {
    fn emit(&self, event: Event) {
        if let Event::Quest(QuestNotice::Identified(started)) = &event {
            let record = self
                .sessions
                .read_quest(&started.id)
                .expect("read the record")
                .expect("a record");
            let request = self
                .sessions
                .quest_request(&started.id, 1024)
                .expect("read the request");
            *self.read.lock().expect("not poisoned") = Some((record, request));
        }
    }
}

#[tokio::test]
async fn a_quest_records_its_definition_request_and_rm() {
    let fixture = quest_fixture().await;
    let review = serde_json::to_string(&pandra_protocol::verdict_schema()).expect("serialize");
    fixture.write_schema("digested", "plan.json", super::SCHEMA);
    fixture.write_schema("digested", "review.json", &review);
    fixture.write_guild(&fixture.write_quest(
        "digested",
        r#"[[steps]]
name = "plan"
member = "writer"
output-schema = "schemas/plan.json"
prompt = "Plan: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/review.json"
prompt = "Review: ${{ steps.previous.output }}"
"#,
    ));
    fixture.approved().await;
    let table = pandra_project::Guild::open(&fixture.app())
        .expect("a valid guild")
        .quest("digested")
        .expect("the quest")
        .digest;
    let schemas = std::collections::BTreeMap::from([
        (
            "schemas/plan.json".to_owned(),
            pandra_package::Digest::sha256(super::SCHEMA.as_bytes()),
        ),
        (
            "schemas/review.json".to_owned(),
            pandra_package::Digest::sha256(review.as_bytes()),
        ),
    ]);
    for (remove, recorded) in [(RemoveOnExit::Keep, false), (RemoveOnExit::Remove, true)] {
        let sink = Arc::new(ReadAtStart {
            sessions: fixture.open_sessions(),
            read: Mutex::default(),
        });
        let sockets = TempDir::new();
        quest_run_in(
            &fixture
                .context()
                .with_events(Arc::<ReadAtStart>::clone(&sink)),
            QuestRequest {
                remove,
                ..request("digested")
            },
            sockets.path(),
        )
        .await;

        let (record, request) = sink
            .read
            .lock()
            .expect("not poisoned")
            .clone()
            .expect("the quest got its ID");
        assert_eq!(record.definition.table, table, "{remove:?}");
        assert_eq!(record.definition.schemas, schemas, "{remove:?}");
        assert_eq!(record.remove, recorded, "{remove:?}");
        assert_eq!(request, "Add a flag.", "{remove:?}");
    }
}
