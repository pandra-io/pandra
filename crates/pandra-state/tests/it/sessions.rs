//! Sessions that share a harness home, a workspace, or both, and the records that say so.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use pandra_protocol::{
    ErrorCode, ErrorObject, FinalAnswer, Issue, IssueCode, Origin, Outcome, QuestId, RunId,
    RunResult, RunSkills, SessionId, StreamEvent, Usage,
};
use pandra_state::testing::{self, session_record};
use pandra_state::{
    Listed, LockAttempt, MayShare, NoPackageUsers, RecordProblem, Resource, RunRecord,
    SessionError, SessionRecord, SessionSkills, Sessions, Store, UsersOfId, WorkspaceKind,
    WorkspaceOwner, WorkspaceRecord, generated_workspace_dir,
};
use pandra_test_support::{CHILD_ENV, ChildTest, limit_file_size};
use serde_json::Value;

use crate::common::StoreFixture;

/// Session records in a fresh home directory.
struct Fixture {
    base: StoreFixture,
    sessions: Sessions,
}

impl std::ops::Deref for Fixture {
    type Target = StoreFixture;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl Fixture {
    fn new() -> Self {
        let base = StoreFixture::new();
        let sessions = base.open_sessions();
        Self { base, sessions }
    }

    /// Creates `record` as a run does.
    fn create(&self, record: &SessionRecord) {
        let lock = self.lock();
        let session_lock = self
            .sessions
            .lock_new_session(&record.id)
            .expect("lock the session");
        self.sessions
            .create_session(&lock, &session_lock, record)
            .expect("create");
    }

    /// A generated session `id` whose workspace is the one of the quest `quest` (else of its
    /// harness home's owner) and whose harness home is the one of `home` (its own when `None`).
    fn record(
        &self,
        id: SessionId,
        home: Option<SessionId>,
        quest: Option<QuestId>,
    ) -> SessionRecord {
        let owner = match quest {
            Some(quest) => WorkspaceOwner::Quest(quest),
            None => WorkspaceOwner::Session(home.unwrap_or(id)),
        };
        SessionRecord {
            workspace: WorkspaceRecord {
                path: generated_workspace_dir(self.dirs.data_dir(), &owner)
                    .to_str()
                    .expect("a UTF-8 path")
                    .to_owned(),
                kind: WorkspaceKind::Generated,
            },
            shares_with: home,
            workspace_quest: quest,
            ..session_record(self.dirs.data_dir(), id)
        }
    }

    /// The IDs of the sessions sharing `resource` with `record`.
    fn sharing(&self, record: &SessionRecord, resource: Resource) -> Vec<SessionId> {
        self.sessions
            .sharing(record, resource)
            .expect("list")
            .into_iter()
            .map(|other| other.id)
            .collect()
    }
}

fn session_id(byte: u8) -> SessionId {
    SessionId::from_random_bytes([byte; 16])
}

fn quest_id(byte: u8) -> QuestId {
    QuestId::from_random_bytes([byte; 16])
}

#[test]
fn workspace_quest_round_trips_and_is_left_out_when_absent() {
    let fixture = Fixture::new();
    let (plain_id, member_id) = (session_id(1), session_id(2));
    let plain = fixture.record(plain_id, None, None);
    let member = fixture.record(member_id, None, Some(quest_id(7)));
    fixture.create(&plain);
    fixture.create(&member);

    assert_eq!(
        fixture.sessions.read(&member_id).expect("read"),
        Some(member)
    );
    let file = fixture
        .dirs
        .data_dir()
        .join("sessions")
        .join(plain_id.to_string())
        .join("session.json");
    let written: Value = serde_json::from_slice(&fs::read(file).expect("read")).expect("JSON");
    assert_eq!(
        written.get("workspace_quest"),
        None,
        "a record without it leaves it out"
    );
}

#[test]
fn a_quest_session_works_in_the_quests_directory_not_its_own() {
    let fixture = Fixture::new();
    let broken = session_id(3);
    let mut record = fixture.record(broken, None, Some(quest_id(7)));
    record.workspace.path =
        generated_workspace_dir(fixture.dirs.data_dir(), &WorkspaceOwner::Session(broken))
            .to_str()
            .expect("a UTF-8 path")
            .to_owned();
    fixture.create(&record);
    let error = fixture.sessions.read(&broken).expect_err("broken");
    assert!(matches!(error, SessionError::Invalid { .. }), "{error:?}");
}

#[test]
fn a_quests_sessions_share_its_workspace_whatever_their_labels_and_not_their_homes() {
    let fixture = Fixture::new();
    let quest = quest_id(7);
    let (first, second, other) = (session_id(1), session_id(2), session_id(4));
    let first_record = fixture.record(first, None, Some(quest));
    // A session a TUI conversation switch created from the second: it records no quest.
    let mut second_record = fixture.record(second, None, Some(quest));
    second_record.guild = None;
    fixture.create(&first_record);
    fixture.create(&second_record);
    // Another quest's session, whose short ID differs, shares nothing.
    fixture.create(&fixture.record(other, None, Some(quest_id(8))));

    assert_eq!(
        fixture.sharing(&first_record, Resource::Workspace),
        [second]
    );
    assert_eq!(fixture.sharing(&first_record, Resource::Home), []);
    let may_share = |record, resource| fixture.sessions.may_share(record, resource).expect("list");
    assert_eq!(
        may_share(&first_record, Resource::Workspace),
        MayShare::Sessions
    );
    assert_eq!(may_share(&first_record, Resource::Home), MayShare::Nobody);
    let second_dir = fixture
        .dirs
        .data_dir()
        .join("sessions")
        .join(second.to_string());
    fs::remove_dir_all(second_dir).expect("remove the second session");
    assert_eq!(
        may_share(&first_record, Resource::Workspace),
        MayShare::Nobody
    );
}

#[test]
fn a_session_with_shares_with_shares_both() {
    let fixture = Fixture::new();
    let (launch, tui) = (session_id(1), session_id(2));
    let launch_record = fixture.record(launch, None, None);
    fixture.create(&launch_record);
    fixture.create(&fixture.record(tui, Some(launch), None));

    assert_eq!(fixture.sharing(&launch_record, Resource::Workspace), [tui]);
    assert_eq!(fixture.sharing(&launch_record, Resource::Home), [tui]);
    let may_share = |resource| {
        fixture
            .sessions
            .may_share(&launch_record, resource)
            .expect("list")
    };
    assert_eq!(may_share(Resource::Workspace), MayShare::Sessions);
    assert_eq!(may_share(Resource::Home), MayShare::Sessions);
}

#[test]
fn a_session_with_both_fields_shares_its_home_with_one_and_its_workspace_with_the_quest() {
    let fixture = Fixture::new();
    let quest = quest_id(7);
    let (first, later, tui) = (session_id(1), session_id(2), session_id(3));
    fixture.create(&fixture.record(first, None, Some(quest)));
    fixture.create(&fixture.record(later, None, Some(quest)));
    let tui_record = fixture.record(tui, Some(later), Some(quest));
    fixture.create(&tui_record);

    assert_eq!(fixture.sharing(&tui_record, Resource::Home), [later]);
    assert_eq!(
        fixture.sharing(&tui_record, Resource::Workspace),
        [first, later]
    );
}

/// The events a run keeps, one of each kind.
fn ending_events(session: SessionId) -> Vec<StreamEvent> {
    vec![
        StreamEvent::Warning(Issue {
            code: IssueCode::PermissionDenied,
            message: "1 permission request was denied: Bash".to_owned(),
            details: None,
        }),
        StreamEvent::Answer(FinalAnswer {
            text: Some("Done.\nTwo lines.".to_owned()),
            data: Some(serde_json::json!({ "ok": true })),
        }),
        StreamEvent::Error(ErrorObject {
            code: ErrorCode::HarnessFailed,
            origin: Origin::Harness,
            message: "the harness failed".to_owned(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
        }),
        StreamEvent::Result(RunResult {
            refused_beyond_limit: 0,
            session_id: Some(session),
            outcome: Outcome::Failed,
            exit_code: 1,
            usage: Usage {
                input_tokens: Some(10),
                output_tokens: None,
                cached_input_tokens: None,
                cost_usd: Some(0.25),
            },
            skills: None,
        }),
    ]
}

/// The kept events file of `run` in `session`.
fn events_file(fixture: &Fixture, session: SessionId, run: RunId) -> PathBuf {
    fixture
        .dirs
        .data_dir()
        .join("sessions")
        .join(session.to_string())
        .join("runs")
        .join(run.to_string())
        .join("events.jsonl")
}

#[test]
fn kept_events_read_back_as_written() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    let events = ending_events(session);
    fixture
        .sessions
        .keep_events(&session, &run, &events)
        .expect("keep");

    assert_eq!(
        fixture.sessions.kept_events(&session, &run).expect("read"),
        Some(events)
    );
}

#[test]
fn kept_events_only_the_user_can_read() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    fixture
        .sessions
        .keep_events(&session, &run, &ending_events(session))
        .expect("keep");

