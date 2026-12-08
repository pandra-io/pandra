//! Black-box tests of `pandra run` with the fake harness on `PATH`: what people see, the event
//! stream, exit codes, signals, and a closed standard output.

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use pandra_fs::{Dirs, EnvVars, LockDir};
use pandra_test_support::{HarnessFixture, PROMPT_ACK, Scenario, Step};
use rustix::process::Signal;
use serde_json::{Value, json};

use crate::common;
use crate::runs;

use common::{Sandbox, printed_step, run_step, schema, text};
use runs::{PATIENCE, RunFixture, assert_snapshot, insert_before, loading, signal, stream};

/// The scenario's answer.
const ANSWER: &str = "OK";

/// A file the fake harness creates once it read the interrupt request.
const INTERRUPT_ACK: &str = "interrupt.ack";

/// What the event stream's lines are, in order: their type, and a progress event's phase.
fn kinds(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            let kind = event["type"].as_str().expect("a type").to_owned();
            match kind.as_str() {
                "progress" => format!("progress {}", event["phase"].as_str().expect("a phase")),
                _ => kind,
            }
        })
        .collect()
}

#[test]
fn run_prints_only_the_answer() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["run", ".", "--prompt", "Say OK."]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "OK\n");
    assert_snapshot(
        "run-session-line.txt",
        &fixture.normalize(&text(&out.stderr)),
    );
}

#[test]
fn json_stream_matches_the_schema() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let first = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let first = fixture.session_id();
    let out = fixture.pandra(["run", ".", "--prompt", "Say OK.", "--json", "--rm"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
    let events = stream(&out.stdout);
    let validator = schema("run-event.schema.json");
    for event in &events {
        assert!(validator.is_valid(event), "{event}");
    }
    assert_eq!(
        kinds(&events),
        [
            "version",
            "progress building",
            "progress preparing",
            "session",
            "progress starting",
            "progress running",
            "answer",
            "result",
        ]
    );
    assert_eq!(events[6]["text"], ANSWER, "{}", events[6]);
    // `--rm` removed the run's own session and kept the other.
    let sessions = fixture.sessions();
    let left: Vec<&Value> = sessions
        .iter()
        .map(|session| &session["session_id"])
        .collect();
    assert_eq!(left, [&json!(first)]);
}

/// A run of an agent without a prompt, given none, refuses before it starts anything.
#[test]
fn a_run_without_a_prompt_starts_nothing() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));

    let out = fixture.pandra(["run", "."]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    let stderr = text(&out.stderr);
    assert!(
        stderr.starts_with("error: . cannot start: 1 problem"),
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|line| line == "  the agent has no prompt; pass --prompt TEXT"),
        "{stderr}"
    );
    assert!(
        !stderr.lines().any(|line| line.starts_with("  To ")),
        "no step: {stderr}"
    );
    assert!(fixture.sessions().is_empty(), "no session");
    assert!(
        !fixture
            .harness
            .invocations()
            .iter()
            .any(|invocation| invocation.argv.iter().any(|arg| arg == "-p")),
        "no run started"
    );
}

