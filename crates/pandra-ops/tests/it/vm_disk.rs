//! A VM session's disk: cloned when the session is created and named in its record from the
//! record's first write, kept by every resume, guarded by the home lock, and removed with the
//! session.

#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::session::remove_session_in;
use pandra_ops::{ContextOptions, Failpoint, Force};
use pandra_protocol::{Backend, ErrorCode, RunId, SessionId};
use pandra_state::{LockAttempt, VmStore};
use pandra_test_support::{Scenario, TempDir, workspace_bin};

use crate::common::command_with_env;
use crate::common::runs::{RunFixture, request};
use crate::common::vm::{resume_request, vm_fixture, vm_fixture_with, vm_request, written};

/// The disks of the data directory `data`.
fn disks(data: &Path) -> Vec<PathBuf> {
    fs::read_dir(data.join("vm/disks"))
        .into_iter()
        .flatten()
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.is_dir())
        .collect()
}

/// A VM session that a run left resumable, with its fixture.
async fn resumable(guest: &Path) -> (RunFixture, SessionId) {
    let f = vm_fixture(guest, &Scenario::answer("Done.").with_transcript()).await;
    let outcome = f.run(vm_request()).await;
    f.assert_ok(&outcome);
    let id = outcome.result.session_id.expect("a session");
    (f, id)
}

/// A session whose creation fails before its record is written leaves no disk; one whose
/// record was written keeps the disk it names, which the session's removal removes with it.
#[tokio::test]
async fn a_failed_creation_removes_only_an_unnamed_disk() {
    let rows = [
        ("before the record", Failpoint::SessionRecordFails, 0),
        ("after the record", Failpoint::TakeAfterSessionRecord, 1),
    ];
    for (name, point, kept) in rows {
        let guest = TempDir::new();
        let f = vm_fixture_with(
            guest.path(),
            &Scenario::answer("Done."),
            ContextOptions {
                failpoints: HashSet::from([point]),
                ..ContextOptions::default()
            },
            "",
        )
        .await;

        let outcome = f.run(vm_request()).await;

        assert_eq!(outcome.exit_code(), 1, "{name}");
        let named: Vec<PathBuf> = f
            .sessions()
            .list()
            .expect("listed")
            .into_iter()
            .filter_map(|listed| match listed {
                pandra_state::Listed::Record(record) => record.vm,
                pandra_state::Listed::Invalid { .. } => None,
            })
            .map(|vm| f.data_dir().join("vm/disks").join(vm.disk.to_string()))
            .collect();
        assert_eq!(
            (disks(&f.data_dir()), named.len()),
            (named, kept),
            "{name}: the disks are those a record names"
        );
    }
}

#[tokio::test]
async fn kept_on_resume() {
    let guest = TempDir::new();
    let (f, id) = resumable(guest.path()).await;
    let before = f.record(&id).vm.expect("a disk");
    // A change of the configuration never moves a session to another backend.
    let config = fs::read_to_string(f.temp.path().join("config.toml")).expect("read");
    f.configure(&format!("{config}\n[defaults]\nbackend = \"host\"\n"));

    let outcome = f.resume(resume_request(&id)).await;

    f.assert_ok(&outcome);
    let record = f.record(&id);
    assert_eq!(
        record.vm.as_ref(),
        Some(&before),
        "the same disk and digest"
    );
    let run = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read")
        .expect("a run");
    assert_eq!(run.backend(), Backend::Vm);
}

#[tokio::test]
async fn resume_without_the_image() {
    let guest = TempDir::new();
    let (f, id) = resumable(guest.path()).await;
    fs::remove_dir_all(f.data_dir().join("vm/images")).expect("remove the images");

    let outcome = f.resume(resume_request(&id)).await;

    f.assert_ok(&outcome);
}

