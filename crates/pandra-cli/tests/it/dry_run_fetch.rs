//! A dry run's fetch end to end, against a Git server on this machine: the step that runs an
//! offline refusal online, replayed as printed, and a fetch stopped by a signal, which leaves no
//! `git` child, lock, or temporary checkout behind.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use pandra_fs::remove_tree;
use pandra_test_support::{
    GitFixture, HttpResponse, Scenario, TempDir, TlsServer, UploadPack, link_git,
};
use rustix::process::{Pid, Signal};
use serde_json::{Value, json};

use crate::common::{Sandbox, json, text};
use crate::runs::{PATIENCE, RunFixture, signal};
use crate::sources::{Remote, SKILL, sandbox_bin};

/// A run fixture whose project has the remote's `tdd` skill locked, and the environment that runs
/// `pandra` with the fake harness and the host's `git` alone on `PATH`.
fn locked_skill(remote: &Remote) -> (RunFixture, Vec<(&'static str, String)>) {
    let fixture = RunFixture::new(&Scenario::answer("Done."));
    let definition = fs::read_to_string(fixture.project.join("pandra.toml")).expect("read");
    fs::write(
        fixture.project.join("pandra.toml"),
        format!(
            "{definition}\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            remote.repository()
        ),
    )
    .expect("add a skill by hand");
    let bin = sandbox_bin(&fixture);
    link_git(Path::new(&bin));
    let env = remote.env(&bin);
    let locked = fixture.pandra_with(["lock"], &pairs(&env));
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    (fixture, env)
}

fn pairs<'a>(env: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
    env.iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect()
}

/// Leaves out what a fetch keeps, the data directory and the caches, so that a build fetches.
fn forget_fetched(sandbox: &Sandbox) {
    for dir in ["data", "cache"] {
        let path = sandbox.root.path().join(dir);
        remove_tree(&path).expect("empty a user directory");
        fs::create_dir(&path).expect("empty a user directory");
    }
}

/// The command `stderr` says runs the failed one online.
fn online_step(stderr: &str) -> &str {
    let mut lines = stderr.lines();
    lines
        .find(|line| line.trim().starts_with("To run the command online"))
        .unwrap_or_else(|| panic!("no online step: {stderr}"));
    lines.next().expect("the step's command").trim()
}

/// Runs `step`, a command a step printed, as `/bin/sh` reads it in `dir`, with the sandbox's
/// user directories and `env`, whose `PATH` directory gets `pandra` and `env` beside its programs.
fn replay(sandbox: &Sandbox, dir: &Path, step: &str, env: &[(&str, &str)]) -> Output {
    let path = env
        .iter()
        .find(|(name, _)| *name == "PATH")
        .map(|(_, path)| PathBuf::from(path))
        .expect("PATH");
    for (program, target) in [
        ("pandra", Path::new(env!("CARGO_BIN_EXE_pandra"))),
        ("env", Path::new("/usr/bin/env")),
    ] {
        if !path.join(program).exists() {
            std::os::unix::fs::symlink(target, path.join(program)).expect("link a program");
        }
    }
    sandbox
        .program("/bin/sh", dir, ["-c", step], env)
        .output()
        .expect("run the step")
}

