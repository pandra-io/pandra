//! A quest's record, lock, and files in the data directory.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_package::Digest;
use pandra_protocol::{FinalAnswer, QuestEvent, QuestId, RecordedQuestEvent, RunId, Tagged};
use pandra_state::testing::quest_record;
use pandra_state::{
    ListedQuest, LockAttempt, QuestDefinition, QuestRecord, RecordProblem, SessionError, Sessions,
    WorkspaceKind, WorkspaceRecord, WorktreeRecord,
};
use pandra_test_support::{TempDir, skip_as_root};

use crate::common::fresh_dirs;

mod inputs;
mod tail;

/// Quest records in a fresh home directory.
struct Fixture {
    _home: TempDir,
    data: PathBuf,
    sessions: Sessions,
}

impl Fixture {
    fn new() -> Self {
        let (home, dirs) = fresh_dirs();
        let sessions = Sessions::open(&dirs).expect("open the sessions");
        Self {
            data: dirs.data_dir().to_path_buf(),
            _home: home,
            sessions,
        }
    }

    /// The quest `id`'s directory.
    fn quest_dir(&self, id: QuestId) -> PathBuf {
        self.data.join("quests").join(id.to_string())
    }
}

fn quest_id(byte: u8) -> QuestId {
    QuestId::from_random_bytes([byte; 16])
}

/// A quest's record with a profile and a schema in its definition, so a round trip reads them,
/// and a control ID and an owner that no quest ID or test process shares, so a reader that mixes
/// them up fails.
fn record(id: QuestId) -> QuestRecord {
    QuestRecord {
        owner_pid: 4242,
        control: RunId::from_random_bytes([9; 16]),
        profile: Some("cross-review".parse().expect("a profile name")),
        workspace: WorkspaceRecord {
            path: "/work/app".to_owned(),
            kind: WorkspaceKind::External,
        },
        definition: QuestDefinition {
            table: Digest::sha256(b"[quests.change]"),
            schemas: BTreeMap::from([("schemas/plan.json".to_owned(), Digest::sha256(b"{}"))]),
        },
        ..quest_record(id)
    }
}

fn quest_event(id: QuestId) -> QuestEvent {
    QuestEvent::Quest {
        name: "change".to_owned(),
        id,
        attempt: 1,
        workspace: "/work/app".to_owned(),
    }
}

fn step_event() -> QuestEvent {
    QuestEvent::Step {
        step: "implement".to_owned(),
        check_of: None,
        member: Some("writer".to_owned()),
        run: None,
        turn: 1,
    }
}

/// `event` as its quest keeps it, at a fixed time.
fn kept(event: QuestEvent) -> RecordedQuestEvent {
    RecordedQuestEvent {
        event,
        recorded_at: "2026-11-19T06:10:03Z".parse().expect("a time"),
    }
}

/// Appends `event` as one JSON line, as the quest's owner does.
fn append(file: &mut fs::File, event: &RecordedQuestEvent) {
    let mut line = serde_json::to_vec(event).expect("serialize");
    line.push(b'\n');
    file.write_all(&line).expect("append");
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn a_new_quest_has_its_record_and_empty_files_only_the_user_can_read() {
    let fixture = Fixture::new();
    let id = quest_id(1);

    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");

    let dir = fixture.quest_dir(id);
    assert_eq!(mode(&dir), 0o700);
    for file in ["quest.json", "events.jsonl", "lines.log"] {
        assert_eq!(mode(&dir.join(file)), 0o600, "{file}");
    }
    assert_eq!(fs::read(dir.join("events.jsonl")).expect("read"), b"");
    assert_eq!(fs::read(dir.join("lines.log")).expect("read"), b"");
    let listed = fixture.sessions.list_quests().expect("list");
    assert!(
        matches!(listed.as_slice(), [ListedQuest::Record(found)] if **found == record(id)),
        "{listed:?}"
    );
}

#[test]
fn a_quests_lock_is_busy_until_its_owner_drops_it() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");

    assert!(matches!(
        fixture.sessions.try_lock_quest(&id).expect("try"),
        LockAttempt::Busy
    ));
    drop(created);
    assert!(matches!(
        fixture.sessions.try_lock_quest(&id).expect("try"),
        LockAttempt::Acquired(_)
    ));
    assert!(matches!(
        fixture.sessions.try_lock_quest(&quest_id(2)).expect("try"),
        LockAttempt::Gone
    ));
}