#[tokio::test]
async fn the_record_names_the_disk_from_its_first_write() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    let cx = f.context(&[]);
    let config = f.temp.path().join("config.toml");
    // The binary's own context: the test guest and the failure point by their variables.
    let out = command_with_env(workspace_bin("pandra"), cx.env_vars())
        .args(["--config-file", config.to_str().expect("UTF-8")])
        .args(["run", ".", "--backend", "vm", "--prompt", "hi"])
        .env("PANDRA_TEST_GUEST", guest.path().join("child"))
        .env(
            "PANDRA_TEST_KEYCHAIN_PROGRAM",
            crate::common::vm::empty_keychain(guest.path()),
        )
        .env("PANDRA_FAILPOINTS", "after_session_record")
        .current_dir(cx.current_dir())
        .output()
        .expect("run pandra");

    assert!(!out.status.success(), "aborted");
    let sessions: Vec<_> = fs::read_dir(f.data_dir().join("sessions"))
        .expect("the sessions")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.is_dir())
        .collect();
    let [session] = sessions.as_slice() else {
        panic!("one session: {sessions:?}");
    };
    let id: SessionId = session
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a name")
        .parse()
        .expect("an ID");
    let disk = f.record(&id).vm.expect("the record names the disk").disk;
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    assert!(store.disk(&disk).expect("lookup").is_some(), "the disk");
}

#[tokio::test]
async fn shared() {
    let guest = TempDir::new();
    let (f, first) = resumable(guest.path()).await;
    let outcome = f.run(vm_request()).await;
    f.assert_ok(&outcome);
    let second = outcome.result.session_id.expect("a session");
    let holder: RunId = "0123456789abcdef0123456789abcdef"
        .parse()
        .expect("a run ID");
    let disk = f.record(&first).vm.expect("a disk");
    let sessions = f.sessions();
    // The second shares the first's home and disk, and the first is in use by a run.
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&second).expect("tried") else {
        panic!("free");
    };
    let mut record = f.record(&second);
    record.shares_with = Some(first);
    record.vm = Some(disk);
    // A sharer works in the workspace of the session whose home it shares.
    record.workspace = f.record(&first).workspace;
    sessions.update(&lock, &record).expect("rewritten");
    drop(lock);
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&first).expect("tried") else {
        panic!("free");
    };
    let mut record = f.record(&first);
    record.owner = Some(holder);
    sessions.update(&lock, &record).expect("rewritten");
    let _home = sessions
        .try_lock_home(&first)
        .expect("tried")
        .expect("free");
    let runs = fs::read_dir(f.data_dir().join("run"))
        .expect("runs")
        .count();

    let refused = f.resume(resume_request(&second)).await;

    assert_eq!(refused.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message),
        (
            ErrorCode::VmDiskBusy,
            format!("the VM disk of session {second} is in use by run {holder} of session {first}")
        )
    );
    assert_eq!(
        fs::read_dir(f.data_dir().join("run"))
            .expect("runs")
            .count(),
        runs,
        "no run record"
    );
    drop(lock);
}