/// A command refused offline, its `PANDRA_OFFLINE`, and the online step it prints.
type OfflineRow<'a> = (&'a [&'a str], &'a str, &'a str);

#[test]
fn a_dry_run_fetches_a_locked_skill_and_steps_online_when_offline() {
    let remote = Remote::new();
    let (fixture, env) = locked_skill(&remote);
    let env = pairs(&env);
    forget_fetched(&fixture.sandbox);
    let plan = ["run", ".", "--dry-run", "--headless", "--prompt", "x"];

    let fetched = fixture.pandra_with(plan, &env);
    let seen = remote.server.requests().len();
    let again = fixture.pandra_with(plan, &env);

    assert_eq!(fetched.status.code(), Some(0), "{}", text(&fetched.stderr));
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    assert_eq!(
        remote.server.requests().len(),
        seen,
        "the second dry run fetched"
    );
    let rows: [OfflineRow<'_>; 5] = [
        (
            &[
                "-q",
                "--offline",
                "run",
                ".",
                "--dry-run",
                "--headless",
                "--prompt",
                "--offline",
            ],
            "0",
            "pandra -q run . --dry-run --headless --prompt --offline",
        ),
        (
            &[
                "run",
                ".",
                "--dry-run",
                "--headless",
                "--prompt=hi",
                "--offline",
                "--",
                "--offline",
            ],
            "0",
            "pandra run . --dry-run --headless --prompt=hi -- --offline",
        ),
        (
            &[
                "run",
                ".",
                "--dry-run",
                "--headless",
                "--offline",
                "--prompt",
                "first\nsecond",
            ],
            "0",
            "pandra run . --dry-run --headless --prompt ...",
        ),
        (
            &[
                "run",
                ".",
                "--dry-run",
                "--headless",
                "--offline",
                "--prompt=first\nsecond",
            ],
            "0",
            "pandra run . --dry-run --headless --prompt=...",
        ),
        (
            &plan,
            "1",
            "env PANDRA_OFFLINE=0 pandra run . --dry-run --headless --prompt x",
        ),
    ];
    let source = format!("{}//skills/tdd", remote.repository());
    for (offline, variable, printed) in rows {
        forget_fetched(&fixture.sandbox);
        let mut with_variable = env.clone();
        with_variable.push(("PANDRA_OFFLINE", variable));
        let refused = fixture.pandra_with(offline, &with_variable);
        let stderr = text(&refused.stderr);
        assert_eq!(refused.status.code(), Some(1), "{offline:?}: {stderr}");
        assert!(
            stderr.contains(&format!(
                "{source} needs fetching, and --offline forbids it"
            )),
            "{offline:?}: {stderr}"
        );
        let step = online_step(&stderr);
        assert_eq!(step, printed, "{offline:?}");
        // As the user pastes it, in the shell that ran the refused command.
        let ran = replay(&fixture.sandbox, &fixture.project, step, &with_variable);
        assert_eq!(
            ran.status.code(),
            Some(0),
            "{printed}: {}",
            text(&ran.stderr)
        );
    }
}

/// A value the step cannot show stays the value of its option, and the step asks the user to
/// write it again.
#[test]
fn an_offline_step_keeps_the_option_of_a_value_it_cannot_show() {
    let remote = Remote::new();
    let (fixture, env) = locked_skill(&remote);
    let env = pairs(&env);
    let root = fixture.sandbox.root.path();
    // A configuration file in a directory whose name a shown step escapes, and on Linux one whose
    // name is not UTF-8, since APFS and other macOS file systems refuse such names.
    let mut dirs = vec![OsStr::new("conf\nig")];
    if cfg!(target_os = "linux") {
        dirs.push(OsStr::from_bytes(b"conf\xffig"));
    }
    let configs = dirs.into_iter().map(|dir| {
        let dir = root.join(dir);
        fs::create_dir(&dir).expect("create the configuration's directory");
        fs::write(dir.join("config.toml"), "").expect("write the configuration");
        dir.join("config.toml").into_os_string()
    });
    let words = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    let config_run = |config: OsString| {
        let mut args = vec![OsString::from("--config-file"), config];
        args.extend(words(&[
            "--offline",
            "run",
            ".",
            "--dry-run",
            "--json",
            "--prompt",
            "x",
        ]));
        args
    };
    let run_step = "pandra --config-file ... run . --dry-run --json --prompt x";
    // The command, its online step, and the error code of the step run as printed.
    let rows: Vec<(Vec<OsString>, &str, Value)> = configs
        .map(|config| {
            (
                config_run(config),
                run_step,
                json!("configuration_not_found"),
            )
        })
        .chain([(
            words(&["--offline", "build", "--json", "-oout\nput.pandra"]),
            "pandra build --json -o...",
            Value::Null,
        )])
        .collect();
    for (args, printed, replayed) in rows {
        forget_fetched(&fixture.sandbox);

        let refused = fixture.pandra_with(&args, &env);

        assert_eq!(
            refused.status.code(),
            Some(1),
            "{printed}: {}",
            text(&refused.stderr)
        );
        let error = &json(&refused)["error"];
        let step = error["remediation"]
            .as_array()
            .and_then(|steps| steps.last())
            .unwrap_or_else(|| panic!("{error}"));
        assert_eq!(step["command"], printed);
        assert_eq!(step["needs_user"], true, "{printed}");
        // As printed, the step is the same command, with the value for the user to write again.
        let ran = replay(&fixture.sandbox, &fixture.project, printed, &env);
        assert_eq!(json(&ran)["error"]["code"], replayed, "{printed}");
    }
}

#[test]
fn an_offline_dry_run_of_a_path_member_steps_online() {
    let remote = Remote::new();
    let (fixture, env) = locked_skill(&remote);
    let env = pairs(&env);
    let root = fixture.sandbox.root.path();
    fs::write(
        root.join("pandra-guild.toml"),
        "[members.notes]\npath = \"reviewer\"\n",
    )
    .expect("write the guild file");
    forget_fetched(&fixture.sandbox);
    let member = ["guild", "run", "notes", "--dry-run"];
    let tail = ["--headless", "--prompt", "x", "--", "--offline"];

    let refused =
        fixture
            .sandbox
            .pandra(root, member.iter().chain(&["--offline"]).chain(&tail), &env);
    let stderr = text(&refused.stderr);

    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    let source = format!("{}//skills/tdd", remote.repository());
    assert!(
        stderr.contains(&format!(
            "{source} needs fetching, and --offline forbids it"
        )),
        "{stderr}"
    );
    assert_eq!(
        online_step(&stderr),
        "pandra guild run notes --dry-run --headless --prompt x -- --offline"
    );
    let ran = replay(&fixture.sandbox, root, online_step(&stderr), &env);
    assert_eq!(ran.status.code(), Some(0), "{}", text(&ran.stderr));
}

/// Two repositories over TLS, `skills` with `skills/tdd` tagged `v1`, and an empty `agents`;
/// once `stall` is set, the server answers a request for `skills` with a body that never ends,
/// and says so on `seen`.
struct Stalling {
    _dir: TempDir,
    agents: GitFixture,
    server: TlsServer,
    stall: Arc<AtomicBool>,
    seen: mpsc::Receiver<()>,
    /// What ends each stalled body when dropped.
    releases: Arc<Mutex<Vec<mpsc::Sender<()>>>>,
}

impl Stalling {
    fn new() -> Self {
        let dir = TempDir::new();
        let skills = GitFixture::init(&dir.path().join("skills"));
        skills.write("skills/tdd/SKILL.md", SKILL.as_bytes());
        skills.commit_all("v1");
        skills.git(&["tag", "v1"]);
        let agents = GitFixture::init(&dir.path().join("agents"));
        let stall = Arc::new(AtomicBool::new(false));
        let (asked, seen) = mpsc::channel();
        let releases: Arc<Mutex<Vec<mpsc::Sender<()>>>> = Arc::default();
        let git = UploadPack::new(dir.path()).smart_http();
        let server = {
            let (stall, asked) = (Arc::clone(&stall), Mutex::new(asked));
            let releases = Arc::clone(&releases);
            TlsServer::start(move |request| {
                if stall.load(Ordering::SeqCst) && request.path.starts_with("/skills") {
                    let (release, wait) = mpsc::channel();
                    releases.lock().expect("not poisoned").push(release);
                    let _ = asked.lock().expect("not poisoned").send(());
                    return HttpResponse::stalled(Vec::new(), wait);
                }
                git(request)
            })
        };
        Self {
            _dir: dir,
            agents,
            server,
            stall,
            seen,
            releases,
        }
    }
}

/// The command lines of the processes that name one of `names`, read from `ps`.
fn processes_naming(names: &[&str]) -> Vec<String> {
    let processes = Command::new("ps")
        .args(["-eo", "args="])
        .output()
        .expect("run ps");
    text(&processes.stdout)
        .lines()
        .filter(|line| names.iter().any(|name| line.contains(name)))
        .map(str::to_owned)
        .collect()
}

/// Whether each Git cache's lock file of the sandbox at `root` can be taken now.
fn git_locks(root: &Path) -> Vec<bool> {
    fs::read_dir(root.join("data/pandra/locks"))
        .expect("the lock directory")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| path.to_string_lossy().contains("/git-"))
        .map(|lock| {
            let taken = pandra_fs::try_lock_existing(&lock).expect("try the lock");
            matches!(taken, Some(Some(_)))
        })
        .collect()
}