#[test]
fn an_event_still_being_written_is_not_read_yet() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    let line = serde_json::to_vec(&kept(quest_event(id))).expect("serialize");
    created
        .events
        .write_all(&line[..line.len() / 2])
        .expect("write half a line");

    assert_eq!(
        fixture.sessions.quest_events(&id).expect("read"),
        vec![kept(step_event())]
    );
}

#[test]
fn a_kept_line_that_is_not_an_event_fails_the_read_naming_it() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(quest_event(id)));
    created
        .events
        .write_all(b"{\"type\":\"version\",\"schema_version\":\"1.0\",\"recorded_at\":\"2026-11-19T06:10:03Z\"}\n")
        .expect("append");

    let error = fixture.sessions.quest_events(&id).expect_err("no event");
    let SessionError::Invalid {
        problem: RecordProblem::NotJson(problem),
        ..
    } = &error
    else {
        panic!("not an invalid line: {error:?}");
    };
    assert!(problem.starts_with("line 2 is not an event"), "{problem}");
}

#[test]
fn a_quests_events_over_the_cap_are_invalid_and_name_it() {
    const CAP: u64 = 64 * 1024 * 1024;
    let fixture = Fixture::new();
    let id = quest_id(1);
    let created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    // A file of exactly the cap is read; it holds no whole line, so no event.
    created.events.set_len(CAP).expect("grow the file");
    assert_eq!(
        fixture.sessions.quest_events(&id).expect("at the cap"),
        vec![]
    );
    created.events.set_len(CAP + 1).expect("grow the file");

    let error = fixture
        .sessions
        .quest_events(&id)
        .expect_err("over the cap");
    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::TooLarge { limit: CAP },
                ..
            }
        ),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("67108864"),
        "the message names the cap: {error}"
    );
}

/// A quest's record rewritten by `edit`, given its JSON, which returns the text to write.
fn rewrite(path: &Path, edit: impl FnOnce(serde_json::Value) -> String) {
    let value = serde_json::from_str(&fs::read_to_string(path).expect("read")).expect("JSON");
    fs::write(path, edit(value)).expect("write");
}

/// A row of [`quest_records_of_an_older_form_are_told_apart`]: a quest record rewritten by `edit`,
/// and the problem its reading gives.
struct OlderFormRow {
    name: &'static str,
    edit: fn(serde_json::Value) -> String,
    is_problem: fn(&RecordProblem) -> bool,
    older_form: bool,
}

#[test]
fn quest_records_of_an_older_form_are_told_apart() {
    let fields = |problem: &RecordProblem| matches!(problem, RecordProblem::Fields(_));
    let mismatch = |problem: &RecordProblem| matches!(problem, RecordProblem::Mismatch);
    let rows = [
        OlderFormRow {
            name: "definition removed",
            edit: |mut value| {
                value
                    .as_object_mut()
                    .expect("an object")
                    .remove("definition");
                value.to_string()
            },
            is_problem: fields,
            older_form: true,
        },
        OlderFormRow {
            name: "remove as text",
            edit: |mut value| {
                value["remove"] = "yes".into();
                value.to_string()
            },
            is_problem: fields,
            older_form: true,
        },
        OlderFormRow {
            name: "another quest's id",
            edit: |mut value| {
                value["id"] = quest_id(0xee).to_string().into();
                value.to_string()
            },
            is_problem: mismatch,
            older_form: false,
        },
        OlderFormRow {
            name: "definition removed and another quest's id",
            edit: |mut value| {
                value
                    .as_object_mut()
                    .expect("an object")
                    .remove("definition");
                value["id"] = quest_id(0xee).to_string().into();
                value.to_string()
            },
            is_problem: mismatch,
            older_form: false,
        },
        OlderFormRow {
            name: "an id that is a number",
            edit: |_| r#"{"version": 1, "id": 3}"#.to_owned(),
            is_problem: mismatch,
            older_form: false,
        },
        OlderFormRow {
            name: "not JSON",
            edit: |_| "{".to_owned(),
            is_problem: |problem| matches!(problem, RecordProblem::NotJson(_)),
            older_form: false,
        },
        OlderFormRow {
            name: "a newer version",
            edit: |_| r#"{"version": 2}"#.to_owned(),
            is_problem: |problem| matches!(problem, RecordProblem::Newer { version: 2 }),
            older_form: false,
        },
    ];
    let fixture = Fixture::new();
    for (index, row) in (1..).zip(&rows) {
        let _created = fixture
            .sessions
            .create_quest(&record(quest_id(index)), "")
            .expect("create");
        rewrite(
            &fixture.quest_dir(quest_id(index)).join("quest.json"),
            row.edit,
        );
    }

    let listed = fixture.sessions.list_quests().expect("list");

    assert_eq!(listed.len(), rows.len(), "{listed:?}");
    for ((index, row), listed) in (1..).zip(&rows).zip(&listed) {
        let id = quest_id(index);
        let name = row.name;
        let error = fixture.sessions.read_quest(&id).expect_err(name);
        let SessionError::Invalid { problem, .. } = &error else {
            panic!("{name}: {error:?}");
        };
        assert!((row.is_problem)(problem), "{name}: {problem:?}");
        assert_eq!(
            problem.is_older_form(),
            row.older_form,
            "{name}: {problem:?}"
        );
        assert!(
            matches!(listed, ListedQuest::Invalid { id: found, problem, .. } if *found == id && (row.is_problem)(problem)),
            "{name}: {listed:?}"
        );
    }
}

