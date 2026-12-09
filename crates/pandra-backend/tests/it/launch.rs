//! Launching with the real backend: the harness's pipes, process group, environment, and files,
//! how it is signalled and reaped, and the bounded capture of a program's output.
//!
//! Harnesses are shell scripts in a temporary directory, which they know as `$DIR`. Tests wait on
//! what the scripts print and on files they create, never on the clock.

use std::ffi::OsString;
use std::fs;
use std::mem::DropGuard;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::time::Duration;

use crate::{LIMIT, eventually, runs};
use pandra_backend::{
    BackendError, CaptureSpec, Captured, ExitInfo, ExitStatus, FileLocations, HarnessProcess,
    Leftover, ProcessSpec, StopSignal, Until, capture, capture_bounded, capture_until, launch,
    process_spec,
};
use pandra_fs::CancelToken;
use pandra_harness::{FileRole, LaunchArg, LaunchDescription, LaunchFile, RoleRef, StdioMode};
use pandra_test_support::{CHILD_ENV, TempDir, workspace_bin};
use rustix::process::{Pid, Signal, getpgid, kill_process_group, test_kill_process};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdout;

/// The search path the scripts run with.
const SEARCH_PATH: &str = "/usr/bin:/bin";

/// The locations of a launch named `name` in `dir`, with a run directory of its own.
fn locations(dir: &Path, name: &str) -> FileLocations {
    FileLocations {
        generation: None,
        home: dir.join("home"),
        workspace: dir.to_path_buf(),
        pandra_bin: workspace_bin("pandra"),
        run: dir.join(format!("{name}.run")),
        socket: None,
    }
}

fn description(args: Vec<LaunchArg>, files: Vec<LaunchFile>) -> LaunchDescription {
    LaunchDescription {
        args,
        env: Vec::new(),
        files,
        cwd: FileRole::Workspace,
        home_updates: Vec::new(),
        sign_in: None,
        credential_variable: None,
    }
}

/// The environment of the scripts.
fn script_env(dir: &Path) -> Vec<(OsString, OsString)> {
    vec![
        ("DIR".into(), dir.as_os_str().to_owned()),
        ("PATH".into(), SEARCH_PATH.into()),
    ]
}

/// Writes `script` as `dir/name.sh` and returns the launch of it with `/bin/sh`.
fn script_spec(dir: &Path, name: &str, script: &str) -> ProcessSpec {
    let path = dir.join(format!("{name}.sh"));
    fs::write(&path, script).expect("write the script");
    let description = description(vec![LaunchArg::Text(path.into())], Vec::new());
    process_spec(
        Path::new("/bin/sh"),
        &description,
        &locations(dir, name),
        script_env(dir),
        StdioMode::Pipes,
    )
    .expect("a process spec")
}

/// Starts `spec` and returns everything it printed and how it ended.
async fn run_to_end(spec: ProcessSpec) -> (Vec<u8>, ExitInfo) {
    let mut process = launch(&spec).expect("launched");
    let output = rest(process.take_stdout().expect("stdout")).await;
    let exit = process.wait().await.expect("waited");
    (output, exit)
}

fn reader(process: &mut HarnessProcess) -> BufReader<ChildStdout> {
    BufReader::new(process.take_stdout().expect("stdout"))
}

async fn line(reader: &mut BufReader<ChildStdout>) -> String {
    let mut line = String::new();
    tokio::time::timeout(LIMIT, reader.read_line(&mut line))
        .await
        .expect("a line in time")
        .expect("read a line");
    line
}

/// Reads until the end, which comes once every process holding the pipe has exited.
async fn rest(mut reader: impl AsyncRead + Unpin) -> Vec<u8> {
    let mut bytes = Vec::new();
    tokio::time::timeout(LIMIT, reader.read_to_end(&mut bytes))
        .await
        .expect("the end of the output in time")
        .expect("read the output");
    bytes
}

