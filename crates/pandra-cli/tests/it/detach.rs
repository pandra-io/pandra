//! Detached runs: the command run with `--detach`, which starts the run's owner and prints what
//! the owner tells it once the run is handed over, and the owner, `pandra __detach-owner`, started
//! directly as the command starts it: what it shows before the hand-over, how it leaves the
//! command's session and standard streams at the run's `session` event, and what the run's stderr
//! file holds after.
//!
//! A controlling terminal is process-wide, so a test that needs one starts the command or the
//! owner in a helper child of the test binary that makes a pseudo-terminal its controlling
//! terminal and gives it to them as standard input and standard error, as a shell on a terminal
//! starts a command. The owner's standard output is a pipe the helper reads, as the command's is.

mod fields;
pub(crate) mod terminal;

use std::fs;
use std::io::{Read, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pandra_test_support::{CHILD_ENV, ChildTest, Invocation, Scenario, Step};
use rustix::fs::OFlags;
use rustix::process::{
    Pid, Resource, Rlimit, Signal, getrlimit, getsid, kill_process, kill_process_group, setrlimit,
};
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};

use crate::common::{assert_valid, json, text};
use crate::runs::{PATIENCE, RunFixture};

use self::terminal::{Terminal, open_terminal, wait_for_shown};

/// Names the sandbox's root to a helper.
const ROOT: &str = "PANDRA_TEST_ROOT";

/// The byte before the line that tells the command the run has detached.
const TAG: char = '\u{6}';

