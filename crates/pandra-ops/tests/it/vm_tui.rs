//! TUI runs on the VM backend through the test guest, a real `sshd -i` on this machine that
//! stands for the VM's guest: the harness runs in the guest on a terminal of its own, its hooks
//! reach the run through a forward of the run's SSH connection to the run's hook socket, and the
//! VM is stopped on every way out of the run.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_ops::testing::test_guest;
use pandra_ops::{ContextOptions, PromptChoice, RemoveOnExit, RunRequest, TestGuest, run_tui_in};
use pandra_protocol::{Backend, ErrorCode, Outcome, SessionId, TuiSource, TuiTurn};
use pandra_state::{Listed, VmStore};
use pandra_test_support::{GuestNet, Scenario, Step, TempDir};
use pandra_vm::{MachineScript, ScriptedStart, ScriptedStop};

use crate::common::Recorder;
use crate::common::runs::RunFixture;
use crate::common::vm::{FAKE_VERSION, guest_harness, networked, vm_fixture, vm_fixture_with};
use crate::tui::{CancelAtStarting, Hooks, drive, tui_scenario};

mod attached;

/// The TUI run of `f` in `cx`, with the owners' sockets under the fixture's directory.
async fn run_tui(f: &RunFixture, cx: &pandra_ops::Context) -> pandra_ops::TuiOutcome {
    let request = RunRequest {
        prompt: PromptChoice::Text(String::new()),
        remove: RemoveOnExit::Keep,
        interaction: pandra_protocol::InteractionMode::Tui,
        ..crate::common::vm::vm_request()
    };
    run_tui_in(cx, request, f.temp.path()).await
}

/// The guest's end of the hook forward in the test guest of `guest`.
fn guest_hook_socket(guest: &Path) -> PathBuf {
    let below = Path::new(pandra_guest::boot::GUEST_CONTROL_SOCKET)
        .strip_prefix(pandra_guest::boot::GUEST_RUN_DIR)
        .expect("under the run directory");
    guest.join("guest").join(below)
}

/// The native conversation Claude Code was launched on, from its `--session-id`.
fn launch_native(hooks: &Hooks) -> String {
    let argv = &hooks.harness.argv;
    let at = argv
        .iter()
        .position(|arg| arg == "--session-id")
        .expect("--session-id");
    argv[at + 1].clone()
}

/// The one session of `f`.
fn only_session(f: &RunFixture) -> SessionId {
    let listed = f.sessions().list().expect("listed");
    let [Listed::Record(record)] = listed.as_slice() else {
        panic!("one session: {listed:?}");
    };
    record.id
}

/// The outcome of the last run of the session `id`.
fn last_outcome(f: &RunFixture, id: &SessionId) -> Option<Outcome> {
    let run = f.record(id).runs.last().expect("a run").run_id;
    f.sessions()
        .read_run(&run)
        .expect("read the run")
        .expect("a run record")
        .outcome
}

#[tokio::test]
async fn the_harness_runs_in_the_guest() {
    let guest = TempDir::new();
    let scenario = Scenario {
        version: format!("{FAKE_VERSION} (Claude Code)"),
        steps: vec![Step::Exit(7)],
    };
    let f = vm_fixture(guest.path(), &scenario).await;
    let cx = f.context(&[("TERM", "xterm-test".to_owned())]);

    let outcome = run_tui(&f, &cx).await;

    assert_eq!(outcome.exit_code, 7, "{}", f.events());
    let started = guest_harness(&f).invocations();
    let env = &started
        .last()
        .expect("the harness started in the guest")
        .env;
    let socket = guest_hook_socket(guest.path());
    for (name, value) in [
        ("PANDRA_GUEST", "1"),
        ("PANDRA_TUI_SOCKET", socket.to_str().expect("UTF-8")),
        ("TERM", "xterm-test"),
    ] {
        assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
    }
    assert!(
        f.harness().invocations().is_empty(),
        "nothing ran on the host"
    );
}