fn pid(raw: u32) -> Pid {
    Pid::from_raw(i32::try_from(raw).expect("a process ID")).expect("a process ID")
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[tokio::test]
async fn started_process_has_pipes_and_its_own_group() {
    let dir = TempDir::new();
    let script = "read line\necho \"$line\"\necho err >&2\n";
    let mut process = launch(&script_spec(dir.path(), "pipes", script)).expect("launched");

    // The script waits for its input, so it is still running.
    let harness = pid(process.pid());
    assert_eq!(
        getpgid(Some(harness)).expect("its group"),
        harness,
        "the harness leads its own process group"
    );
    assert!(
        !process.started_at().is_empty(),
        "the start time is read for the record"
    );
    let mut stdin = process.take_stdin().expect("stdin");
    stdin.write_all(b"hello\n").await.expect("written");
    drop(stdin);
    let stdout = rest(process.take_stdout().expect("stdout")).await;
    let stderr = rest(process.take_stderr().expect("stderr")).await;
    assert_eq!(String::from_utf8_lossy(&stdout), "hello\n");
    assert_eq!(String::from_utf8_lossy(&stderr), "err\n");
    let exit = process.wait().await.expect("waited");
    assert_eq!(
        exit,
        ExitInfo {
            status: ExitStatus::Code(0),
            signalled_by_pandra: false,
        }
    );
}

#[tokio::test]
async fn signals_reach_the_group_and_exit_status_is_kept() {
    // Each script says `ready` once what it leaves in its group is started. The last one ignores
    // SIGTERM, and so does the background `sleep` it leaves, so only SIGKILL to the group ends
    // the output.
    let rows = [
        (
            "echo ready\nexec sleep 1000\n",
            &[StopSignal::Term][..],
            ExitStatus::Signal(15),
        ),
        ("echo ready\nexit 3\n", &[], ExitStatus::Code(3)),
        (
            "trap '' TERM\nsleep 1000 &\necho ready\nexec sleep 1000\n",
            &[StopSignal::Term, StopSignal::Kill],
            ExitStatus::Signal(9),
        ),
    ];
    for (script, signals, status) in rows {
        let dir = TempDir::new();
        let mut process = launch(&script_spec(dir.path(), "signal", script)).expect("launched");
        let mut stdout = reader(&mut process);
        assert_eq!(line(&mut stdout).await, "ready\n", "{script:?}");
        for signal in signals {
            process.signal(*signal);
        }
        let exit = process.wait().await.expect("waited");
        assert_eq!(
            exit,
            ExitInfo {
                status,
                signalled_by_pandra: !signals.is_empty(),
            },
            "{script:?}"
        );
        // Every holder of the pipe is gone, the background `sleep` included.
        assert_eq!(rest(stdout).await, b"", "{script:?}");
    }
}

/// Names what the helper below aims `stop_leftover` at: its own process or its own group.
const OWN_TARGET: &str = "PANDRA_TEST_OWN_TARGET";

#[tokio::test]
async fn stop_leftover_never_signals_itself_or_its_own_group() {
    let helper = std::env::current_exe().expect("the test binary");
    let helper_args = [
        "--exact",
        "launch::own_group_helper",
        "--ignored",
        "--nocapture",
    ];
    // A shell that leads the group and waits for the helper, as the script Pandra runs from
    // leads the group Pandra shares on the terminal.
    let shell = |target: &str| {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", "\"$@\" & wait $!", "sh"])
            .arg(&helper)
            .args(helper_args)
            .env(OWN_TARGET, target);
        command
    };
    let leader = |target: &str| {
        let mut command = std::process::Command::new(&helper);
        command.args(helper_args).env(OWN_TARGET, target);
        command
    };
    let rows = [
        ("its own process, which leads its group", leader("process")),
        (
            "its own process, in a group another leads",
            shell("process"),
        ),
        ("the leader of the group it is in", shell("group")),
    ];
    for (name, mut command) in rows {
        command
            .env(CHILD_ENV, "own_group")
            .stdout(std::process::Stdio::piped())
            // Any signals must reach only the helper and its shell, never the test runner.
            .process_group(0);
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()
            .expect("start the helper");
        let stdout = child.stdout.take().expect("stdout");
        let Ok(status) = tokio::time::timeout(LIMIT, child.wait()).await else {
            child.kill().await.expect("kill the helper");
            panic!("{name}: the helper did not exit within {LIMIT:?}");
        };
        let status = status.expect("wait for the helper");
        assert!(status.success(), "{name}: the helper survived: {status}");
        let output = rest(stdout).await;
        assert!(
            String::from_utf8_lossy(&output)
                .lines()
                .any(|line| line == "survived"),
            "{name}: the helper finished stop_leftover: {output:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "runs only as a child of the test that needs stop_leftover in its own process group"]
async fn own_group_helper() {
    if std::env::var(CHILD_ENV).as_deref() != Ok("own_group") {
        return;
    }
    let pid = match std::env::var(OWN_TARGET).as_deref() {
        Ok("process") => std::process::id(),
        Ok("group") => rustix::process::getpgrp()
            .as_raw_nonzero()
            .get()
            .unsigned_abs(),
        other => panic!("no target to aim at: {other:?}"),
    };
    pandra_backend::stop_leftover(
        pid,
        &pandra_backend::process_start_time(pid).expect("the target's start time"),
        Duration::from_millis(200),
    )
    .await;
    println!("survived");
}

#[tokio::test]
async fn stop_leftover_kills_group_members_that_outlive_the_leader() {
    let dir = TempDir::new();
    // The child announces readiness only after it ignores SIGTERM. The leader waits with the
    // `wait` builtin, which a trapped signal interrupts at once, so it exits well before the
    // grace ends; a foreground command would delay the trap until it finished.
    let script = "trap 'exit 0' TERM\n(trap '' TERM; echo ready; exec sleep 1000) &\nwait\n";
    let mut process = launch(&script_spec(dir.path(), "leftover", script)).expect("launched");
    // A timeout must not leave a process holding the pipe alive.
    let _cleanup = DropGuard::new(pid(process.pid()), |group| {
        let _ = kill_process_group(group, Signal::KILL);
    });
    let mut stdout = reader(&mut process);
    assert_eq!(line(&mut stdout).await, "ready\n");
    let pid = process.pid();
    let started_at = process.started_at().to_owned();

    // Reap the leader promptly so its zombie cannot keep a leader-only poll alive.
    let (stopped, exit) = tokio::time::timeout(LIMIT, async {
        tokio::join!(
            pandra_backend::stop_leftover(pid, &started_at, Duration::from_millis(200)),
            process.wait()
        )
    })
    .await
    .expect("the leader exits and stopping finishes in time");
    assert_eq!(stopped, Leftover::Stopped);
    assert_eq!(exit.expect("waited").status, ExitStatus::Code(0));
    assert_eq!(rest(stdout).await, b"");
}

#[tokio::test]
async fn a_leftover_outside_its_own_group_is_stopped_by_pid() {
    // Both run in the test's process group, as a harness on the terminal runs in Pandra's.
    let spawn = || {
        tokio::process::Command::new("/bin/sleep")
            .arg("1000")
            .kill_on_drop(true)
            .spawn()
            .expect("start sleep")
    };
    let mut leftover = spawn();
    let mut bystander = spawn();
    let pid = leftover.id().expect("running");
    let started_at = pandra_backend::process_start_time(pid).expect("its start time");

    let (stopped, exit) = tokio::time::timeout(LIMIT, async {
        tokio::join!(
            pandra_backend::stop_leftover(pid, &started_at, Duration::from_millis(200)),
            leftover.wait()
        )
    })
    .await
    .expect("the leftover ends and stopping finishes in time");
    assert_eq!(stopped, Leftover::Stopped);
    assert_eq!(
        exit.expect("waited").signal(),
        Some(15),
        "stopped by SIGTERM"
    );
    assert!(
        bystander.try_wait().expect("looked at").is_none(),
        "the rest of its group is left alone"
    );
    bystander.kill().await.expect("kill the bystander");
}

#[tokio::test]
async fn a_process_with_another_start_time_is_left_alone() {
    let mut sleep = tokio::process::Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .expect("start sleep");
    let pid = sleep.id().expect("running");

    let stopped = pandra_backend::stop_leftover(pid, "0", Duration::from_millis(200)).await;

    assert_eq!(stopped, Leftover::Absent);
    assert!(
        sleep.try_wait().expect("looked at").is_none(),
        "a process whose start time differs is left alone"
    );
    sleep.kill().await.expect("kill the sleep");
}

#[tokio::test]
async fn capture_is_bounded() {
    const MAX_OUTPUT: usize = 64 * 1024;
    let dir = TempDir::new();
    let spec = |script: String, timeout| CaptureSpec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        env: script_env(dir.path()),
        dir: None,
        timeout,
        max_output: MAX_OUTPUT,
    };

    let printed = capture(&spec(
        "printf start; head -c 1048576 /dev/zero".to_owned(),
        LIMIT,
    ))
    .await
    .expect("captured");
    let mut first = b"start".to_vec();
    first.resize(MAX_OUTPUT, 0);
    assert_eq!(
        printed,
        Captured {
            status: ExitStatus::Code(0),
            stdout: first,
            overflowed: true,
        }
    );

    // The program, and what it leaves in its group, sleep with an argument no other process has.
    let limit = Duration::from_millis(100);
    let sleeping = format!("sleep 1000.{}", std::process::id());
    let hang = format!("{sleeping} &\nexec {sleeping}");
    let error = tokio::time::timeout(LIMIT, capture(&spec(hang, limit)))
        .await
        .expect("the program is killed, not waited for")
        .expect_err("timed out");
    assert!(
        matches!(error, BackendError::Timeout { limit: found } if found == limit),
        "{error:?}"
    );
    eventually("the program's group is gone", || !runs(&sleeping)).await;

    // A capture whose caller stops waiting once the program runs: neither the program nor the
    // member it left in its group stays.
    let sleeping = format!("sleep 1001.{}", std::process::id());
    let hang = spec(format!("{sleeping} &\nexec {sleeping}"), LIMIT);
    let mut capturing = Box::pin(capture(&hang));
    tokio::select! {
        ended = &mut capturing => panic!("the program ended: {ended:?}"),
        () = eventually("the program runs", || runs(&sleeping)) => {}
    }
    drop(capturing);
    eventually("the cancelled program's group is gone", || !runs(&sleeping)).await;

    // A bounded capture stops a program, with its group, at the first byte past the limit, and
    // keeps one that prints exactly the limit.
    let sleeping = format!("sleep 1002.{}", std::process::id());
    let flood = format!(
        "{sleeping} &\nhead -c {} /dev/zero\nexec {sleeping}",
        MAX_OUTPUT + 1
    );
    let stopped = capture_bounded(&spec(flood, LIMIT))
        .await
        .expect("stopped before the time limit");
    assert_eq!(
        stopped,
        Captured {
            status: ExitStatus::Signal(9),
            stdout: vec![0; MAX_OUTPUT],
            overflowed: true,
        }
    );
    eventually("the stopped program's group is gone", || !runs(&sleeping)).await;
    // One that prints past the limit and exits before the signal reaches it still overflowed.
    let quick = format!("head -c {} /dev/zero", MAX_OUTPUT + 1);
    let quick = capture_bounded(&spec(quick, LIMIT))
        .await
        .expect("captured");
    assert!(quick.overflowed, "{quick:?}");
    let exact = format!("head -c {MAX_OUTPUT} /dev/zero");
    let exact = capture_bounded(&spec(exact, LIMIT))
        .await
        .expect("captured");
    assert_eq!(
        exact,
        Captured {
            status: ExitStatus::Code(0),
            stdout: vec![0; MAX_OUTPUT],
            overflowed: false,
        }
    );
}

#[tokio::test]
async fn environment_and_cwd_are_exact() {
    let dir = TempDir::new();
    let work = dir.path().join("work");
    fs::create_dir(&work).expect("create the workspace");
    let run = |name: &str, program: &str, args: &[&str], env: Vec<(OsString, OsString)>| {
        let description = description(
            args.iter().map(|arg| LaunchArg::Text(arg.into())).collect(),
            Vec::new(),
        );
        let locations = FileLocations {
            workspace: work.clone(),
            ..locations(dir.path(), name)
        };
        let spec = process_spec(
            Path::new(program),
            &description,
            &locations,
            env,
            StdioMode::Pipes,
        )
        .expect("a process spec");
        run_to_end(spec)
    };

    let env: Vec<(OsString, OsString)> = vec![
        ("A".into(), "1".into()),
        ("SPACED".into(), "two words".into()),
        ("BYTES".into(), OsString::from_vec(vec![0xff, b'x'])),
    ];
    let (printed, exit) = run("env", "/usr/bin/env", &[], env.clone()).await;
    assert_eq!(exit.status, ExitStatus::Code(0));
    let mut printed: Vec<&[u8]> = printed.split(|&byte| byte == b'\n').collect();
    assert_eq!(printed.pop(), Some(&b""[..]), "every line ends");
    printed.sort_unstable();
    let mut expected: Vec<Vec<u8>> = env
        .iter()
        .map(|(name, value)| [name.as_bytes(), b"=", value.as_bytes()].concat())
        .collect();
    expected.sort_unstable();
    assert_eq!(printed, expected, "exactly the spec's environment");

    let (printed, exit) = run("pwd", "/bin/pwd", &["-P"], Vec::new()).await;
    assert_eq!(exit.status, ExitStatus::Code(0));
    let mut expected = fs::canonicalize(&work)
        .expect("the workspace")
        .into_os_string()
        .into_vec();
    expected.push(b'\n');
    assert_eq!(printed, expected, "the spec's working directory");
}

#[tokio::test]
async fn launch_files_are_private() {
    let dir = TempDir::new();
    let script = dir.path().join("cat.sh");
    fs::write(&script, "cat \"$1\"\n").expect("write the script");
    let contents = b"{\"apiKeyHelper\":\"helper\"}";
    let settings = |path: &str| LaunchFile {
        path: path.to_owned(),
        contents: contents.to_vec(),
        mode: 0o600,
    };
    let launch_description = description(
        vec![
            LaunchArg::Text(script.clone().into()),
            LaunchArg::Path(RoleRef {
                role: FileRole::Run,
                path: "settings.json".to_owned(),
            }),
        ],
        vec![settings("settings.json")],
    );
    let spec_in = |locations: &FileLocations| {
        process_spec(
            Path::new("/bin/sh"),
            &launch_description,
            locations,
            script_env(dir.path()),
            StdioMode::Pipes,
        )
        .expect("a process spec")
    };

    // The file is in place, by the path its argument names, before the harness starts.
    let private = locations(dir.path(), "private");
    let (printed, _) = run_to_end(spec_in(&private)).await;
    assert_eq!(printed, contents);
    assert_eq!(mode(&private.run), 0o700, "the run's directory");
    assert_eq!(mode(&private.run.join("settings.json")), 0o600, "its file");

    // A link planted where the run's directory goes is neither followed nor replaced.
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("create the link's target");
    let planted = locations(dir.path(), "planted");
    symlink(&elsewhere, &planted.run).expect("plant a link");
    let error = launch(&spec_in(&planted)).expect_err("refused");
    assert!(
        matches!(error, BackendError::LaunchFile { .. }),
        "{error:?}"
    );
    assert!(
        fs::read_dir(&elsewhere).expect("list").next().is_none(),
        "nothing was written through the link"
    );

    // A file that would leave the run's directory is refused before anything is written.
    let escaping = LaunchDescription {
        files: vec![settings("../settings.json")],
        ..launch_description.clone()
    };
    let error = process_spec(
        Path::new("/bin/sh"),
        &escaping,
        &locations(dir.path(), "escaping"),
        Vec::new(),
        StdioMode::Pipes,
    )
    .expect_err("refused");
    assert!(
        matches!(error, BackendError::UnresolvedPath { .. }),
        "{error:?}"
    );
}

/// A spec marked written starts on the launch's directory and files as an earlier launch of the
/// same description left them, where an unmarked one is refused for the directory in place.
#[tokio::test]
async fn a_spec_marked_written_starts_on_the_files_in_place() {
    let dir = TempDir::new();
    let script = dir.path().join("cat.sh");
    fs::write(&script, "cat \"$1\"\n").expect("write the script");
    let spec = |contents: &[u8]| {
        let launch_description = description(
            vec![
                LaunchArg::Text(script.clone().into()),
                LaunchArg::Path(RoleRef {
                    role: FileRole::Run,
                    path: "settings.json".to_owned(),
                }),
            ],
            vec![LaunchFile {
                path: "settings.json".to_owned(),
                contents: contents.to_vec(),
                mode: 0o600,
            }],
        );
        process_spec(
            Path::new("/bin/sh"),
            &launch_description,
            &locations(dir.path(), "shared"),
            script_env(dir.path()),
            StdioMode::Pipes,
        )
        .expect("a process spec")
    };
    let (first, _) = run_to_end(spec(b"first")).await;
    assert_eq!(first, b"first");

    let error = launch(&spec(b"second")).expect_err("the directory is in place");
    assert!(
        matches!(error, BackendError::LaunchFile { .. }),
        "{error:?}"
    );
    let mut marked = spec(b"second");
    marked.mark_written();
    let (output, exit) = run_to_end(marked).await;
    assert_eq!(output, b"first", "the file the first launch wrote");
    assert_eq!(exit.status, ExitStatus::Code(0));
}

/// A capture until an answer of `script`, run by bash with `DIR` set to `dir`, whose answer is the
/// line `ok`, with one line of input.
fn until_spec(dir: &Path, script: &str, timeout: Duration, max_output: usize) -> CaptureSpec {
    CaptureSpec {
        program: "/bin/bash".into(),
        args: vec!["-c".into(), script.into()],
        env: script_env(dir),
        dir: None,
        timeout,
        max_output,
    }
}

/// Whether the process `pid`, read from the file a script wrote, is gone: reaped, not a zombie.
fn reaped(pid_file: &Path) -> bool {
    let pid: i32 = fs::read_to_string(pid_file)
        .expect("the script's PID")
        .trim()
        .parse()
        .expect("a PID");
    let pid = Pid::from_raw(pid).expect("a positive PID");
    matches!(test_kill_process(pid), Err(rustix::io::Errno::SRCH))
}

#[tokio::test]
async fn a_capture_until_an_answer() {
    struct Row {
        name: &'static str,
        script: &'static str,
        timeout: Duration,
        max_output: usize,
        expected: Until,
    }
    let rows = [
        Row {
            name: "answers",
            script: "read a; echo ok; sleep 60",
            timeout: LIMIT,
            max_output: 1024,
            expected: Until::Answered(b"ok".to_vec()),
        },
        Row {
            name: "deadline",
            script: "read a; sleep 60",
            timeout: Duration::from_millis(200),
            max_output: 1024,
            expected: Until::TimedOut,
        },
        Row {
            name: "flood",
            script: "yes",
            timeout: LIMIT,
            max_output: 1024,
            expected: Until::Overflowed,
        },
        Row {
            name: "ends",
            script: "echo no; exit 3",
            timeout: LIMIT,
            max_output: 1024,
            expected: Until::Ended {
                status: ExitStatus::Code(3),
            },
        },
        // `read -t` waits out its timeout on an open input, while a closed one ends it at once and
        // the script exits 9. The wait is measured, since macOS's bash 3.2 returns 1 both on a
        // timeout and at the end of the input, and `SECONDS` counts whole seconds only.
        Row {
            name: "input_kept_open",
            script: "read a; t=$SECONDS; read -t 2 b; [ $((SECONDS - t)) -ge 1 ] || exit 9; echo ok; sleep 60",
            timeout: LIMIT,
            max_output: 1024,
            expected: Until::Answered(b"ok".to_vec()),
        },
    ];
    let dir = TempDir::new();
    for row in rows {
        let spec = until_spec(dir.path(), row.script, row.timeout, row.max_output);
        let found = tokio::time::timeout(
            LIMIT,
            capture_until(&spec, b"x\n", |line| line == b"ok", &CancelToken::new()),
        )
        .await
        .unwrap_or_else(|_| panic!("{}: the capture ends", row.name))
        .unwrap_or_else(|error| panic!("{}: {error:?}", row.name));
        assert_eq!(found, row.expected, "{}", row.name);
    }
}

#[tokio::test]
async fn a_capture_reaps_its_leader_at_its_end() {
    let dir = TempDir::new();
    let pid_file = dir.path().join("pid");
    let record = r#"echo $$ > "$DIR/pid.tmp" && mv "$DIR/pid.tmp" "$DIR/pid"; read a; "#;

    // Answered: the script recorded its PID before it printed the answer.
    let spec = until_spec(
        dir.path(),
        &format!("{record}echo ok; sleep 60"),
        LIMIT,
        1024,
    );
    let found = capture_until(&spec, b"x\n", |line| line == b"ok", &CancelToken::new())
        .await
        .expect("captured");
    assert_eq!(found, Until::Answered(b"ok".to_vec()));
    assert!(reaped(&pid_file), "the answered capture's leader is reaped");
    fs::remove_file(&pid_file).expect("remove the PID file");

    // Cancelled once the script runs, which a thread of the test sees by its PID file.
    let spec = until_spec(dir.path(), &format!("{record}sleep 60 & wait"), LIMIT, 1024);
    let cancel = CancelToken::new();
    let watcher = {
        let cancel = cancel.clone();
        let pid_file = pid_file.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !pid_file.exists() {
                assert!(std::time::Instant::now() < deadline, "the script runs");
                std::thread::sleep(Duration::from_millis(5));
            }
            cancel.cancel();
        })
    };
    let found = capture_until(&spec, b"x\n", |line| line == b"ok", &cancel)
        .await
        .expect("captured");
    watcher.join().expect("the watcher saw the script");
    assert_eq!(found, Until::Cancelled);
    assert!(
        reaped(&pid_file),
        "the cancelled capture's leader is reaped"
    );
}