#[test]
fn an_unreadable_record_is_listed_beside_the_others() {
    if skip_as_root() {
        return;
    }
    let fixture = Fixture::new();
    let _unreadable = fixture
        .sessions
        .create_quest(&record(quest_id(1)), "")
        .expect("create");
    let _healthy = fixture
        .sessions
        .create_quest(&record(quest_id(2)), "")
        .expect("create");
    let path = fixture.quest_dir(quest_id(1)).join("quest.json");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("take the read away");

    let listed = fixture.sessions.list_quests().expect("list");

    assert!(
        matches!(
            listed.as_slice(),
            [
                ListedQuest::Unreadable(SessionError::Io { path: found, .. }),
                ListedQuest::Record(record),
            ] if *found == path && record.id == quest_id(2)
        ),
        "{listed:?}"
    );
}

#[test]
fn a_budgeted_read_takes_no_more_than_its_budget() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    append(&mut created.events, &kept(quest_event(id)));
    let size = fs::metadata(fixture.quest_dir(id).join("events.jsonl"))
        .expect("the events")
        .len();
    let read = |budget: &mut u64| {
        let mut events = Vec::new();
        let whole = fixture
            .sessions
            .visit_quest_events(&id, budget, |event| events.push(event))
            .expect("read");
        (whole, events)
    };

    let mut short = size - 1;
    assert_eq!(read(&mut short), (false, vec![]), "one byte short");
    assert_eq!(short, size - 1, "nothing charged");
    let mut exact = size;
    assert_eq!(
        read(&mut exact),
        (true, vec![kept(step_event()), kept(quest_event(id))]),
        "the whole budget"
    );
    assert_eq!(exact, 0, "the file's size charged");
}

#[test]
fn a_quest_record_reads_back_with_its_own_generated_workspace() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut written = record(id);
    let path = fixture.data.join("workspaces").join(&id.to_string()[..12]);
    written.workspace = WorkspaceRecord {
        path: path.to_str().expect("a UTF-8 path").to_owned(),
        kind: WorkspaceKind::Generated,
    };
    let _created = fixture.sessions.create_quest(&written, "").expect("create");

    assert_eq!(
        fixture.sessions.read_quest(&id).expect("read"),
        Some(written)
    );
    assert_eq!(
        fixture.sessions.read_quest(&quest_id(2)).expect("read"),
        None
    );
}

