//! Codex's TUI: its thread is bound at the first turn, and the control socket relays one client.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use pandra_harness_codex::MAX_CLIENT_MESSAGE_BYTES;
use pandra_ops::{ContextOptions, Failpoint, PromptChoice, RemoveOnExit, RunRequest, run_tui_in};
use pandra_protocol::{ErrorCode, Event, HarnessKind, TuiSource, TuiTurn};
use pandra_test_support::{Branch, Invocation, Scenario, Step, codex_hook_trust};
use rustix::process::{Pid, test_kill_process_group};

use super::{Fixture, Hooks, LIMIT, POLL, drive, tui_request};

/// A fixture whose fake Codex plays `steps` as the TUI's app server and `client` as the TUI that
/// attaches to it.
pub(super) async fn codex_fixture(client: Vec<Step>, steps: Vec<Step>) -> Fixture {
    codex_fixture_with(client, steps, ContextOptions::default()).await
}

/// [`codex_fixture`], with `options` in place of the default ones.
async fn codex_fixture_with(
    client: Vec<Step>,
    steps: Vec<Step>,
    options: ContextOptions,
) -> Fixture {
    let mut all = vec![Step::Attached(client)];
    all.extend(steps);
    let scenario = Scenario {
        version: "codex-cli 0.167.2".to_owned(),
        steps: all,
    };
    Fixture::with_options("codex", &scenario, options).await
}

/// A TUI run of the project on Codex.
pub(super) fn codex_tui_request() -> RunRequest {
    RunRequest {
        harness: Some(HarnessKind::Codex),
        ..tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep)
    }
}

/// Waits until the fake harness created the file at `path`, without blocking the run's tasks,
/// and returns whether it did within [`LIMIT`]: the test stops the run before it asserts, so a
/// file that never comes leaves no fake Codex behind.
async fn appeared(path: &Path) -> bool {
    let deadline = Instant::now() + LIMIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
    true
}

/// The client's first message, which the server acknowledges once it read it.
fn initialize() -> serde_json::Value {
    serde_json::json!({"id": 1, "method": "initialize", "params": {}})
}

#[tokio::test]
async fn codex_binds_its_thread_at_the_first_turn() {
    let f = codex_fixture(vec![Step::WaitSignal], vec![Step::WaitEof]).await;
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let status = hooks.client.status(&hooks.run).await.expect("status");
        let launch = status.active_session.expect("the launch session");
        let before = f.record(&launch).conversation;
        // Codex names the thread only in the first turn's `SessionStart`.
        let bound = hooks
            .start_saved(&f, "019a-thread", TuiSource::Startup)
            .await
            .expect("bound");
        let turn = hooks.turn("019a-thread").await;
        hooks.stop().await;
        (launch, before, bound, turn)
    };
    let (_, (launch, before, bound, turn)) = drive(Box::pin(tui), script).await;

    assert_eq!(before, None, "no thread before the first turn");
    assert_eq!(bound, launch, "the first startup binds the launch session");
    assert_eq!(turn, TuiTurn::Allowed);
    assert_eq!(
        f.record(&launch).conversation.map(|c| c.id).as_deref(),
        Some("019a-thread")
    );
}

#[tokio::test]
async fn a_failed_flush_after_the_bind_leaves_the_thread_this_runs() {
    let options = ContextOptions {
        failpoints: [Failpoint::ResumableFlushFails].into(),
        ..ContextOptions::default()
    };
    let f = codex_fixture_with(vec![Step::WaitSignal], vec![Step::WaitEof], options).await;
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let mut hooks = Hooks::connect(&f, 0).await;
        let bound = hooks
            .start_saved(&f, "019a-thread", TuiSource::Startup)
            .await;
        let turn = hooks.turn("019a-thread").await;
        hooks.stop().await;
        (bound, turn)
    };
    let (_, (bound, turn)) = drive(Box::pin(tui), script).await;

    assert!(
        bound.is_err(),
        "the failed flush reaches the hook: {bound:?}"
    );
    assert_eq!(turn, TuiTurn::Allowed, "the run's own thread is not busy");
}

