//! Running a bash script: its command line, directory, and environment, how it ended, its lines
//! as they arrive and their cut, the stdout it keeps, and how it is stopped; and running a program
//! with arguments and a standard input as a script runs.
//!
//! Every script runs with the real `bash` found on `PATH`. A script that waits is ended by the
//! test's cancel, the stop, or the drain, never by the clock of the test.

use std::path::PathBuf;
use std::time::Duration;

use pandra_backend::{
    BackendError, ProgramRun, ProgramSpec, ScriptEnd, ScriptRun, ScriptSpec, StderrTo, run_program,
    run_script,
};
use pandra_fs::{CancelToken, EnvVars, find_program};
use pandra_test_support::TempDir;

use crate::{LIMIT, eventually, runs};

/// The search path the scripts run with.
const SEARCH_PATH: &str = "/usr/bin:/bin";

/// The longest unfinished line that is passed on whole.
const MAX_LINE: usize = 65_536;

fn bash() -> PathBuf {
    find_program("bash", &EnvVars::from_vars(std::env::vars_os())).expect("bash on PATH")
}

fn spec(script: &str) -> ScriptSpec {
    ScriptSpec {
        program: bash(),
        script: script.to_owned(),
        dir: std::env::temp_dir(),
        env: vec![("PATH".into(), SEARCH_PATH.into())],
        keep_stdout: None,
        term_grace: Duration::from_millis(50),
        drain: Duration::from_millis(50),
    }
}

/// Runs `spec` to its end and returns how it ended with every line it passed on.
async fn run(spec: &ScriptSpec) -> (ScriptRun, Vec<String>) {
    run_labeled("script", spec).await
}

/// [`run`], naming `label` if the script times out or fails to run.
async fn run_labeled(label: &str, spec: &ScriptSpec) -> (ScriptRun, Vec<String>) {
    let mut lines = Vec::new();
    let run = tokio::time::timeout(
        LIMIT,
        run_script(spec, &CancelToken::new(), |line| lines.push(line)),
    )
    .await
    .unwrap_or_else(|_| panic!("{label}: the script ends in time"))
    .unwrap_or_else(|error| panic!("{label}: the script runs: {error}"));
    (run, lines)
}

async fn end_of(script: &str) -> ScriptEnd {
    run(&spec(script)).await.0.end
}

#[tokio::test]
async fn exit_status_and_signal() {
    assert_eq!(end_of("exit 3").await, ScriptEnd::Exited(3));
    assert_eq!(end_of("kill -TERM $$").await, ScriptEnd::Exited(143));
}

#[tokio::test]
async fn errexit_and_pipefail_are_on() {
    assert_eq!(end_of("false | true").await, ScriptEnd::Exited(1));
    let (run, lines) = run(&spec("false; echo after")).await;
    assert_eq!(run.end, ScriptEnd::Exited(1));
    assert!(lines.is_empty(), "{lines:?}");
}

