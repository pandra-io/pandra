use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pandra_fs::{CancelToken, EnvVars};
use pandra_test_support::TempDir;

use super::{OSC52_LIMIT, copy_with_program, encoded_len, osc52};

/// The program the console runs first on this platform.
#[cfg(target_os = "macos")]
const PROGRAM: &str = "pbcopy";
#[cfg(not(target_os = "macos"))]
const PROGRAM: &str = "xclip";

/// Writes the shell script `body` as the program `name` in `dir`.
fn program(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the program");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    path
}

/// An environment whose `PATH` is `dir` and the system's own, with `vars` beside it.
fn env(dir: &Path, vars: &[(&str, &str)]) -> EnvVars {
    let path = format!("{}:/usr/bin:/bin", dir.display());
    EnvVars::from_vars(
        std::iter::once(("PATH".into(), path.into())).chain(
            vars.iter()
                .map(|(name, value)| ((*name).into(), (*value).into())),
        ),
    )
}

/// Copies `text` with the programs on `env`'s `PATH`, as a job does on its own runtime.
fn copy(text: &str, env: &EnvVars) -> bool {
    crate::testing::block_on(copy_with_program(text, env, &CancelToken::new()))
}

/// Waits until the process `pid` no longer runs, and fails when it still runs after ten seconds.
///
/// A process its group's kill reached can still be listed until the system schedules it to end,
/// which a loaded machine delays; the program's own child, `sleep 60`, ends far later on its own.
fn assert_ends(what: &str, pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "{what} {} still runs",
            pid.trim()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Whether the process `pid` still runs: `ps` lists it, and not as a zombie.
fn alive(pid: &str) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid.trim()])
        .output()
        .expect("run ps");
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
}

#[test]
fn copy_runs_the_first_program_found() {
    let temp = TempDir::new();
    let dir = temp.path();
    program(dir, PROGRAM, &format!("cat > '{}/taken'", dir.display()));
    // A program the platform tries later, which must not run.
    program(dir, "xsel", &format!("cat > '{}/later'", dir.display()));

    assert!(copy("4b1d0e9a2c7f", &env(dir, &[])));
    assert_eq!(
        fs::read_to_string(dir.join("taken")).expect("read"),
        "4b1d0e9a2c7f"
    );
    assert!(!dir.join("later").exists());
}

#[test]
fn a_program_that_never_reads_is_stopped_by_the_deadline() {
    let temp = TempDir::new();
    let dir = temp.path();
    // It and a child of its own outlive any deadline unless their group is stopped.
    program(
        dir,
        PROGRAM,
        &format!(
            "echo $$ > '{0}/pid'\nsleep 60 &\necho $! > '{0}/child'\nwait",
            dir.display()
        ),
    );

    let started = Instant::now();
    assert!(!copy(&"x".repeat(1 << 20), &env(dir, &[])));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    for file in ["pid", "child"] {
        let pid = fs::read_to_string(dir.join(file)).expect("the program wrote its PIDs");
        assert_ends(file, &pid);
    }
}

#[test]
fn the_limit_counts_the_base64_payload() {
    assert_eq!(OSC52_LIMIT, 74_994);
    assert_eq!(encoded_len(&"x".repeat(56_244)), 74_992);
    assert_eq!(encoded_len(&"x".repeat(56_245)), 74_996);
    assert!(osc52(&"x".repeat(56_244)).is_some());
    assert!(osc52(&"x".repeat(56_245)).is_none());
    assert_eq!(osc52("hi").as_deref(), Some("\u{1b}]52;c;aGk=\u{7}"));
}

#[test]
fn a_program_that_fails_falls_back() {
    let temp = TempDir::new();
    let dir = temp.path();
    program(dir, PROGRAM, "cat > /dev/null\nexit 1");
    assert!(!copy("4b1d0e9a2c7f", &env(dir, &[])));
}

#[test]
fn a_program_gets_the_display() {
    let temp = TempDir::new();
    let dir = temp.path();
    program(
        dir,
        PROGRAM,
        &format!("cat > /dev/null\nenv > '{}/env'", dir.display()),
    );
    let vars = [
        ("DISPLAY", ":9"),
        ("XAUTHORITY", "/home/me/.Xauthority"),
        ("HOME", "/home/me"),
        ("ANTHROPIC_API_KEY", "a-key-the-program-must-not-get"),
    ];
    assert!(copy("4b1d0e9a2c7f", &env(dir, &vars)));
    let written = fs::read_to_string(dir.join("env")).expect("read");
    let mut names: Vec<&str> = written
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name)
        // What the shell sets itself.
        .filter(|name| !["PWD", "SHLVL", "_", "OLDPWD"].contains(name))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["DISPLAY", "HOME", "PATH", "XAUTHORITY"]);
    assert!(written.contains("DISPLAY=:9\n"), "{written}");
}

#[test]
fn a_program_takes_more_than_osc_52_can() {
    let temp = TempDir::new();
    let dir = temp.path();
    program(dir, PROGRAM, &format!("cat > '{}/taken'", dir.display()));
    let text = "x".repeat(100_000);
    assert!(osc52(&text).is_none());
    assert!(copy(&text, &env(dir, &[])));
    assert_eq!(
        fs::metadata(dir.join("taken")).expect("taken").len(),
        100_000
    );
}

#[test]
fn a_server_the_program_leaves_keeps_the_clipboard() {
    let temp = TempDir::new();
    let dir = temp.path();
    // As `xclip` and `wl-copy` do: it takes the text, leaves a process that serves the clipboard
    // with what it inherited, and ends.
    program(
        dir,
        PROGRAM,
        &format!(
            "cat > /dev/null\nsleep 30 &\necho $! > '{}/server'",
            dir.display()
        ),
    );

    let started = Instant::now();
    assert!(copy("4b1d0e9a2c7f", &env(dir, &[])));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    let server =
        fs::read_to_string(dir.join("server")).expect("the program wrote its server's PID");
    assert!(alive(&server), "the server was stopped");
    let _ = std::process::Command::new("kill")
        .arg(server.trim())
        .status();
}

#[test]
fn a_program_that_takes_part_of_the_text_falls_back() {
    let temp = TempDir::new();
    let dir = temp.path();
    // It closes its input before the end of a text larger than the pipe holds, and succeeds.
    program(dir, PROGRAM, "exec 0<&-\nexit 0");
    assert!(!copy(&"x".repeat(1 << 20), &env(dir, &[])));
}

#[test]
fn a_program_that_reads_and_never_ends_is_stopped_by_the_deadline() {
    let temp = TempDir::new();
    let dir = temp.path();
    // It takes the whole text, then neither ends nor lets its child end.
    program(
        dir,
        PROGRAM,
        &format!(
            "cat > /dev/null\necho $$ > '{0}/pid'\nsleep 60 &\necho $! > '{0}/child'\nwait",
            dir.display()
        ),
    );

    let started = Instant::now();
    assert!(!copy("4b1d0e9a2c7f", &env(dir, &[])));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    for file in ["pid", "child"] {
        let pid = fs::read_to_string(dir.join(file)).expect("the program wrote its PIDs");
        assert_ends(file, &pid);
    }
}
