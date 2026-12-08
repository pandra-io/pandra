//! `session remove --force` of a session whose record is of an older form: what its ID names goes,
//! what readable sessions use stays, and anything else unusable is refused as before.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pandra_ops::session::{
    RemoveRefusal, RemoveSessionsRequest, Removed, list_sessions, remove_session_in, session_rm,
};
use pandra_ops::{Force, PlannedWorkspace, SessionPackage, allocate_session_id};
use pandra_protocol::{ErrorCode, Event, IssueCode, LockKind, SessionId};
use pandra_state::{Environments, Store, external_workspace, launch_dir};
use pandra_test_support::{GitFixture, git_env, skip_as_root};
use serde_json::json;

use crate::common::{Recorder, command_with_env};
use crate::remove::{Fixture, INTERRUPTED};

/// The harness home of `id`, which a run would have made.
fn home(fixture: &Fixture, id: &SessionId) -> PathBuf {
    Environments::open(fixture.cx.dirs())
        .expect("open the environments")
        .home_dir(id)
}

/// The lock file of the harness home of `id`.
fn home_lock_file(fixture: &Fixture, id: &SessionId) -> PathBuf {
    fixture.data_dir().join(format!("locks/home-{id}.lock"))
}

/// Makes the harness home of `id` with a transcript in it, and its lock file, as a run does.
fn make_home(fixture: &Fixture, id: &SessionId) {
    let home = home(fixture, id);
    fs::create_dir_all(&home).expect("create the home");
    fs::write(home.join("transcript.jsonl"), "{}\n").expect("write the transcript");
    drop(fixture.sessions().try_lock_home(id).expect("lock the home"));
    assert!(
        home_lock_file(fixture, id).exists(),
        "the home has its lock file"
    );
}

/// The record file of `id`.
fn record_file(fixture: &Fixture, id: &SessionId) -> PathBuf {
    fixture
        .data_dir()
        .join("sessions")
        .join(id.to_string())
        .join("session.json")
}

/// Replaces `from` with `to` in the record of `id`, once.
fn edit_record(fixture: &Fixture, id: &SessionId, from: &str, to: &str) {
    let file = record_file(fixture, id);
    let text = fs::read_to_string(&file).expect("read the record");
    assert_eq!(text.matches(from).count(), 1, "{text}");
    fs::write(&file, text.replace(from, to)).expect("write the record");
}

/// Makes the record of `id`, whose session can be resumed, one of an older form.
fn make_unusable(fixture: &Fixture, id: &SessionId) {
    edit_record(fixture, id, r#""resumable": true"#, r#""resumable": "yes""#);
}

/// Every entry under `dir`: a file with its contents, a link with its target, a directory, or
/// another kind.
pub(crate) fn snapshot(dir: &Path) -> BTreeMap<PathBuf, String> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).expect("inspect");
        let entry = if metadata.is_symlink() {
            format!("link {}", fs::read_link(&path).expect("a link").display())
        } else if metadata.is_dir() {
            for child in fs::read_dir(&path).expect("list") {
                pending.push(child.expect("an entry").path());
            }
            "directory".to_owned()
        } else if metadata.is_file() {
            format!(
                "file {}",
                String::from_utf8_lossy(&fs::read(&path).expect("read"))
            )
        } else {
            // A run's control socket.
            "special".to_owned()
        };
        entries.insert(path, entry);
    }
    entries
}

/// What a forced removal of `id` returns when it removed the session and what its ID names.
fn removed(id: SessionId) -> Removed {
    Removed {
        session_id: id,
        name: None,
        workspace_removed: true,
        quest_id: None,
        workspace_quest: None,
        force: Force::Yes,
        warnings: Vec::new(),
    }
}