// A program that left its own session holds the output's pipe past the capture, and reads what
// the capture left in it through `/proc`, which only Linux has.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_capture_reads_no_further_than_one_byte_past_its_bound() {
    let dir = TempDir::new();
    let left = dir.path().join("left");
    // Writes 2 KiB at once, then counts what is still in the pipe once the test says the capture
    // returned.
    let script = r#"setsid sh -c 'exec 3</proc/self/fd/1; head -c 2048 /dev/zero; i=0; while [ ! -e "$DIR/go" ] && [ $i -lt 200 ]; do sleep 0.05; i=$((i+1)); done; exec 1>&-; n=$(cat <&3 | wc -c); echo $n > "$DIR/left.tmp"; mv "$DIR/left.tmp" "$DIR/left"' & sleep 60"#;
    let spec = until_spec(dir.path(), script, LIMIT, 1024);

    let found = capture_until(&spec, b"", |_| false, &CancelToken::new())
        .await
        .expect("captured");
    fs::write(dir.path().join("go"), "").expect("tell the program");

    assert_eq!(found, Until::Overflowed);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !left.exists() {
        assert!(std::time::Instant::now() < deadline, "the program counts");
        std::thread::sleep(Duration::from_millis(10));
    }
    // 2048 written, 1025 read: the bound and the one byte that shows it was passed.
    assert_eq!(fs::read_to_string(&left).expect("the count").trim(), "1023");
}

#[tokio::test]
async fn a_capture_hands_each_line_over_once() {
    let dir = TempDir::new();
    let script = r#"printf '{"n":1}\n{"n"'; sleep 0.05; printf ':2}\n{"id":'; sleep 0.05; printf '2}\n'; sleep 60"#;
    let spec = until_spec(dir.path(), script, LIMIT, 1024);
    let mut lines = Vec::new();
    let found = capture_until(
        &spec,
        b"",
        |line| {
            lines.push(String::from_utf8_lossy(line).into_owned());
            line == br#"{"id":2}"#
        },
        &CancelToken::new(),
    )
    .await
    .expect("captured");
    assert_eq!(found, Until::Answered(br#"{"id":2}"#.to_vec()));
    assert_eq!(lines, [r#"{"n":1}"#, r#"{"n":2}"#, r#"{"id":2}"#]);
}