#[tokio::test]
async fn a_server_ending_first_fails_the_run() {
    let f = codex_fixture(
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

    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(run_tui_in(&f.cx, codex_tui_request(), f.temp.path())),
    )
    .await
    .expect("the run ends once Pandra stopped the client");

    assert_eq!(outcome.exit_code, 3, "the server's exit code");
    let error = f.error();
    assert_eq!(error.code, ErrorCode::HarnessExited, "{error:?}");
    assert!(
        error.message.contains("the server broke"),
        "the end of the server's error output: {error:?}"
    );
}

#[tokio::test]
async fn the_socket_serves_one_client() {
    let f = codex_fixture(
        vec![Step::Emit(initialize()), Step::WaitSignal],
        vec![
            Step::Expect {
                pattern: initialize(),
                bind: BTreeMap::new(),
                ack: Some("attached".to_owned()),
            },
            Step::WaitEof,
        ],
    )
    .await;
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        let attached = appeared(&f.harness.path_dir().join("attached")).await;
        let second = attached.then(|| {
            let client = f
                .harness
                .invocations()
                .into_iter()
                .find(|invocation| invocation.argv.iter().any(|arg| arg == "--remote"))
                .expect("the client started");
            let at = client.argv.iter().position(|arg| arg == "--remote");
            let endpoint = at
                .and_then(|at| client.argv.get(at + 1))
                .expect("an endpoint");
            let socket = endpoint.strip_prefix("unix://").expect("a unix socket");
            std::os::unix::net::UnixStream::connect(socket)
        });
        hooks.stop().await;
        second
    };
    let (outcome, second) = drive(Box::pin(tui), script).await;

    let second = second.expect("the server read the client's message in time");
    assert!(second.is_err(), "a second client is refused: {second:?}");
    assert_eq!(
        outcome.exit_code, 0,
        "the client's own status after the stop"
    );
}

/// A message to the server of more bytes than a pipe holds.
fn large_message(method: &str) -> serde_json::Value {
    serde_json::json!({"method": method, "params": {"pad": "x".repeat(100 * 1024)}})
}

#[tokio::test]
async fn a_stop_ends_a_blocked_server_input() {
    // The server reads the first message and no more, so the relay's write of the next one
    // blocks on the full pipe.
    let f = codex_fixture(
        vec![
            Step::Emit(initialize()),
            Step::Emit(large_message("first")),
            Step::WaitSignal,
        ],
        vec![
            Step::Expect {
                pattern: initialize(),
                bind: BTreeMap::new(),
                ack: Some("read".to_owned()),
            },
            Step::WaitSignal,
        ],
    )
    .await;
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        let read = appeared(&f.harness.path_dir().join("read")).await;
        hooks.stop().await;
        read
    };
    let (outcome, read) = drive(Box::pin(tui), script).await;

    assert!(read, "the server read the client's message in time");
    assert_eq!(
        outcome.exit_code, 0,
        "the client's own status after the stop"
    );
    // The server ignores the end of its input: only Pandra's signals end it.
    let server = f
        .harness
        .invocations()
        .into_iter()
        .find(|invocation| invocation.argv.iter().any(|arg| arg == "app-server"))
        .expect("the server started");
    let group = Pid::from_raw(server.pgid).expect("a process group");
    assert!(
        test_kill_process_group(group).is_err(),
        "the server's group is gone after the run"
    );
}

#[tokio::test]
async fn a_client_exit_ends_a_blocked_client_output() {
    // The client reads nothing, so the relay's writes to it block once the socket is full.
    let mut server = vec![Step::Expect {
        pattern: initialize(),
        bind: BTreeMap::new(),
        ack: Some("read".to_owned()),
    }];
    server.extend((0..4).map(|_| Step::Emit(large_message("update"))));
    server.push(Step::WaitEof);
    let f = codex_fixture(vec![Step::Emit(initialize()), Step::WaitSignal], server).await;
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        let read = appeared(&f.harness.path_dir().join("read")).await;
        hooks.stop().await;
        read
    };
    let (outcome, read) = drive(Box::pin(tui), script).await;

    assert!(read, "the server read the client's message in time");
    assert_eq!(
        outcome.exit_code, 0,
        "the client's own status after the stop"
    );
}