/// The owner's command line for a run of the fixture's project with `options`.
pub(super) fn owner(options: &[&'static str]) -> Vec<&'static str> {
    let mut args = vec!["__detach-owner", "run", ".", "--detach", "--prompt", "hi"];
    args.extend_from_slice(options);
    args
}

#[test]
fn on_a_terminal_the_owner_leaves_its_session_and_streams_and_outlives_the_hangup() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let _stop = StopOnFailure(&fixture);

    // The helper exits once the owner has detached, which hangs its terminal up.
    run_helper(&fixture, "leaves_the_terminal");

    let id = fixture.session_id();
    let root = fixture.sandbox.root.path();
    let tag = fs::read_to_string(root.join("tag")).expect("the helper kept the tag");
    assert_eq!(tag, format!("{TAG}{id}\n"));
    // Long enough for a hangup that reached the owner to have ended the run.
    let out = fixture.pandra(["session", "wait", "--timeout", "1s", &id]);
    assert_eq!(out.status.code(), Some(124), "{}", text(&out.stderr));
    goes_on(&fixture);
    let out = fixture.pandra(["session", "stop", &id]);
    assert_eq!(text(&out.stdout), format!("Stopped session {id}\n"));
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let shown = fs::read_to_string(root.join("shown")).expect("the helper kept the terminal");
    assert!(shown.contains('\u{1b}'), "the run drew progress: {shown:?}");
    // The owner writes its last line after `session wait` has seen the run end.
    let end = format!("interrupted, session {}\n", &id[..12]);
    let deadline = Instant::now() + PATIENCE;
    let log = loop {
        let log = fs::read_to_string(stderr_log(root, &id)).expect("read the stderr file");
        if log.ends_with(&end) || Instant::now() >= deadline {
            break log;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(log.ends_with(&end), "{log}");
    assert!(!log.contains('\u{1b}'), "{log:?}");
}

#[test]
#[ignore = "runs only as a child of on_a_terminal_the_owner_leaves_its_session_and_streams_and_outlives_the_hangup"]
fn leaves_the_terminal() {
    if !is_helper("leaves_the_terminal") {
        return;
    }
    let root = helper_root();
    // The helper leads the terminal's session, so the hangup sends it SIGHUP, which it watches
    // instead of dying of it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let mut hangup = {
        let _entered = runtime.enter();
        signal(SignalKind::hangup()).expect("watch SIGHUP")
    };
    let mut terminal = Terminal::take();
    let (owner, mut stdout) = terminal.start(&root, &owner(&[]));
    let pipe = rustix::fs::fstat(&stdout)
        .expect("the pipe's status")
        .st_ino;
    let tag = read_until(&mut stdout, b"\n");
    fs::write(root.join("tag"), &tag).expect("keep the tag");
    let id = tag.trim_start_matches(TAG).trim_end();
    let session_field = format!("Session:  {} (", &id[..12]);
    let shown = wait_for_shown(&terminal.shown, &["Built", &session_field]);
    fs::write(root.join("shown"), shown).expect("keep what the terminal showed");
    // The pipe ends once the owner has closed its copies of it.
    let mut rest = Vec::new();
    stdout.read_to_end(&mut rest).expect("read the pipe");
    assert!(rest.is_empty(), "{}", String::from_utf8_lossy(&rest));
    let pid = Pid::from_child(&owner);
    assert_eq!(getsid(Some(pid)).expect("the owner's session"), pid);
    #[cfg(target_os = "linux")]
    assert_left_the_streams(pid, &stderr_log(&root, id), &terminal.path, pipe);
    #[cfg(not(target_os = "linux"))]
    let _ = pipe;
    terminal.hang_up();
    runtime
        .block_on(async { tokio::time::timeout(PATIENCE, hangup.recv()).await })
        .expect("the terminal hung up");
    println!("ok");
}

#[test]
fn with_json_the_owner_shows_warnings_and_tags_one_run_detach_document() {
    let fixture = RunFixture::new(&Scenario::failed_turn(
        "error_during_execution",
        "the model gave up",
        3,
    ));
    // A license file whose name Pandra does not take, which the build warns about.
    fs::write(fixture.project.join("license.md"), "MIT\n").expect("write the license");

    // With color forced, which the stderr file never takes.
    let out = fixture
        .command(owner(&["--json"]))
        .env("FORCE_COLOR", "1")
        .output()
        .expect("run the owner");

    let id = fixture.session_id();
    let stdout = text(&out.stdout);
    let line = stdout.strip_prefix(TAG).expect("a tagged line");
    let document: Value = serde_json::from_str(line).expect("one JSON document");
    assert_eq!(document["session"]["session_id"], id.as_str(), "{document}");
    assert_eq!(
        document["session"]["agent"],
        fixture.project.display().to_string(),
        "{document}"
    );
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("left out the license file license.md: "),
        "{stderr}"
    );
    assert_eq!(stderr.lines().count(), 1, "no session field: {stderr}");
    let log = fs::read_to_string(stderr_log(fixture.sandbox.root.path(), &id))
        .expect("read the stderr file");
    assert!(log.contains("the model gave up"), "{log}");
    assert!(!log.contains('\u{1b}'), "no escape sequence: {log:?}");
    let plain = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), plain.status.code(), "{stderr}");
}

#[test]
fn an_owner_that_cannot_leave_its_session_fails_the_run_with_detach_failed() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    // An owner that leads its own process group cannot start a session.
    let failed = |options: &[&'static str]| {
        fixture
            .command(owner(options))
            .process_group(0)
            .output()
            .expect("run the owner")
    };

    let out = failed(&["--json"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_error_document(&document, "detach_failed");

    let out = failed(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("error: cannot detach the run"),
        "{}",
        text(&out.stderr)
    );
    let started = conversations(&fixture);
    assert!(started.is_empty(), "{started:?}");
}

/// A tag that cannot be written moves the owner's streams back, so the command shows the error:
/// on standard error, and with `--json` as the document on standard output, which the full device
/// refuses in turn.
#[cfg(target_os = "linux")]
#[test]
fn an_owner_that_cannot_tell_its_command_shows_it_detach_failed() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let full = || {
        fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .expect("open a device that is always full")
    };

    let out = fixture
        .command(owner(&[]))
        .stdout(full())
        .output()
        .expect("run the owner");

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("error: cannot detach the run"), "{stderr}");

    let out = fixture
        .command(owner(&["--json"]))
        .stdout(full())
        .output()
        .expect("run the owner");

    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("pandra: cannot write output: "),
        "the document went elsewhere: {stderr}"
    );
    let started = conversations(&fixture);
    assert!(started.is_empty(), "{started:?}");
}

