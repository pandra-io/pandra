//! A change of an idle session's policy: it waits for no resume of any session on the disk, it
//! holds a bounded number of session locks, and the step of a nested refusal works as printed.

use std::time::Duration;

use pandra_ops::{PolicyNetworkRequest, policy_network_in};
use pandra_protocol::{ErrorCode, NetworkPreset, SessionId};
use pandra_test_support::TempDir;

use super::network::set;
use super::{allow, disk_policy, finished_run, go, next_device, served_session, sharing_many};
use crate::common::runs::RunFixture;
use crate::common::vm::{linux_harness, networked_runs, resume_request, step_command, waiting};

/// Configures a secret every run of `f` reads after its preflight, which waits for the file
/// `gate` and first writes `started`.
fn gate_secret(f: &RunFixture, started: &std::path::Path, gate: &std::path::Path) {
    let file = f.options().config_file.expect("a configuration file");
    let staged = std::fs::read_to_string(&file).expect("the configuration");
    std::fs::write(
        &file,
        format!(
            "{staged}\n[secrets.gate]\ncommand = \": > {}; while [ ! -e {} ]; do /bin/sleep 0.05; done; printf v\"\n\n[agents.\"{}\"]\nenv.GATE_TOKEN = {{ secret = \"gate\" }}\n",
            started.display(),
            gate.display(),
            f.identity()
        ),
    )
    .expect("the configuration");
}

/// A change of an idle session's policy waits for no resume: from a resume's preflight, which
/// reads the policy, to its VM's start, a change named for any session on the disk is refused as
/// the disk being in use, whether the resume is of the named session or of one that shares its
/// disk, so the resume never starts without a change that was answered.
#[tokio::test]
async fn a_change_while_a_resume_starts_is_refused() {
    let guest = TempDir::new();
    let (f, devices) = networked_runs(&guest, &waiting(), "", None).await;
    let (started, gate) = (guest.path().join("started"), guest.path().join("gate"));
    std::fs::write(&gate, "").expect("the gate open");
    gate_secret(&f, &started, &gate);
    let named = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    let [sibling] =
        <[SessionId; 1]>::try_from(sharing_many(&f, &named, 1).await).expect("one sibling");
    let busy = format!("the VM disk of session {} is in use", named.short());

    for (row, resumed) in [("the named session", named), ("a sibling", sibling)] {
        std::fs::remove_file(&gate).expect("the gate closed");
        std::fs::remove_file(&started).expect("ready for the resume");
        let drive = async {
            tokio::time::timeout(Duration::from_secs(20), async {
                while !started.exists() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the resume reads its secret");
            let refused = (
                allow(&f, &named, &["late.example.test"]).await,
                set(&f, &named, NetworkPreset::Strict).await,
            );
            let kept = disk_policy(&f, &named);
            std::fs::write(&gate, "").expect("the gate open");
            drop(next_device(&devices).await);
            served_session(&f, &resumed).await;
            go(&f);
            (refused, kept)
        };

        let (outcome, ((allowed, narrowed), kept)) =
            tokio::join!(f.resume(resume_request(&resumed)), drive);

        f.assert_ok(&outcome);
        std::fs::remove_file(linux_harness(&f).join("go")).expect("the go file");
        for (change, refused) in [
            ("allow host", allowed.map(drop)),
            ("network-preset", narrowed.map(drop)),
        ] {
            let error = refused.expect_err(change);
            assert_eq!(
                (error.code(), error.to_string()),
                (ErrorCode::SessionBusy, busy.clone()),
                "{row}: {change}"
            );
        }
        assert_eq!(kept, pandra_state::DiskPolicy::default(), "{row}");
    }
}

/// An idle change holds the lock of each session on the disk while it writes, at most 256
/// together: a disk of 256 sessions takes one, and a disk of 257 is refused before any lock.
#[tokio::test]
async fn a_change_locks_at_most_256_sessions() {
    let guest = TempDir::new();
    let (f, _devices) = networked_runs(&guest, &waiting(), "", None).await;
    let named = finished_run(&f).await;
    sharing_many(&f, &named, 255).await;

    let at_bound = allow(&f, &named, &["a.example.test"]).await;
    sharing_many(&f, &named, 1).await;
    let past = allow(&f, &named, &["b.example.test"]).await;

    assert!(at_bound.is_ok(), "{at_bound:?}");
    let error = past.expect_err("257 sessions");
    assert_eq!(
        (error.code(), error.exit_code()),
        (ErrorCode::UsageError, 2)
    );
    assert_eq!(
        error.to_string(),
        format!(
            "session {} shares its VM disk with 256 other sessions, and a change of the disk's policy takes at most 256 together; remove sessions with `pandra session remove`",
            named.short()
        )
    );
    assert_eq!(
        disk_policy(&f, &named)
            .allowed_hosts
            .into_iter()
            .collect::<Vec<_>>(),
        ["a.example.test:443"]
    );
}

/// A nested `policy network-preset` with `--no-config` prints a step that keeps it, and the step, run
/// by the user outside the run, records the preset.
#[tokio::test]
async fn a_nested_step_without_configuration_works_as_printed() {
    let guest = TempDir::new();
    let (f, _devices) = networked_runs(&guest, &waiting(), "", None).await;
    let named = finished_run(&f).await;
    let nested = f.context_with(
        pandra_ops::ContextOptions {
            config_file: None,
            no_config: true,
            ..f.options()
        },
        &[(
            "PANDRA_RUN_ID",
            "0123456789abcdef0123456789abcdef".to_owned(),
        )],
    );
    let request = PolicyNetworkRequest {
        session: named.to_string(),
        preset: NetworkPreset::Open,
    };

    let error = policy_network_in(&nested, request, f.temp.path())
        .await
        .expect_err("nested");

    assert_eq!(error.code(), ErrorCode::NestedRefused);
    let command = error.to_error_object().remediation[0]
        .command
        .clone()
        .expect("a command");
    assert!(
        command.ends_with(&format!("--no-config policy network-preset {named} open")),
        "{command}"
    );
    let out = step_command(&f, guest.path(), &command)
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "network-preset open\n"
    );
    assert_eq!(disk_policy(&f, &named).network, Some(NetworkPreset::Open));
}