#[tokio::test]
async fn removed_with_the_session() {
    let guest = TempDir::new();
    let (f, id) = resumable(guest.path()).await;
    assert_eq!(disks(&f.data_dir()).len(), 1);

    remove_session_in(&f.context(&[]), &id, Force::No, f.temp.path())
        .await
        .expect("removed");

    assert_eq!(disks(&f.data_dir()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn clone_unsupported() {
    let guest = TempDir::new();
    let f = vm_fixture_with(
        guest.path(),
        &Scenario::answer("Done."),
        ContextOptions {
            failpoints: HashSet::from([Failpoint::DiskCloneUnsupported]),
            ..ContextOptions::default()
        },
        "",
    )
    .await;

    let outcome = f.run(vm_request()).await;

    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(f.last_error().code, ErrorCode::VmDiskCloneUnsupported);
    let sessions = f.data_dir().join("sessions");
    let records: Vec<_> = written(&f.data_dir())
        .into_iter()
        .filter(|path| path.starts_with(&sessions))
        .collect();
    assert_eq!(records, Vec::<PathBuf>::new(), "no session record");
    assert_eq!(disks(&f.data_dir()), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn a_host_session_has_none() {
    let f = RunFixture::new().await;

    let outcome = f.run(request()).await;

    f.assert_ok(&outcome);
    let record = f.record(&outcome.result.session_id.expect("a session"));
    assert_eq!(record.vm, None);
    assert_eq!(record.backend(), Backend::Host);
    let started: Vec<Backend> = f
        .recorded()
        .iter()
        .filter_map(|event| match event {
            pandra_protocol::Event::Session { started, .. } => Some(started.backend),
            _ => None,
        })
        .collect();
    assert_eq!(started, [Backend::Host], "the session event says the host");
}

/// An ACP resume of a session whose disk another run uses is refused with `vm_disk_busy` before
/// anything is begun, as a resume from the command line is: here an idle session that a TUI run
/// created on the disk of a session another run holds.
#[tokio::test]
async fn an_acp_resume_of_a_session_on_a_busy_disk_is_vm_disk_busy() {
    use pandra_ops::testing::begin_root;
    use pandra_ops::{
        Conversation, ConversationStart, EndpointRequest, LockfileMode, NewSession, OpenSession,
        PlannedWorkspace, Requests, RunEnd, RunOwner, SessionPackage, allocate_session_id,
        resolve_endpoint_in,
    };
    use pandra_protocol::{InteractionMode, Outcome, Usage};
    use pandra_state::NativeConversation;

    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    let outcome = f.run(vm_request()).await;
    f.assert_ok(&outcome);
    let first = outcome.result.session_id.expect("a session");
    let cx = f.context(&[]);
    let owner = RunOwner::start_in(&cx, f.temp.path()).expect("an owner");
    let take = |run: &mut pandra_ops::Run| {
        let LockAttempt::Acquired(lock) = f.sessions().try_lock_session(&first).expect("tried")
        else {
            panic!("the first session is free");
        };
        run.activate_session(&cx, &first, lock).expect("taken");
    };
    // A TUI run on the first session creates a second one on its disk, left to resume.
    let mut tui = begin_root(&cx, &owner, InteractionMode::Tui, None).expect("begun");
    take(&mut tui);
    let record = f.record(&first);
    let new = NewSession {
        id: allocate_session_id().expect("an ID"),
        name: None,
        agent: record.agent.clone(),
        target: None,
        harness: record.harness,
        workspace: PlannedWorkspace::Generated,
        package: SessionPackage::Stored,
        lineage: None,
        instructions_mode: None,
        added_instructions: Vec::new(),
        environment: None,
        shares_with: Some(first),
        preload: None,
        vm: record.vm.clone(),
    };
    let second = tui.create_session(&cx, new).await.expect("created");
    tui.update_session(&cx, &second, |record| {
        record.conversation = Some(NativeConversation {
            id: second.as_uuid(),
            path: None,
        });
        record.resumable = true;
    })
    .expect("a conversation");
    let completed = RunEnd {
        outcome: Outcome::Completed,
        exit_code: Some(0),
        skills: Vec::new(),
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
        },
    };
    tui.finish(&cx, completed).expect("finished");
    // Another run holds the first session and its disk.
    let mut holder = begin_root(&cx, &owner, InteractionMode::Headless, None).expect("begun");
    take(&mut holder);
    holder.take_home_lock(&first).expect("the disk");
    let endpoint = EndpointRequest {
        reference: ".".to_owned(),
        target: None,
        harness: None,
        provider: None,
        lockfile: LockfileMode::Frozen,
        options: vm_request().options,
    };
    let endpoint = resolve_endpoint_in(&cx, endpoint, f.temp.path())
        .await
        .expect("the endpoint resolves its agent");
    let start = ConversationStart {
        session: OpenSession::Resume(second),
        requests: Requests::Headless,
        servers: Vec::new(),
    };

    let error = Box::pin(Conversation::start(&cx, &endpoint, start))
        .await
        .expect_err("the disk is busy");

    assert_eq!(error.code(), ErrorCode::VmDiskBusy, "{error}");
    assert!(error.to_string().contains(&first.to_string()), "{error}");
}