#[tokio::test]
async fn force_removes_what_the_id_names() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    let (other, _) = fixture.idle_session().await;
    make_home(&fixture, &other);
    let other_record = fixture.read(&other);
    make_unusable(&fixture, &id);

    let done = fixture.remove(&id, Force::Yes).await.expect("removed");

    assert_eq!(done, removed(id));
    for gone in [
        record_file(&fixture, &id)
            .parent()
            .expect("its directory")
            .to_path_buf(),
        fixture.session_lock_file(&id),
        home(&fixture, &id),
        home_lock_file(&fixture, &id),
        fixture.workspace(&id),
    ] {
        assert!(fs::symlink_metadata(&gone).is_err(), "{}", gone.display());
    }
    assert_eq!(
        list_sessions(&fixture.cx).expect("list").warnings,
        Vec::new()
    );
    assert_eq!(fixture.read(&other), other_record);
    assert!(home(&fixture, &other).join("transcript.jsonl").is_file());
    assert!(fixture.workspace(&other).join("notes.md").is_file());
}

#[tokio::test]
async fn other_unusable_records_stay() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    edit_record(&fixture, &id, r#""version": 1"#, r#""version": 2"#);
    let before = snapshot(fixture.data_dir());

    let refusal = fixture.remove(&id, Force::Yes).await.expect_err("refused");

    let RemoveRefusal::Failed(error) = refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert_eq!(snapshot(fixture.data_dir()), before);
}

/// How a row of [`a_damaged_session_is_removed_by_force`] damages the session whose record is at
/// `record`, given a directory outside the data directory, `outside`.
type Damage = fn(record: &Path, outside: &Path);

#[tokio::test]
async fn a_damaged_session_is_removed_by_force() {
    let rows: [(&str, Damage, bool); 6] = [
        (
            "not JSON",
            |record, _| fs::write(record, "{").expect("damage"),
            true,
        ),
        (
            "another session's ID",
            |record, _| {
                let text = fs::read_to_string(record).expect("read the record");
                let mut fields: serde_json::Value = serde_json::from_str(&text).expect("JSON");
                fields["id"] = json!(SessionId::from_random_bytes([7; 16]));
                fs::write(record, fields.to_string()).expect("damage");
            },
            true,
        ),
        (
            "a directory at the record",
            |record, _| {
                fs::remove_file(record).expect("remove the record");
                fs::create_dir(record).expect("a directory in its place");
            },
            true,
        ),
        (
            "a file in the directory's place",
            |record, _| file_in_place(record),
            true,
        ),
        (
            "a link in the directory's place",
            |record, outside| {
                let dir = record.parent().expect("the session's directory");
                fs::remove_dir_all(dir).expect("remove the directory");
                symlink(outside, dir).expect("a link in its place");
            },
            true,
        ),
        (
            "a file in the directory's place, without a lock file",
            |record, _| file_in_place(record),
            false,
        ),
    ];
    for (label, damage, with_lock) in rows {
        let fixture = Fixture::new().await;
        let outside = fixture.temp.path().join("outside");
        fs::create_dir(&outside).expect("a directory outside");
        fs::write(outside.join("kept.txt"), "kept").expect("a file in it");
        let (id, _) = fixture.idle_session().await;
        make_home(&fixture, &id);
        damage(&record_file(&fixture, &id), &outside);
        if !with_lock {
            fs::remove_file(fixture.session_lock_file(&id)).expect("remove the lock file");
        }

        let warnings = list_sessions(&fixture.cx).expect("list").warnings;
        let step = warnings
            .last()
            .and_then(|warning| warning.details.as_ref())
            .and_then(|details| details["remediation"][0]["command"].as_str());
        assert_eq!(
            step,
            Some(format!("pandra session remove --force {id}").as_str()),
            "{label}: {warnings:?}"
        );

        let refusal = fixture.remove(&id, Force::No).await;

        let Err(RemoveRefusal::Unreadable(error)) = refusal else {
            panic!("{label}: {refusal:?}");
        };
        assert_eq!(error.code(), ErrorCode::RecordInvalid, "{label}");
        assert_eq!(
            fixture.session_lock_file(&id).exists(),
            with_lock,
            "{label}: a refusal creates no lock file"
        );

        let done = fixture.remove(&id, Force::Yes).await;

        assert_eq!(done, Ok(removed(id)), "{label}");
        for gone in [
            record_file(&fixture, &id)
                .parent()
                .expect("its directory")
                .to_path_buf(),
            fixture.session_lock_file(&id),
            home(&fixture, &id),
            fixture.workspace(&id),
        ] {
            assert!(
                fs::symlink_metadata(&gone).is_err(),
                "{label}: {}",
                gone.display()
            );
        }
        assert_eq!(
            fs::read_to_string(outside.join("kept.txt")).ok().as_deref(),
            Some("kept"),
            "{label}: what a link points to stays"
        );
    }
}

