//! Codex's TUI in a VM: its app server and the TUI attached to it both run in the guest, the
//! server's hooks reach the run through the hook forward, and the TUI reaches the relay on the
//! host through a second forward, so the run's settings and the guest's bounds apply.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pandra_harness_codex::MAX_CLIENT_MESSAGE_BYTES;
use pandra_ops::{PromptChoice, RemoveOnExit, RunRequest, run_tui_in};
use pandra_protocol::{ErrorCode, HarnessKind, TuiSource};
use pandra_test_support::{HarnessFixture, Invocation, Scenario, Step, TempDir};
use pandra_vm::{MachineScript, ScriptedStart, ScriptedStop};
use rustix::process::{Pid, test_kill_process_group};

use super::{Hooks, drive, guest_hook_socket};
use crate::common::runs::RunFixture;

/// The version of Codex these rows stage as the guest's Linux build.
const CODEX_VERSION: &str = "0.167.2";

/// A VM fixture whose guest's Codex plays `steps` as the TUI's app server and `client` as the TUI
/// attached to it.
async fn codex_fixture(guest: &TempDir, client: Vec<Step>, steps: Vec<Step>) -> RunFixture {
    let test_guest = pandra_ops::testing::test_guest(guest.path());
    codex_fixture_with(guest, (client, steps), test_guest).await
}