/// A signal stops a dry run's fetch through its token: the `git` children are reaped, the Git
/// pull's temporary checkout and the fetch's lock are released, and the command prints nothing.
#[test]
fn a_dry_run_stopped_by_a_signal_leaves_no_fetch_behind() {
    let fixture = RunFixture::new(&Scenario::answer("Done."));
    let Stalling {
        _dir,
        agents,
        server,
        stall,
        seen: request_seen,
        releases,
    } = Stalling::new();
    let bin = sandbox_bin(&fixture);
    link_git(Path::new(&bin));
    let ca = server.ca_file().to_string_lossy().into_owned();
    let env = [
        ("PATH", bin.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_SSL_CAINFO", ca.as_str()),
        ("SSL_CERT_FILE", ca.as_str()),
    ];
    // The base `reviewer` in `agents`, whose own skill comes from `skills`.
    agents.write(
        "reviewer/pandra.toml",
        format!(
            "name = \"reviewer\"\n\n[skills.tdd]\ngit = \"{}\"\npath = \"skills/tdd\"\ntag = \"v1\"\n",
            server.url("/skills")
        )
        .as_bytes(),
    );
    let base = agents.path().join("reviewer");
    let locked = fixture.sandbox.pandra(&base, ["lock"], &env);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    agents.commit_all("v1");
    agents.git(&["tag", "v1"]);
    let definition = fs::read_to_string(fixture.project.join("pandra.toml")).expect("read");
    fs::write(
        fixture.project.join("pandra.toml"),
        format!(
            "{definition}\n[base]\ngit = \"{}\"\npath = \"reviewer\"\ntag = \"v1\"\n",
            server.url("/agents")
        ),
    )
    .expect("add a base by hand");
    let locked = fixture.pandra_with(["lock"], &env);
    assert_eq!(locked.status.code(), Some(0), "{}", text(&locked.stderr));
    // The project is a guild's `path` member, whose resolution line waits for its plan.
    let root = fixture.sandbox.root.path();
    fs::write(
        root.join("pandra-guild.toml"),
        "[members.notes]\npath = \"reviewer\"\n",
    )
    .expect("write the guild file");
    forget_fetched(&fixture.sandbox);
    stall.store(true, Ordering::SeqCst);
    let plan = [
        "guild",
        "run",
        "notes",
        "--dry-run",
        "--headless",
        "--prompt",
        "x",
    ];
    let child = fixture
        .sandbox
        .command(root, plan, &env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    request_seen
        .recv_timeout(PATIENCE)
        .expect("the skill's fetch reaches the server");
    let tmp = fixture.sandbox.root.path().join("data/pandra/tmp");
    let checkouts = || {
        fs::read_dir(&tmp).map_or(0, |entries| {
            entries
                .filter(|entry| {
                    let name = entry.as_ref().expect("an entry").file_name();
                    name.to_string_lossy().starts_with("pull")
                })
                .count()
        })
    };
    assert_eq!(checkouts(), 1, "the base's temporary checkout");

    signal(&child, Signal::INT);
    let out = child.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), "", "the interruption was shown");
    let address = server.url("").trim_start_matches("https://").to_owned();
    let left = processes_naming(&[&address, &root.to_string_lossy()]);
    assert_eq!(left, Vec::<String>::new(), "processes left");
    assert_eq!(checkouts(), 0, "the temporary checkout was left");
    // The fetches' locks, the base's and the skill's Git caches', are free.
    assert_eq!(git_locks(root), [true, true]);
    drop(releases);
}

