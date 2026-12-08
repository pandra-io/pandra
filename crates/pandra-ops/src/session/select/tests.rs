use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use pandra_fs::Clock;
use pandra_protocol::{PermissionMode, RunId, Timestamp};
use pandra_state::testing::session_record;
use pandra_state::{
    NativeConversation, Store, WorkspaceOwner, WorkspaceRecord, generated_workspace_dir,
};
use pandra_test_support::{TempDir, hermetic_env};

use super::*;
use crate::run::PreflightMode;

/// A dry run of a resume in `read-only`, which the steps it prints repeat.
const DRY_READ_ONLY: Repeated = Repeated {
    mode: PreflightMode::DryRun,
    permission: Some(PermissionMode::ReadOnly),
};
use crate::testing::ContextBuilder;
use crate::{ContextOptions, PromptError, Prompter};

/// 2026-11-10T00:00:00Z, the time of every test clock.
const NOW: &str = "2026-11-10T00:00:00Z";

#[derive(Debug)]
struct FixedClock(SystemTime);

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        self.0
    }
}

/// A prompter that gives the answer it is set to and keeps what it was asked.
#[derive(Debug)]
struct TestPrompter {
    answer: Mutex<Answer>,
    asked: Mutex<Vec<Question>>,
}

impl Prompter for TestPrompter {
    fn ask(&self, question: &Question) -> Result<Answer, PromptError> {
        self.asked
            .lock()
            .expect("not poisoned")
            .push(question.clone());
        Ok(self.answer.lock().expect("not poisoned").clone())
    }
}

/// Where a test session works.
#[derive(Debug, Clone, Copy)]
enum Workspace {
    /// The directory the context was started in.
    Current,
    /// Another directory the user named.
    Other,
    /// A directory Pandra generated.
    Generated,
}

/// A context in a home of its own, started in a directory of its own, with a test prompter.
struct Fixture {
    temp: TempDir,
    work: PathBuf,
    prompter: Arc<TestPrompter>,
    cx: Context,
}