/// [`codex_fixture`] with `test_guest` standing for the VM.
async fn codex_fixture_with(
    guest: &TempDir,
    (client, steps): (Vec<Step>, Vec<Step>),
    test_guest: pandra_ops::TestGuest,
) -> RunFixture {
    let options = pandra_ops::ContextOptions {
        test_guest: Some(test_guest),
        keychain_program: Some(crate::common::vm::empty_keychain(guest.path())),
        ..pandra_ops::ContextOptions::default()
    };
    let f = RunFixture::builder()
        .config_file("")
        .without_harness()
        .options(options)
        .build()
        .await;
    let staged = pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (HarnessKind::Codex, CODEX_VERSION),
        &f.temp.path().join("vm-parts"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage Codex's parts");
    f.configure(&staged);
    let mut all = vec![Step::Attached(client)];
    all.extend(steps);
    let scenario = Scenario {
        version: format!("codex-cli {CODEX_VERSION}"),
        steps: all,
    };
    std::fs::write(
        codex_build(&f).join(format!("codex{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&scenario).expect("a scenario is JSON"),
    )
    .expect("write the scenario");
    f
}

/// The directory of the staged Linux build of Codex's program.
fn codex_build(f: &RunFixture) -> PathBuf {
    f.data_dir()
        .join("harnesses/codex")
        .join(format!("{CODEX_VERSION}-linux-arm64/bin"))
}

/// The guest's Codex, whose record says what each start received.
fn guest_codex(f: &RunFixture) -> HarnessFixture {
    HarnessFixture::at(&codex_build(f), "codex")
}

/// Codex's TUI run of the project in a VM.
async fn run_codex_tui(f: &RunFixture) -> pandra_ops::TuiOutcome {
    let request = RunRequest {
        harness: Some(HarnessKind::Codex),
        prompt: PromptChoice::Text(String::new()),
        remove: RemoveOnExit::Keep,
        interaction: pandra_protocol::InteractionMode::Tui,
        ..crate::common::vm::vm_request()
    };
    run_tui_in(&f.context(&[]), request, f.temp.path()).await
}

/// The start of the guest's server, and of its client.
fn server_and_client(f: &RunFixture) -> (Invocation, Invocation) {
    let started = guest_codex(f).invocations();
    let find = |arg: &str| {
        started
            .iter()
            .find(|invocation| invocation.argv.iter().any(|a| a == arg))
            .cloned()
            .unwrap_or_else(|| panic!("a start with {arg}: {started:?}"))
    };
    (find("app-server"), find("--remote"))
}

/// The client's first message, which the server acknowledges once it read it.
fn initialize() -> serde_json::Value {
    serde_json::json!({"id": 1, "method": "initialize", "params": {}})
}

/// Waits until the guest's Codex created the file at `path`, without blocking the run's tasks,
/// and returns whether it did within 20 seconds: the test stops the run before it asserts, so a
/// file that never comes leaves no guest process behind.
async fn appeared(path: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// The guest's end of the forward to the relay's socket.
fn guest_codex_socket(guest: &Path) -> PathBuf {
    let below = Path::new(pandra_guest::boot::GUEST_CODEX_SOCKET)
        .strip_prefix(pandra_guest::boot::GUEST_RUN_DIR)
        .expect("under the run directory");
    guest.join("guest").join(below)
}

#[tokio::test]
async fn both_run_in_the_guest_and_the_servers_hooks_reach_the_run() {
    let guest = TempDir::new();
    let f = codex_fixture(&guest, vec![Step::WaitSignal], vec![Step::WaitEof]).await;
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_codex(&f), 0).await;
        let bound = hooks
            .start("019a-thread", TuiSource::Startup, None)
            .await
            .expect("bound through the server's forward");
        // Read while the run holds it: a session without a transcript is removed at the end.
        let conversation = f.record(&bound).conversation.map(|c| c.id);
        f.cancel().cancel();
        conversation
    };

    let (_, conversation) = drive(Box::pin(run_codex_tui(&f)), script).await;

    let (server, client) = server_and_client(&f);
    let hook = guest_hook_socket(guest.path());
    for (name, invocation) in [("server", &server), ("client", &client)] {
        assert_eq!(
            invocation.env.get("PANDRA_GUEST").map(String::as_str),
            Some("1"),
            "{name}"
        );
    }
    assert_eq!(
        server.env.get("PANDRA_TUI_SOCKET").map(String::as_str),
        hook.to_str()
    );
    assert_eq!(client.env.get("PANDRA_TUI_SOCKET"), None);
    let endpoint = format!("unix://{}", guest_codex_socket(guest.path()).display());
    assert!(client.argv.contains(&endpoint), "{:?}", client.argv);
    assert_eq!(conversation.as_deref(), Some("019a-thread"));
}

#[tokio::test]
async fn a_thread_carries_the_runs_settings() {
    let guest = TempDir::new();
    let read = guest.path().join("read");
    let start = serde_json::json!({
        "id": 2,
        "method": "thread/start",
        "params": {"approvalPolicy": "untrusted", "sandbox": "read-only", "config": {}},
    });
    let f = codex_fixture(
        &guest,
        vec![Step::Emit(start), Step::WaitSignal],
        vec![
            Step::Expect {
                pattern: serde_json::json!({"method": "thread/start"}),
                bind: BTreeMap::new(),
                ack: Some(read.to_string_lossy().into_owned()),
            },
            Step::WaitEof,
        ],
    )
    .await;
    let script = async {
        let read = appeared(&read).await;
        f.cancel().cancel();
        read
    };

    let (_, read) = drive(Box::pin(run_codex_tui(&f)), script).await;

    assert!(read, "the server read the thread in time");
    let (server, _) = server_and_client(&f);
    let line: serde_json::Value =
        serde_json::from_str(server.stdin.first().expect("the server read the thread"))
            .expect("JSON");
    assert_eq!(
        (
            &line["params"]["approvalPolicy"],
            &line["params"]["sandbox"]
        ),
        (
            &serde_json::json!("on-request"),
            &serde_json::json!("workspace-write")
        ),
        "{line}"
    );
}

#[tokio::test]
async fn the_exit_code_is_the_clients() {
    let guest = TempDir::new();
    let f = codex_fixture(&guest, vec![Step::Exit(4)], vec![Step::WaitEof]).await;

    let outcome = tokio::time::timeout(Duration::from_secs(30), run_codex_tui(&f))
        .await
        .expect("the run ends");

    assert_eq!(outcome.exit_code, 4, "{}", f.events());
}

#[tokio::test]
async fn a_stop_ends_both() {
    let guest = TempDir::new();
    let f = codex_fixture(&guest, vec![Step::WaitSignal], vec![Step::WaitEof]).await;
    let script = async {
        Hooks::connect_on(&guest_codex(&f), 0).await;
        f.cancel().cancel();
    };

    drive(Box::pin(run_codex_tui(&f)), script).await;

    for invocation in guest_codex(&f).invocations() {
        let group = Pid::from_raw(invocation.pgid).expect("a process group");
        assert!(
            test_kill_process_group(group).is_err(),
            "{:?} is gone after the run",
            invocation.argv
        );
    }
}

#[tokio::test]
async fn a_server_that_ends_first_fails_the_run() {
    let guest = TempDir::new();
    let f = codex_fixture(
        &guest,
        vec![Step::Emit(initialize()), Step::WaitSignal],
        vec![
            Step::Expect {
                pattern: initialize(),
                bind: BTreeMap::new(),
                ack: None,
            },
            Step::Stderr("the server broke".to_owned()),
            Step::Exit(3),
        ],
    )
    .await;

    let outcome = tokio::time::timeout(Duration::from_secs(30), run_codex_tui(&f))
        .await
        .expect("the run ends once Pandra stopped the client");

    assert_eq!(outcome.exit_code, 3, "the server's exit code");
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessExited, "{error:?}");
    assert!(error.message.contains("the server broke"), "{error:?}");
}

#[tokio::test]
async fn a_client_message_past_the_bound_closes() {
    let guest = TempDir::new();
    let read = guest.path().join("read");
    // `{"method":"..","params":{"pad":"..."}}` of exactly `bytes` bytes, sent from a file and
    // counted rather than recorded, since a debug build takes seconds to encode, parse, or record
    // 16 MiB of JSON.
    let message = |method: &str, bytes: usize| {
        let frame = format!(r#"{{"method":"{method}","params":{{"pad":""}}}}"#).len();
        let pad = "x".repeat(bytes - frame);
        let path = guest.path().join(method);
        std::fs::write(
            &path,
            format!(r#"{{"method":"{method}","params":{{"pad":"{pad}"}}}}"#),
        )
        .expect("write the message");
        Step::EmitFile(path.to_string_lossy().into_owned())
    };
    let f = codex_fixture(
        &guest,
        vec![
            message("at", MAX_CLIENT_MESSAGE_BYTES),
            // The relay ends the connection at the first frame it refuses and drops a message the
            // same read completed before it, so the second goes once the server counted the first.
            Step::WaitFile(read.to_string_lossy().into_owned()),
            // Its connection closed under this write, the client fails with the fake's status 97,
            // which ends the run; a relay that took the write ends it with the client's own 9.
            message("past", MAX_CLIENT_MESSAGE_BYTES + 1),
            Step::Exit(9),
        ],
        vec![
            Step::CountLine {
                ack: read.to_string_lossy().into_owned(),
            },
            Step::WaitEof,
        ],
    )
    .await;

    // The client's failure ends the run once the server counted; the script stops it otherwise.
    let script = async {
        let counted = appeared(&read).await;
        if !counted {
            f.cancel().cancel();
        }
        counted
    };

    let (outcome, counted) = drive(Box::pin(run_codex_tui(&f)), script).await;

    assert!(
        counted,
        "the server counted the message at the bound in time"
    );
    assert_eq!(
        outcome.exit_code, 97,
        "the client's write past the bound failed"
    );
    let (server, _) = server_and_client(&f);
    assert_eq!(
        (
            std::fs::read_to_string(&read).expect("the server's count"),
            server.stdin
        ),
        (MAX_CLIENT_MESSAGE_BYTES.to_string(), Vec::<String>::new()),
        "the server read the message at the bound and not the one past it"
    );
}

#[tokio::test]
async fn a_lost_server_fails_the_run() {
    let guest = TempDir::new();
    let died = guest.path().join("died");
    let f = codex_fixture(
        &guest,
        vec![Step::Emit(initialize()), Step::WaitSignal],
        vec![
            Step::Expect {
                pattern: initialize(),
                bind: BTreeMap::new(),
                ack: None,
            },
            Step::WriteFile {
                path: died.to_string_lossy().into_owned(),
                contents: String::new(),
            },
            Step::Exit(255),
        ],
    )
    .await;
    let dying = pandra_ops::ContextOptions {
        test_guest: Some(pandra_ops::TestGuest {
            machine: Some(MachineScript {
                start: ScriptedStart::Running,
                stop: ScriptedStop::Stopped,
                dies_when: Some(died),
            }),
            ..pandra_ops::testing::test_guest(guest.path())
        }),
        ..f.options()
    };
    let request = RunRequest {
        harness: Some(HarnessKind::Codex),
        prompt: PromptChoice::Text(String::new()),
        interaction: pandra_protocol::InteractionMode::Tui,
        ..crate::common::vm::vm_request()
    };

    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        run_tui_in(&f.context_with(dying, &[]), request, f.temp.path()),
    )
    .await
    .expect("the run ends");

    assert_eq!(outcome.exit_code, 1, "{}", f.events());
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessExited);
    assert!(
        error.message.contains("the VM stopped"),
        "{}",
        error.message
    );
    for invocation in guest_codex(&f).invocations() {
        let group = Pid::from_raw(invocation.pgid).expect("a process group");
        assert!(
            test_kill_process_group(group).is_err(),
            "{:?} is gone after the run",
            invocation.argv
        );
    }
}

/// A server whose ssh fails with a message of its own, here because its hook forward cannot bind
/// over a directory planted at the guest's path, fails the run as a lost connection, and the
/// client's ssh, still running, is stopped and waited for before the launch ends. The test guest
/// holds every connection made once the run's hook socket is gone, which is the VM's stop after
/// the launch ended, until the test looked at the client: so the stop, which would end the
/// client's connection anyway, comes only after the look.
#[tokio::test]
async fn a_server_whose_ssh_fails_stops_the_client() {
    let guest = TempDir::new();
    let root: Arc<OnceLock<PathBuf>> = Arc::default();
    let release = guest.path().join("release");
    let test_guest = held_after_the_launch(guest.path(), Arc::clone(&root), release.clone());
    let f = codex_fixture_with(
        &guest,
        (vec![Step::WaitSignal], vec![Step::WaitEof]),
        test_guest,
    )
    .await;
    root.set(f.temp.path().to_owned()).expect("set once");
    std::fs::create_dir_all(guest_hook_socket(guest.path())).expect("a directory in the way");
    let watch = async {
        let deadline = Instant::now() + Duration::from_secs(10);
        let (client, hooks) = loop {
            if let (Some(pid), Some(hooks)) = (
                terminal_ssh_children().first().copied(),
                hook_socket(f.temp.path()),
            ) {
                break (pid, hooks);
            }
            assert!(
                Instant::now() < deadline,
                "the client and the hook socket appear"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        };
        while hooks.exists() {
            assert!(Instant::now() < deadline, "the hook socket goes");
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let left = std::path::Path::new(&format!("/proc/{client}")).exists();
        std::fs::write(&release, "").expect("release the VM's stop");
        left
    };

    let (outcome, client_left) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(run_codex_tui(&f), watch)
    })
    .await
    .expect("the run ends");

    assert_eq!(outcome.exit_code, 1, "{}", f.events());
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessExited);
    assert!(
        error.message.contains("the connection to the VM ended"),
        "{}",
        error.message
    );
    assert!(
        !client_left,
        "the client's ssh was stopped and waited for when the launch ended"
    );
}

