//! Removing sessions on the VM backend: the disk and its policy go with the last session that
//! shares their home, stay while another may use them, and a held home lock refuses the removal
//! of a disk's last session before anything changes, its leftover runs included.

use std::fs;
use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pandra_backend::process_start_time;
use pandra_ops::session::{RemoveRefusal, remove_session_in};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, ContextOptions, Force, OperationLimits};
use pandra_package::Digest;
use pandra_protocol::{ErrorCode, Event, IssueCode, LockKind, RunId, SessionId, SessionState};
use pandra_state::{
    DiskId, DiskPolicy, ImageFacts, LaunchRecord, SessionVm, Store, VmStore, launch_dir,
};
use pandra_test_support::hermetic_env;
use tokio::process::Command;

use crate::common::Recorder;
use crate::remove::Fixture;

/// The VM store as the removal reads it.
fn vm_store(fixture: &Fixture) -> VmStore {
    VmStore::new(fixture.cx.dirs(), pandra_image::WRITER_VERSION)
}

/// A disk cloned from a small unpacked image, with a policy written for it.
fn disk(fixture: &Fixture) -> (DiskId, DiskPolicy) {
    let store = vm_store(fixture);
    let manifest = Digest::sha256(b"manifest");
    let staged = store.stage_image(&manifest).expect("stage");
    fs::write(staged.dir().join("disk.img"), b"disk").expect("write the disk");
    store
        .write_image_facts(&staged, &ImageFacts { env: Vec::new() })
        .expect("facts");
    staged.publish().expect("publish");
    let image = store.image(&manifest).expect("lookup").expect("the image");
    let id = store.create_disk(&image).expect("a disk");
    let policy = DiskPolicy {
        allowed_hosts: ["api.example.com:443".to_owned()].into(),
        network: None,
    };
    store.write_policy(&id, &policy).expect("write the policy");
    (id, policy)
}

/// Gives the session `id` the disk `disk`, and the home of `shares_with` when given.
fn use_disk(fixture: &Fixture, id: &SessionId, disk: &DiskId, shares_with: Option<SessionId>) {
    // A sharer works in the workspace of the session whose home it shares.
    let workspace = shares_with.map(|first| fixture.read(&first).expect("its record").workspace);
    fixture.rewrite(id, |record| {
        if let Some(workspace) = workspace {
            record.workspace = workspace;
        }
        record.vm = Some(SessionVm {
            disk: disk.clone(),
            image: "ghcr.io/acme/dev:1".to_owned(),
            image_digest: Digest::sha256(b"manifest"),
            image_env: Vec::new(),
        });
        record.shares_with = shares_with;
    });
}

/// A session with the disk `disk`, sharing the home of `shares_with` when given.
async fn vm_session(
    fixture: &Fixture,
    disk: &DiskId,
    shares_with: Option<SessionId>,
) -> (SessionId, RunId) {
    let (id, run) = fixture.idle_session().await;
    use_disk(fixture, &id, disk, shares_with);
    // The home a run would have prepared.
    fs::create_dir_all(home(fixture, shares_with.as_ref().unwrap_or(&id))).expect("a home");
    (id, run)
}

fn home(fixture: &Fixture, id: &SessionId) -> PathBuf {
    fixture
        .data_dir()
        .join("environments/homes")
        .join(id.to_string())
}

/// Stages the launch directory of `run` with a file in it, as a crashed owner leaves it.
fn stage_launch(fixture: &Fixture, run: &RunId) -> PathBuf {
    let dir = launch_dir(fixture.data_dir(), run);
    fs::create_dir_all(&dir).expect("the launch directory");
    fs::write(dir.join("ca.pem"), "bundle").expect("a file in it");
    dir
}