/// Puts a regular file in the place of the directory of the session whose record is at `record`.
fn file_in_place(record: &Path) {
    let dir = record.parent().expect("the session's directory");
    fs::remove_dir_all(dir).expect("remove the directory");
    fs::write(dir, "planted").expect("a file in its place");
}

#[tokio::test]
async fn an_unusable_session_needs_force() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    make_unusable(&fixture, &id);
    let before = snapshot(fixture.data_dir());

    let refusal = fixture.remove(&id, Force::No).await.expect_err("refused");

    let RemoveRefusal::Unreadable(error) = refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert_eq!(snapshot(fixture.data_dir()), before);
}

#[tokio::test]
async fn a_forced_removal_reports_its_wait_for_the_store_lock() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_unusable(&fixture, &id);
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .cx
        .clone()
        .with_events(Arc::<Recorder>::clone(&events));
    // The store's lock held, as by another command.
    let store = Store::open(cx.dirs()).expect("open the store");
    let locks = store.lock_dir().expect("the lock directory");
    let held = locks.store(|| {}).await.expect("the store lock");
    let waits = || {
        events.events().iter().any(|event| {
            matches!(
                event,
                Event::LockWait {
                    lock: LockKind::Store
                }
            )
        })
    };

    let (done, ()) = tokio::join!(
        remove_session_in(&cx, &id, Force::Yes, fixture.temp.path()),
        async {
            for _ in 0..1000 {
                if waits() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(waits(), "the removal reports its wait for the store lock");
            drop(held);
        }
    );

    assert_eq!(done.expect("removed"), removed(id));
}

#[tokio::test]
async fn what_a_readable_session_uses_stays() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    fs::write(fixture.workspace(&id).join("notes.md"), "work\n").expect("write a file");
    run.update_session(&fixture.cx, &id, |record| record.resumable = true)
        .expect("updated");
    // A session of the same TUI run, which uses the first one's home and workspace.
    let sharing = pandra_ops::NewSession {
        shares_with: Some(id),
        package: SessionPackage::Stored,
        ..fixture
            .new_session(
                allocate_session_id().expect("an ID"),
                PlannedWorkspace::Generated,
            )
            .await
    };
    let sharer = run
        .create_session(&fixture.cx, sharing)
        .await
        .expect("created");
    run.finish(&fixture.cx, INTERRUPTED).expect("finished");
    make_home(&fixture, &id);
    make_unusable(&fixture, &id);

    let done = fixture.remove(&id, Force::Yes).await.expect("removed");

    assert_eq!(
        done,
        Removed {
            workspace_removed: false,
            ..removed(id)
        }
    );
    assert!(home(&fixture, &id).join("transcript.jsonl").is_file());
    assert!(fixture.workspace(&id).join("notes.md").is_file());
    assert!(fixture.read(&sharer).is_some(), "the sharer still reads");
}

#[tokio::test]
async fn a_planted_workspace_refuses() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    make_unusable(&fixture, &id);
    // The workspaces directory moved outside the data directory, and a link left in its place.
    let workspaces = fixture.data_dir().join("workspaces");
    let outside = fixture.temp.path().join("outside");
    fs::rename(&workspaces, &outside).expect("move the workspaces");
    symlink(&outside, &workspaces).expect("plant a link");
    let before = snapshot(fixture.data_dir());

    let refusal = fixture.remove(&id, Force::Yes).await.expect_err("refused");

    assert!(matches!(refusal, RemoveRefusal::Failed(_)), "{refusal:?}");
    assert_eq!(snapshot(fixture.data_dir()), before);
    let file = outside.join(id.short()).join("notes.md");
    assert_eq!(fs::read_to_string(&file).expect("the file stays"), "work\n");
}