#[tokio::test]
async fn directory_and_environment_are_exact() {
    let dir = TempDir::new();
    let dir = dir.path().canonicalize().expect("canonical directory");
    let mut spec = spec("pwd; export -p");
    spec.dir.clone_from(&dir);
    spec.env = vec![("FOO".into(), "bar".into())];
    let (run, lines) = run(&spec).await;
    assert_eq!(run.end, ScriptEnd::Exited(0));
    assert_eq!(lines[0], dir.to_str().expect("a UTF-8 directory"));
    assert!(
        lines.contains(&r#"declare -x FOO="bar""#.to_owned()),
        "{lines:?}"
    );
    // Bash adds only these itself; a login shell or the test's own environment would add more.
    for line in &lines[1..] {
        let name = line
            .strip_prefix("declare -x ")
            .and_then(|rest| rest.split('=').next())
            .expect("an exported variable");
        assert!(
            ["FOO", "OLDPWD", "PWD", "SHLVL"].contains(&name),
            "{name} reached the script"
        );
    }
}

#[tokio::test]
async fn both_streams_keep_their_order_and_the_last_line_needs_no_newline() {
    let (_, lines) = run(&spec(
        "for i in 1 2 3; do echo out$i; echo err$i >&2; done; printf out-last",
    ))
    .await;
    let of = |prefix: &str| -> Vec<&str> {
        lines
            .iter()
            .map(String::as_str)
            .filter(|line| line.starts_with(prefix))
            .collect()
    };
    assert_eq!(of("out"), ["out1", "out2", "out3", "out-last"]);
    assert_eq!(of("err"), ["err1", "err2", "err3"]);
}

#[tokio::test]
async fn lines_are_utf8_and_cut_at_the_limit() {
    let rows = [
        (
            "invalid UTF-8 is replaced",
            r"printf '\xff\n'",
            vec!["\u{FFFD}".to_owned()],
        ),
        (
            // 65,535 bytes of `a`, then a two-byte character whose first byte is the 65,536th.
            "a long line is cut before a character that does not fit",
            r"head -c 65535 /dev/zero | tr '\0' a; printf '\xc3\xa9\n'",
            vec!["a".repeat(MAX_LINE - 1), "\u{e9}".to_owned()],
        ),
        (
            "a long line of continuation bytes is cut at the limit",
            r"head -c 65537 /dev/zero | tr '\0' '\200'",
            vec!["\u{FFFD}".repeat(MAX_LINE), "\u{FFFD}".to_owned()],
        ),
        (
            "a line of exactly the limit is one line",
            r"head -c 65536 /dev/zero | tr '\0' a; echo; echo next",
            vec!["a".repeat(MAX_LINE), "next".to_owned()],
        ),
    ];
    for (row, script, expected) in rows {
        let (_, lines) = run_labeled(row, &spec(script)).await;
        assert_eq!(lines, expected, "{row}");
    }
}

#[tokio::test]
async fn stdout_is_kept_without_trailing_newlines_only_when_asked() {
    // Only newlines go, as command substitution takes them: a space or a tab stays.
    let mut kept = spec(r"printf ' x\t\n\n\n'; echo noise >&2");
    kept.keep_stdout = Some(100);
    assert_eq!(run(&kept).await.0.stdout.as_deref(), Some(" x\t"));
    assert_eq!(run(&spec(r"printf 'x\n\n\n'")).await.0.stdout, None);
}

#[tokio::test]
async fn kept_stdout_is_not_cut_with_its_lines() {
    let mut spec = spec(r"head -c 70000 /dev/zero | tr '\0' a");
    spec.keep_stdout = Some(100_000);
    let (run, lines) = run(&spec).await;
    assert_eq!(run.stdout, Some("a".repeat(70_000)));
    assert_eq!(lines.len(), 2);
}

#[tokio::test]
async fn a_program_that_cannot_start_is_a_spawn_error() {
    let mut spec = spec("exit 0");
    spec.program = PathBuf::from("/nonexistent/bash");
    let result = run_script(&spec, &CancelToken::new(), |_| {}).await;
    assert!(
        matches!(result, Err(BackendError::Spawn { ref program, .. }) if *program == spec.program),
        "{result:?}"
    );
}

/// The longest a test of a stop waits, well under the production grace, so a stop that waited for
/// it would fail.
const STOP_LIMIT: Duration = Duration::from_secs(2);

/// Runs `spec`, cancelling it once it prints `ready`, and returns how it ended with its lines.
async fn interrupted(spec: &ScriptSpec) -> (ScriptEnd, Vec<String>) {
    interrupted_labeled("script", spec).await
}

/// [`interrupted`], naming `label` if the stop times out or the script fails to run.
async fn interrupted_labeled(label: &str, spec: &ScriptSpec) -> (ScriptEnd, Vec<String>) {
    let cancel = CancelToken::new();
    let mut lines = Vec::new();
    let run = tokio::time::timeout(
        STOP_LIMIT,
        run_script(spec, &cancel, |line| {
            if line == "ready" {
                cancel.cancel();
            }
            lines.push(line);
        }),
    )
    .await
    .unwrap_or_else(|_| panic!("{label}: the stop ends the script in time"))
    .unwrap_or_else(|error| panic!("{label}: the script runs: {error}"));
    (run.end, lines)
}

/// Runs `spec` under [`STOP_LIMIT`] and returns how it ended with its lines.
async fn ended(spec: &ScriptSpec) -> (ScriptEnd, Vec<String>) {
    let mut lines = Vec::new();
    let run = tokio::time::timeout(
        STOP_LIMIT,
        run_script(spec, &CancelToken::new(), |line| lines.push(line)),
    )
    .await
    .expect("the script ends in time")
    .expect("the script runs");
    (run.end, lines)
}

#[tokio::test]
async fn a_cancel_sends_sigterm_and_ends_once_the_script_did() {
    // A grace longer than the test's limit: the stop must end when the script does, not after it.
    let mut spec =
        spec("trap 'echo stopping; exit 0' TERM; echo ready; while :; do sleep 0.01; done");
    spec.term_grace = LIMIT;
    let (end, lines) = interrupted(&spec).await;
    assert_eq!(end, ScriptEnd::Interrupted);
    assert!(lines.contains(&"stopping".to_owned()), "{lines:?}");
}

#[tokio::test]
async fn a_cancel_before_the_start_starts_nothing() {
    let cancel = CancelToken::new();
    cancel.cancel();
    // A start would fail on this program.
    let mut spec = spec("exit 0");
    spec.program = PathBuf::from("/nonexistent/bash");
    let run = run_script(&spec, &cancel, |_| {})
        .await
        .expect("nothing was started");
    assert_eq!(run.end, ScriptEnd::Interrupted);
}

#[tokio::test]
async fn a_stop_kills_trapped_and_outliving_processes() {
    let perl = r#"$| = 1; setpgrp(0, getpgrp(getppid())); print "ready\n"; sleep 1000"#;
    let short_grace = Duration::from_millis(50);
    let rows = [
        (
            "a trapped SIGTERM gets SIGKILL after the grace",
            "trap '' TERM; sleep 1000.1 & echo ready; while :; do sleep 0.01; done".to_owned(),
            short_grace,
            "sleep 1000.1".to_owned(),
        ),
        (
            "a child that outlives bash gets SIGKILL",
            "(trap '' TERM; echo ready; exec sleep 1000.2) & wait".to_owned(),
            short_grace,
            "sleep 1000.2".to_owned(),
        ),
        (
            // The child closed its output, so the run ends with bash, well before the grace.
            "a stop kills what bash left after its output ended",
            "(trap '' TERM; echo ready; exec sleep 1000.5 >/dev/null 2>&1) & wait".to_owned(),
            LIMIT,
            "sleep 1000.5".to_owned(),
        ),
        (
            "a stop kills bash when it left its group",
            format!("exec perl -e '{perl}'"),
            short_grace,
            format!("perl -e {perl}"),
        ),
    ];
    for (row, script, term_grace, needle) in rows {
        let mut spec = spec(&script);
        spec.term_grace = term_grace;
        let (end, _) = interrupted_labeled(row, &spec).await;
        assert_eq!(end, ScriptEnd::Interrupted, "{row}");
        eventually(row, || !runs(&needle)).await;
    }
}

#[tokio::test]
async fn a_process_that_closed_its_output_outlives_a_normal_exit() {
    let (end, lines) = ended(&spec("sleep 1000.6 >/dev/null 2>&1 & echo $!")).await;
    assert_eq!(end, ScriptEnd::Exited(0));
    // The sleep closes its output before its exec, so it may show up only after the run ended.
    eventually("the background sleep runs", || runs("sleep 1000.6")).await;
    std::process::Command::new("kill")
        .arg(&lines[0])
        .status()
        .expect("kill runs");
}

#[tokio::test]
async fn a_script_that_starts_with_a_dash_runs_as_a_script() {
    let (end, lines) = ended(&spec("--version 2>/dev/null || echo ran")).await;
    assert_eq!((end, lines), (ScriptEnd::Exited(0), vec!["ran".to_owned()]));
}

#[tokio::test]
async fn stdout_up_to_the_limit_is_kept_and_one_byte_more_stops_the_script() {
    let limited = |script: &str| {
        let mut spec = spec(script);
        spec.keep_stdout = Some(1_000);
        spec
    };
    let (end, _) = ended(&limited(r"head -c 1000 /dev/zero | tr '\0' a")).await;
    assert_eq!(end, ScriptEnd::Exited(0));
    let (end, _) = ended(&limited(
        r"head -c 1001 /dev/zero | tr '\0' a; while :; do sleep 0.01; done",
    ))
    .await;
    assert_eq!(end, ScriptEnd::StdoutTooLarge);
    let (end, _) = ended(&limited("yes")).await;
    assert_eq!(end, ScriptEnd::StdoutTooLarge);
}

#[tokio::test]
async fn a_quiet_process_left_holding_the_output_is_killed_after_the_drain() {
    let (end, lines) = ended(&spec("(sleep 1000.3; echo late) & echo now")).await;
    assert_eq!(end, ScriptEnd::Exited(0));
    assert_eq!(lines, ["now"]);
    eventually("the background sleep is gone", || !runs("sleep 1000.3")).await;
}

#[tokio::test]
async fn a_writing_process_left_holding_the_output_is_killed_after_the_drain() {
    // The writer ignores SIGPIPE and its failed writes, so only the drain's SIGKILL ends it. Its pid
    // comes from `$!`: macOS's bash 3.2 has no `$BASHPID`.
    let (end, lines) = ended(&spec(
        "(trap '' PIPE; while :; do echo x || :; done) & echo $!; echo now",
    ))
    .await;
    assert_eq!(end, ScriptEnd::Exited(0));
    assert!(lines.contains(&"now".to_owned()));
    let writer = lines
        .iter()
        .find_map(|line| line.parse::<u32>().ok())
        .expect("the writer printed its pid");
    eventually("the writer is gone", || !alive(writer)).await;
}

#[tokio::test]
async fn an_unfinished_line_is_passed_on_when_the_drain_ends_the_run() {
    let (end, lines) = ended(&spec("printf diagnostic >&2; sleep 1000.7 & exit 1")).await;
    assert_eq!(
        (end, lines),
        (ScriptEnd::Exited(1), vec!["diagnostic".to_owned()])
    );
}

#[tokio::test]
async fn dropping_the_run_after_bash_ended_kills_what_it_left() {
    let mut spec = spec("sleep 1000.4 & echo ready");
    spec.drain = LIMIT;
    let cancel = CancelToken::new();
    let mut running = Box::pin(run_script(&spec, &cancel, |_| {}));
    // Bash is reaped once the sleep is alone in its group: a zombie is still listed.
    tokio::select! {
        ended = &mut running => panic!("the run ended: {ended:?}"),
        () = eventually("bash is reaped", || alone_in_its_group("sleep 1000.4")) => {}
    }
    drop(running);
    eventually("the background sleep is gone", || !runs("sleep 1000.4")).await;
}

#[tokio::test]
async fn dropping_the_run_kills_bash_when_it_left_its_group() {
    let program = r#"$| = 1; setpgrp(0, getpgrp(getppid())); print "ready\n"; sleep 1001"#;
    let spec = spec(&format!("exec perl -e '{program}'"));
    let cancel = CancelToken::new();
    let (ready, mut started) = tokio::sync::mpsc::unbounded_channel();
    let mut running = Box::pin(run_script(&spec, &cancel, |line| {
        ready.send(line).ok();
    }));
    tokio::select! {
        ended = &mut running => panic!("the run ended: {ended:?}"),
        _ = started.recv() => {}
    }
    drop(running);
    eventually("bash is gone", || !runs(&format!("perl -e {program}"))).await;
}

/// Whether the process `pid` runs: it exists and is not a zombie.
fn alive(pid: u32) -> bool {
    let listing = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("look up the process");
    let state = String::from_utf8_lossy(&listing.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

/// Whether a process with exactly the command line `command` runs with no other process in its
/// group, not even an unreaped one.
fn alone_in_its_group(command: &str) -> bool {
    let listing = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pgid=,args="])
        .output()
        .expect("list the processes");
    let listing = String::from_utf8_lossy(&listing.stdout);
    let processes: Vec<(&str, &str)> = listing
        .lines()
        .filter_map(|line| line.trim().split_once(' '))
        .map(|(group, args)| (group, args.trim()))
        .collect();
    processes
        .iter()
        .find(|(_, args)| *args == command)
        .is_some_and(|(group, _)| processes.iter().filter(|(other, _)| other == group).count() == 1)
}

fn program(args: &[&str]) -> ProgramSpec {
    ProgramSpec {
        program: "/bin/sh".into(),
        args: args.iter().map(Into::into).collect(),
        stdin: None,
        stderr: StderrTo::Lines,
        dir: std::env::temp_dir(),
        env: vec![("PATH".into(), SEARCH_PATH.into())],
        keep_stdout: Some(1_000),
        term_grace: Duration::from_millis(50),
        drain: Duration::from_millis(50),
    }
}

/// Runs the program of `spec` to its end and returns how it ended with every line it passed on.
async fn run_to_end(spec: &ProgramSpec) -> (ProgramRun, Vec<String>) {
    let mut lines = Vec::new();
    let run = tokio::time::timeout(
        LIMIT,
        run_program(spec, &CancelToken::new(), |line| lines.push(line)),
    )
    .await
    .expect("the program ends in time")
    .expect("the program runs");
    (run, lines)
}

#[tokio::test]
async fn a_program_gets_its_arguments_and_its_standard_input() {
    let mut spec = program(&["-c", r#"printf '%s|' "$1"; cat"#, "sh", "-x"]);
    spec.stdin = Some(b"in".to_vec());
    let (run, _) = run_to_end(&spec).await;
    assert_eq!(run.end, ScriptEnd::Exited(0));
    assert_eq!(run.stdout.as_deref(), Some(&b"-x|in"[..]));
}

#[tokio::test]
async fn kept_stdout_is_the_exact_prefix_at_the_limit() {
    let mut spec = program(&["-c", r"printf 'aaaa\nbbbb\ncccc\n'; sleep 10"]);
    spec.keep_stdout = Some(7);
    let (run, _) = run_to_end(&spec).await;
    assert_eq!(run.end, ScriptEnd::StdoutTooLarge);
    assert_eq!(run.stdout.as_deref(), Some(&b"aaaa\nbb"[..]));
}

#[tokio::test]
async fn an_inherited_stderr_is_not_read() {
    let mut spec = program(&["-c", "echo err >&2; echo out"]);
    spec.stderr = StderrTo::Inherit;
    let (run, lines) = run_to_end(&spec).await;
    assert_eq!(run.end, ScriptEnd::Exited(0));
    assert_eq!(lines, ["out"]);
}

#[tokio::test]
async fn a_program_that_ends_without_reading_its_input_ends_as_it_exited() {
    // More than a pipe holds, so the writer is still writing when the program exits.
    let mut spec = program(&["-c", "exit 3"]);
    spec.stdin = Some(vec![b'x'; 1024 * 1024]);
    let (run, _) = run_to_end(&spec).await;
    assert_eq!(run.end, ScriptEnd::Exited(3));
}