#[test]
fn activity_is_opt_in() {
    let mut scenario = Scenario::answer(ANSWER);
    insert_before(
        &mut scenario,
        "assistant",
        [
            Step::Emit(json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": "toolu_01",
                    "name": "Bash",
                    "input": {"command": "echo hello", "description": "input-canary"},
                }]},
            })),
            Step::Emit(json!({
                "type": "user",
                "message": {"role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_01",
                    "content": "output-canary",
                    "is_error": false,
                }]},
            })),
        ],
    );
    let fixture = RunFixture::new(&scenario);

    let out = fixture.pandra([
        "run", ".", "--prompt", "x", "--json", "--events", "activity",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(!stdout.contains("canary"), "{stdout}");
    let activity: Vec<Value> = stream(&out.stdout)
        .into_iter()
        .filter(|event| event["type"] == "activity")
        .collect();
    assert_eq!(
        activity,
        [
            json!({"type": "activity", "update": "tool_call", "text": null, "tool_call_id": "toolu_01", "title": "Bash: echo hello", "kind": "execute", "status": "pending", "entries": null}),
            json!({"type": "activity", "update": "tool_call_update", "text": null, "tool_call_id": "toolu_01", "title": null, "kind": null, "status": "completed", "entries": null}),
            json!({"type": "activity", "update": "agent_message", "text": ANSWER, "tool_call_id": null, "title": null, "kind": null, "status": null, "entries": null}),
        ]
    );

    let out = fixture.pandra(["run", ".", "--prompt", "x", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        stream(&out.stdout)
            .iter()
            .all(|event| event["type"] != "activity"),
        "{}",
        text(&out.stdout)
    );

    let out = fixture.pandra(["run", ".", "--prompt", "x", "--events", "activity"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
}

#[test]
fn failed_turn_exit_codes() {
    // The harness's own exit code when it is not 0, 1 when it is, and 128 plus the signal that
    // killed it, which Pandra did not send.
    let rows: [(Step, i32, Option<&str>); 3] = [
        (Step::Exit(3), 3, Some("run-harness-failed.txt")),
        (Step::Exit(0), 1, None),
        (Step::KillSelf(9), 137, None),
    ];
    for (end, code, golden) in rows {
        let mut scenario = Scenario::failed_turn("error_during_execution", "the model gave up", 3);
        insert_before(
            &mut scenario,
            "result",
            [Step::Stderr(
                "warning: \u{1b}[31mdisk \"almost\" full\u{1b}[0m".to_owned(),
            )],
        );
        *scenario.steps.last_mut().expect("the scenario ends") = end;
        let fixture = RunFixture::new(&scenario);
        let out = fixture.pandra(["run", ".", "--prompt", "x"]);
        assert_eq!(out.status.code(), Some(code), "{}", text(&out.stderr));
        assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
        if let Some(golden) = golden {
            assert_snapshot(golden, &fixture.normalize(&text(&out.stderr)));
        }
    }
}

#[test]
fn json_run_says_on_stderr_what_yes_approved() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["build", "-o", "r.agent.tar"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = fixture.pandra(["run", "./r.agent.tar", "--prompt", "x", "--yes", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let events = stream(&out.stdout);
    assert_eq!(kinds(&events).last().map(String::as_str), Some("result"));
    let stderr = text(&out.stderr);
    let lines: Vec<&str> = stderr.lines().collect();
    // The block's layout belongs to pandra-ops; here it is on stderr, beside the event stream.
    let approved = lines
        .iter()
        .position(|line| line.starts_with("Approved "))
        .unwrap_or_else(|| panic!("the approved line: {stderr}"));
    let removal = lines
        .iter()
        .position(|line| *line == "To remove the approval:")
        .unwrap_or_else(|| panic!("the removal step: {stderr}"));
    assert!(approved < removal, "{stderr}");
}

#[test]
fn quiet_hides_the_session_field() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["run", ".", "--prompt", "x", "-q"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "OK\n");
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
}

#[test]
fn interrupt_with_sigint() {
    // One SIGINT interrupts the turn, which the harness ends; its transcript keeps the session.
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt().with_transcript());
    let child = fixture.spawn(["run", ".", "--prompt", "x"]);
    fixture.harness.wait_for(PROMPT_ACK, PATIENCE);
    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert_eq!(
        fixture.normalize(&text(&out.stderr)),
        "Session:  <session-id> (reviewer)\ninterrupted, session <session-id>\n"
    );
    let sessions = fixture.sessions();
    assert_eq!(sessions[0]["last_run_outcome"], "interrupted");

    // A second SIGINT skips the waits for the turn to end and for SIGTERM to work, which this
    // harness ignores until SIGKILL ends it.
    let mut scenario = Scenario::slow_until_interrupt();
    let at = scenario
        .steps
        .iter()
        .position(|step| matches!(step, Step::Expect { pattern, .. } if pattern["request"]["subtype"] == "interrupt"))
        .expect("the scenario takes an interrupt");
    scenario.steps.truncate(at + 1);
    if let Some(Step::Expect { ack, .. }) = scenario.steps.last_mut() {
        *ack = Some(INTERRUPT_ACK.to_owned());
    }
    scenario.steps.extend([
        Step::WaitEof,
        Step::WaitSignal,
        Step::WaitSignal,
        Step::Exit(0),
    ]);
    let fixture = RunFixture::new(&scenario.with_transcript());
    let child = fixture.spawn(["run", ".", "--prompt", "x"]);
    fixture.harness.wait_for(PROMPT_ACK, PATIENCE);
    signal(&child, Signal::INT);
    fixture.harness.wait_for(INTERRUPT_ACK, PATIENCE);
    let second = Instant::now();
    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");
    let stopped = second.elapsed();
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).ends_with(&format!(
            "interrupted, session {}\n",
            &fixture.session_id()[..12]
        )),
        "{}",
        text(&out.stderr)
    );
    // Without the second SIGINT the stop takes 10 seconds for the turn and 5 for SIGTERM.
    assert!(
        stopped < Duration::from_secs(4),
        "stopped after {stopped:?}"
    );
    let out = fixture.pandra(["session", "inspect", &fixture.session_id(), "--json"]);
    let inspected = common::json(&out);
    assert_eq!(
        inspected["sessions"][0]["runs"][0]["exit_code"], 130,
        "the record keeps the run's exit code, not the harness's SIGKILL: {inspected}"
    );
}

#[test]
fn other_commands_exit_on_signals() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("reviewer");
    let out = sandbox.pandra(&dir, ["init"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // The store-wide lock, held as another pandra process would hold it.
    let root = sandbox.root.path();
    let dirs = Dirs::from_env(&EnvVars::from_vars([
        ("HOME".into(), root.join("home").into()),
        ("XDG_DATA_HOME".into(), root.join("data").into()),
    ]))
    .expect("HOME is set");
    let locks = LockDir::open(&dirs.data_dir().join("locks")).expect("the lock directory");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let held = runtime
        .block_on(locks.store(|| panic!("nothing else holds the lock")))
        .expect("the store lock");

    let mut child = sandbox
        .command(&dir, ["build"], &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start pandra");
    let stderr = BufReader::new(child.stderr.take().expect("piped"));
    let waiting = stderr
        .lines()
        .map(|line| line.expect("stderr is UTF-8"))
        .any(|line| line == "waiting for the store lock held by another pandra process");
    assert!(waiting, "pandra build said nothing about the lock");
    signal(&child, Signal::TERM);
    let status = child.wait().expect("wait for pandra");
    assert_eq!(status.code(), Some(143));
    drop(held);
}

#[test]
fn closed_stdout_keeps_running() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let mut child = fixture.spawn(["run", ".", "--prompt", "x", "--json"]);
    let mut stdout = BufReader::new(child.stdout.take().expect("piped"));
    for _ in 0..2 {
        let mut line = String::new();
        stdout.read_line(&mut line).expect("read a line");
        assert!(line.ends_with('\n'), "{line:?}");
    }
    drop(stdout);
    // The prompt is taken after the reader is gone, so the stream's later lines meet a closed
    // pipe.
    fixture.harness.wait_for(PROMPT_ACK, PATIENCE);
    signal(&child, Signal::INT);
    let status = child.wait().expect("wait for pandra");
    assert_eq!(status.code(), Some(130));
    let sessions = fixture.sessions();
    assert_eq!(sessions[0]["state"], "idle", "{sessions:?}");
    assert_eq!(
        sessions[0]["last_run_outcome"], "interrupted",
        "{sessions:?}"
    );
}

/// The text of the prompt the fake harness received in its headless run.
fn sent_prompt(fixture: &RunFixture) -> String {
    let invocations = fixture.harness.invocations();
    let run = invocations
        .iter()
        .find(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
        .expect("the harness ran");
    let prompt = run
        .stdin
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).expect("JSON"))
        .find(|line| line["type"] == "user")
        .expect("the prompt");
    prompt["message"]["content"]
        .as_str()
        .expect("text")
        .to_owned()
}

#[test]
fn prompt_option_value_is_not_json() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["run", ".", "--prompt", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "OK\n");
    assert_eq!(sent_prompt(&fixture), "--json");
}

#[test]
fn prompt_from_standard_input_with_appends() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let mut child = fixture
        .command([
            "run",
            ".",
            "--prompt",
            "-",
            "--prompt-append",
            "Focus on auth.\n",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    // Dropped once written, which ends the input.
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(b"diff --git a/x b/x\n")
        .expect("write the prompt");
    let out = child.wait_with_output().expect("wait for pandra");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "OK\n");
    assert_eq!(
        sent_prompt(&fixture),
        "diff --git a/x b/x\n\nFocus on auth."
    );
}

#[test]
fn verbose_shows_the_harness_stderr() {
    let marker = "harness says \u{1b}[1mhello\u{1b}[0m";
    let mut scenario = Scenario::answer(ANSWER);
    insert_before(&mut scenario, "result", [Step::Stderr(marker.to_owned())]);
    let fixture = RunFixture::new(&scenario);

    // As the harness wrote it, control characters included.
    let out = fixture.pandra(["run", ".", "--prompt", "x", "-v"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.lines().any(|line| line == marker), "{stderr:?}");

    let out = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(!stderr.contains("harness says"), "{stderr:?}");
}

#[test]
fn the_workspace_field_ends_the_run() {
    let mut scenario = Scenario::answer(ANSWER);
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "Reviewed.\n".to_owned(),
        },
    );
    let fixture = RunFixture::new(&scenario);
    let out = fixture.pandra(["run", ".", "--workspace", "new", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let workspace = fixture.sessions()[0]["workspace"]
        .as_str()
        .expect("a workspace")
        .to_owned();
    let stderr = text(&out.stderr);
    assert_eq!(
        stderr.lines().last(),
        Some(format!("Workspace:  {workspace}").as_str()),
        "{stderr}"
    );

    for flag in ["-q", "--rm"] {
        let out = fixture.pandra(["run", ".", "--workspace", "new", "--prompt", "x", flag]);
        assert_eq!(out.status.code(), Some(0), "{flag}: {}", text(&out.stderr));
        let stderr = text(&out.stderr);
        assert!(
            !stderr.lines().any(|line| line.starts_with("Workspace:")),
            "{flag}: {stderr}"
        );
    }
}

#[test]
fn workspace_defaults_to_the_current_directory() {
    for (case, options, expected_workspace) in [
        ("current directory", vec![], "<root>/reviewer"),
        (
            "generated",
            vec!["--workspace", "new"],
            "<root>/data/pandra/workspaces/<session-id>",
        ),
        (
            "directory named new",
            vec!["--workspace", "./new"],
            "<root>/reviewer/new",
        ),
    ] {
        let mut scenario = Scenario::answer(ANSWER);
        scenario.steps.insert(
            0,
            Step::WriteFile {
                path: "out.txt".to_owned(),
                contents: "written in the workspace\n".to_owned(),
            },
        );
        let fixture = RunFixture::new(&scenario);
        std::fs::create_dir(fixture.project.join("new")).expect("create new directory");
        let out = fixture.pandra(["run", ".", "--prompt", "x"].into_iter().chain(options));
        assert_eq!(out.status.code(), Some(0), "{case}: {}", text(&out.stderr));
        let sessions = fixture.sessions();
        let workspace = sessions[0]["workspace"].as_str().expect("a workspace");
        let contents = std::fs::read_to_string(std::path::Path::new(workspace).join("out.txt"))
            .expect("the harness wrote in the recorded workspace");
        assert_eq!(fixture.normalize(workspace), expected_workspace, "{case}");
        assert_eq!(contents, "written in the workspace\n", "{case}");
    }
}

#[test]
fn pi_provider_without_model_is_a_usage_error() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra([
        "run",
        ".",
        "--harness",
        "pi",
        "--provider",
        "openai",
        "--permission-mode",
        "bypass",
        "--prompt",
        "x",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("pi needs a model with a provider"),
        "{}",
        text(&out.stderr)
    );
}

/// `--permission-mode` sets the run's mode on `run` and on `resume`, over a configured mode;
/// the old flag is gone.
#[test]
fn the_permission_mode_option_sets_the_run_s_mode() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    let config = fixture.sandbox.root.path().join("config/pandra");
    std::fs::create_dir_all(&config).expect("create the configuration directory");
    let rows: [(&str, &[&str], Option<&str>, &str); 2] = [
        (
            "run",
            &[
                "run",
                ".",
                "--permission-mode",
                "read-only",
                "--prompt",
                "x",
            ],
            None,
            "read-only",
        ),
        (
            "resume",
            &["resume", &id, "--permission-mode", "auto", "--prompt", "x"],
            Some("[defaults]\npermission-mode = \"read-only\"\n"),
            "auto",
        ),
    ];
    for (name, args, configured, expected) in rows {
        std::fs::write(config.join("config.toml"), configured.unwrap_or_default())
            .expect("write the configuration");
        let out = fixture.pandra(args.iter().chain(&["--dry-run", "--json"]));
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stdout));
        let document: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        let mode = &document["plan"]["permission_mode"];
        assert_eq!(mode["value"], expected, "{name}: {mode}");
        assert_eq!(
            (&mode["origin"]["kind"], &mode["origin"]["key"]),
            (&json!("flag"), &json!("--permission-mode")),
            "{name}: {mode}"
        );
    }

    let out = fixture.pandra([
        "run",
        ".",
        "--dangerously-skip-permissions",
        "--prompt",
        "x",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}

#[test]
fn a_bad_permission_mode_is_named_escaped() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    // `run` and `resume` declare the option each; parsing fails before the session is looked up.
    for (form, command) in [("run", ["run", "."]), ("resume", ["resume", "last"])] {
        let out = fixture.pandra(command.into_iter().chain([
            "--prompt",
            "x",
            "--permission-mode",
            "\u{1b}[31m",
        ]));
        assert_eq!(out.status.code(), Some(2), "{form}");
        let stderr = text(&out.stderr);
        assert!(stderr.contains(r"'\u{1b}[31m'"), "{form}: {stderr}");
        assert!(
            stderr.contains("expected auto, bypass, or read-only"),
            "{form}: {stderr}"
        );
        assert!(!stderr.contains('\u{1b}'), "{form}: {stderr:?}");
    }
}