#[tokio::test]
async fn a_linked_sessions_directory_refuses_before_anything_goes() {
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    // `sessions/` moved outside the data directory, and a link left in its place, so the session's
    // own directory is a real one beneath the link.
    let sessions = fixture.data_dir().join("sessions");
    let outside = fixture.temp.path().join("outside");
    fs::rename(&sessions, &outside).expect("move the sessions");
    symlink(&outside, &sessions).expect("plant a link");
    let before = snapshot(fixture.data_dir());

    let refusal = fixture.remove(&id, Force::Yes).await.expect_err("refused");

    assert!(matches!(refusal, RemoveRefusal::Failed(_)), "{refusal:?}");
    assert_eq!(snapshot(fixture.data_dir()), before);
    assert!(fixture.workspace(&id).is_dir(), "the workspace stays");
    assert!(home(&fixture, &id).is_dir(), "the home stays");
    let record = outside.join(id.to_string()).join("session.json");
    assert!(record.is_file(), "the record stays");
}

/// The command on the line after `intro` in `message`.
fn step_after<'a>(message: &'a str, intro: &str) -> &'a str {
    let mut lines = message.lines();
    lines
        .find(|line| line.ends_with(intro))
        .unwrap_or_else(|| panic!("no {intro:?} in: {message}"));
    lines.next().expect("the step's command").trim()
}

#[tokio::test]
async fn a_worktree_leaves_its_branch_named() {
    // The workspace is a worktree of a repository, added locked as Pandra adds its worktrees.
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    let repo = GitFixture::init(&fixture.temp.path().join("app"));
    repo.write("README.md", b"app\n");
    repo.commit_all("first");
    let workspace = fixture.workspace(&id);
    fs::remove_dir_all(&workspace).expect("remove the generated workspace");
    let branch = format!("pandra/{}", id.short());
    let workspace_text = workspace.to_str().expect("UTF-8").to_owned();
    repo.git(&["worktree", "add", "--lock", "-b", &branch, &workspace_text]);
    make_unusable(&fixture, &id);

    let done = fixture.remove(&id, Force::Yes).await.expect("removed");

    let [warning] = done.warnings.as_slice() else {
        panic!("{:?}", done.warnings);
    };
    assert_eq!(warning.code, IssueCode::RecordInvalid);
    for part in ["if its workspace was a Git worktree", branch.as_str()] {
        assert!(warning.message.contains(part), "{}", warning.message);
    }
    let details = warning.details.as_ref().expect("details");
    assert_eq!(details["branch"], branch.as_str());
    // The step, run as printed with the repository in REPOSITORY's place, passed as an argument
    // so that a temporary directory with a space stays one, drops the locked entry; the branch
    // stays.
    let step = step_after(
        &warning.message,
        "with REPOSITORY the repository the worktree was made from:",
    );
    let status = command_with_env("sh", &git_env(fixture.temp.path()))
        .arg("-c")
        .arg(step.replacen("REPOSITORY", "\"$1\"", 1))
        .arg("sh")
        .arg(repo.path())
        .status()
        .expect("run the step");
    assert!(status.success(), "{step}");
    let listed = repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(&workspace_text), "{listed}");
    assert_eq!(
        repo.git(&["branch", "--list", &branch])
            .trim_start_matches(['*', '+', ' ']),
        branch
    );

    // The workspace has a `.git` directory, as a repository a run made has.
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    fs::create_dir(fixture.workspace(&id).join(".git")).expect("create");
    make_unusable(&fixture, &id);

    let done = fixture.remove(&id, Force::Yes).await.expect("removed");

    assert_eq!(done, removed(id));
}

