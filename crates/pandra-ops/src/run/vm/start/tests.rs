use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pandra_backend::{BackendError, ExitInfo, ExitStatus, GuestChannel, GuestSide};
use pandra_protocol::SessionId;
use pandra_test_support::TempDir;
use pandra_vm::{Machine, MachineScript, ScriptedStart, ScriptedStop, StopOutcome};
use tokio::sync::OnceCell;
use tokio::time::Instant;

use super::{GuestLoss, VmRun, guest_loss};

/// A VM of `machine` whose channel's files are in `dir`, which this creates.
async fn vm(dir: &Path, machine: Option<Machine>) -> VmRun {
    std::fs::create_dir_all(dir).expect("the VM's directory");
    let side = GuestSide {
        user: "agent",
        stop_user: "root",
        run_dir: dir,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let (channel, _) =
        GuestChannel::create(&dir.join("ssh"), &dir.join("bridge.ssh"), &side, deadline)
            .await
            .expect("the channel");
    VmRun {
        machine: machine.map(Arc::new),
        channel,
        bridge: dir.join("bridge.ssh"),
        home: "0123456789abcdef0123456789abcdef"
            .parse::<SessionId>()
            .expect("an ID"),
        serving: OnceLock::new(),
        ready: OnceLock::new(),
        stopped: OnceCell::new(),
        network: std::sync::Mutex::new(None),
    }
}

fn exited(code: i32) -> ExitInfo {
    ExitInfo {
        status: ExitStatus::Code(code),
        signalled_by_pandra: false,
    }
}

fn ssh(message: &str) -> BackendError {
    BackendError::Ssh {
        message: message.to_owned(),
    }
}

/// While the machine runs, or with none, ssh's own failure is a lost connection, and every exit
/// of the process, 255 included, is the harness's own.
#[tokio::test]
async fn a_running_guest_loses_only_its_connection() {
    let dir = TempDir::new();
    let running = Machine::scripted(MachineScript {
        start: ScriptedStart::Running,
        stop: ScriptedStop::Stopped,
        dies_when: None,
    })
    .await
    .machine;
    let vms = [
        ("no machine", vm(&dir.path().join("none"), None).await),
        (
            "a running machine",
            vm(&dir.path().join("running"), Some(running)).await,
        ),
    ];
    // The wait for a stop the machine never reports passes at once.
    tokio::time::pause();
    for (name, vm) in &vms {
        let rows = [
            (
                "ssh failed",
                Err(ssh("client_loop: send disconnect: Broken pipe")),
                Some(GuestLoss::Connection(
                    "client_loop: send disconnect: Broken pipe".to_owned(),
                )),
            ),
            ("exit 255", Ok(exited(255)), None),
            ("exit 1", Ok(exited(1)), None),
        ];
        for (row, end, expected) in rows {
            let lost = guest_loss(vm, end.as_ref()).await;
            assert_eq!(lost, expected, "{name}: {row}");
        }
    }
}

/// Once the machine stopped, an exit of 255 and ssh's failure are a stopped VM, with the console's
/// lines; the harness's other exits stay its own.
#[tokio::test]
async fn a_stopped_machine_is_a_lost_guest() {
    let dir = TempDir::new();
    let machine = Machine::scripted(MachineScript {
        start: ScriptedStart::Running,
        stop: ScriptedStop::Stopped,
        dies_when: None,
    })
    .await
    .machine;
    assert_eq!(machine.stop(Duration::ZERO).await, StopOutcome::Stopped);
    let vm = vm(dir.path(), Some(machine)).await;
    tokio::time::pause();
    let rows = [
        (
            "exit 255",
            Ok(exited(255)),
            Some(GuestLoss::VmStopped(Vec::new())),
        ),
        (
            "ssh failed",
            Err(ssh("lost")),
            Some(GuestLoss::VmStopped(Vec::new())),
        ),
        ("exit 1", Ok(exited(1)), None),
    ];
    for (row, end, expected) in rows {
        assert_eq!(guest_loss(&vm, end.as_ref()).await, expected, "{row}");
    }
}

/// The messages name the loss, ssh's text escaped, and only a stopped VM's error carries the
/// console's lines.
#[test]
fn the_loss_s_error() {
    let connection = GuestLoss::Connection("closed\u{1b}[31m".to_owned()).into_op_error();
    assert_eq!(
        (connection.code(), connection.message()),
        (
            pandra_protocol::ErrorCode::HarnessExited,
            "the connection to the VM ended: closed\\u{1b}[31m"
        )
    );
    assert_eq!(connection.details(), None);
    let stopped = GuestLoss::VmStopped(vec!["panic".to_owned()]).into_op_error();
    assert_eq!(stopped.message(), "the VM stopped");
    assert_eq!(
        stopped.details(),
        Some(&serde_json::json!({ "console": ["panic"] }))
    );
}