impl Fixture {
    fn new(interaction: Interaction, answer: Answer) -> Self {
        let temp = TempDir::new();
        let work = temp.path().join("work");
        fs::create_dir(&work).expect("create the working directory");
        // Records hold canonical paths, and the temporary directory may be behind a link.
        let work = fs::canonicalize(&work).expect("a canonical working directory");
        let prompter = Arc::new(TestPrompter {
            answer: Mutex::new(answer),
            asked: Mutex::new(Vec::new()),
        });
        let cx = ContextBuilder::new(&work)
            .vars(hermetic_env(temp.path()))
            .clock(Arc::new(FixedClock(timestamp(NOW).to_system_time())))
            .options(ContextOptions {
                interaction,
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
            .with_prompter(Arc::<TestPrompter>::clone(&prompter));
        Self {
            temp,
            work,
            prompter,
            cx,
        }
    }

    /// The records as another process sees them, through lock files it opens itself.
    fn sessions(&self) -> Sessions {
        Sessions::open(self.cx.dirs()).expect("open the sessions")
    }

    /// The record of an idle session `n` in `workspace`, created and last active at
    /// `updated`.
    fn record(&self, n: u8, workspace: Workspace, updated: &str) -> SessionRecord {
        let id = session_id(n);
        let (path, kind) = match workspace {
            Workspace::Current => (self.work.clone(), WorkspaceKind::External),
            Workspace::Other => (
                fs::canonicalize(self.temp.path())
                    .expect("a canonical temporary directory")
                    .join("other"),
                WorkspaceKind::External,
            ),
            Workspace::Generated => (
                generated_workspace_dir(self.cx.dirs().data_dir(), &WorkspaceOwner::Session(id)),
                WorkspaceKind::Generated,
            ),
        };
        SessionRecord {
            created_at: timestamp(updated),
            updated_at: timestamp(updated),
            conversation: Some(NativeConversation {
                id: "conversation".to_owned(),
                path: None,
            }),
            resumable: true,
            workspace: WorkspaceRecord {
                path: path.to_str().expect("UTF-8").to_owned(),
                kind,
            },
            ..session_record(self.cx.dirs().data_dir(), id)
        }
    }

    /// The record of a session `n` that run 7 owns, last active at `updated`.
    fn owned_record(&self, n: u8, updated: &str) -> SessionRecord {
        let mut record = self.record(n, Workspace::Generated, updated);
        record.state = SessionState::Active;
        record.owner = Some(owner_run());
        record
    }

    /// Writes `record` and returns its lock; a test keeps it to play the run that owns the
    /// session, and drops it otherwise.
    async fn write(&self, record: &SessionRecord) -> SessionLock {
        let sessions = self.sessions();
        let lock = sessions
            .lock_new_session(&record.id)
            .expect("a new session's lock");
        let store = Store::open(self.cx.dirs()).expect("open the store");
        let locks = store.lock_dir().expect("the lock directory");
        let store_lock = locks.store(|| {}).await.expect("the store lock");
        sessions
            .create_session(&store_lock, &lock, record)
            .expect("write the record");
        lock
    }

    /// Writes `record` as an idle session nobody holds.
    async fn write_idle(&self, record: &SessionRecord) {
        drop(self.write(record).await);
    }

    /// Answers the next question with `answer`, and forgets the questions asked so far.
    fn set_answer(&self, answer: Answer) {
        *self.prompter.answer.lock().expect("not poisoned") = answer;
        self.prompter.asked.lock().expect("not poisoned").clear();
    }

    fn asked(&self) -> Vec<Question> {
        self.prompter.asked.lock().expect("not poisoned").clone()
    }

    fn record_path(&self, id: &SessionId) -> PathBuf {
        self.cx
            .dirs()
            .data_dir()
            .join("sessions")
            .join(id.to_string())
            .join("session.json")
    }
}

fn timestamp(text: &str) -> Timestamp {
    text.parse().expect("a valid time")
}

fn session_id(n: u8) -> SessionId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

/// The run that owns every owned test session.
fn owner_run() -> RunId {
    format!("{:032x}", 7).parse().expect("32 hex digits")
}

fn commands(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.command.unwrap_or_default())
        .collect()
}

fn descriptions(error: &OpError) -> Vec<String> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| step.description)
        .collect()
}

fn message(error: &OpError) -> String {
    error.to_error_object().message
}

/// The short IDs in the first column of the rows of the one question asked.
fn offered(fixture: &Fixture) -> Vec<String> {
    let asked = fixture.asked();
    let [Question::Select { choices, .. }] = asked.as_slice() else {
        panic!("one selection was asked: {asked:?}");
    };
    choices
        .iter()
        .map(|choice| choice.cells[0].clone())
        .collect()
}

#[tokio::test]
async fn named_selection_is_wired() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    let mut named = fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z");
    named.name = Some("pr-12".parse().expect("a name"));
    fixture.write_idle(&named).await;
    fixture
        .write_idle(&fixture.record(2, Workspace::Generated, "2026-11-09T11:00:00Z"))
        .await;

    let found = select_session(
        &fixture.cx,
        &SessionChoice::Named("pr-12".to_owned()),
        Repeated::NONE,
    )
    .expect("the named session");

    assert_eq!(found.id, named.id);

    // A name that is also an ID prefix selects the session with that name, and one more
    // character of the ID reaches the other.
    let mut cafe = fixture.record(3, Workspace::Current, "2026-11-09T12:00:00Z");
    cafe.name = Some("cafe".parse().expect("a name"));
    fixture.write_idle(&cafe).await;
    let mut prefixed = fixture.record(4, Workspace::Current, "2026-11-09T13:00:00Z");
    prefixed.id = format!("cafe1{:027x}", 4).parse().expect("32 hex digits");
    fixture.write_idle(&prefixed).await;
    let rows = [("cafe", cafe.id), ("cafe1", prefixed.id)];
    for (selector, want) in rows {
        let found = select_session(
            &fixture.cx,
            &SessionChoice::Named(selector.to_owned()),
            Repeated::NONE,
        )
        .expect("a session");
        assert_eq!(found.id, want, "{selector}");
    }
    // With no session of that name, the same text is a prefix.
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    fixture.write_idle(&prefixed).await;
    let found = select_session(
        &fixture.cx,
        &SessionChoice::Named("cafe".to_owned()),
        Repeated::NONE,
    )
    .expect("the session whose ID starts with it");
    assert_eq!(found.id, prefixed.id);
}