/// The context of the fixture with `leftovers_held` as the batch of a VM removal's passes.
fn with_batch(fixture: &Fixture, leftovers_held: usize) -> Context {
    ContextBuilder::new(&fixture.dir)
        .vars(hermetic_env(fixture.temp.path()))
        .options(ContextOptions {
            limits: OperationLimits {
                leftovers_held,
                ..OperationLimits::default()
            },
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set")
}

#[tokio::test]
async fn a_vm_disk_goes_with_its_last_session() {
    let fixture = Fixture::new().await;
    let (disk, policy) = disk(&fixture);
    let (first, _) = vm_session(&fixture, &disk, None).await;
    let (second, _) = vm_session(&fixture, &disk, Some(first)).await;
    let store = vm_store(&fixture);

    fixture.remove(&first, Force::No).await.expect("removed");
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the second session uses it"
    );
    assert!(home(&fixture, &first).is_dir(), "the home stays");
    assert_eq!(store.read_policy(&disk).expect("read"), policy);

    fixture.remove(&second, Force::No).await.expect("removed");
    assert_eq!(store.disk(&disk).expect("lookup"), None);
    assert!(!home(&fixture, &first).exists(), "the home goes");
    assert_eq!(
        store.read_policy(&disk).expect("read"),
        DiskPolicy::default()
    );
    let tmp: Vec<String> = fs::read_dir(fixture.data_dir().join("tmp"))
        .expect("tmp")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .filter(|name| name.starts_with("vm-disk-remove-"))
        .collect();
    assert_eq!(tmp, Vec::<String>::new());
}

#[tokio::test]
async fn a_held_home_lock_refuses_the_disks_last_session() {
    let fixture = Fixture::new().await;
    let (disk, policy) = disk(&fixture);
    let (id, run) = vm_session(&fixture, &disk, None).await;
    let launch = stage_launch(&fixture, &run);
    let store = vm_store(&fixture);
    let held = fixture
        .sessions()
        .try_lock_home(&id)
        .expect("tried")
        .expect("the home is free");

    let refusal = fixture.remove(&id, Force::No).await.expect_err("refused");
    assert_eq!(refusal, RemoveRefusal::Busy { run: None });
    let record = fixture.read(&id).expect("the record stays");
    assert_eq!(record.state, SessionState::Idle, "not removing");
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert_eq!(store.read_policy(&disk).expect("read"), policy);
    assert!(home(&fixture, &id).is_dir(), "the home stays");
    assert!(
        launch.join("ca.pem").is_file(),
        "the launch directory stays"
    );

    drop(held);
    fixture.remove(&id, Force::No).await.expect("removed");
    assert_eq!(store.disk(&disk).expect("lookup"), None);
    assert_eq!(
        store.read_policy(&disk).expect("read"),
        DiskPolicy::default()
    );
    assert!(!home(&fixture, &id).exists());
    assert!(!launch.exists());

    // A host session's removal does not try its home lock.
    let (host, _) = fixture.idle_session().await;
    let _held = fixture
        .sessions()
        .try_lock_home(&host)
        .expect("tried")
        .expect("the home is free");
    fixture.remove(&host, Force::No).await.expect("removed");
    assert_eq!(fixture.read(&host), None);
}

#[tokio::test]
async fn a_sharer_is_removed_while_its_sibling_runs() {
    let fixture = Fixture::new().await;
    let (disk, policy) = disk(&fixture);
    let (first, _) = vm_session(&fixture, &disk, None).await;
    let (second, _) = vm_session(&fixture, &disk, Some(first)).await;
    let store = vm_store(&fixture);
    // As the second session's run holds it.
    let _held = fixture
        .sessions()
        .try_lock_home(&first)
        .expect("tried")
        .expect("the home is free");

    fixture.remove(&first, Force::No).await.expect("removed");
    assert_eq!(fixture.read(&first), None);
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert_eq!(store.read_policy(&disk).expect("read"), policy);
    assert!(home(&fixture, &first).is_dir(), "the home stays");

    let refusal = fixture
        .remove(&second, Force::No)
        .await
        .expect_err("now the disk's last");
    assert_eq!(refusal, RemoveRefusal::Busy { run: None });
    let record = fixture.read(&second).expect("the record stays");
    assert_eq!(record.state, SessionState::Idle, "not removing");
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert_eq!(store.read_policy(&disk).expect("read"), policy);
    assert!(home(&fixture, &first).is_dir(), "the home stays");
}

#[tokio::test]
async fn two_removals_at_once_keep_a_held_disk() {
    let fixture = Fixture::new().await;
    let (disk, policy) = disk(&fixture);
    let (first, _) = vm_session(&fixture, &disk, None).await;
    let (second, _) = vm_session(&fixture, &disk, Some(first)).await;
    let store = vm_store(&fixture);
    // As a process that keeps it after a stop its machine did not confirm.
    let _held = fixture
        .sessions()
        .try_lock_home(&first)
        .expect("tried")
        .expect("the home is free");
    let locks = Store::open(fixture.cx.dirs())
        .expect("open the store")
        .lock_dir()
        .expect("the lock directory");
    let store_lock = locks.store(|| {}).await.expect("the store lock");
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .cx
        .clone()
        .with_events(Arc::<Recorder>::clone(&events));
    let removals = [first, second].map(|id| {
        let cx = cx.clone();
        let root = fixture.temp.path().to_path_buf();
        tokio::spawn(async move { remove_session_in(&cx, &id, Force::No, &root).await })
    });

    // Both have read their records and wait for the store-wide lock.
    let waits = || {
        events
            .events()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::LockWait {
                        lock: LockKind::Store
                    }
                )
            })
            .count()
    };
    for _ in 0..1000 {
        if waits() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(waits(), 2, "both removals wait for the store lock");
    drop(store_lock);

    let mut results = Vec::new();
    for removal in removals {
        results.push(removal.await.expect("joined"));
    }
    let removed: Vec<_> = results.iter().filter(|result| result.is_ok()).collect();
    assert_eq!(removed.len(), 1, "{results:?}");
    let refused = [first, second]
        .into_iter()
        .zip(&results)
        .find_map(|(id, result)| result.as_ref().err().map(|refusal| (id, refusal)));
    let (kept, refusal) = refused.expect("one is refused");
    assert_eq!(*refusal, RemoveRefusal::Busy { run: None });
    let record = fixture.read(&kept).expect("its record stays");
    assert_ne!(record.state, SessionState::Removing);
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert_eq!(store.read_policy(&disk).expect("read"), policy);
    assert!(home(&fixture, &first).is_dir(), "the home stays");
}