#[tokio::test]
async fn a_held_unusable_session_is_busy() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::Generated,
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    edit_record(
        &fixture,
        &id,
        r#""resumable": false"#,
        r#""resumable": "yes""#,
    );
    let before = snapshot(fixture.data_dir());

    let refusal = fixture.remove(&id, Force::Yes).await.expect_err("held");

    assert_eq!(refusal, RemoveRefusal::Busy { run: None });
    assert_eq!(snapshot(fixture.data_dir()), before);
    drop(run);
}

#[tokio::test]
async fn a_stopped_removal_reports_what_it_removed() {
    if skip_as_root() {
        return;
    }
    // A generated workspace with a `.git` file, taken before the home could not be.
    let fixture = Fixture::new().await;
    let (id, _) = fixture.idle_session().await;
    make_home(&fixture, &id);
    make_unusable(&fixture, &id);
    fs::write(
        fixture.workspace(&id).join(".git"),
        "gitdir: /home/me/app/.git\n",
    )
    .expect("write");
    let homes = fixture.data_dir().join("environments/homes");
    let request = || RemoveSessionsRequest {
        sessions: vec![id.to_string()],
        force: Force::Yes,
    };
    fs::set_permissions(&homes, fs::Permissions::from_mode(0o555)).expect("chmod");

    let error = session_rm(&fixture.cx, request())
        .await
        .expect_err("stopped");
    fs::set_permissions(&homes, fs::Permissions::from_mode(0o700)).expect("chmod");

    let error = error.to_error_object();
    assert_eq!(error.code, ErrorCode::RemovalIncomplete);
    assert!(
        error.message.contains("after its workspace was removed"),
        "{}",
        error.message
    );
    // The retry no longer finds the `.git` file, so the warning comes now.
    let branch = format!("pandra/{}", id.short());
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::RecordInvalid && issue.message.contains(&branch)),
        "{:?}",
        error.issues
    );
    let step = format!("pandra session remove --force {id}");
    assert!(
        error
            .remediation
            .iter()
            .any(|remediation| remediation.command.as_deref() == Some(step.as_str())),
        "{:?}",
        error.remediation
    );
    assert!(fs::symlink_metadata(fixture.workspace(&id)).is_err());
    assert!(home(&fixture, &id).join("transcript.jsonl").is_file());
    assert!(home_lock_file(&fixture, &id).exists());
    assert!(record_file(&fixture, &id).is_file());

    session_rm(&fixture.cx, request()).await.expect("removed");
    for gone in [
        record_file(&fixture, &id)
            .parent()
            .expect("its directory")
            .to_path_buf(),
        fixture.session_lock_file(&id),
        home(&fixture, &id),
        home_lock_file(&fixture, &id),
    ] {
        assert!(fs::symlink_metadata(&gone).is_err(), "{}", gone.display());
    }

    // An external workspace, so nothing was taken before the home.
    let fixture = Fixture::new().await;
    let external = fixture.temp.path().join("project");
    fs::create_dir(&external).expect("create the external directory");
    let canonical = external_workspace(&external, fixture.data_dir()).expect("usable");
    let mut run = fixture.begin();
    let new = fixture
        .new_session(
            allocate_session_id().expect("an ID"),
            PlannedWorkspace::External(canonical),
        )
        .await;
    let id = fixture.create(&mut run, new).await;
    run.finish(&fixture.cx, INTERRUPTED).expect("finished");
    make_home(&fixture, &id);
    edit_record(
        &fixture,
        &id,
        r#""resumable": false"#,
        r#""resumable": "yes""#,
    );
    // The agent made its home read-only.
    let home = home(&fixture, &id);
    fs::set_permissions(&home, fs::Permissions::from_mode(0o500)).expect("chmod");
    let homes = fixture.data_dir().join("environments/homes");
    let before = snapshot(fixture.data_dir());
    fs::set_permissions(&homes, fs::Permissions::from_mode(0o555)).expect("chmod");

    let refusal = fixture.remove(&id, Force::Yes).await.expect_err("refused");
    fs::set_permissions(&homes, fs::Permissions::from_mode(0o700)).expect("chmod");

    assert!(matches!(refusal, RemoveRefusal::Failed(_)), "{refusal:?}");
    assert_eq!(snapshot(fixture.data_dir()), before);
    let mode = fs::metadata(&home).expect("the home").permissions().mode() & 0o777;
    assert_eq!(mode, 0o500, "the home keeps its mode");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod");
}