/// The test guest of `dir`, whose connections made after the run's hook socket under `root` was
/// bound and is gone again wait until `release` exists, for at most 20 seconds.
fn held_after_the_launch(
    dir: &Path,
    root: Arc<OnceLock<PathBuf>>,
    release: PathBuf,
) -> pandra_ops::TestGuest {
    let mut test_guest = pandra_ops::testing::test_guest(dir);
    let inner = Arc::clone(&test_guest.connect);
    let seen = Arc::new(AtomicBool::new(false));
    test_guest.connect = Arc::new(move |boot: &Path| {
        let (inner, boot, release) = (Arc::clone(&inner), boot.to_owned(), release.clone());
        let bound = root.get().and_then(|root| hook_socket(root)).is_some();
        let hold = if bound {
            seen.store(true, Ordering::SeqCst);
            false
        } else {
            seen.load(Ordering::SeqCst)
        };
        Box::pin(async move {
            let deadline = Instant::now() + Duration::from_secs(20);
            while hold && !release.exists() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            inner(&boot).await
        })
    });
    test_guest
}

/// The run's hook socket under `dir`, once it is bound.
fn hook_socket(dir: &Path) -> Option<PathBuf> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(&current).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(_) if path.extension().is_some_and(|ext| ext == "hooks") => return Some(path),
                _ => {}
            }
        }
    }
    None
}