#[test]
fn an_owner_whose_command_has_ended_interrupts_the_run_and_starts_no_harness() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let mut child = fixture
        .command(owner(&[]))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the owner");

    drop(child.stdout.take());

    let out = child.wait_with_output().expect("wait for the owner");
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let sessions = fixture.sessions();
    assert_eq!(
        sessions[0]["last_run_outcome"], "interrupted",
        "{sessions:?}"
    );
    let started = conversations(&fixture);
    assert!(started.is_empty(), "{started:?}");
}

#[test]
fn the_command_prints_the_session_s_id_and_exits_while_the_run_goes_on() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let _stop = StopOnFailure(&fixture);

    // Both streams are read to their end, as a caller's `$(...)` reads them.
    let out = fixture.pandra(["run", ".", "--detach", "--prompt", "hi"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    assert_eq!(text(&out.stdout), format!("{id}\n"));
    goes_on(&fixture);
    let out = fixture.pandra(["session", "stop", &id]);
    assert_eq!(text(&out.stdout), format!("Stopped session {id}\n"));
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
}

#[test]
fn with_json_the_command_prints_one_run_detach_document() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));

    let out = fixture.pandra(["run", ".", "--detach", "--json", "--prompt", "hi"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("run-detach.schema.json", &document);
    let id = fixture.session_id();
    assert_eq!(document["session"]["session_id"], id.as_str(), "{document}");
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(text(&out.stdout), "ok\n", "{}", text(&out.stderr));
}

/// The ID of the last run that `session inspect --json` lists for the session `id`.
fn last_run(fixture: &RunFixture, id: &str) -> Value {
    let inspected = json(&fixture.pandra(["session", "inspect", id, "--json"]));
    let run = inspected["sessions"][0]["runs"]
        .as_array()
        .and_then(|runs| runs.last())
        .unwrap_or_else(|| panic!("a run: {inspected}"));
    run["run_id"].clone()
}

#[test]
fn the_detach_document_names_the_run_it_started() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));

    let out = fixture.pandra(["run", ".", "--detach", "--json", "--prompt", "hi"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let first = json(&out)["session"]["run_id"].clone();
    let id = fixture.session_id();
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(first, last_run(&fixture, &id));

    let out = fixture.pandra(["resume", &id, "--detach", "--json", "--prompt", "again"]);

    assert_eq!(
        out.status.code(),
        Some(0),
        "{}{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let second = json(&out)["session"]["run_id"].clone();
    assert_eq!(second, last_run(&fixture, &id));
    assert_ne!(second, first, "a resume names its own run");
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn the_owner_reads_the_prompt_from_the_command_s_standard_input() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let mut command = fixture
        .command(["run", ".", "--detach", "--prompt", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    // Dropped once written, which ends the input.
    command
        .stdin
        .take()
        .expect("standard input")
        .write_all(b"Review the diff.\n")
        .expect("write the prompt");

    let out = command.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    assert_eq!(text(&out.stdout), format!("{id}\n"));
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let started = conversations(&fixture);
    assert_eq!(started.len(), 1, "{started:?}");
    let sent = started[0].stdin.join("\n");
    assert!(sent.contains("Review the diff."), "{sent}");
}

#[test]
fn resume_and_guild_run_print_the_session_s_id_too() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();

    let out = fixture.pandra(["resume", &id, "--detach", "--prompt", "again"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("{id}\n"));
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let root = fixture.sandbox.root.path();
    fs::write(
        root.join("pandra-guild.toml"),
        "[members.notes]\npath = \"reviewer\"\n",
    )
    .expect("write the guild file");
    let bin = root.join("bin");
    let path = bin.to_str().expect("a UTF-8 directory");

    let out = fixture.sandbox.pandra(
        root,
        ["guild", "run", "notes", "--detach", "--prompt", "hi"],
        &[("PATH", path)],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let sessions = fixture.sessions();
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    let member = sessions
        .iter()
        .filter_map(|session| session["session_id"].as_str())
        .find(|member| *member != id)
        .expect("the member's session");
    assert_eq!(text(&out.stdout), format!("{member}\n"));
    let out = fixture.pandra(["session", "wait", member]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn an_offline_failure_tells_to_run_the_command_online_and_not_its_owner() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let dir = fixture.sandbox.root.path().join("offline");
    fs::create_dir(&dir).expect("create the guild's directory");
    // A member pinned to a package that is not in the store, which offline mode cannot fetch.
    fs::write(
        dir.join("pandra-guild.toml"),
        "[members.slow]\noci = \"127.0.0.1:9/acme/slow:1.0.0\"\n",
    )
    .expect("write the guild file");
    fs::write(
        dir.join("pandra-guild.lock"),
        format!(
            "version = 1\n\n[[member]]\nname = \"slow\"\noci = \"127.0.0.1:9/acme/slow:1.0.0\"\n\
             digest = \"sha256:{}\"\n",
            "a".repeat(64)
        ),
    )
    .expect("write the lock file");

    let out = fixture.sandbox.pandra(
        &dir,
        [
            "guild",
            "run",
            "slow",
            "--detach",
            "--json",
            "--prompt",
            "x",
            "--offline",
        ],
        &[],
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_error_document(&document, "offline_unavailable");
    assert_eq!(
        document["error"]["remediation"][0]["command"],
        "pandra guild run slow --detach --json --prompt x"
    );
}

#[test]
fn steps_that_run_or_resume_again_detach_again() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));
    let out = fixture.pandra(["run", ".", "--name", "n", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let out = fixture.pandra([
        "run", ".", "--detach", "--name", "n", "--json", "--prompt", "hi",
    ]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_error_document(&document, "preflight_failed");
    assert_eq!(
        document["error"]["remediation"][0]["command"],
        "pandra resume n --detach --prompt ..."
    );

    let out = fixture.pandra([
        "resume", "n", "--detach", "--json", "--prompt", "hi", "--", "--effort", "high",
    ]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_error_document(&document, "preflight_failed");
    let step = document["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a step");
    assert!(
        step.starts_with("pandra resume ")
            && step.ends_with(" --detach --prompt hi --effort LEVEL"),
        "{step}"
    );
}

#[test]
fn a_failure_before_the_session_is_the_run_s_own_and_leaves_no_session() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let plain = fixture.pandra(["run", "./missing", "--prompt", "hi"]);

    let out = fixture.pandra(["run", "./missing", "--detach", "--prompt", "hi"]);

    assert_eq!(out.status.code(), plain.status.code());
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), text(&plain.stderr));

    let out = fixture.pandra(["run", "./missing", "--detach", "--json", "--prompt", "hi"]);

    assert_eq!(out.status.code(), plain.status.code());
    let document = json(&out);
    assert_error_document(&document, "agent_not_found");
    assert!(fixture.sessions().is_empty(), "no session");
}

/// A foreground run whose harness exits before it created a conversation removes its session;
/// a detached one keeps it, so `session wait` reports the failure the foreground run showed.
#[test]
fn a_detached_run_without_a_conversation_keeps_its_session_for_wait() {
    let fixture = RunFixture::new(&Scenario {
        steps: vec![Step::Exit(5)],
        ..Scenario::answer("never")
    });
    let plain = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert!(fixture.sessions().is_empty(), "{}", text(&plain.stderr));
    let error = text(&plain.stderr)
        .lines()
        .find(|line| line.starts_with("error"))
        .map(str::to_owned)
        .expect("the run's error");

    let out = fixture.pandra(["run", ".", "--detach", "--prompt", "hi"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(
        out.status.code(),
        plain.status.code(),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stderr).contains(&error), "{}", text(&out.stderr));
}

#[test]
fn a_nested_invocation_detaches_a_run_but_not_a_quest() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let nested = [("PANDRA_RUN_ID", "run-x")];

    // The owner runs the preflight, which finds no parent run under the malformed ID.
    let out = fixture.pandra_with(
        ["run", ".", "--detach", "--json", "--prompt", "hi"],
        &nested,
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document = json(&out);
    assert_error_document(&document, "preflight_failed");
    assert_eq!(
        document["error"]["issues"][0]["code"], "parent_run_not_found",
        "{document}"
    );
    for quest in [
        ["quest", "run", "Q", "--detach", "--json"],
        ["quest", "resume", "Q", "--detach", "--json"],
    ] {
        let out = fixture.pandra_with(quest, &nested);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{quest:?}: {}",
            text(&out.stderr)
        );
        assert_error_document(&json(&out), "nested_mode_unsupported");
    }
    // The preflight asks the harness its version, and starts no conversation.
    assert!(
        fixture
            .harness
            .invocations()
            .iter()
            .all(|invocation| !invocation.argv.iter().any(|arg| arg == "-p")),
        "no conversation started"
    );
    assert!(fixture.sessions().is_empty(), "no session");

    // A dry run starts nothing, so a nested invocation plans it, with the plan's own problems
    // (here, a parent run that does not exist) and without the nested check's.
    let out = fixture.pandra_with(
        [
            "run",
            ".",
            "--detach",
            "--dry-run",
            "--json",
            "--prompt",
            "hi",
        ],
        &nested,
    );
    let document = json(&out);
    assert_valid("dry-run.schema.json", &document);
    assert_eq!(
        out.status.code().map(i64::from),
        document["exit_code"].as_i64(),
        "{document}"
    );
    let problems = document["problems"].as_array().expect("problems");
    assert!(
        problems
            .iter()
            .all(|problem| problem["code"] != "nested_mode_unsupported"),
        "{document}"
    );
}

#[test]
fn before_the_hand_over_the_owner_gets_the_command_s_signals_and_the_command_exits_as_it_does() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    // An owner that SIGQUIT ends leaves no core file.
    let core = getrlimit(Resource::Core);
    setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: core.maximum,
        },
    )
    .expect("turn core files off");
    for (signal, to_group, code) in [
        (Signal::TERM, false, 143),
        (Signal::HUP, false, 129),
        // As a terminal's Ctrl-C and Ctrl-\ send them.
        (Signal::INT, true, 130),
        (Signal::QUIT, true, 131),
    ] {
        let (terminal, _own_end, mut command) =
            reading_the_prompt(fixture.command(["run", ".", "--detach", "--prompt", "-"]));
        let pid = Pid::from_child(&command);

        if to_group {
            kill_process_group(pid, signal).expect("signal the group");
        } else {
            kill_process(pid, signal).expect("signal the command");
        }

        let status = command.wait().expect("wait for the command");
        assert_eq!(status.code(), Some(code), "{signal:?}");
        // An owner that missed the signal would run this prompt. Its standard error, the
        // command's, ends once it has exited or handed the run over.
        let emulator = fs::File::from(terminal);
        (&emulator).write_all(b"hi\n\x04").expect("type the prompt");
        let mut stderr = String::new();
        command
            .stderr
            .take()
            .expect("the command's errors")
            .read_to_string(&mut stderr)
            .expect("read the owner's errors");
        let out = fixture.pandra(["ps", "-a", "-q"]);
        assert_eq!(text(&out.stdout), "", "{signal:?}: {stderr}");
        let started = fixture.harness.invocations();
        assert!(started.is_empty(), "{signal:?}: {started:?}");
    }
}

#[test]
fn a_command_killed_before_the_hand_over_leaves_its_run_interrupted() {
    let fixture = RunFixture::new(&Scenario::answer("never"));
    let (terminal, _own_end, mut command) =
        reading_the_prompt(fixture.command(["run", ".", "--detach", "--prompt", "-"]));

    command.kill().expect("kill the command");
    command.wait().expect("wait for the command");
    // The line, then Ctrl-D, which ends the input; the emulator stays open meanwhile.
    let emulator = fs::File::from(terminal);
    (&emulator).write_all(b"hi\n\x04").expect("type the prompt");

    let mut stdout = String::new();
    command
        .stdout
        .take()
        .expect("the command's output")
        .read_to_string(&mut stdout)
        .expect("read the command's output");
    // The owner's standard error until the hand-over.
    let mut stderr = String::new();
    command
        .stderr
        .take()
        .expect("the command's errors")
        .read_to_string(&mut stderr)
        .expect("read the owner's errors");
    let id = fixture.session_id();
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let sessions = fixture.sessions();
    assert_eq!(
        sessions[0]["last_run_outcome"], "interrupted",
        "{sessions:?}"
    );
    let started = conversations(&fixture);
    assert!(started.is_empty(), "{started:?}");
    assert_eq!(stdout, "");
    assert!(!stderr.contains(&id), "{stderr}");
}

#[test]
fn after_the_hand_over_a_signal_ends_the_command_and_not_the_run() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let _stop = StopOnFailure(&fixture);
    // A full pipe that nobody reads keeps the command from exiting after the hand-over.
    let (reader, writer) = std::io::pipe().expect("a pipe");
    rustix::fs::fcntl_setfl(&writer, OFlags::NONBLOCK).expect("make the pipe non-blocking");
    while rustix::io::write(&writer, &[0; 4096]).is_ok() {}
    while rustix::io::write(&writer, &[0]).is_ok() {}
    rustix::fs::fcntl_setfl(&writer, OFlags::empty()).expect("make the pipe blocking");
    let mut command = fixture
        .command(["run", ".", "--detach", "--prompt", "hi"])
        .stdout(writer)
        .spawn()
        .expect("start pandra");
    // The harness starts after the hand-over, so the session is active once the owner has left
    // the command's process group, whether or not the command has read the tag yet.
    let deadline = Instant::now() + PATIENCE;
    while !fixture
        .sessions()
        .first()
        .is_some_and(|session| session["state"] == "active")
    {
        assert!(Instant::now() < deadline, "the session never went on");
        thread::sleep(Duration::from_millis(10));
    }

    kill_process(Pid::from_child(&command), Signal::TERM).expect("signal the command");

    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        if let Some(status) = command.try_wait().expect("the command's status") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the signal did not end the command"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(143), "{status}");
    drop(reader);
    let id = fixture.session_id();
    goes_on(&fixture);
    let out = fixture.pandra(["session", "stop", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

/// Checks that `document` is an error document with the code `code`.
fn assert_error_document(document: &Value, code: &str) {
    assert_valid("error.schema.json", document);
    assert_eq!(document["error"]["code"], code, "{document}");
}

/// Waits until the fixture's session is `active`; a run is `creating` until its harness confirms its
/// conversation, and ended runs fail the wait.
fn goes_on(fixture: &RunFixture) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let sessions = fixture.sessions();
        let state = &sessions[0]["state"];
        if state == "active" {
            return;
        }
        assert!(
            state == "creating" && Instant::now() < deadline,
            "{sessions:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// The fake harness's starts other than its version check, each of which begins a conversation.
fn conversations(fixture: &RunFixture) -> Vec<Invocation> {
    let mut starts = fixture.harness.invocations();
    starts.retain(|start| start.argv[1..] != ["--version"]);
    starts
}

/// The owner's stderr file of the only run of the session `id` in the sandbox at `root`.
pub(super) fn stderr_log(root: &Path, id: &str) -> PathBuf {
    let runs = root.join("data/pandra/sessions").join(id).join("runs");
    let mut entries = fs::read_dir(&runs)
        .expect("the session's runs")
        .map(|entry| entry.expect("an entry").path());
    let run = entries.next().expect("a run");
    assert!(entries.next().is_none(), "one run in {}", runs.display());
    run.join("stderr.log")
}

/// Stops every session of the fixture when the test fails, so that a detached owner does not
/// outlive it.
struct StopOnFailure<'a>(&'a RunFixture);

impl Drop for StopOnFailure<'_> {
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        let out = self.0.pandra(["ps", "--json"]);
        let listed: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        for session in listed["sessions"].as_array().into_iter().flatten() {
            if let Some(id) = session["session_id"].as_str() {
                let _ = self.0.pandra(["session", "stop", id]);
            }
        }
    }
}

/// Runs the helper `name` in the fixture's sandbox and checks that it reports `ok` and succeeds.
pub(super) fn run_helper(fixture: &RunFixture, name: &str) {
    let mut helper = ChildTest::spawn(
        &format!("detach::{name}"),
        name,
        &[(ROOT, fixture.sandbox.root.path().as_os_str())],
    );
    helper.wait_line("ok");
    assert!(helper.wait().success(), "the helper {name} failed");
}

/// Whether this process is the helper `role`.
pub(super) fn is_helper(role: &str) -> bool {
    std::env::var(CHILD_ENV).as_deref() == Ok(role)
}

/// The sandbox's root, in a helper.
pub(super) fn helper_root() -> PathBuf {
    std::env::var_os(ROOT).expect("the sandbox's root").into()
}

/// What `pipe` gives up to the end of `end`, read a byte at a time so that nothing after it is
/// consumed; all of it, when `end` never comes.
#[expect(
    clippy::unbuffered_bytes,
    reason = "a buffer would take what follows `end` from the pipe"
)]
fn read_until(pipe: &mut impl Read, end: &[u8]) -> String {
    let mut read = Vec::new();
    for byte in pipe.bytes() {
        read.push(byte.expect("read the pipe"));
        if read.ends_with(end) {
            break;
        }
    }
    String::from_utf8(read).expect("UTF-8 text")
}