#[tokio::test]
async fn a_hook_in_the_guest_reaches_the_run() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &tui_scenario()).await;
    let cx = f.context(&[]);
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let native = launch_native(&hooks);
        let launch = hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("the launch conversation");
        let created = hooks
            .start("n2", TuiSource::New, None)
            .await
            .expect("a new conversation");
        let unknown = hooks.turn("never-recorded").await;
        // Read while the run holds them: one without a transcript is removed at the run's end.
        let records = (f.record(&launch), f.record(&created));
        // The hook socket serves no stop; the run's own token stops it.
        f.cancel().cancel();
        (records, unknown)
    };

    let (_, ((launch, created), unknown)) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    assert!(
        matches!(unknown, TuiTurn::Blocked { .. }),
        "a conversation the run never recorded: {unknown:?}"
    );
    assert_ne!(launch.id, created.id);
    assert_eq!(created.backend(), Backend::Vm);
    assert_eq!(created.vm, launch.vm, "the new session shares the disk");
}

#[tokio::test]
async fn a_stop_ends_the_tui() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &tui_scenario()).await;
    let cx = f.context(&[]);
    let script = async {
        let hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let socket = f
            .sessions()
            .read_run(&hooks.run)
            .expect("read the run")
            .expect("a run record")
            .socket
            .expect("the run's socket");
        f.cancel().cancel();
        PathBuf::from(socket).with_extension("hooks")
    };

    let (outcome, hook_socket) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    // As a host TUI stopped the same way: the fake harness exits 0 on SIGTERM.
    assert_eq!(outcome.exit_code, 0, "{}", f.events());
    let id = only_session(&f);
    assert_eq!(last_outcome(&f, &id), Some(Outcome::Interrupted));
    assert!(
        guest.path().join("stopped").exists(),
        "the guest was stopped"
    );
    assert!(!hook_socket.exists(), "{} is gone", hook_socket.display());
}

#[tokio::test]
async fn a_failed_launch_stops_the_vm() {
    let guest = TempDir::new();
    let options = ContextOptions {
        failpoints: [pandra_ops::Failpoint::AfterVmStarted].into(),
        ..ContextOptions::default()
    };
    let f = vm_fixture_with(guest.path(), &tui_scenario(), options, "").await;
    let cx = f.context(&[]);

    let outcome = tokio::time::timeout(Duration::from_secs(30), run_tui(&f, &cx))
        .await
        .expect("the run ends");

    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        f.last_error().code,
        ErrorCode::LaunchFailed,
        "{}",
        f.events()
    );
    assert!(
        guest.path().join("stopped").exists(),
        "the guest was stopped"
    );
    // The session without a conversation was removed with its disk, which the stopped VM no
    // longer held.
    let disks = std::fs::read_dir(f.data_dir().join("vm/disks"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_none_or(|ext| ext != "lock"))
        .count();
    assert_eq!((f.sessions().list().expect("listed").len(), disks), (0, 0));
}

/// Ctrl-C while the VM boots, a boot that then fails included, reports the interruption, and
/// the VM is stopped.
#[tokio::test]
async fn an_interrupted_boot_that_fails_reports_the_interruption() {
    let guest = TempDir::new();
    let options = ContextOptions {
        failpoints: [pandra_ops::Failpoint::AfterVmStarted].into(),
        ..ContextOptions::default()
    };
    let f = vm_fixture_with(guest.path(), &tui_scenario(), options, "").await;
    let cx = f.context(&[]);
    let sink = std::sync::Arc::new(CancelAtStarting {
        cancel: cx.cancel().clone(),
        events: Recorder::default(),
    });
    let cx = cx.with_events(std::sync::Arc::<CancelAtStarting>::clone(&sink));

    let outcome = tokio::time::timeout(Duration::from_secs(30), run_tui(&f, &cx))
        .await
        .expect("the run ends");

    let events = sink.events.events();
    let error = events.iter().find_map(|event| match event {
        pandra_protocol::Event::Error(error) => Some(error.code),
        _ => None,
    });
    assert_eq!(
        (outcome.exit_code, error),
        (130, Some(ErrorCode::Interrupted)),
        "{events:?}"
    );
    assert!(
        guest.path().join("stopped").exists(),
        "the guest was stopped"
    );
}

