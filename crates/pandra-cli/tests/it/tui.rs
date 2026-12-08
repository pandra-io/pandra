//! `--tui`: the options it cannot go with, and how the command treats signals while the harness
//! has the terminal.

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use pandra_ops::ControlClient;
use pandra_protocol::{RunId, RunState};
use pandra_test_support::{Scenario, Step};
use rustix::process::Signal;

use crate::common::{self, text};
use crate::runs::{PATIENCE, RunFixture, signal};

/// A TUI that waits for the signal that stops it, then exits 0.
fn tui() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![Step::WaitSignal],
    }
}

/// How often the test looks again.
const POLL: Duration = Duration::from_millis(10);

/// How many times the run's state is read after the interrupt keys, a tenth of a second in all.
const WATCHES: usize = 10;

#[test]
fn tui_refuses_json_and_a_prompt_from_stdin() {
    let fixture = RunFixture::new(&tui());
    // Where the usage error goes: the JSON document on stdout with `--json`, text on stderr
    // without.
    let (json, text_error) = (true, false);
    for (args, as_json) in [
        (&["run", ".", "--tui", "--json"][..], json),
        (&["--json", "run", ".", "--tui"], json),
        (&["--json", "resume", "--last", "--tui"], json),
        (&["run", ".", "--tui", "--prompt", "-"], text_error),
        (&["resume", "--last", "--tui", "--prompt", "-"], text_error),
    ] {
        let out = fixture.pandra(args);
        let (shown, other) = if as_json {
            (text(&out.stdout), text(&out.stderr))
        } else {
            (text(&out.stderr), text(&out.stdout))
        };
        assert_eq!(out.status.code(), Some(2), "{args:?}: {shown}{other}");
        assert!(shown.contains("--tui"), "{args:?}: {shown}");
        assert_eq!(
            shown.contains("\"usage_error\""),
            as_json,
            "{args:?}: {shown}"
        );
        assert_eq!(other, "", "{args:?}");
    }
    // A dry run's own --json asks for the plan as JSON, which then plans the TUI.
    for args in [
        &["run", ".", "--tui", "--json", "--dry-run"][..],
        &["--json", "run", ".", "--tui", "--dry-run"],
    ] {
        let out = fixture.pandra(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(common::json(&out)["plan"]["mode"], "tui", "{args:?}");
    }
    assert!(
        fixture.harness.invocations().is_empty(),
        "nothing was started"
    );
}

#[test]
fn tui_ignores_interrupt_keys_and_forwards_sigterm() {
    // The transcript keeps the session, whose last run the test reads.
    let fixture = RunFixture::new(&tui().with_transcript());
    let child = fixture.spawn(["run", ".", "--tui"]);
    let deadline = Instant::now() + PATIENCE;
    let harness = loop {
        let started = fixture
            .harness
            .invocations()
            .into_iter()
            .find(|invocation| invocation.env.contains_key("PANDRA_TUI_SOCKET"));
        if let Some(harness) = started {
            break harness;
        }
        assert!(Instant::now() < deadline, "the TUI starts in time");
        thread::sleep(POLL);
    };
    let socket = PathBuf::from(&harness.env["PANDRA_TUI_SOCKET"]);
    let run: RunId = harness.env["PANDRA_RUN_ID"].parse().expect("a run ID");

    // The terminal sends these to the harness itself; Pandra neither stops the run nor exits.
    signal(&child, Signal::INT);
    signal(&child, Signal::QUIT);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let states: Vec<RunState> = runtime.block_on(async {
        let mut client = ControlClient::connect(&socket).await.expect("connect");
        let mut states = Vec::new();
        for _ in 0..WATCHES {
            states.push(client.status(&run).await.expect("status").state);
            tokio::time::sleep(POLL).await;
        }
        states
    });
    assert_eq!(states, [RunState::Running; WATCHES], "the run kept running");
    signal(&child, Signal::TERM);
    let out = child.wait_with_output().expect("wait for pandra");

    // The harness exited 0 on the SIGTERM Pandra forwarded, and its status is the command's.
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let sessions = fixture.sessions();
    assert_eq!(sessions[0]["last_run_outcome"], "interrupted");
}

#[test]
fn the_harness_status_is_the_commands() {
    let exits = Scenario {
        steps: vec![Step::Exit(3)],
        ..tui()
    };
    let fixture = RunFixture::new(&exits);
    let out = fixture.pandra(["run", ".", "--tui"]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
}

/// A TUI that writes a file in its workspace and a line on stderr, then exits 0.
fn writes_notes() -> Scenario {
    Scenario {
        steps: vec![
            Step::WriteFile {
                path: "notes.md".to_owned(),
                contents: "Reviewed.\n".to_owned(),
            },
            Step::Stderr("harness done".to_owned()),
            Step::Exit(0),
        ],
        ..tui()
    }
    .with_transcript()
}

#[test]
fn the_workspace_field_comes_before_the_resume_lines() {
    let fixture = RunFixture::new(&writes_notes());

    let out = fixture.pandra(["run", ".", "--tui", "--workspace", "new"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = &fixture.sessions()[0];
    let workspace = session["workspace"].as_str().expect("a workspace");
    let id = session["session_id"].as_str().expect("an ID");
    let stderr = text(&out.stderr);
    // Off a terminal no progress is drawn, so the session field opens stderr at the start of
    // its line.
    let session_field = format!("Session:  {} (reviewer)", &id[..12]);
    assert_eq!(
        stderr.lines().next(),
        Some(session_field.as_str()),
        "{stderr}"
    );
    assert!(!stderr.contains("Prepar"), "{stderr}");
    let end: Vec<&str> = stderr.lines().rev().take(3).collect();
    assert_eq!(
        end,
        [
            format!("  pandra resume {id} --tui").as_str(),
            "To resume this session:",
            format!("Workspace:  {workspace}").as_str(),
        ],
        "{stderr}"
    );
    // What the harness printed comes first.
    let harness_line = stderr.lines().position(|line| line == "harness done");
    let fields_line = stderr.lines().count() - 3;
    assert!(harness_line.is_some_and(|at| at < fields_line), "{stderr}");
}

#[test]
fn quiet_drops_the_workspace_field() {
    let fixture = RunFixture::new(&writes_notes());

    let out = fixture.pandra(["run", ".", "--tui", "--workspace", "new", "-q"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        !stderr.lines().any(|line| line.starts_with("Workspace:")),
        "{stderr}"
    );
    assert!(stderr.contains("To resume this session:"), "{stderr}");
}

/// A write to stderr that fails only at the run's end, where the skills fields close it, leaves
/// the harness's status the command's; one that fails earlier, at the `Session:` field, still
/// fails the command.
#[cfg(target_os = "linux")]
#[test]
fn only_a_failed_write_before_the_end_fails_a_tui_run() {
    // The bytes the run writes before its end: its `Session:` field and the harness's line.
    let before_the_end = "Session:  123456789abc (reviewer)\nharness done\n".len();
    // Each row: the room stderr has, the command's exit status, and the last line that fit.
    let rows = [
        (
            "the closing fields fail",
            before_the_end,
            Some(3),
            Some("harness done"),
        ),
        ("the session field fails", 0, Some(1), None),
    ];
    for (name, room, code, last) in rows {
        let (status, written) = run_with_stderr_room(room);
        assert_eq!(status, code, "{name}: {written}");
        assert_eq!(written.lines().last(), last, "{name}: {written}");
    }
}

/// Runs `run . --tui --workspace new` on the harness of [`writes_notes`], made to exit 3, with
/// stderr appended to a file that takes only `room` more bytes, as a full disk would. Gives the
/// command's exit status and what it wrote on stderr.
#[cfg(target_os = "linux")]
fn run_with_stderr_room(room: usize) -> (Option<i32>, String) {
    let mut scenario = writes_notes();
    *scenario.steps.last_mut().expect("the harness's exit") = Step::Exit(3);
    let fixture = RunFixture::new(&scenario);
    let log = fixture.sandbox.root.path().join("stderr.log");
    // The limit holds for every file the run writes, so the room starts past the size of any
    // of its records.
    let padding = vec![b'#'; 1 << 20];
    std::fs::write(&log, &padding).expect("write the padding");
    let stderr = std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .expect("open the stderr file");
    let limit = padding.len() + room;
    let bin = fixture
        .harness
        .path_dir()
        .to_str()
        .expect("a UTF-8 directory")
        .to_owned();
    let system_path = std::env::var("PATH").expect("a PATH");
    // A write past the limit sends SIGXFSZ, which ignored, a disposition `exec` keeps, leaves the
    // write to fail with EFBIG.
    let script = r#"trap '' XFSZ; exec prlimit --fsize="$1" -- env PATH="$2" "$3" run . --tui --workspace new"#;
    let status = fixture
        .sandbox
        .program(
            "/bin/sh",
            &fixture.project,
            [
                "-c",
                script,
                "sh",
                &limit.to_string(),
                &bin,
                env!("CARGO_BIN_EXE_pandra"),
            ],
            &[("PATH", &system_path)],
        )
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr)
        .status()
        .expect("run pandra");
    let written = std::fs::read(&log).expect("read the stderr file");
    (
        status.code(),
        String::from_utf8_lossy(&written[padding.len()..]).into_owned(),
    )
}