#[tokio::test]
async fn a_full_id_whose_record_is_malformed_is_record_invalid() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    let record = fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z");
    fixture.write_idle(&record).await;
    let path = fixture.record_path(&record.id);
    fs::write(&path, "not json").expect("break the record");

    let error = select_session(
        &fixture.cx,
        &SessionChoice::Named(record.id.to_string()),
        Repeated::NONE,
    )
    .expect_err("a malformed record");

    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert!(
        error.message().contains(&path.display().to_string()),
        "{}",
        error.message()
    );
}

#[tokio::test]
async fn last_takes_the_newest() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    fixture
        .write_idle(&fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z"))
        .await;
    let idle = fixture.record(2, Workspace::Generated, "2026-11-09T11:00:00Z");
    fixture.write_idle(&idle).await;
    let resume_idle = [format!("pandra resume {} --prompt ...", idle.id)];
    let read_only = Some(PermissionMode::ReadOnly);
    let run = |permission| Repeated {
        mode: PreflightMode::Run,
        permission,
    };

    let found = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::CurrentDirectory,
        },
        Repeated::NONE,
    )
    .expect("the newest");
    assert_eq!(found.id, idle.id);

    // The run that owns the newest session lives: it holds the lock.
    let active = fixture.owned_record(3, "2026-11-09T12:00:00Z");
    let _owner = fixture.write(&active).await;
    // The step that resumes the idle one repeats the resume's permission mode.
    let error = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::CurrentDirectory,
        },
        run(read_only),
    )
    .expect_err("busy");
    assert_eq!(error.code(), ErrorCode::SessionBusy);
    assert_eq!(
        message(&error),
        format!(
            "the most recently active session, {}, is in use by run {}",
            active.id,
            owner_run()
        )
    );
    assert_eq!(
        commands(&error),
        [format!(
            "pandra resume {} --permission-mode read-only --prompt ...",
            idle.id
        )]
    );

    let mut unavailable = fixture.record(4, Workspace::Generated, "2026-11-09T13:00:00Z");
    unavailable.state = SessionState::Unavailable;
    unavailable.resumable = false;
    fixture.write_idle(&unavailable).await;
    let error = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::CurrentDirectory,
        },
        Repeated::NONE,
    )
    .expect_err("unavailable");
    assert_eq!(error.code(), ErrorCode::SessionUnavailable);
    assert_eq!(
        message(&error),
        format!(
            "the most recently active session, {}, cannot be resumed: it ended before the harness started a conversation; `{}` resumes the newest session that can be resumed",
            unavailable.id, resume_idle[0]
        )
    );
    // Removing it is the step; the other way is in the message.
    assert_eq!(
        commands(&error),
        [format!("pandra session remove {}", unavailable.id)]
    );
}

/// A dry run's steps and messages to the newest session that can be resumed plan its resume, and
/// say so.
#[tokio::test]
async fn a_dry_run_of_last_plans_the_newest_resumable() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    let idle = fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z");
    fixture.write_idle(&idle).await;
    let last = SessionChoice::Last {
        scope: PickScope::CurrentDirectory,
    };
    let dry_resume = format!(
        "pandra resume {} --dry-run --permission-mode read-only --prompt ...",
        idle.id
    );

    let active = fixture.owned_record(2, "2026-11-09T11:00:00Z");
    let _owner = fixture.write(&active).await;
    let error = select_session(&fixture.cx, &last, DRY_READ_ONLY).expect_err("busy");
    assert_eq!(
        (commands(&error), descriptions(&error)),
        (
            vec![dry_resume.clone()],
            vec!["dry-run the resume of the newest session that can be resumed".to_owned()]
        )
    );

    let mut unavailable = fixture.record(3, Workspace::Generated, "2026-11-09T12:00:00Z");
    unavailable.state = SessionState::Unavailable;
    unavailable.resumable = false;
    fixture.write_idle(&unavailable).await;
    let error = select_session(&fixture.cx, &last, DRY_READ_ONLY).expect_err("unavailable");
    assert_eq!(
        message(&error),
        format!(
            "the most recently active session, {}, cannot be resumed: it ended before the harness started a conversation; `{dry_resume}` plans the resume of the newest session that can be resumed",
            unavailable.id
        )
    );
}