#[tokio::test]
async fn a_policy_change_during_a_tui_run() {
    let guest = TempDir::new();
    let (f, device) = networked(&guest, &tui_scenario(), "").await;
    let _net = GuestNet::start(device);
    let cx = f.context(&[]);
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let native = launch_native(&hooks);
        let session = hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("the launch conversation");
        let request = pandra_ops::PolicyAllowHost {
            session: session.to_string(),
            destinations: vec!["example.com".to_owned()],
            save: pandra_ops::SavePolicy::SessionOnly,
        };
        let allowed = tokio::time::timeout(
            Duration::from_secs(10),
            pandra_ops::policy_allow_host_in(&cx, request, f.temp.path()),
        )
        .await
        .expect("answered while the TUI runs");
        f.cancel().cancel();
        (session, allowed)
    };

    let (_, (session, allowed)) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    let document = allowed.expect("allowed");
    let listed: Vec<&str> = document
        .network
        .as_ref()
        .expect("a network")
        .destinations
        .iter()
        .map(|d| d.destination.as_str())
        .collect();
    assert!(listed.contains(&"example.com:443"), "{listed:?}");
    let record = f.record(&session);
    let policy = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION)
        .read_policy(record.vm_disk().expect("a VM session"))
        .expect("the disk's policy");
    assert!(
        policy.allowed_hosts.contains("example.com:443"),
        "{policy:?}"
    );
}

#[tokio::test]
async fn a_lost_guest_fails_the_run() {
    let guest = TempDir::new();
    let died = guest.path().join("died");
    let scenario = Scenario {
        version: format!("{FAKE_VERSION} (Claude Code)"),
        steps: vec![
            Step::WriteFile {
                path: died.to_string_lossy().into_owned(),
                contents: String::new(),
            },
            Step::Exit(255),
        ],
    };
    let f = vm_fixture(guest.path(), &scenario).await;
    let dying = ContextOptions {
        test_guest: Some(TestGuest {
            machine: Some(MachineScript {
                start: ScriptedStart::Running,
                stop: ScriptedStop::Stopped,
                dies_when: Some(died),
            }),
            ..test_guest(guest.path())
        }),
        ..f.options()
    };
    let cx = f.context_with(dying, &[]);

    let outcome = run_tui(&f, &cx).await;

    assert_eq!(outcome.exit_code, 1, "{}", f.events());
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::HarnessExited);
    assert!(
        error.message.contains("the VM stopped"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn the_sessions_a_run_holds_are_bounded() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &tui_scenario()).await;
    let cx = f.context(&[]);
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let native = launch_native(&hooks);
        hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("the launch conversation");
        for n in 1..=63 {
            hooks
                .start(&format!("n{n}"), TuiSource::New, None)
                .await
                .expect("a session within the bound");
        }
        let refused = hooks.start("n64", TuiSource::New, None).await;
        let blocked = hooks.turn("n64").await;
        let held = hooks.turn("n63").await;
        let sessions = f.sessions().list().expect("listed").len();
        f.cancel().cancel();
        (refused, blocked, held, sessions)
    };

    let (_, (refused, blocked, held, sessions)) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    let bound = "this run holds 64 sessions, the most one TUI run in a VM holds; start another run to work in this conversation";
    let refused = refused.expect_err("the 65th conversation is refused");
    assert!(refused.to_string().contains(bound), "{refused}");
    assert_eq!(
        blocked,
        TuiTurn::Blocked {
            reason: bound.to_owned()
        }
    );
    assert_eq!(held, TuiTurn::Allowed);
    assert_eq!(sessions, 64, "no record for the refused conversation");
}