#[tokio::test]
async fn a_server_without_output_keeps_the_run() {
    // The server closes its output and goes on reading its input; the client sees its connection
    // end and waits to be stopped.
    let f = codex_fixture(
        vec![
            Step::Emit(initialize()),
            Step::WaitEof,
            Step::WriteFile {
                path: "${env:HOME}/connection-ended".to_owned(),
                contents: String::new(),
            },
            Step::WaitSignal,
        ],
        vec![
            Step::Expect {
                pattern: initialize(),
                bind: BTreeMap::new(),
                ack: None,
            },
            Step::CloseStdout,
            Step::WaitEof,
        ],
    )
    .await;
    let ended = f.temp.path().join("home/connection-ended");
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        let ended = appeared(&ended).await;
        hooks.stop().await;
        ended
    };
    let (outcome, ended) = drive(Box::pin(tui), script).await;

    assert!(ended, "the client saw its connection end in time");
    assert_eq!(
        outcome.exit_code, 0,
        "the client's own status after the stop"
    );
    let errors = f
        .events
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .filter(|event| matches!(event, Event::Error(_)))
        .count();
    assert_eq!(errors, 0, "a server without output has not ended");
}

/// A host client's message one byte past the bound a guest's client has reaches the server: a
/// host run's client is the user's own Codex, held only to the run's bound for a line.
#[tokio::test]
async fn a_host_client_message_past_the_guest_bound_passes() {
    // `{"method":"big","params":{"pad":"..."}}` of one byte more than the guest's bound, sent as
    // text and counted rather than recorded, since a debug build of the fake harness takes
    // seconds to write or record 16 MiB of JSON.
    let frame = r#"{"method":"big","params":{"pad":""}}"#.len();
    let pad = "x".repeat(MAX_CLIENT_MESSAGE_BYTES + 1 - frame);
    let big = format!(r#"{{"method":"big","params":{{"pad":"{pad}"}}}}"#);
    let f = codex_fixture(
        vec![Step::EmitRaw(big.clone()), Step::WaitSignal],
        vec![
            Step::CountLine {
                ack: "read".to_owned(),
            },
            Step::WaitEof,
        ],
    )
    .await;
    let read = f.harness.path_dir().join("read");
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        let counted = appeared(&read).await;
        hooks.stop().await;
        counted
    };
    let (_, counted) = drive(Box::pin(tui), script).await;

    assert!(counted, "the server counted the client's message in time");
    assert_eq!(
        std::fs::read_to_string(&read).expect("the server's count"),
        big.len().to_string(),
        "the server read the client's one message whole"
    );
}

/// The project's one `Stop` hook as Codex lists it from the home's `config.toml`.
fn listed_hook() -> serde_json::Value {
    serde_json::json!({
        "eventName": "stop",
        "matcher": null,
        "command": "\"$CODEX_HOME/pandra-hooks/run/1\"",
        "timeoutSec": 600,
    })
}