/// The step that replaces an owned flag skipping permissions with Pandra's option runs as
/// printed, in `bypass`.
#[test]
fn an_owned_bypass_flag_steps_to_the_option_as_printed() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "x",
        "--",
        "--dangerously-skip-permissions",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    let step = printed_step(
        &stderr,
        "To skip the harness's permission checks with Pandra's own option:",
    );
    assert_eq!(
        step,
        [
            "run",
            ".",
            "--permission-mode",
            "bypass",
            "--headless",
            "--prompt",
            "x"
        ]
    );

    // Where the tests run as root, the root rule would refuse `bypass` without the marker.
    let out = fixture.pandra_with(step, &[("IS_SANDBOX", "1")]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    let out = fixture.pandra(["session", "inspect", &id, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("JSON");
    assert_eq!(
        document["sessions"][0]["runs"][0]["effective"]["permission_mode"], "bypass",
        "{document}"
    );
}

/// A harness without `auto` offers a run in each mode it has, and each runs as printed, on `run`
/// and on `resume`.
#[test]
fn a_harness_without_auto_steps_run_as_printed() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let bin = fixture.sandbox.root.path().join("bin");
    let _pi = HarnessFixture::install_as(&bin, "pi", &Scenario::pi_answer(ANSWER));
    let read_only = "To run on pi in read-only:";
    let bypass = "To run on pi with its permission checks skipped:";
    let ids = || -> Vec<String> {
        fixture
            .sessions()
            .iter()
            .map(|session| session["session_id"].as_str().expect("an ID").to_owned())
            .collect()
    };
    // The mode the newest run of the session `id` recorded.
    let recorded = |id: &str| {
        let out = fixture.pandra(["session", "inspect", id, "--json"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        let document: Value = serde_json::from_slice(&out.stdout).expect("JSON");
        let runs = document["sessions"][0]["runs"]
            .as_array()
            .expect("runs")
            .clone();
        runs.last().expect("a run")["effective"]["permission_mode"].clone()
    };

    let out = fixture.pandra(["run", ".", "--harness", "pi", "--prompt", "x"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.ends_with(&format!(
            "  {read_only}\n    pandra run . --harness pi --permission-mode read-only --headless --prompt x\n  {bypass}\n    pandra run . --harness pi --permission-mode bypass --headless --prompt x\n"
        )),
        "{stderr}"
    );
    let mut sessions = Vec::new();
    for (intro, mode) in [(read_only, "read-only"), (bypass, "bypass")] {
        let before = ids();
        let out = run_step(&fixture, &stderr, intro);
        assert_eq!(out.status.code(), Some(0), "{mode}: {}", text(&out.stderr));
        let id = ids()
            .into_iter()
            .find(|id| !before.contains(id))
            .expect("a new session");
        assert_eq!(recorded(&id), mode, "{intro}");
        sessions.push(id);
    }

    // Pi's resume reads the conversation its first run wrote.
    std::fs::write(
        bin.join(format!("pi{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&Scenario::pi_resumed(ANSWER)).expect("JSON"),
    )
    .expect("write the scenario");
    let id = &sessions[0];
    let out = fixture.pandra(["resume", id, "--prompt", "x"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.ends_with(&format!(
            "  {read_only}\n    pandra resume {id} --permission-mode read-only --headless --prompt x\n  {bypass}\n    pandra resume {id} --permission-mode bypass --headless --prompt x\n"
        )),
        "{stderr}"
    );
    for (intro, mode) in [(read_only, "read-only"), (bypass, "bypass")] {
        let out = run_step(&fixture, &stderr, intro);
        assert_eq!(out.status.code(), Some(0), "{mode}: {}", text(&out.stderr));
        assert_eq!(recorded(id), mode, "{intro}");
    }
}

#[test]
fn a_missed_target_with_a_provider_on_pi_reports_the_target() {
    // A target could have given the model `--provider` needs, so the target is the problem.
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    for extra in [&["--dry-run"][..], &[]] {
        let mut args = vec![
            "run",
            ".",
            "--target",
            "typo",
            "--harness",
            "pi",
            "--provider",
            "openai",
            "--permission-mode",
            "bypass",
            "--prompt",
            "x",
        ];
        args.extend(extra);
        let out = fixture.pandra(&args);
        let shown = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert_eq!(out.status.code(), Some(1), "{extra:?}: {shown}");
        assert!(
            shown.contains("--target typo names no target") && !shown.contains("needs a model"),
            "{extra:?}: {shown}"
        );
    }
}

#[test]
fn an_offline_run_on_a_named_file_installs_online() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let file = fixture.sandbox.root.path().join("team.toml");
    std::fs::write(&file, "").expect("write the configuration");
    let file = file.to_str().expect("a UTF-8 temporary directory");

    let out = fixture.pandra_with(
        [
            "--config-file",
            file,
            "run",
            ".",
            "--prompt",
            "hi",
            "--harness",
            "codex",
        ],
        &[("PANDRA_OFFLINE", "1")],
    );

    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "    env PANDRA_OFFLINE=0 pandra --config-file {file} harness install codex\n"
        )),
        "{stderr}"
    );
}

#[test]
fn source_flags_refuse_none_with_a_source() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let cases: [(&str, &[&str], &str); 2] = [
        (
            "none with a source",
            &[
                "run",
                ".",
                "--dry-run",
                "--skill-sources",
                "none",
                "--skill-sources",
                "pandra",
            ],
            "--skill-sources none stands for no source",
        ),
        (
            "none with a source, on resume",
            &[
                "resume",
                "--last",
                "--prompt",
                "x",
                "--instruction-sources",
                "pandra",
                "--instruction-sources",
                "none",
            ],
            "--instruction-sources none stands for no source",
        ),
    ];
    for (case, args, message) in cases {
        let out = fixture.pandra(args.iter().copied());
        let stderr = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{case}: {stderr}");
        assert!(stderr.contains(message), "{case}: {stderr}");
    }
}

#[test]
fn detach_with_an_option_that_needs_the_output_or_the_terminal_is_a_usage_error() {
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    // clap checks the options before the session is looked up, so the name need not exist.
    let cases: [&[&str]; 6] = [
        &["run", ".", "--detach", "--tui"],
        &["run", ".", "--detach", "--acp"],
        &["run", ".", "--detach", "--rm"],
        &["run", ".", "--detach", "--events", "activity"],
        &["resume", "s", "--detach", "--tui"],
        &["resume", "s", "--detach", "--events", "activity"],
    ];
    for args in cases {
        let out = fixture.pandra(args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        // A conflict, not an option the command does not know.
        let stderr = text(&out.stderr);
        assert!(
            stderr.contains("--detach") && stderr.contains("cannot be used with"),
            "{args:?}: {stderr}"
        );
        assert!(out.stdout.is_empty(), "{args:?}: {}", text(&out.stdout));
    }
    assert!(fixture.harness.invocations().is_empty(), "nothing started");
    assert!(fixture.sessions().is_empty(), "no session");
}

#[test]
fn the_step_for_an_empty_gateway_url_sets_it_on_the_target() {
    // The target's gateway URL comes from a secret that resolves empty, in a configuration file
    // the run names; the step the refusal prints, with a URL for its placeholder, repairs it.
    let fixture = RunFixture::new(&Scenario::answer(ANSWER));
    let root = fixture.sandbox.root.path();
    let (token, url) = (root.join("token"), root.join("url"));
    std::fs::write(&token, "gw-token-7f3a9c").expect("write the token");
    std::fs::write(&url, "").expect("write the empty URL");
    let file = root.join("team.toml");
    std::fs::write(
        &file,
        format!(
            "[defaults]\ntarget = \"g\"\n\n[targets.g]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = {{ secret = \"t\" }}\nenv.ANTHROPIC_BASE_URL = {{ secret = \"u\" }}\n\n[secrets.t]\nfile = \"{}\"\n\n[secrets.u]\nfile = \"{}\"\n",
            token.display(),
            url.display()
        ),
    )
    .expect("write the configuration");
    let file = file.to_str().expect("a UTF-8 temporary directory");
    let run = ["--config-file", file, "run", ".", "--prompt", "x", "--json"];

    let refused = fixture.pandra(run);
    let error = stream(&refused.stdout)
        .into_iter()
        .find(|event| event["type"] == "error")
        .unwrap_or_else(|| panic!("no error: {}", text(&refused.stdout)));
    let step = error["remediation"][0]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("no step: {error}"));
    let step = step
        .strip_suffix(" URL")
        .unwrap_or_else(|| panic!("no URL placeholder at the end: {step}"));
    let bin = root.join("bin");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pandra"), bin.join("pandra"))
        .expect("put pandra on PATH");
    let set = fixture
        .sandbox
        .program(
            "/bin/sh",
            &fixture.project,
            ["-c", &format!("{step} https://gw.example")],
            &[("PATH", bin.to_str().expect("UTF-8"))],
        )
        .output()
        .expect("run the step");
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));

    let out = fixture.pandra(run);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// A time after every run's start, so the load belongs to the run that recorded it.
const LATER: &str = "2999-01-01T00:00:00.000Z";

#[test]
fn the_skills_fields_end_a_headless_run() {
    let fixture = RunFixture::new(&loading(Scenario::answer(ANSWER), "review", LATER));

    let out = fixture.pandra(["run", ".", "--prompt", "x"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.ends_with("Skills loaded:  review\n"), "{stderr}");
}

#[test]
fn the_skills_fields_follow_quiet_and_json() {
    let fixture = RunFixture::new(&loading(Scenario::answer(ANSWER), "review", LATER));

    let quiet = fixture.pandra(["run", ".", "--prompt", "x", "-q"]);
    let json = fixture.pandra(["run", ".", "--prompt", "x", "--json"]);

    assert_eq!(quiet.status.code(), Some(0), "{}", text(&quiet.stderr));
    assert_eq!(text(&quiet.stderr), "", "-q");
    assert_eq!(json.status.code(), Some(0), "{}", text(&json.stderr));
    assert_eq!(text(&json.stderr), "", "--json");
    let result = stream(&json.stdout).pop().expect("a result");
    assert_eq!(result["skills"]["loaded"], json!(["review"]), "{result}");
}