/// Starts `command`, a detached run's or quest's with `--prompt -`, in a process group of its
/// own, with standard input a terminal that is no process's controlling terminal, and waits until
/// its owner reads the prompt there. Returns the terminal's emulator end, a copy of its own end,
/// and the command, whose standard output and error are pipes. Both ends must stay open
/// meanwhile: macOS refuses a write to the emulator end with EIO once no process holds the own
/// end, as after the command exited.
pub(crate) fn reading_the_prompt(mut command: Command) -> (OwnedFd, OwnedFd, Child) {
    let (emulator, own_end, _) = open_terminal();
    let kept = own_end.try_clone().expect("a copy of the terminal");
    let mut command = command
        .process_group(0)
        .stdin(own_end)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let mut stderr = command.stderr.take().expect("the command's errors");
    let shown = read_until(&mut stderr, b"end it with Ctrl-D\n");
    assert!(shown.ends_with("end it with Ctrl-D\n"), "{shown}");
    command.stderr = Some(stderr);
    (emulator, kept, command)
}

/// Checks, from `/proc`, that the owner `pid` has no controlling terminal and no descriptor open
/// on the terminal at `terminal` or on the pipe whose inode is `pipe`, and that its standard
/// input and output are `/dev/null` and its standard error the run's file at `stderr`.
#[cfg(target_os = "linux")]
fn assert_left_the_streams(pid: Pid, stderr: &Path, terminal: &Path, pipe: u64) {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("the owner's status");
    let (_, fields) = stat.rsplit_once(')').expect("the command's name");
    // After the name: the state, the parent, the group, the session, then the terminal.
    let tty = fields.split_whitespace().nth(4);
    assert_eq!(
        tty,
        Some("0"),
        "the owner has a controlling terminal: {stat}"
    );
    let fds = PathBuf::from(format!("/proc/{pid}/fd"));
    let link = |fd: &str| fs::read_link(fds.join(fd)).expect("a descriptor's target");
    assert_eq!(link("0"), Path::new("/dev/null"), "standard input");
    assert_eq!(link("1"), Path::new("/dev/null"), "standard output");
    assert_eq!(link("2"), stderr, "standard error");
    let pipe = PathBuf::from(format!("pipe:[{pipe}]"));
    let kept = [terminal, Path::new("/dev/ptmx"), &pipe];
    for entry in fs::read_dir(&fds).expect("the owner's descriptors") {
        // A descriptor closed since the listing has no target any more.
        let Ok(target) = fs::read_link(entry.expect("a descriptor").path()) else {
            continue;
        };
        assert!(
            !kept.contains(&target.as_path()),
            "the owner keeps {}",
            target.display()
        );
    }
}