/// The processes of this test that run `ssh -tt`, the client of a TUI in the guest.
fn terminal_ssh_children() -> Vec<u32> {
    let me = std::process::id().to_string();
    std::fs::read_dir("/proc")
        .expect("/proc")
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            let parent = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.split_whitespace().nth(1).map(str::to_owned));
            let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            let args: Vec<&[u8]> = cmdline.split(|byte| *byte == 0).collect();
            parent.as_deref() == Some(me.as_str())
                && args
                    .first()
                    .is_some_and(|program| program.ends_with(b"ssh"))
                && args.contains(&b"-tt".as_slice())
        })
        .collect()
}

#[tokio::test]
async fn the_hooks_are_trusted_in_the_guest_before_the_tui() {
    use std::os::unix::fs::PermissionsExt as _;

    let guest = TempDir::new();
    let listed = serde_json::json!({
        "eventName": "stop",
        "matcher": null,
        "command": "\"$CODEX_HOME/pandra-hooks/run/1\"",
        "timeoutSec": 600,
    });
    let mut setup = pandra_test_support::codex_hook_trust(&listed, "trusted");
    setup.extend([Step::WaitEof, Step::Exit(0)]);
    // The setup's `initialize` names Pandra's client; the server's first line is the client's.
    let server = vec![Step::Choose {
        branches: vec![
            pandra_test_support::Branch {
                contains: Some("pandra".to_owned()),
                env: BTreeMap::new(),
                steps: setup,
            },
            pandra_test_support::Branch {
                contains: Some("initialize".to_owned()),
                env: BTreeMap::new(),
                steps: vec![Step::WaitEof],
            },
        ],
    }];
    let f = codex_fixture(
        &guest,
        vec![Step::Emit(initialize()), Step::WaitSignal],
        server,
    )
    .await;
    f.define("\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/stop.sh\"\n");
    std::fs::create_dir(f.project().join("hooks")).expect("create hooks/");
    let stop = f.project().join("hooks/stop.sh");
    std::fs::write(&stop, "#!/bin/sh\nexit 0\n").expect("write the hook");
    std::fs::set_permissions(&stop, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let script = async {
        Hooks::connect_on(&guest_codex(&f), 0).await;
        f.cancel().cancel();
    };

    drive(Box::pin(run_codex_tui(&f)), script).await;

    let started: Vec<Invocation> = guest_codex(&f)
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.contains(&"--version".to_owned()))
        .collect();
    let [setup, second, third]: [Invocation; 3] = started.try_into().expect("three starts");
    let methods: Vec<String> = setup
        .stdin
        .iter()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).expect("JSON");
            line["method"].as_str().unwrap_or_default().to_owned()
        })
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "hooks/list",
            "config/batchWrite",
            "hooks/list",
        ],
        "the setup starts first and trusts the hook: {:?}",
        setup.argv
    );
    assert_eq!(
        setup.env.get("PANDRA_GUEST").map(String::as_str),
        Some("1"),
        "the setup runs in the guest"
    );
    let remote = |start: &Invocation| start.argv.contains(&"--remote".to_owned());
    assert!(
        remote(&second) != remote(&third),
        "the server and the client start after the setup: {:?} {:?}",
        second.argv,
        third.argv
    );
}