/// A command that ends at once on a signal stops its fetch first: an SSH fetch with Pandra's own
/// SSH command runs in a process group of its own, which the terminal's signal does not reach.
#[test]
fn a_lock_ended_by_a_signal_stops_its_ssh_fetch() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("agent");
    let bin = sandbox.root.path().join("bin");
    fs::create_dir(&bin).expect("create the program directory");
    link_git(&bin);
    let started = sandbox.root.path().join("transport.pid");
    // An `ssh` that starts a long-lived child of its own and never answers.
    let ssh = bin.join("ssh");
    fs::write(
        &ssh,
        "#!/bin/sh\nfor arg; do [ \"$arg\" = -G ] && exit 0; done\nsh -c 'echo $$ > \"$0.tmp\"; mv \"$0.tmp\" \"$0\"; exec sleep 300' \"$TRANSPORT_PID\" &\nwait\n",
    )
    .expect("write the program");
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let started_text = started.to_string_lossy().into_owned();
    let env = [
        ("PATH", path.as_str()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("TRANSPORT_PID", started_text.as_str()),
    ];
    let init = sandbox.pandra(&dir, ["init"], &env);
    assert_eq!(init.status.code(), Some(0), "{}", text(&init.stderr));
    let definition = fs::read_to_string(dir.join("pandra.toml")).expect("read");
    fs::write(
        dir.join("pandra.toml"),
        format!(
            "{definition}\n[skills.tdd]\ngit = \"ssh://git@localhost/acme/skills.git\"\npath = \"skills/tdd\"\ntag = \"v1\"\n"
        ),
    )
    .expect("add a skill by hand");
    // Pandra leads its own group, which a terminal's Ctrl-C reaches whole.
    let child = sandbox
        .command(&dir, ["lock"], &env)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start pandra");
    let deadline = std::time::Instant::now() + PATIENCE;
    let transport = loop {
        if let Ok(pid) = fs::read_to_string(&started) {
            break pid.trim().to_owned();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the fetch never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    let group = Pid::from_raw(i32::try_from(child.id()).expect("a pid")).expect("a pid");
    rustix::process::kill_process_group(group, Signal::INT).expect("send the signal");
    let out = child.wait_with_output().expect("wait for pandra");

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    // Killed with its group; until its new parent reaps it, it may be listed as a zombie. A killed
    // process dies only once it is next scheduled, which may be after Pandra has exited.
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        let state = Command::new("ps")
            .args(["-o", "stat=", "-p", &transport])
            .output()
            .expect("run ps");
        let state = text(&state.stdout).trim().to_owned();
        if state.is_empty() || state.starts_with('Z') {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the transport runs: {state}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
