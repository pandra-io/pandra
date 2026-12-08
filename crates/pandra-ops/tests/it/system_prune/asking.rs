//! Prune asks before it removes anything, asks about sessions once, and handles a failed removal or a planted FIFO.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pandra_ops::{Answer, PruneRequest, Question, system_prune_in};
use pandra_protocol::{ErrorCode, PrunedCounts, RunId, SessionId};

use super::{Fixture, package, package_dir};

#[tokio::test]
async fn asks_before_removing() {
    let (fixture, prompter) = Fixture::asking(vec![Answer::No]);
    let unused = fixture.publish(&package("unused"));

    let removed = fixture.prune().await;

    assert_eq!(removed, PrunedCounts::default());
    assert!(
        package_dir(fixture.data(), &unused).is_dir(),
        "declining removes nothing"
    );
    assert_eq!(prompter.asked().len(), 1);
}

#[tokio::test]
async fn sessions_are_asked_about_once() {
    let (fixture, prompter) = Fixture::asking(vec![Answer::Yes]);
    let digest = fixture.publish(&package("used"));
    let session = fixture.session_after(1, digest, None, None);

    let document = system_prune_in(
        &fixture.cx,
        PruneRequest { sessions: true },
        fixture.fallback_root.path(),
    )
    .await
    .expect("pruned");

    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one confirmation: {asked:?}");
    };
    assert!(message.contains("1 session"), "{message}");
    assert_eq!(document.sessions_kept, None, "the sessions went");
    let removed: Vec<SessionId> = document
        .sessions
        .expect("the sessions' document")
        .removed
        .iter()
        .map(|removed| removed.session_id)
        .collect();
    assert_eq!(removed, [session]);
    assert!(
        !package_dir(fixture.data(), &digest).exists(),
        "the session's package went with it"
    );
}

#[tokio::test]
async fn a_failed_session_removal_reports_the_others() {
    let fixture = Fixture::new();
    let digest = fixture.publish(&package("used"));
    let removed = fixture.session_after(1, digest, None, None);
    // The last run of the second session has a record nobody can read.
    let broken = RunId::from_random_bytes([2; 16]);
    fs::write(fixture.data().join(format!("run/{broken}.json")), "{").expect("plant");
    let kept = fixture.session_after(2, digest, None, Some(broken));

    let error = system_prune_in(
        &fixture.cx,
        PruneRequest { sessions: true },
        fixture.fallback_root.path(),
    )
    .await
    .expect_err("one removal failed");

    let error = error.to_error_object();
    assert_eq!(error.code, ErrorCode::RemovalIncomplete);
    let details = error.details.expect("details");
    assert_eq!(
        details["document"]["sessions"]["removed"][0]["session_id"],
        removed.to_string(),
        "{details}"
    );
    assert_eq!(
        fixture
            .sessions
            .read(&kept)
            .expect("read")
            .map(|record| record.id),
        Some(kept),
        "the session whose harness could not be checked stays"
    );
}

#[test]
fn planted_fifos_do_not_hang_prune() {
    let fixture = Fixture::new();
    // A kept package whose manifest an agent replaced with a FIFO, and a FIFO in place of a Git
    // cache's lock file.
    let digest = fixture.publish(&package("named"));
    fixture.bind("named", digest);
    let package = package_dir(fixture.data(), &digest);
    fs::set_permissions(&package, fs::Permissions::from_mode(0o755)).expect("make it writable");
    fs::remove_file(package.join("agent.json")).expect("remove the manifest");
    let git = fixture.cx.dirs().cache_dir().join("git/aa");
    fs::create_dir_all(&git).expect("create a Git cache");
    for fifo in [
        package.join("agent.json"),
        fixture.data().join("locks/git-aa.lock"),
    ] {
        let made = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(made.success(), "mkfifo {}", fifo.display());
    }

    let (done, finished) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let result = runtime.block_on(system_prune_in(
                &fixture.cx,
                PruneRequest::default(),
                fixture.fallback_root.path(),
            ));
            done.send(result.is_err()).expect("report");
        });
        let failed = finished
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|_| {
                // Open each FIFO from the other end, so a prune waiting on one goes on and the
                // scope can end; then fail.
                let manifest = package.join("agent.json");
                let lock = fixture.data().join("locks/git-aa.lock");
                thread::spawn(move || fs::OpenOptions::new().write(true).open(manifest));
                thread::spawn(move || fs::File::open(lock));
                panic!("prune waited on a planted FIFO");
            });
        assert!(
            failed,
            "the planted lock file is reported as a failed removal"
        );
    });
    assert!(git.is_dir(), "the Git cache behind the planted lock stays");
}