    let file = events_file(&fixture, session, run);
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().expect("the run's directory")), 0o700);
}

#[test]
fn a_run_without_kept_events_reads_as_none() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    assert_eq!(
        fixture.sessions.kept_events(&session, &run).expect("read"),
        None
    );
}

#[test]
fn kept_events_that_are_not_a_regular_file_are_invalid_without_blocking() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    let file = events_file(&fixture, session, run);
    fs::create_dir_all(file.parent().expect("the run's directory")).expect("create");
    let made = Command::new("mkfifo")
        .arg(&file)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo failed");

    let error = fixture
        .sessions
        .kept_events(&session, &run)
        .expect_err("a FIFO");
    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::NotJson(_),
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_kept_line_that_is_not_an_event_is_invalid() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    fixture
        .sessions
        .keep_events(&session, &run, &ending_events(session))
        .expect("keep");
    let file = events_file(&fixture, session, run);
    let mut text = fs::read_to_string(&file).expect("read");
    text.push_str("{\"type\":\"nonsense\"}\n");
    fs::write(&file, text).expect("write");

    let error = fixture
        .sessions
        .kept_events(&session, &run)
        .expect_err("a bad line");
    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::NotJson(_),
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn kept_events_go_with_their_session() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    fixture.create(&fixture.record(session, None, None));
    fixture
        .sessions
        .keep_events(&session, &run, &ending_events(session))
        .expect("keep");

    let store = Store::open(&fixture.dirs).expect("open the store");
    let lock = fixture.lock();
    let session_lock = match fixture.sessions.try_lock_session(&session).expect("lock") {
        LockAttempt::Acquired(lock) => lock,
        other => panic!("the session is free: {other:?}"),
    };
    let record = fixture
        .sessions
        .read(&session)
        .expect("read")
        .expect("a record");
    let _finished = fixture
        .sessions
        .finish_removal(&lock, session_lock, &record, &store, &NoPackageUsers)
        .expect("remove");

    assert!(
        !events_file(&fixture, session, run).exists(),
        "the kept events are removed with the session"
    );
}