#[tokio::test]
async fn a_resumed_tui_runs_in_the_guest_and_stops_its_vm() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    let outcome = f.run(crate::common::vm::vm_request()).await;
    f.assert_ok(&outcome);
    let id = outcome.result.session_id.expect("a session");
    std::fs::remove_file(guest.path().join("stopped")).expect("the first run's stop marker");
    crate::common::vm::play_in_guest(&f, &tui_scenario());
    let request = pandra_ops::session::ResumeRequest {
        prompt: pandra_ops::session::ResumePrompt::Text(String::new()),
        interaction: pandra_protocol::InteractionMode::Tui,
        ..crate::common::vm::resume_request(&id)
    };
    let cx = f.context(&[]);
    let script = async {
        let hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        f.cancel().cancel();
        hooks.harness
    };

    let (_, harness) = drive(
        Box::pin(pandra_ops::resume_tui_in(&cx, request, f.temp.path())),
        script,
    )
    .await;

    assert_eq!(
        harness.env.get("PANDRA_GUEST").map(String::as_str),
        Some("1")
    );
    assert!(
        guest.path().join("stopped").exists(),
        "the guest was stopped"
    );
    assert_eq!(last_outcome(&f, &id), Some(Outcome::Interrupted));
}

#[tokio::test]
async fn a_tui_run_reports_its_refusals() {
    let guest = TempDir::new();
    let (f, device) = networked(&guest, &tui_scenario(), "").await;
    let net = GuestNet::start(device);
    let cx = f.context(&[]);
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let native = launch_native(&hooks);
        let launch = hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("the launch conversation");
        // A conversation that never writes a transcript: its session goes at the run's end.
        hooks
            .start("n2", TuiSource::New, None)
            .await
            .expect("a new conversation");
        assert_eq!(
            net.resolve("blocked.example.com").await,
            pandra_test_support::DnsAnswer::NoSuchName,
            "the lookup is refused"
        );
        f.cancel().cancel();
        launch
    };

    let (outcome, launch) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    let refused: Vec<(&str, Option<u16>)> = outcome
        .refused
        .iter()
        .map(|refused| (refused.host.as_str(), refused.port))
        .collect();
    assert_eq!(refused, [("blocked.example.com", None)]);
    assert_eq!(outcome.refused_beyond_limit, 0);
    // The launch session stays, so the command that names it still works.
    assert_eq!(only_session(&f), launch, "the other session went");
    assert!(!outcome.session_removed);
    assert!(
        outcome.refused[0]
            .allow_command
            .as_deref()
            .is_some_and(|command| command.contains(&launch.to_string()[..8])),
        "{:?}",
        outcome.refused
    );
}

#[tokio::test]
async fn a_transcript_through_a_link_in_the_home_is_not_recorded() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &tui_scenario()).await;
    let cx = f.context(&[]);
    let script = async {
        let mut hooks = Hooks::connect_on(&guest_harness(&f), 0).await;
        let native = launch_native(&hooks);
        let launch = hooks
            .start(&native, TuiSource::Startup, None)
            .await
            .expect("the launch conversation");
        let transcript = linked_transcript(&f, &launch);
        let session = hooks
            .start("n2", TuiSource::New, transcript.to_str())
            .await
            .expect("a new conversation");
        let path = f.record(&session).conversation.and_then(|c| c.path);
        f.cancel().cancel();
        path
    };

    let (_, path) = drive(Box::pin(run_tui(&f, &cx)), script).await;

    assert_eq!(path, None, "a guest's path through a link is not recorded");
}

/// A regular file in the harness home of `session`, as a path that passes a link to a directory
/// inside that home.
fn linked_transcript(f: &RunFixture, session: &SessionId) -> PathBuf {
    let home = pandra_state::home_dir(&f.data_dir(), f.record(session).home_id());
    std::fs::create_dir_all(home.join("real")).expect("a directory in the home");
    std::fs::write(home.join("real/n2.jsonl"), "{}\n").expect("a transcript");
    std::os::unix::fs::symlink(home.join("real"), home.join("link")).expect("a link");
    home.join("link/n2.jsonl")
}