#[tokio::test]
async fn one_step_removes_every_older_form() {
    let fixture = Fixture::new().await;
    // A newer Pandra's record whose ID sorts after every other, so its warning would come last.
    let newer = fixture
        .data_dir()
        .join("sessions/ffffffffffffffffffffffffffffffff");
    fs::create_dir_all(&newer).expect("the newer session's directory");
    fs::write(
        newer.join("session.json"),
        r#"{"version": 2, "id": "ffffffffffffffffffffffffffffffff"}"#,
    )
    .expect("the newer record");

    let alone = list_sessions(&fixture.cx).expect("list").warnings;

    assert_eq!(alone.len(), 1, "{alone:?}");
    assert_eq!(
        alone[0]
            .details
            .as_ref()
            .map(|details| details.get("remediation")),
        Some(None),
        "{alone:?}"
    );

    let (first, _) = fixture.idle_session().await;
    make_unusable(&fixture, &first);
    let (second, _) = fixture.idle_session().await;
    make_unusable(&fixture, &second);

    let warnings = list_sessions(&fixture.cx).expect("list").warnings;

    assert_eq!(warnings.len(), 3, "{warnings:?}");
    assert_eq!(
        warnings[0], alone[0],
        "the newer record's warning comes first, without a step"
    );
    let position = |id: &SessionId| {
        warnings
            .iter()
            .position(|warning| warning.message.contains(&format!("sessions/{id}/")))
            .unwrap_or_else(|| panic!("no warning names {id}: {warnings:?}"))
    };
    let mut older = [first, second];
    older.sort_by_key(position);
    let path = fixture
        .data_dir()
        .join(format!("sessions/{}/session.json", older[1]));
    assert_eq!(
        warnings[2].details,
        Some(json!({
            "path": path.to_string_lossy(),
            "remediation": [{
                "command": format!("pandra session remove --force {} {}", older[0], older[1]),
                "needs_user": true,
                "description": "remove the sessions whose records are damaged or of an older form",
            }],
        }))
    );
    assert!(
        !warnings[2].message.contains("To remove"),
        "the message has no step: {}",
        warnings[2].message
    );
    assert_eq!(
        warnings[1].details,
        Some(json!({
            "path": fixture
                .data_dir()
                .join(format!("sessions/{}/session.json", older[0]))
                .to_string_lossy(),
        })),
        "only the last warning carries the step"
    );
}

#[tokio::test]
async fn a_host_removal_refuses_before_its_leftovers() {
    if skip_as_root() {
        return;
    }
    let fixture = Fixture::new().await;
    let (id, run) = fixture.idle_session().await;
    make_home(&fixture, &id);
    // What a crashed owner leaves of the session's last run.
    let launch = launch_dir(fixture.data_dir(), &run);
    fs::create_dir_all(&launch).expect("the launch directory");
    fs::write(launch.join("ca.pem"), "bundle").expect("a file in it");
    let (other, _) = fixture.idle_session().await;
    let locked = record_file(&fixture, &other);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("lock the record");

    let refusal = fixture.remove(&id, Force::No).await.expect_err("refused");

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).expect("unlock the record");
    let RemoveRefusal::Failed(error) = refusal else {
        panic!("{refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::IoError, "{error:?}");
    assert!(
        launch.join("ca.pem").is_file(),
        "the launch directory stays"
    );
    assert!(fixture.read(&id).is_some(), "the session stays");
}