/// The file of the owner's standard error for `run` in `session`.
fn owner_stderr_file(fixture: &Fixture, session: SessionId, run: RunId) -> PathBuf {
    events_file(fixture, session, run).with_file_name("stderr.log")
}

/// Asserts that `result` is the refusal of a path that is already taken.
fn assert_taken(result: Result<fs::File, SessionError>) {
    match result {
        Err(SessionError::Io { source, .. }) => {
            assert_eq!(
                source.kind(),
                std::io::ErrorKind::AlreadyExists,
                "the path is taken"
            );
        }
        other => panic!("the path is taken: {other:?}"),
    }
}

#[test]
fn the_owners_stderr_file_is_new_and_only_the_user_can_read_it() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));

    let mut file = fixture
        .sessions
        .create_owner_stderr(&session, &run)
        .expect("create");
    file.write_all(b"error: the harness failed\n")
        .expect("write");

    let path = owner_stderr_file(&fixture, session, run);
    assert_eq!(
        fs::read(&path).expect("read"),
        b"error: the harness failed\n"
    );
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().expect("the run's directory")), 0o700);
}

#[test]
fn an_owners_stderr_file_already_there_is_refused_and_left_as_it_was() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    let path = owner_stderr_file(&fixture, session, run);
    fs::create_dir_all(path.parent().expect("the run's directory")).expect("create");
    fs::write(&path, "planted\n").expect("plant");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");

    assert_taken(fixture.sessions.create_owner_stderr(&session, &run));

    assert_eq!(fs::read(&path).expect("read"), b"planted\n");
    assert_eq!(
        fs::metadata(&path).expect("metadata").permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn a_link_at_the_owners_stderr_file_is_refused_and_its_target_never_created() {
    let fixture = Fixture::new();
    let (session, run) = (session_id(1), RunId::from_random_bytes([7; 16]));
    let path = owner_stderr_file(&fixture, session, run);
    fs::create_dir_all(path.parent().expect("the run's directory")).expect("create");
    let target = fixture.dirs.data_dir().join("elsewhere.log");
    symlink(&target, &path).expect("plant a link");

    assert_taken(fixture.sessions.create_owner_stderr(&session, &run));

    assert!(!target.exists(), "nothing is written through the link");
}

impl Fixture {
    /// The record file of the session `id`.
    fn record_file(&self, id: SessionId) -> PathBuf {
        self.dirs
            .data_dir()
            .join("sessions")
            .join(id.to_string())
            .join("session.json")
    }

    /// Makes the record of the session `id` one of an older form: a field holds a value of
    /// another type.
    fn make_unusable(&self, id: SessionId) {
        let file = self.record_file(id);
        let text = fs::read_to_string(&file).expect("read the record");
        assert!(text.contains(r#""resumable": false"#), "{text}");
        fs::write(
            &file,
            text.replace(r#""resumable": false"#, r#""resumable": "yes""#),
        )
        .expect("write the record");
    }
}

/// A session ID whose first 12 characters, and so its short ID, are those of
/// `session_id(byte)`, while the rest differ.
fn same_short_id(byte: u8, rest: u8) -> SessionId {
    let mut bytes = [rest; 16];
    bytes[..6].fill(byte);
    SessionId::from_random_bytes(bytes)
}

#[test]
fn an_invalid_listing_names_the_session() {
    let fixture = Fixture::new();
    let id = session_id(1);
    let file = fixture.record_file(id);
    fs::create_dir_all(file.parent().expect("the session's directory")).expect("create");
    fs::write(&file, "{}").expect("plant");

    let listed = fixture.sessions.list().expect("list");
    assert!(
        matches!(listed.as_slice(), [Listed::Invalid { id: listed_id, .. }] if *listed_id == id),
        "{listed:?}"
    );
}

#[test]
fn users_of_an_id() {
    let fixture = Fixture::new();
    let unusable = session_id(1);
    fixture.create(&fixture.record(unusable, None, None));
    fixture.make_unusable(unusable);
    // Its own home and an external workspace, under an ID with the same short ID.
    let external = same_short_id(1, 2);
    assert_eq!(external.short(), unusable.short());
    let mut external_record = fixture.record(external, None, None);
    external_record.workspace = WorkspaceRecord {
        path: "/work/app".to_owned(),
        kind: WorkspaceKind::External,
    };
    fixture.create(&external_record);
    let users = || fixture.sessions.users_of_id(&unusable).expect("list");

    assert_eq!(
        users(),
        UsersOfId {
            home: false,
            workspace: false
        }
    );

    // A generated workspace named by the same short ID, and its own home.
    let generated = same_short_id(1, 3);
    fixture.create(&fixture.record(generated, None, None));
    assert_eq!(
        users(),
        UsersOfId {
            home: false,
            workspace: true
        }
    );

    fs::remove_dir_all(
        fixture
            .record_file(generated)
            .parent()
            .expect("its directory"),
    )
    .expect("remove the generated session");
    // A session of the same TUI run, whose home and workspace are the unusable session's.
    fixture.create(&fixture.record(session_id(4), Some(unusable), None));
    assert_eq!(
        users(),
        UsersOfId {
            home: true,
            workspace: true
        }
    );
}

#[test]
fn taking_an_unusable_session_removes_its_directory_and_lock() {
    let fixture = Fixture::new();
    let id = session_id(1);
    fixture.create(&fixture.record(id, None, None));
    fixture.make_unusable(id);
    let data = fixture.dirs.data_dir();
    let lock_file = data.join("locks").join(format!("session-{id}.lock"));
    assert!(lock_file.exists());
    let LockAttempt::Acquired(session_lock) = fixture.sessions.try_lock_session(&id).expect("try")
    else {
        panic!("the session's lock is free");
    };

    let pending = {
        let lock = fixture.lock();
        fixture
            .sessions
            .take_unreadable(&lock, session_lock)
            .expect("take")
            .expect("a directory to take")
    };
    pending.finish().expect("delete");

    assert!(fs::symlink_metadata(data.join("sessions").join(id.to_string())).is_err());
    assert!(!lock_file.exists());
    assert_eq!(
        fs::read_dir(data.join("tmp")).expect("list").count(),
        0,
        "nothing is left in tmp/"
    );
}

/// A run that switched through many sessions keeps lists that fill what its record leaves, and
/// the record still reads back.
#[test]
fn a_run_record_at_the_lists_budget_reads_back() {
    let fixture = Fixture::new();
    let id = RunId::from_random_bytes([7; 16]);
    let mut record = testing::run_record(id);
    // About 4 MB of session IDs, 40 bytes each as written, which leave the lists far less than
    // their 1 MiB of the 4 MiB read: 1 MiB of them by `record_bytes` takes about 0.4 MB.
    record.sessions_activated = (0..100_000_u32)
        .map(|i| {
            let mut bytes = [0; 16];
            bytes[..4].copy_from_slice(&i.to_be_bytes());
            SessionId::from_random_bytes(bytes)
        })
        .collect();
    let room = (1 << 20).min(record.skills_room());
    // One-byte names, which cost the most in the record for their bytes.
    let names = || vec!["a".to_owned(); 50];
    let mut left = room;
    for session in record.sessions_activated.clone() {
        let object = SessionSkills {
            session_id: session,
            skills: RunSkills {
                loaded: names(),
                preloaded: names(),
                not_loaded: names(),
                loaded_in_run: names(),
            },
        };
        let Some(after) = left.checked_sub(object.record_bytes()) else {
            break;
        };
        left = after;
        record.skills.push(object);
    }
    assert!(
        left < room / 10,
        "the lists fill the room: {left} of {room} left"
    );

    fixture.sessions.write_run(&record).expect("written");

    assert_eq!(
        fixture.sessions.read_run(&id).expect("read back"),
        Some(record)
    );
}

impl Fixture {
    /// The file of the run record `id`.
    fn run_file(&self, id: RunId) -> PathBuf {
        self.dirs.data_dir().join("run").join(format!("{id}.json"))
    }

    /// Writes the run record `record` and returns the length of its file.
    fn written_run(&self, record: &RunRecord) -> u64 {
        self.sessions.write_run(record).expect("written");
        fs::metadata(self.run_file(record.id))
            .expect("the run's record")
            .len()
    }
}

/// What the lists may take is what a reader's 4 MiB leaves past the record as written without
/// them and the 1,024 bytes kept for the run's end, whatever lists the record holds already.
#[test]
fn the_lists_room_is_what_a_read_leaves_of_the_record_as_written() {
    let fixture = Fixture::new();
    let mut record = testing::run_record(RunId::from_random_bytes([8; 16]));
    let written = fixture.written_run(&record);
    let room =
        |record: &RunRecord| u64::try_from(record.skills_room()).expect("a room fits in 64 bits");

    assert_eq!(room(&record) + written + 1024, 4 * 1024 * 1024);
    let empty = room(&record);
    record.skills.push(SessionSkills {
        session_id: session_id(1),
        skills: RunSkills {
            loaded: vec!["review".to_owned()],
            preloaded: Vec::new(),
            not_loaded: vec!["lint".to_owned()],
            loaded_in_run: vec!["review".to_owned()],
        },
    });
    assert_eq!(room(&record), empty, "the lists held take no room");
}

/// A run record whose size is exactly what the budget has left is read, and charged in full.
#[test]
fn a_run_record_the_budget_holds_is_read_and_charged() {
    let fixture = Fixture::new();
    let record = testing::run_record(RunId::from_random_bytes([9; 16]));
    let mut budget = fixture.written_run(&record);

    let read = fixture.sessions.read_run_within(&record.id, &mut budget);

    assert_eq!(read.expect("read"), Some(record));
    assert_eq!(budget, 0);
}

/// A run record a byte larger than what the budget has left is refused, unread and uncharged.
#[test]
fn a_run_record_past_the_budget_is_refused_uncharged() {
    let fixture = Fixture::new();
    let record = testing::run_record(RunId::from_random_bytes([10; 16]));
    let short = fixture.written_run(&record) - 1;
    let mut budget = short;

    let error = fixture
        .sessions
        .read_run_within(&record.id, &mut budget)
        .expect_err("past the budget");

    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::TooLarge { limit },
                ..
            } if limit == short
        ),
        "{error:?}"
    );
    assert_eq!(budget, short);
}

/// The role [`a_session_whose_record_cannot_be_written_leaves_nothing_behind`] plays in its own
/// child process.
const FULL_DISK_ROLE: &str = "full-disk";

/// The largest file the child may write: more than the preloaded text, less than the session's
/// record.
const FILE_SIZE_LIMIT: u64 = 256;

/// A session that preloads skills, whose record cannot be written after its text was, as on a
/// full disk, leaves neither the text nor its directory. The test runs itself again as a child
/// process, which alone takes the file-size limit, creates the session there, and prints the
/// error and whether the session's directory is left.
#[test]
fn a_session_whose_record_cannot_be_written_leaves_nothing_behind() {
    if std::env::var(CHILD_ENV).as_deref() != Ok(FULL_DISK_ROLE) {
        let mut child = ChildTest::rerun(
            "sessions::a_session_whose_record_cannot_be_written_leaves_nothing_behind",
            FULL_DISK_ROLE,
            &[],
        );
        child.wait_line("io error: true, session directory left: false");
        assert!(child.wait().success());
        return;
    }
    let fixture = Fixture::new();
    let record = fixture.record(session_id(1), None, None);
    let lock = fixture.lock();
    let session_lock = fixture
        .sessions
        .lock_new_session(&record.id)
        .expect("lock the session");
    let _limit = limit_file_size(FILE_SIZE_LIMIT);

    let error = fixture
        .sessions
        .create_session_preloading(&lock, &session_lock, &record, "Preloaded.\n")
        .expect_err("the record is past the limit");

    let left = fixture
        .dirs
        .data_dir()
        .join("sessions")
        .join(record.id.to_string())
        .exists();
    println!(
        "io error: {}, session directory left: {left}",
        matches!(error, SessionError::Io { .. })
    );
}
