//! A quest's request and the input files of its checks.

use std::fs;
use std::io::Write as _;

use pandra_fs::{Dirs, EnvVars};
use pandra_state::{LockAttempt, RecordProblem, SessionError, Sessions};
use pandra_test_support::{CHILD_ENV, ChildTest, TempDir};

use super::{Fixture, mode, quest_id, record};

#[test]
fn a_quest_keeps_its_request_only_the_user_can_read() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let request = "Add --json to `guild list`, ré-écrit.\n";

    let _created = fixture
        .sessions
        .create_quest(&record(id), request)
        .expect("create");

    let path = fixture.quest_dir(id).join("request.txt");
    assert_eq!(mode(&path), 0o600);
    assert_eq!(
        fixture.sessions.quest_request(&id, 1024).expect("read"),
        request
    );
}

#[test]
fn a_request_past_its_bound_is_refused() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    // The bound falls inside the two bytes of `é`, so a cut by characters would differ.
    let request = "abcé";
    let _created = fixture
        .sessions
        .create_quest(&record(id), request)
        .expect("create");

    assert_eq!(
        fixture
            .sessions
            .quest_request(&id, 5)
            .expect("at the bound"),
        request
    );
    let error = fixture
        .sessions
        .quest_request(&id, 4)
        .expect_err("one byte past the bound");
    assert!(
        matches!(
            error,
            SessionError::Invalid {
                problem: RecordProblem::TooLarge { limit: 4 },
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_fifo_at_the_request_is_refused_without_blocking() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let path = fixture.quest_dir(id).join("request.txt");
    fs::remove_file(&path).expect("remove");
    let status = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    let error = fixture
        .sessions
        .quest_request(&id, 1024)
        .expect_err("a FIFO");
    assert!(
        matches!(&error, SessionError::Invalid { path: found, .. } if *found == path),
        "{error:?}"
    );
}

#[test]
fn a_quest_input_file_is_private_and_goes_when_dropped() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let _created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let name = "tests".parse().expect("a check name");

    let (input, mut file) = fixture
        .sessions
        .create_quest_input(&id, 1, &name)
        .expect("create the input file");
    file.write_all(b"{}").expect("write");

    let path = fixture.quest_dir(id).join("input-1-tests.json");
    assert_eq!(input.path(), path);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(fs::read(&path).expect("read"), b"{}");
    fixture
        .sessions
        .create_quest_input(&id, 1, &name)
        .expect_err("the path is taken");
    assert_eq!(fs::read(&path).expect("read"), b"{}", "left in place");
    drop(input);
    assert!(!path.exists(), "removed with its handle");
    assert_eq!(
        fixture.sessions.read_quest(&id).expect("read"),
        Some(record(id))
    );
}

#[test]
fn a_take_over_removes_a_dead_owner_s_input_files_and_the_next_attempt_names_its_own() {
    let fixture = Fixture::new();
    let id = quest_id(1);
    let created = fixture
        .sessions
        .create_quest(&record(id), "")
        .expect("create");
    let (input, _file) = fixture
        .sessions
        .create_quest_input(&id, 1, &"tests".parse().expect("a check name"))
        .expect("create the input file");
    let path = input.path().to_owned();
    // An owner that died never dropped its handle.
    std::mem::forget(input);
    drop(created);
    let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
        panic!("the quest's lock is free");
    };

    fixture
        .sessions
        .resume_quest(&lock, &record(id), None, &mut 1_000_000)
        .expect("resume");

    assert!(!path.exists(), "removed at the take-over");
    let (next, _file) = fixture
        .sessions
        .create_quest_input(&id, 2, &"tests".parse().expect("a check name"))
        .expect("the next attempt's script creates its own");
    assert_ne!(
        next.path(),
        path,
        "a script that outlived its owner never reaches the next attempt's file"
    );
}

/// The variable that names the working directory of [`relative_home_role`].
const WORKING_DIR: &str = "PANDRA_TEST_WORKING_DIR";

#[test]
fn an_input_file_path_is_absolute_under_a_relative_home() {
    let dir = TempDir::new();
    let id = quest_id(1);
    let expected = fs::canonicalize(dir.path())
        .expect("canonicalize")
        .join("home/.local/share/pandra/quests")
        .join(id.to_string())
        .join("input-1-tests.json");

    let mut child = ChildTest::spawn(
        "quests::inputs::relative_home_role",
        "relative-home",
        &[(WORKING_DIR, dir.path().as_os_str())],
    );

    child.wait_line(expected.to_str().expect("a UTF-8 path"));
    assert!(child.wait().success());
}

/// The child half of the relative home: works in the directory the parent names, with the data
/// directory under `HOME=home`, and prints the path of a quest's input file.
#[test]
#[ignore = "runs only as a child of the test of a relative home, since it changes its working directory"]
fn relative_home_role() {
    if std::env::var(CHILD_ENV).as_deref() != Ok("relative-home") {
        return;
    }
    let dir = std::env::var_os(WORKING_DIR).expect("the working directory");
    std::env::set_current_dir(dir).expect("enter the working directory");
    let dirs = Dirs::from_env(&EnvVars::from_vars([("HOME".into(), "home".into())])).expect("dirs");
    let sessions = Sessions::open(&dirs).expect("open the sessions");
    let id = quest_id(1);
    let _created = sessions.create_quest(&record(id), "").expect("create");

    let (input, _file) = sessions
        .create_quest_input(&id, 1, &"tests".parse().expect("a check name"))
        .expect("create the input file");

    println!("{}", input.path().display());
}

#[test]
fn a_take_over_rewrites_the_request_it_is_given() {
    let rows: [(&str, Option<&str>, &str); 2] = [
        ("a new request", Some("hi\n\nmore"), "hi\n\nmore"),
        ("no request", None, "hi"),
    ];
    for (label, request, expected) in rows {
        let fixture = Fixture::new();
        let id = quest_id(1);
        drop(
            fixture
                .sessions
                .create_quest(&record(id), "hi")
                .expect("create"),
        );
        let LockAttempt::Acquired(lock) = fixture.sessions.try_lock_quest(&id).expect("try") else {
            panic!("{label}: the quest's lock is free");
        };

        fixture
            .sessions
            .resume_quest(&lock, &record(id), request, &mut 1_000_000)
            .expect("resume");

        assert_eq!(
            fixture.sessions.quest_request(&id, 1024).expect("read"),
            expected,
            "{label}"
        );
        assert_eq!(
            mode(&fixture.quest_dir(id).join("request.txt")),
            0o600,
            "{label}"
        );
    }
}