/// A session with a disk and `sharers` sessions that share its home, each with its last run's
/// launch directory staged; the sharers are in ID order.
async fn shared_disk(
    fixture: &Fixture,
    sharers: usize,
) -> (SessionId, DiskId, Vec<(SessionId, RunId)>, Vec<PathBuf>) {
    let (disk, _) = disk(fixture);
    let (first, first_run) = vm_session(fixture, &disk, None).await;
    let mut launches = vec![stage_launch(fixture, &first_run)];
    let mut others = Vec::new();
    for _ in 0..sharers {
        let (id, run) = vm_session(fixture, &disk, Some(first)).await;
        launches.push(stage_launch(fixture, &run));
        others.push((id, run));
    }
    others.sort();
    (first, disk, others, launches)
}

#[tokio::test]
async fn a_vm_removal_stops_leftovers_past_one_batch() {
    let fixture = Fixture::new().await;
    // Six runs in batches of two: three batches, two of them after the first.
    let (first, disk, sharers, launches) = shared_disk(&fixture, 5).await;
    let (_, last_run) = *sharers.last().expect("a sharer");
    let mut leftover = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("a leftover process");
    let pid = leftover.id().expect("running");
    let started_at = process_start_time(pid).expect("its start time");
    let sessions = fixture.sessions();
    let mut record = sessions
        .read_run(&last_run)
        .expect("readable")
        .expect("the run");
    record.launch = Some(LaunchRecord { pid, started_at });
    record.exit_code = None;
    sessions.write_run(&record).expect("write the run");
    let cx = with_batch(&fixture, 2);

    let (removed, status) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(20),
            remove_session_in(&cx, &first, Force::No, fixture.temp.path())
        ),
        tokio::time::timeout(Duration::from_secs(20), leftover.wait())
    );

    removed.expect("in time").expect("removed");
    let status = status.expect("the leftover ends in time").expect("waited");
    assert_eq!(status.signal(), Some(15), "stopped by SIGTERM");
    for launch in &launches {
        assert!(!launch.exists(), "{} is gone", launch.display());
    }
    for (id, _) in &sharers {
        assert!(fixture.read(id).is_some(), "the sharer stays");
    }
    assert!(
        vm_store(&fixture).disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert!(home(&fixture, &first).is_dir(), "the home stays");
}