#[test]
fn a_quest_record_whose_workspace_is_elsewhere_is_invalid() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let worktree = WorkspaceKind::Worktree(WorktreeRecord {
        common_dir: "/work/app/.git".to_owned(),
        branch: format!("pandra/{}", &id.to_string()[..12]),
        start_commit: "01".repeat(20),
    });
    let cases = [
        // Another quest's directory: removal would take that one.
        (
            "a worktree at another path",
            fixture
                .data
                .join("workspaces")
                .join(&quest_id(2).to_string()[..12]),
            worktree,
        ),
        (
            "an external workspace inside the data directory",
            fixture.data.join("sessions"),
            WorkspaceKind::External,
        ),
    ];
    for (case, path, kind) in cases {
        let mut written = record(id);
        written.workspace = WorkspaceRecord {
            path: path.to_str().expect("a UTF-8 path").to_owned(),
            kind,
        };
        let created = fixture.sessions.create_quest(&written, "").expect("create");

        let error = fixture.sessions.read_quest(&id).expect_err(case);
        assert!(
            matches!(
                error,
                SessionError::Invalid {
                    problem: RecordProblem::Inconsistent(_),
                    ..
                }
            ),
            "{case}: {error:?}"
        );
        let listed = fixture.sessions.list_quests().expect("list");
        assert!(
            matches!(listed.as_slice(), [ListedQuest::Invalid { .. }]),
            "{case}: {listed:?}"
        );
        fixture.sessions.remove_quest(created.lock).expect("remove");
    }
}

#[test]
fn a_link_at_a_new_quests_directory_is_refused_and_its_target_left_empty() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let target = TempDir::new();
    fs::create_dir_all(fixture.data.join("quests")).expect("create");
    symlink(target.path(), fixture.quest_dir(id)).expect("plant");

    fixture
        .sessions
        .create_quest(&record(id), "")
        .expect_err("a link is refused");

    assert_eq!(
        fs::read_dir(target.path()).expect("list").count(),
        0,
        "nothing is written through the link"
    );
}

#[test]
fn a_link_at_a_quests_record_or_files_is_refused() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let dir = fixture.quest_dir(id);
    let elsewhere = TempDir::new();
    for file in ["quest.json", "events.jsonl", "lines.log"] {
        let target = elsewhere.path().join(file);
        fs::copy(dir.join(file), &target).expect("copy");
        fs::remove_file(dir.join(file)).expect("remove");
        symlink(&target, dir.join(file)).expect("plant");
    }

    let listed = fixture.sessions.list_quests().expect("list");
    assert!(
        matches!(
            listed.as_slice(),
            [ListedQuest::Invalid {
                problem: RecordProblem::NotJson(_),
                ..
            }]
        ),
        "{listed:?}"
    );
    assert!(
        matches!(
            fixture.sessions.quest_events(&id),
            Err(SessionError::Invalid { .. })
        ),
        "the events"
    );
    assert!(
        matches!(
            fixture.sessions.open_quest_lines(&id),
            Err(SessionError::Invalid { .. })
        ),
        "the lines"
    );
}

#[test]
fn a_link_at_a_quests_directory_or_above_it_is_not_followed() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let elsewhere = TempDir::new();
    let moved = elsewhere.path().join("moved");
    let quests = fixture.data.join("quests");

    // The quest's own directory, whose record cannot be used then, and `quests/` itself, which
    // the quests cannot be read through, moved away and linked to.
    for (linked, record_invalid) in [(fixture.quest_dir(id), true), (quests.clone(), false)] {
        fs::rename(&linked, &moved).expect("move");
        symlink(&moved, &linked).expect("plant");

        let read = fixture.sessions.read_quest(&id);
        let shown = format!("{}: {read:?}", linked.display());
        assert_eq!(
            matches!(read, Err(SessionError::Invalid { .. })),
            record_invalid,
            "{shown}"
        );
        assert_eq!(
            matches!(read, Err(SessionError::Io { .. })),
            !record_invalid,
            "{shown}"
        );
        assert!(
            fixture.sessions.quest_events(&id).is_err(),
            "the events through {}",
            linked.display()
        );
        assert!(fixture.sessions.open_quest_lines(&id).is_err(), "the lines");
        assert!(fixture.sessions.quest_lines_path(&id).is_err(), "the lines");
        let listed = fixture.sessions.list_quests();
        assert!(
            matches!(
                listed.as_deref(),
                Err(_) | Ok([ListedQuest::Invalid { .. }])
            ),
            "{listed:?}"
        );

        fs::remove_file(&linked).expect("remove the link");
        fs::rename(&moved, &linked).expect("move back");
    }

    // A removal through a linked `quests/` deletes nothing; a new quest is not created in it.
    fs::rename(&quests, &moved).expect("move");
    symlink(&moved, &quests).expect("plant");
    fixture
        .sessions
        .remove_quest(created.lock)
        .expect_err("a linked quests directory");
    assert!(moved.join(id.to_string()).is_dir(), "the quest stays");
    fixture
        .sessions
        .create_quest(&record(quest_id(2)), "")
        .expect_err("a linked quests directory");
    assert!(!moved.join(quest_id(2).to_string()).exists());
}