#[tokio::test]
async fn last_follows_the_picker_scope() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    let current = fixture.record(1, Workspace::Current, "2026-11-09T10:00:00Z");
    let other = fixture.record(2, Workspace::Other, "2026-11-09T11:00:00Z");
    fixture.write_idle(&other).await;

    let error = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::CurrentDirectory,
        },
        DRY_READ_ONLY,
    )
    .expect_err("only another directory has a session");
    assert_eq!(error.code(), ErrorCode::SessionNotFound);
    assert_eq!(
        commands(&error),
        ["pandra resume --last --all --dry-run --permission-mode read-only --prompt ..."]
    );
    assert_eq!(
        descriptions(&error),
        ["dry-run the resume of the most recently active session in any directory"]
    );

    fixture.write_idle(&current).await;
    let found = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::CurrentDirectory,
        },
        Repeated::NONE,
    )
    .expect("the newest session in the current directory");
    assert_eq!(found.id.to_string(), "00000000000000000000000000000001");

    let found = select_session(
        &fixture.cx,
        &SessionChoice::Last {
            scope: PickScope::All,
        },
        Repeated::NONE,
    )
    .expect("the newest session in any directory");
    assert_eq!(found.id.to_string(), "00000000000000000000000000000002");

    let generated = fixture.record(3, Workspace::Generated, "2026-11-09T12:00:00Z");
    fixture.write_idle(&generated).await;
    for scope in [PickScope::CurrentDirectory, PickScope::All] {
        let found = select_session(&fixture.cx, &SessionChoice::Last { scope }, Repeated::NONE)
            .expect("the newest generated-workspace session");
        assert_eq!(
            found.id.to_string(),
            "00000000000000000000000000000003",
            "{scope:?}"
        );
    }
}

#[tokio::test]
async fn picker_filters_by_directory() {
    let fixture = Fixture::new(Interaction::Terminal, Answer::Selected(vec![0]));
    let current = fixture.record(1, Workspace::Current, "2026-11-09T10:00:00Z");
    let other = fixture.record(2, Workspace::Other, "2026-11-09T11:00:00Z");
    let generated = fixture.record(3, Workspace::Generated, "2026-11-09T12:00:00Z");
    for record in [&current, &other, &generated] {
        fixture.write_idle(record).await;
    }
    let _owner = fixture
        .write(&fixture.owned_record(4, "2026-11-09T13:00:00Z"))
        .await;
    let mut unavailable = fixture.record(5, Workspace::Current, "2026-11-09T14:00:00Z");
    unavailable.state = SessionState::Unavailable;
    unavailable.resumable = false;
    fixture.write_idle(&unavailable).await;

    let picked = select_session(
        &fixture.cx,
        &SessionChoice::Pick {
            scope: PickScope::CurrentDirectory,
        },
        Repeated::NONE,
    )
    .expect("the first row");
    assert_eq!(picked.id, generated.id);
    assert_eq!(
        offered(&fixture),
        [generated.id.short(), current.id.short()]
    );
    let asked = fixture.asked();
    let [
        Question::Select {
            header,
            choices,
            selection,
            ..
        },
    ] = asked.as_slice()
    else {
        panic!("one selection was asked: {asked:?}");
    };
    assert_eq!(*selection, Selection::One);
    assert_eq!(*header, SESSION_COLUMNS.map(str::to_owned).to_vec());
    assert_eq!(
        choices[0].cells,
        [
            &generated.id.short(),
            "-",
            "ghcr.io/acme/reviewer",
            "claude-code",
            "idle",
            "-",
            "12 hours ago"
        ]
    );

    fixture.set_answer(Answer::Selected(vec![2]));
    let picked = select_session(
        &fixture.cx,
        &SessionChoice::Pick {
            scope: PickScope::All,
        },
        Repeated::NONE,
    )
    .expect("the third row");
    assert_eq!(picked.id, current.id);
    assert_eq!(
        offered(&fixture),
        [generated.id.short(), other.id.short(), current.id.short()]
    );
}

