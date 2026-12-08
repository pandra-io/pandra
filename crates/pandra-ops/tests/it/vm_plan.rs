//! The dry run's plan of a VM: where the run's CPUs, memory, image, and harness come from, and
//! a resume that keeps its session's disk.

use std::fs;

use pandra_ops::{ContextOptions, RunRequest, WorkspaceChoice, dry_run, dry_run_resume};
use pandra_package::Digest;
use pandra_protocol::BackendPlanDocument;
use pandra_state::{DiskId, LockAttempt, SessionVm};
use pandra_test_support::{HarnessFixture, Scenario, TempDir};
use serde_json::json;

use crate::common::runs::RunFixture;
use crate::common::vm::{FAKE_VERSION, resume_request, vm_request, with_guest};

/// A fixture whose host harness is a managed installation of [`FAKE_VERSION`], with the test
/// guest.
async fn fixture(guest: &TempDir) -> RunFixture {
    let f = RunFixture::builder()
        .without_harness()
        .options(with_guest(guest.path(), ContextOptions::default()))
        .build()
        .await;
    let dir = f
        .data_dir()
        .join("harnesses/claude-code")
        .join(FAKE_VERSION);
    fs::create_dir_all(&dir).expect("the installation");
    HarnessFixture::install_managed(&dir, &Scenario::answer("Done."));
    f
}

fn flag(name: &str) -> serde_json::Value {
    json!({ "kind": "flag", "key": name, "file": null, "line": null })
}

#[tokio::test]
async fn a_run_plans_its_vm() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    let mut request: RunRequest = vm_request();
    request.workspace = WorkspaceChoice::Worktree;
    request.options.vm.cpus = Some(2);
    request.options.vm.memory = Some("2GiB".parse().expect("a size"));

    let plan = dry_run(&f.context(&[]), request).await.expect("planned");

    let default = json!({ "kind": "default", "key": null, "file": null, "line": null });
    assert_eq!(
        serde_json::to_value(&plan.plan.backend).expect("JSON"),
        json!({
            "kind": "vm",
            "image": { "value": pandra_vm::pins().base_image, "origin": default },
            "kernel": pandra_vm::pins().kernel.version,
            "cpus": { "value": 2, "origin": flag("--cpus") },
            "memory": { "value": "2GiB", "origin": flag("--memory") },
            "harness": { "name": "claude-code", "version": FAKE_VERSION },
            "login": { "hosts": ["api.anthropic.com:443"] },
            "tokens": [],
        })
    );
}

#[tokio::test]
async fn a_resume_keeps_its_disk() {
    let guest = TempDir::new();
    let f = fixture(&guest).await;
    let outcome = f.run(crate::common::runs::request()).await;
    f.assert_ok(&outcome);
    let id = outcome.result.session_id.expect("a session");
    let sessions = f.sessions();
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&id).expect("tried") else {
        panic!("the session is free");
    };
    let mut record = f.record(&id);
    record.vm = Some(SessionVm {
        disk: "0123456789abcdef0123456789abcdef"
            .parse::<DiskId>()
            .expect("a disk ID"),
        image: "registry.test/acme/base:1".to_owned(),
        image_digest: Digest::sha256(b"image"),
        image_env: Vec::new(),
    });
    sessions.update(&lock, &record).expect("rewritten");
    drop(lock);
    let request = resume_request(&id);

    let plan = dry_run_resume(&f.context(&[]), request)
        .await
        .expect("planned");

    let BackendPlanDocument::Vm(vm) = &plan.plan.backend else {
        panic!("a VM: {:?}", plan.plan.backend);
    };
    assert_eq!(vm.image, None, "the session's disk");
}

/// A host whose interface addresses cannot be read cannot have them refused in the guest, so the
/// plan of a VM run says it would not start, as its launch would refuse it.
#[tokio::test]
async fn unreadable_host_addresses_stop_the_plan() {
    let guest = TempDir::new();
    let f = RunFixture::builder()
        .without_harness()
        .options(with_guest(
            guest.path(),
            ContextOptions {
                failpoints: std::collections::HashSet::from([
                    pandra_ops::Failpoint::HostAddressesUnreadable,
                ]),
                ..ContextOptions::default()
            },
        ))
        .build()
        .await;
    let dir = f
        .data_dir()
        .join("harnesses/claude-code")
        .join(FAKE_VERSION);
    fs::create_dir_all(&dir).expect("the installation");
    HarnessFixture::install_managed(&dir, &Scenario::answer("Done."));

    let plan = dry_run(&f.context(&[]), vm_request())
        .await
        .expect("planned");

    let messages: Vec<&str> = plan
        .problems
        .iter()
        .filter(|problem| problem.issue.code == pandra_protocol::IssueCode::IoError)
        .map(|problem| problem.issue.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["the host's addresses cannot be read: EIO: I/O error"]
    );
}