#[test]
fn a_quest_whose_directory_cannot_be_inspected_is_an_io_error() {
    if skip_as_root() {
        return;
    }
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let quests = fixture.data.join("quests");
    fs::set_permissions(&quests, fs::Permissions::from_mode(0o000)).expect("take the search away");

    let read = fixture.sessions.read_quest(&id);

    fs::set_permissions(&quests, fs::Permissions::from_mode(0o700)).expect("give it back");
    assert!(matches!(read, Err(SessionError::Io { .. })), "{read:?}");
}

#[test]
fn a_quests_lines_are_appended_to_the_existing_file() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");

    let mut first = fixture.sessions.open_quest_lines(&id).expect("open");
    first.write_all(b"[implement] approved\n").expect("write");
    let mut second = fixture.sessions.open_quest_lines(&id).expect("open");
    second
        .write_all(b"[review] sent back (1 of 3)\n")
        .expect("write");

    assert_eq!(
        fs::read(fixture.quest_dir(id).join("lines.log")).expect("read"),
        b"[implement] approved\n[review] sent back (1 of 3)\n"
    );
}

#[test]
fn a_missing_lines_file_is_not_created() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let path = fixture.quest_dir(id).join("lines.log");
    fs::remove_file(&path).expect("remove");

    fixture
        .sessions
        .open_quest_lines(&id)
        .expect_err("a missing file");
    assert!(!path.exists(), "the file is not created");
}

#[test]
fn removing_a_quest_deletes_its_directory_and_its_lock_file() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");

    fixture.sessions.remove_quest(created.lock).expect("remove");

    assert!(!fixture.quest_dir(id).exists(), "the directory");
    assert!(
        !fixture
            .data
            .join("locks")
            .join(format!("quest-{id}.lock"))
            .exists(),
        "the lock file"
    );
    assert!(fixture.sessions.list_quests().expect("list").is_empty());
}

#[test]
fn a_resumed_quest_drops_a_partial_event_and_ends_a_partial_line() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    append(&mut created.events, &kept(quest_event(id)));
    let complete = fs::read(fixture.quest_dir(id).join("events.jsonl")).expect("read");
    created
        .events
        .write_all(br#"{"type":"step""#)
        .expect("write half a line");
    let lines = fixture.quest_dir(id).join("lines.log");
    fs::write(&lines, "[a] $ echo\n[a] half").expect("write the lines");
    drop(created);
    let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest's lock is free");
    };
    let mut resumed = record(id);
    resumed.owner_pid = 5151;
    let mut budget = 1_000_000;

    let mut events = fixture
        .sessions
        .resume_quest(&lock, &resumed, None, &mut budget)
        .expect("resume");
    append(&mut events, &kept(step_event()));

    let mut expected = complete.clone();
    expected.extend(serde_json::to_vec(&kept(step_event())).expect("serialize"));
    expected.push(b'\n');
    assert_eq!(
        fs::read(fixture.quest_dir(id).join("events.jsonl")).expect("read"),
        expected
    );
    assert_eq!(
        fs::read_to_string(&lines).expect("read"),
        "[a] $ echo\n[a] half\n"
    );
    let read_back = 1_000_000 - budget;
    assert!(
        read_back > 0 && read_back <= u64::try_from(complete.len() + 14).expect("fits"),
        "the bytes read back are charged: {read_back}"
    );
    assert_eq!(
        fixture.sessions.read_quest(&id).expect("read"),
        Some(resumed)
    );
}