#[tokio::test]
async fn an_unreadable_leftover_past_one_batch_refuses_the_removal() {
    let fixture = Fixture::new().await;
    // Four runs in batches of two: the last sharer's run is in the second.
    let (first, disk, sharers, launches) = shared_disk(&fixture, 3).await;
    let (_, last_run) = *sharers.last().expect("a sharer");
    let unreadable = launch_dir(fixture.data_dir(), &last_run);
    fs::write(
        fixture.data_dir().join(format!("run/{last_run}.json")),
        "not JSON",
    )
    .expect("replace the run's record");
    let cx = with_batch(&fixture, 2);

    let refusal = remove_session_in(&cx, &first, Force::No, fixture.temp.path())
        .await
        .expect_err("refused");
    let RemoveRefusal::Failed(error) = refusal else {
        panic!("not a failure: {refusal:?}");
    };
    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    let record = fixture.read(&first).expect("the record stays");
    assert_eq!(record.state, SessionState::Idle, "not removing");
    for launch in &launches {
        assert!(
            launch.join("ca.pem").is_file(),
            "{} stays",
            launch.display()
        );
    }
    assert!(
        vm_store(&fixture).disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert!(home(&fixture, &first).is_dir(), "the home stays");

    let removed = remove_session_in(&cx, &first, Force::Yes, fixture.temp.path())
        .await
        .expect("removed");
    let codes: Vec<_> = removed.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::RecordInvalid], "{:?}", removed.warnings);
    assert!(
        removed.warnings[0].message.contains(&first.to_string()),
        "{}",
        removed.warnings[0].message
    );
    assert_eq!(fixture.read(&first), None);
    assert!(unreadable.exists(), "the unreadable run's directory stays");
    for launch in launches.iter().filter(|launch| **launch != unreadable) {
        assert!(!launch.exists(), "{} is gone", launch.display());
    }
    for (id, _) in &sharers {
        assert!(fixture.read(id).is_some(), "the sharer stays");
    }
    assert!(
        vm_store(&fixture).disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    assert!(home(&fixture, &first).is_dir(), "the home stays");
}

#[tokio::test]
async fn an_unreadable_record_keeps_the_vm_disk() {
    let fixture = Fixture::new().await;
    let (disk, _) = disk(&fixture);
    let (id, _) = vm_session(&fixture, &disk, None).await;
    let other = fixture
        .data_dir()
        .join("sessions/0123456789abcdef0123456789abcdef");
    fs::create_dir(&other).expect("a session directory");
    fs::write(other.join("session.json"), "not JSON").expect("an unreadable record");

    let removed = fixture.remove(&id, Force::No).await.expect("removed");

    assert!(
        vm_store(&fixture).disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    let warning = removed
        .warnings
        .iter()
        .find(|issue| issue.code == IssueCode::RecordInvalid)
        .expect("a warning");
    assert!(warning.message.contains("VM disk"), "{}", warning.message);
    let details = warning.details.as_ref().expect("details");
    assert_eq!(details["vm_disk"], disk.as_str());
}

#[tokio::test]
async fn a_sharers_lock_that_cannot_be_tried_refuses_the_removal() {
    let fixture = Fixture::new().await;
    let (disk, _) = disk(&fixture);
    let (first, first_run) = vm_session(&fixture, &disk, None).await;
    let own = stage_launch(&fixture, &first_run);
    let (sharer, sharer_run) = vm_session(&fixture, &disk, Some(first)).await;
    let launch = stage_launch(&fixture, &sharer_run);
    // A directory where the sharer's lock file belongs, so trying the lock fails.
    let lock = fixture.session_lock_file(&sharer);
    fs::remove_file(&lock).expect("remove the lock file");
    fs::create_dir(&lock).expect("a directory in its place");

    let refusal = fixture
        .remove(&first, Force::No)
        .await
        .expect_err("refused");

    assert!(matches!(refusal, RemoveRefusal::Failed(_)), "{refusal:?}");
    let record = fixture.read(&first).expect("the record stays");
    assert_eq!(record.state, SessionState::Idle, "not removing");
    assert!(
        launch.join("ca.pem").is_file(),
        "the sharer's launch directory stays"
    );
    assert!(own.join("ca.pem").is_file(), "nothing was stopped");

    // Forced, the runs gathered before the sharer's error are still handled.
    let removed = fixture.remove(&first, Force::Yes).await.expect("removed");
    let codes: Vec<IssueCode> = removed.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::RecordInvalid], "{:?}", removed.warnings);
    assert!(!own.exists(), "the session's own launch directory goes");
    assert!(launch.join("ca.pem").is_file(), "the sharer's stays");
}