/// Gives the project of `f` one `Stop` hook.
fn add_hook(f: &Fixture) {
    use std::os::unix::fs::PermissionsExt as _;

    let project = f.temp.path().join("reviewer");
    let definition = project.join("pandra.toml");
    let mut text = std::fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str("\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/stop.sh\"\n");
    std::fs::write(&definition, text).expect("write pandra.toml");
    std::fs::create_dir(project.join("hooks")).expect("create hooks/");
    let stop = project.join("hooks/stop.sh");
    std::fs::write(&stop, "#!/bin/sh\nexit 0\n").expect("write the hook");
    std::fs::set_permissions(&stop, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The server's steps: `setup` for the setup's start, whose `initialize` names Pandra's client,
/// and `server` for the server's, which reads the client's `initialize` first.
fn setup_then(setup: Vec<Step>, server: Vec<Step>) -> Vec<Step> {
    vec![Step::Choose {
        branches: vec![
            Branch {
                contains: Some("pandra".to_owned()),
                env: BTreeMap::new(),
                steps: setup,
            },
            Branch {
                contains: Some("initialize".to_owned()),
                env: BTreeMap::new(),
                steps: server,
            },
        ],
    }]
}

/// The starts of the fake Codex that ran a server, a setup, or a client: not `--version`.
fn starts(f: &Fixture) -> Vec<Invocation> {
    f.harness
        .invocations()
        .into_iter()
        .filter(|invocation| !invocation.argv.contains(&"--version".to_owned()))
        .collect()
}

/// The methods of the lines `invocation` read, in order.
fn methods(invocation: &Invocation) -> Vec<String> {
    invocation
        .stdin
        .iter()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).expect("JSON");
            line["method"].as_str().unwrap_or_default().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_codex_tui_trusts_its_hooks_before_its_client() {
    let mut setup = codex_hook_trust(&listed_hook(), "trusted");
    setup.extend([Step::WaitEof, Step::Exit(0)]);
    let f = codex_fixture(
        vec![Step::Emit(initialize()), Step::WaitSignal],
        setup_then(setup, vec![Step::WaitEof]),
    )
    .await;
    add_hook(&f);
    let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 0).await;
        // The server read the client's `initialize`.
        let deadline = Instant::now() + LIMIT;
        while !f.harness.invocations().iter().any(|invocation| {
            invocation.argv.contains(&"app-server".to_owned())
                && methods(invocation) == ["initialize"]
        }) {
            assert!(
                Instant::now() < deadline,
                "the server reads the client's initialize in time"
            );
            tokio::time::sleep(POLL).await;
        }
        hooks.stop().await;
    };
    let (outcome, ()) = drive(Box::pin(tui), script).await;

    assert_eq!(
        outcome.exit_code, 0,
        "the client's own status after the stop"
    );
    // The setup ends before the server and the client start, which start in either order.
    let [setup, second, third]: [Invocation; 3] = starts(&f).try_into().expect("three starts");
    assert_eq!(
        methods(&setup),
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
    let remote = |start: &Invocation| start.argv.contains(&"--remote".to_owned());
    let (server, client) = if remote(&third) {
        (second, third)
    } else {
        (third, second)
    };
    assert!(remote(&client), "{:?}", client.argv);
    assert_eq!(
        methods(&server),
        ["initialize"],
        "the server read the client's initialize: {:?}",
        server.argv
    );
}

#[tokio::test]
async fn a_codex_tui_whose_hook_is_not_trusted_starts_no_client() {
    let mut untrusted = codex_hook_trust(&listed_hook(), "untrusted");
    untrusted.extend([Step::WaitEof, Step::Exit(0)]);
    let rows = [
        ("untrusted", untrusted, "Stop"),
        ("the setup exits", vec![Step::Exit(3)], "exited"),
    ];
    for (name, setup, said) in rows {
        let f = codex_fixture(
            vec![Step::Emit(initialize()), Step::WaitSignal],
            setup_then(setup, vec![Step::WaitEof]),
        )
        .await;
        add_hook(&f);

        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            Box::pin(run_tui_in(&f.cx, codex_tui_request(), f.temp.path())),
        )
        .await
        .expect("the run ends");

        assert_ne!(outcome.exit_code, 0, "{name}");
        let error = f.error();
        assert_eq!(error.code, ErrorCode::HookTrustFailed, "{name}: {error:?}");
        assert!(
            error
                .message
                .starts_with("Pandra could not trust the agent's hooks in Codex: ")
                && error.message.contains(said),
            "{name}: {error:?}"
        );
        let took = f
            .events
            .0
            .lock()
            .expect("not poisoned")
            .iter()
            .any(|event| matches!(event, Event::HarnessTakesTerminal));
        assert!(!took, "{name}: the terminal is not taken");
        assert_eq!(starts(&f).len(), 1, "{name}: only the setup started");
    }
}

/// Ctrl-C while the setup trusts the hooks ends the run as interrupted, not as a failed trust.
#[tokio::test]
async fn a_codex_tui_interrupted_in_its_setup_is_interrupted() {
    let f = codex_fixture(
        vec![Step::WaitSignal],
        setup_then(vec![Step::WaitSignal], vec![Step::WaitEof]),
    )
    .await;
    add_hook(&f);
    let cancel = f.cx.cancel().clone();

    let tui = Box::pin(run_tui_in(&f.cx, codex_tui_request(), f.temp.path()));
    let interrupt = async {
        // The setup read its `initialize`, so the run waits on the setup's answer.
        let deadline = Instant::now() + LIMIT;
        while !starts(&f)
            .iter()
            .any(|start| methods(start) == ["initialize"])
        {
            assert!(
                Instant::now() < deadline,
                "the setup reads its initialize in time"
            );
            tokio::time::sleep(POLL).await;
        }
        cancel.cancel();
    };
    let (outcome, ()) = tokio::time::timeout(LIMIT, async { tokio::join!(tui, interrupt) })
        .await
        .expect("the run ends");

    let error = f.error();
    assert_eq!(
        (outcome.exit_code, error.code),
        (130, ErrorCode::Interrupted),
        "{error:?}"
    );
    assert_eq!(starts(&f).len(), 1, "only the setup started");
}