#[test]
fn a_partial_event_longer_than_a_read_back_is_dropped_alone() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    append(&mut created.events, &kept(quest_event(id)));
    // A complete answer longer than one read back, so the last newline is found past the start of
    // the file.
    append(
        &mut created.events,
        &kept(QuestEvent::Answer(Tagged {
            step: Some("a".to_owned()),
            event: FinalAnswer {
                text: Some("y".repeat(100 * 1024)),
                data: None,
            },
        })),
    );
    let complete = fs::read(fixture.quest_dir(id).join("events.jsonl")).expect("read");
    // An answer cut in its write, longer than one read back from the end.
    let partial = format!(
        r#"{{"type":"answer","step":"a","text":"{}"#,
        "x".repeat(200 * 1024)
    );
    created
        .events
        .write_all(partial.as_bytes())
        .expect("write a long half line");
    drop(created);
    let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest's lock is free");
    };
    let mut budget = 1_000_000;

    fixture
        .sessions
        .resume_quest(&lock, &record(id), None, &mut budget)
        .expect("resume");

    assert_eq!(
        fs::read(fixture.quest_dir(id).join("events.jsonl")).expect("read"),
        complete
    );
    assert!(
        1_000_000 - budget > 200 * 1024,
        "every chunk read back is charged: {budget}"
    );
}

#[test]
fn a_take_over_that_cannot_use_the_lines_changes_nothing() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    created
        .events
        .write_all(br#"{"type":"step""#)
        .expect("write half a line");
    drop(created);
    let dir = fixture.quest_dir(id);
    fs::remove_file(dir.join("lines.log")).expect("remove the lines");
    let before: Vec<Vec<u8>> = ["quest.json", "events.jsonl"]
        .iter()
        .map(|file| fs::read(dir.join(file)).expect("read"))
        .collect();
    let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest's lock is free");
    };
    let mut resumed = record(id);
    resumed.owner_pid = 5151;

    fixture
        .sessions
        .resume_quest(&lock, &resumed, None, &mut 1_000_000)
        .expect_err("no lines file");

    let after: Vec<Vec<u8>> = ["quest.json", "events.jsonl"]
        .iter()
        .map(|file| fs::read(dir.join(file)).expect("read"))
        .collect();
    assert_eq!(after, before);
}

#[test]
fn an_event_that_does_not_parse_names_its_line() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    append(&mut created.events, &kept(step_event()));
    // An empty line still counts as a line of the file.
    created
        .events
        .write_all(b"\nnot an event\n")
        .expect("write the lines");

    let error = fixture.sessions.quest_events(&id).expect_err("invalid");

    assert!(
        matches!(
            &error,
            SessionError::Invalid {
                problem: RecordProblem::NotJson(reason),
                ..
            } if reason.starts_with("line 3 is not an event: ")
        ),
        "{error:?}"
    );
}

#[test]
fn a_take_over_reads_events_up_to_the_cap_and_refuses_them_past_it() {
    const CAP: u64 = 64 * 1024 * 1024;
    let fixture = Fixture::new();
    let id = quest_id(1);
    drop(
        fixture
            .sessions
            .create_quest(&record(id), "")
            .expect("create"),
    );
    let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest's lock is free");
    };
    let events = fixture.quest_dir(id).join("events.jsonl");
    // Each file ends with a newline, so a take-over keeps it whole; the budget is no limit.
    let grow = |size: u64| {
        let file = fs::OpenOptions::new()
            .append(true)
            .open(&events)
            .expect("open the events");
        file.set_len(size - 1).expect("grow the file");
        (&file).write_all(b"\n").expect("end the line");
    };
    grow(CAP);
    let mut budget = u64::MAX;
    fixture
        .sessions
        .resume_quest(&lock, &record(id), None, &mut budget)
        .expect("events of exactly the cap");
    grow(CAP + 1);

    let error = fixture
        .sessions
        .resume_quest(&lock, &record(id), None, &mut budget)
        .expect_err("events over the cap");

    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::TooLarge { limit: CAP },
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_record_with_unknown_fields_reads_as_without_them() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let mut written = record(id);
    let path = fixture.data.join("workspaces").join(&id.to_string()[..12]);
    written.workspace = WorkspaceRecord {
        path: path.to_str().expect("a UTF-8 path").to_owned(),
        kind: WorkspaceKind::Worktree(WorktreeRecord {
            common_dir: "/work/app/.git".to_owned(),
            branch: format!("pandra/{}", &id.to_string()[..12]),
            start_commit: "01".repeat(20),
        }),
    };
    let _created = fixture.sessions.create_quest(&written, "").expect("create");
    let before = fixture.sessions.read_quest(&id).expect("read");

    pandra_test_support::add_unknown_fields(
        &fixture.quest_dir(id).join("quest.json"),
        &["", "/workspace", "/workspace/kind/worktree", "/definition"],
    );

    assert_eq!(fixture.sessions.read_quest(&id).expect("read"), before);
}