#[tokio::test]
async fn picker_cancel_is_interrupted() {
    let fixture = Fixture::new(Interaction::Terminal, Answer::Cancelled);
    fixture
        .write_idle(&fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z"))
        .await;

    let error = select_session(
        &fixture.cx,
        &SessionChoice::Pick {
            scope: PickScope::All,
        },
        Repeated::NONE,
    )
    .expect_err("cancelled");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(error.exit_code(), 130);
    assert_eq!(message(&error), "cancelled; no session was resumed");
}

#[tokio::test]
async fn non_interactive_needs_a_session() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Selected(vec![0]));
    fixture
        .write_idle(&fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z"))
        .await;

    let error = select_session(
        &fixture.cx,
        &SessionChoice::Pick {
            scope: PickScope::CurrentDirectory,
        },
        DRY_READ_ONLY,
    )
    .expect_err("nobody to ask");

    assert_eq!(error.code(), ErrorCode::SessionRequired);
    // The command the message names plans the resume in its mode, as the resume asked.
    assert_eq!(
        message(&error),
        "no session was named, and nobody can be asked to pick one; `pandra resume --last --dry-run --permission-mode read-only --prompt ...` plans the resume of the most recently active session"
    );
    assert_eq!(commands(&error), ["pandra ps -a"]);
    assert!(fixture.asked().is_empty(), "nobody was asked");
}

/// The command a message names is shown as a terminal reads it back, so a configuration file whose
/// name holds an escape character puts none on the terminal.
#[tokio::test]
async fn the_command_a_message_names_holds_no_control_character() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Selected(vec![0]));
    fixture
        .write_idle(&fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z"))
        .await;
    let file = fixture.temp.path().join("c\u{1b}[2J.toml");
    fs::write(&file, "").expect("write the configuration file");
    let cx = ContextBuilder::new(&fixture.work)
        .vars(hermetic_env(fixture.temp.path()))
        .options(ContextOptions {
            interaction: Interaction::NonInteractive,
            config_file: Some(file),
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set");

    let error = select_session(
        &cx,
        &SessionChoice::Pick {
            scope: PickScope::CurrentDirectory,
        },
        Repeated::NONE,
    )
    .expect_err("nobody to ask");

    let message = message(&error);
    assert!(
        !message.contains('\u{1b}') && message.contains(r"/c'$'\x1b''[2J.toml' resume --last"),
        "{message:?}"
    );
}

#[tokio::test]
async fn lock_for_resume_rules() {
    let fixture = Fixture::new(Interaction::NonInteractive, Answer::Cancelled);
    let cx = &fixture.cx;

    // The record vanished after its lock file was opened.
    let gone = fixture.record(1, Workspace::Generated, "2026-11-09T10:00:00Z");
    fixture.write_idle(&gone).await;
    fs::remove_file(fixture.record_path(&gone.id)).expect("delete the record");
    let error = lock_for_resume(cx, &gone).expect_err("gone");
    assert_eq!(error.code(), ErrorCode::SessionNotFound);

    // The run that owns the session lives: it holds the lock.
    let owned = fixture.owned_record(2, "2026-11-09T11:00:00Z");
    let _owner = fixture.write(&owned).await;
    let error = lock_for_resume(cx, &owned).expect_err("owned");
    assert_eq!(error.code(), ErrorCode::SessionBusy);
    assert_eq!(
        message(&error),
        format!("session {} is in use by run {}", owned.id, owner_run())
    );
}
