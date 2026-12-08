//! Runs on the VM backend through the test guest, a real `sshd -i` on this machine that stands
//! for the VM's guest: the harness starts over SSH as the guest user, with the guest's
//! environment, and the run's VM is stopped and recorded as the specification says.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pandra_fs::CancelToken;
use pandra_vm::{MachineScript, ScriptedStart, ScriptedStop};

use pandra_ops::session::{RemoveRefusal, remove_session_in};
use pandra_ops::testing::{refusing_stop, test_guest};
use pandra_ops::{
    ContextOptions, DetachError, Detacher, EnvFlag, Force, RunOutcome, Started, TestGuest,
};
use pandra_protocol::{Backend, ErrorCode, Event, Outcome, SessionState};
use pandra_state::VmStore;
use pandra_test_support::{Scenario, Step, TempDir};
use serde_json::{Value, json};

use crate::common::runs::RunFixture;
use crate::common::vm::{
    guest_harness, play_in_guest, resume_request, run_printed, stage, vm_fixture, vm_fixture_with,
    vm_request,
};

#[tokio::test]
async fn a_run_through_the_guest() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;

    let outcome = f.run(vm_request()).await;

    f.assert_ok(&outcome);
    assert_eq!(f.answer_texts(), ["Done."]);
    assert_eq!(
        (
            guest_harness(&f).invocations().len(),
            f.harness().invocations().len()
        ),
        (1, 0),
        "the guest's harness ran, the host's did not"
    );
    let events = f.recorded();
    let session_at = events
        .iter()
        .position(
            |event| matches!(event, Event::Session { started, .. } if started.backend == Backend::Vm),
        )
        .expect("a session event on the VM backend");
    let answer_at = events
        .iter()
        .position(|event| matches!(event, Event::Answer(_)))
        .expect("an answer");
    assert!(session_at < answer_at, "the session comes first");
    let starting = events.iter().find_map(|event| match event {
        Event::Progress {
            phase: pandra_protocol::Phase::Starting,
            subject,
        } => subject.clone(),
        _ => None,
    });
    assert_eq!(
        starting.as_deref(),
        Some("claude-code 2.1.285 (linux-arm64)"),
        "the harness's Linux build, named with its platform"
    );
    let id = outcome.result.session_id.expect("a session");
    let record = f.record(&id);
    assert_eq!(record.backend(), Backend::Vm);
    let disk = record.vm_disk().expect("a disk").clone();
    let store = VmStore::new(f.context(&[]).dirs(), pandra_image::WRITER_VERSION);
    assert!(store.disk(&disk).expect("lookup").is_some(), "the disk");
    let session_vm = record.vm.as_ref().expect("the session's disk");
    assert_eq!(session_vm.image, "registry.test/acme/base:1");
    assert!(
        session_vm
            .image_env
            .contains(&("IMAGE_MARK".to_owned(), "1".to_owned())),
        "{:?}",
        session_vm.image_env
    );
    let run = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read the run")
        .expect("a run record");
    assert_eq!(run.backend(), Backend::Vm);
    let vm = run.vm.expect("the run's VM");
    assert_eq!(
        (vm.image.as_str(), vm.cpus, vm.memory.to_string().as_str()),
        ("registry.test/acme/base:1", 4, "4GiB")
    );
}

#[tokio::test]
async fn the_guest_harness_sees_only_the_guest_environment() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    // The configuration refuses every `PANDRA_*` name, so the host's environment sets it.
    let extra = [
        ("PANDRA_GUEST", "0".to_owned()),
        ("AWS_SECRET_ACCESS_KEY", "canary".to_owned()),
        ("SSH_AUTH_SOCK", "/tmp/agent.sock".to_owned()),
        ("LANG", "en_US.UTF-8".to_owned()),
    ];
    let cx = f.context(&extra);

    let outcome = f.run_in(&cx, vm_request()).await;

    f.assert_ok(&outcome);
    let started = guest_harness(&f).invocations();
    let env = &started.last().expect("the harness started").env;
    for (name, value) in [
        ("HOME", "/home/agent"),
        ("IMAGE_MARK", "1"),
        ("LANG", "C.UTF-8"),
        ("PANDRA_BIN", "/run/pandra/pandra"),
        ("PANDRA_GUEST", "1"),
    ] {
        assert_eq!(env.get(name).map(String::as_str), Some(value), "{name}");
    }
    assert_eq!(env.get("PANDRA_CONFIG_FILE"), None);
    assert_eq!(env.get("SSH_AUTH_SOCK"), None);
    assert!(
        !env.keys().any(|name| name.starts_with("PANDRA_HOST_")),
        "{env:?}"
    );
    assert!(
        !env.values().any(|value| value.contains("canary")),
        "{env:?}"
    );
}

/// `--env` passes the value written, or the host's, over the configuration's layers; a name the
/// host does not set is not passed, the last of a name applies, and no record keeps a value.
#[tokio::test]
async fn env_flags_reach_the_guest_harness() {
    let guest = TempDir::new();
    let config = "[defaults.env]\nLAYERED = \"config\"\nKEPT = \"config\"\n";
    let f = vm_fixture_with(
        guest.path(),
        &Scenario::answer("Done."),
        ContextOptions::default(),
        config,
    )
    .await;
    let cx = f.context(&[("FROM_HOST", "host-7c2e".to_owned())]);
    let mut request = vm_request();
    request.options.vm.env = [
        ("LAYERED", Some("flag-91ab")),
        ("FROM_HOST", None),
        ("NOT_ON_HOST", None),
        ("TWICE", Some("first")),
        ("TWICE", Some("last")),
    ]
    .map(|(name, value)| EnvFlag {
        name: name.parse().expect("a name"),
        value: value.map(str::to_owned),
    })
    .to_vec();

    let outcome = f.run_in(&cx, request).await;

    f.assert_ok(&outcome);
    let started = guest_harness(&f).invocations();
    let env = &started.last().expect("the harness started").env;
    let seen: Vec<(&str, Option<&str>)> = ["LAYERED", "KEPT", "FROM_HOST", "NOT_ON_HOST", "TWICE"]
        .map(|name| (name, env.get(name).map(String::as_str)))
        .to_vec();
    assert_eq!(
        seen,
        [
            ("LAYERED", Some("flag-91ab")),
            ("KEPT", Some("config")),
            ("FROM_HOST", Some("host-7c2e")),
            ("NOT_ON_HOST", None),
            ("TWICE", Some("last")),
        ]
    );
    // The session's and the run's records; the staged harness's own record holds what it got.
    for value in ["flag-91ab", "host-7c2e"] {
        pandra_test_support::assert_secret_absent(&f.data_dir().join("sessions"), value);
    }
}

#[tokio::test]
async fn the_client_keys_are_outside_every_share() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;

    let outcome = f.run(vm_request()).await;

    f.assert_ok(&outcome);
    let id = outcome.result.session_id.expect("a session");
    let run = f.record(&id).runs.last().expect("a run").run_id;
    let ssh = f
        .data_dir()
        .join("sessions")
        .join(id.to_string())
        .join("runs")
        .join(run.to_string())
        .join("ssh");
    assert_eq!(mode(&ssh), 0o700, "{}", ssh.display());
    let boot: Value =
        serde_json::from_slice(&fs::read(guest.path().join("boot.json")).expect("the boot file"))
            .expect("JSON");
    for mount in boot["mounts"].as_array().expect("mounts") {
        let shared = Path::new(mount["path"].as_str().expect("a path"));
        assert!(
            !ssh.starts_with(shared),
            "{} shares {}",
            shared.display(),
            ssh.display()
        );
    }
    let text = boot.to_string();
    for key in ["user_key", "stop_key"] {
        let private = fs::read_to_string(ssh.join(key)).expect("a client key");
        // The first line of data is a header every OpenSSH key shares.
        let body = private.lines().nth(2).expect("the key's own data");
        assert!(!text.contains(body), "{key} is in the boot file");
        let public = fs::read_to_string(ssh.join(format!("{key}.pub"))).expect("its public line");
        assert!(text.contains(public.trim_end()), "{key}'s public line");
    }
}

#[tokio::test]
async fn a_failed_turn_exits_as_on_the_host() {
    let guest = TempDir::new();
    let f = vm_fixture(
        guest.path(),
        &Scenario::failed_turn("error_during_execution", "the model failed", 3),
    )
    .await;

    let outcome = f.run(vm_request()).await;

    assert_eq!(outcome.exit_code(), 3, "{}", f.events());
}

#[tokio::test]
async fn an_unconfirmed_stop_keeps_the_disk_locked() {
    let guest = TempDir::new();
    let f = RunFixture::builder()
        .config_file("")
        .options(ContextOptions {
            test_guest: Some(refusing_stop(guest.path())),
            keychain_program: Some(crate::common::vm::empty_keychain(guest.path())),
            ..ContextOptions::default()
        })
        .build()
        .await;
    f.configure(&stage(&f));
    play_in_guest(&f, &Scenario::answer("Done."));

    let outcome = f.run(vm_request()).await;

    f.assert_ok(&outcome);
    let id = outcome.result.session_id.expect("a session");
    let runs = f.record(&id).runs.len();
    let resumed = f.resume(resume_request(&id)).await;
    assert_eq!(resumed.exit_code(), 1);
    assert_eq!(f.last_error().code, ErrorCode::VmDiskBusy);
    assert_eq!(f.record(&id).runs.len(), runs, "no run record");

    // The disk's files beside its image, which a removal must leave too.
    let disk = f.record(&id).vm_disk().expect("a disk").clone();
    let store = VmStore::new(f.context(&[]).dirs(), pandra_image::WRITER_VERSION);
    store
        .write_policy(&disk, &pandra_state::DiskPolicy::default())
        .expect("a policy");

    let refusal = remove_session_in(&f.context(&[]), &id, Force::No, f.temp.path())
        .await
        .expect_err("refused");
    assert!(
        matches!(refusal, RemoveRefusal::Busy { .. }),
        "not busy: {refusal:?}"
    );
    let record = f.record(&id);
    assert_eq!(record.state, SessionState::Idle);
    assert!(
        store.disk(&disk).expect("lookup").is_some(),
        "the disk stays"
    );
    let disk_dir = f.data_dir().join("vm/disks").join(disk.to_string());
    assert!(
        disk_dir.join("policy.json").is_file(),
        "the disk's policy stays"
    );
    assert!(
        pandra_state::home_dir(&f.data_dir(), record.home_id()).is_dir(),
        "the home stays"
    );
}

/// The permission bits of `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// A test guest of `dir` whose connections close at once, so its guest never answers.
fn silent_guest(dir: &Path) -> TestGuest {
    TestGuest {
        connect: Arc::new(|_| {
            Box::pin(async {
                let (ours, theirs) = tokio::net::UnixStream::pair()?;
                drop(theirs);
                Ok(ours)
            })
        }),
        ..test_guest(dir)
    }
}

/// What becomes of the session of a run whose VM did not start, which never had a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// The run's end could not remove it, since the disk's lock is kept: the machine's stop was
    /// not confirmed. A removal is refused too, and the disk stays.
    Kept,
    /// The run's end removed it with its disk, as a host run's that never started: the run held
    /// no machine, or the machine's stop was confirmed.
    Removed,
}

/// A row of [`a_failed_start_stops_its_vm`].
struct FailedStart {
    name: &'static str,
    guest: fn(&Path) -> TestGuest,
    machine: Option<MachineScript>,
    limit: Duration,
    /// What the error's cause starts with.
    cause: &'static str,
    then: Then,
}

#[tokio::test]
async fn a_failed_start_stops_its_vm() {
    const SHORT: Duration = Duration::from_millis(500);
    let script = |start, stop| {
        Some(MachineScript {
            start,
            stop,
            dies_when: None,
        })
    };
    let rows = [
        FailedStart {
            name: "never_answers",
            guest: silent_guest,
            machine: None,
            limit: SHORT,
            cause: "the guest did not answer",
            then: Then::Kept,
        },
        FailedStart {
            name: "no_time_for_the_keys",
            guest: test_guest,
            machine: None,
            limit: Duration::ZERO,
            cause: "the SSH keys were not made within 0 seconds",
            then: Then::Removed,
        },
        FailedStart {
            name: "start_never_answers",
            guest: test_guest,
            machine: script(ScriptedStart::Pending, ScriptedStop::Stopped),
            limit: SHORT,
            cause: "Virtualization.framework did not answer the start within 0.5 seconds",
            then: Then::Kept,
        },
        FailedStart {
            name: "forced_stop_fails",
            guest: silent_guest,
            machine: script(ScriptedStart::Running, ScriptedStop::Failed),
            limit: SHORT,
            cause: "the guest did not answer",
            then: Then::Kept,
        },
        FailedStart {
            name: "forced_stop_confirmed",
            guest: silent_guest,
            machine: script(ScriptedStart::Running, ScriptedStop::Stopped),
            limit: SHORT,
            cause: "the guest did not answer",
            then: Then::Removed,
        },
    ];
    for row in rows {
        let guest = TempDir::new();
        let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
        let failing = ContextOptions {
            test_guest: Some(TestGuest {
                machine: row.machine.clone(),
                ..(row.guest)(guest.path())
            }),
            vm_boot_timeout: Some(row.limit),
            ..f.options()
        };

        let outcome = f.run_in(&f.context_with(failing, &[]), vm_request()).await;

        check_failed_start(&f, &outcome, &row, guest.path()).await;
    }
}

/// Checks the run `outcome` of `row`, whose test guest's directory is `guest`.
async fn check_failed_start(f: &RunFixture, outcome: &RunOutcome, row: &FailedStart, guest: &Path) {
    let name = row.name;
    assert_eq!(outcome.exit_code(), 1, "{name}");
    let error = f
        .errors()
        .into_iter()
        .find(|error| error.code == ErrorCode::VmStartFailed)
        .unwrap_or_else(|| panic!("{name}: {}", f.events()));
    assert!(
        error
            .message
            .starts_with(&format!("the VM did not start: {}", row.cause)),
        "{name}: {}",
        error.message
    );
    let id = outcome.result.session_id.expect("a session");
    let disks = || {
        fs::read_dir(f.data_dir().join("vm/disks"))
            .into_iter()
            .flatten()
            .filter(|entry| entry.as_ref().is_ok_and(|entry| entry.path().is_dir()))
            .count()
    };
    match row.then {
        Then::Kept => {
            assert_eq!(f.record(&id).state, SessionState::Unavailable, "{name}");
            let refusal = remove_session_in(&f.context(&[]), &id, Force::No, f.temp.path())
                .await
                .expect_err("refused");
            assert!(
                matches!(refusal, RemoveRefusal::Busy { .. }),
                "{name}: {refusal:?}"
            );
            assert_eq!(disks(), 1, "{name}: the disk stays");
        }
        Then::Removed => {
            assert_eq!(f.sessions().read(&id).expect("read"), None, "{name}");
            assert_eq!(disks(), 0, "{name}: the disk went with it");
        }
    }
    if row.limit.is_zero() {
        assert_eq!(
            error.details.as_ref().map(|details| &details["console"]),
            Some(&json!([])),
            "{name}"
        );
        assert!(!guest.join("stopped").exists(), "{name}: no VM to stop");
    }
}

#[tokio::test]
async fn an_unbuilt_machine_fails_at_the_deadline() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    let stalled = ContextOptions {
        test_guest: Some(TestGuest {
            machine: Some(MachineScript {
                start: ScriptedStart::QueueStalls,
                stop: ScriptedStop::Stopped,
                dies_when: None,
            }),
            ..test_guest(guest.path())
        }),
        vm_boot_timeout: Some(Duration::from_millis(500)),
        ..f.options()
    };

    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        f.run_in(&f.context_with(stalled, &[]), vm_request()),
    )
    .await
    .expect("the run ends at its deadline");

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::VmStartFailed,
            "the VM did not start: Virtualization.framework did not build the machine within 0.5 seconds"
        )
    );
    assert_eq!(
        error.details.as_ref().map(|details| &details["console"]),
        Some(&json!([]))
    );
    // It held no machine, so no lock kept the session its harness never started.
    let id = outcome.result.session_id.expect("a session");
    assert_eq!(f.sessions().read(&id).expect("read"), None);
}

#[tokio::test]
async fn interrupt_stops_the_guest() {
    // The first ends its turn when it is interrupted, so the stop takes no grace; the second
    // ignores SIGTERM, so only the hard stop's SIGKILL ends it.
    let rows = [
        ("exits_on_term", Scenario::slow_until_interrupt(), false),
        (
            "ignores_term",
            Scenario::claude_taking([Step::IgnoreTerm, Step::WaitFile("never".to_owned())]),
            true,
        ),
    ];
    for (name, scenario, hard_stop) in rows {
        let guest = TempDir::new();
        let f = vm_fixture(guest.path(), &scenario).await;
        let harness = guest_harness(&f);
        let (stop, hard) = (CancelToken::new(), CancelToken::new());
        let cx = f
            .context(&[])
            .with_cancel(stop.clone())
            .with_hard_cancel(hard.clone());
        let interrupt = async {
            prompted(&harness).await;
            // A soft stop first, which the hard one then escalates, as a second Ctrl-C does.
            stop.cancel();
            if hard_stop {
                hard.cancel();
            }
        };

        let (outcome, ()) = tokio::join!(f.run_in(&cx, vm_request()), interrupt);

        assert_eq!(outcome.result.outcome, Outcome::Interrupted, "{name}");
        assert_eq!(outcome.exit_code(), 130, "{name}");
        assert_eq!(
            guest.path().join("stopped").exists(),
            !hard_stop,
            "{name}: the guest was asked to stop"
        );
        assert_eq!(
            files_named(f.temp.path(), "ssh"),
            Vec::<std::path::PathBuf>::new(),
            "{name}: the bridge's socket file is gone"
        );
        // A hard stop's SIGKILL reaches the guest over a connection the run's end may outpace;
        // in a VM the forced stop then ends every guest process, which a test guest runs none
        // of, so only the harness that ends by itself is checked.
        if !hard_stop {
            let pid: i32 = fs::read_to_string(guest.path().join("guest/pids/0"))
                .expect("the launch script's pid")
                .trim()
                .parse()
                .expect("a pid");
            gone(pid).await;
        }
    }
}

/// Waits until the fake harness in the guest read its prompt.
async fn prompted(harness: &pandra_test_support::HarnessFixture) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !harness.invocations().iter().any(|started| {
            started
                .stdin
                .iter()
                .any(|line| line.contains("\"type\":\"user\""))
        }) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the harness read its prompt");
}

/// Waits until the process `pid` is gone, a zombie counting as gone.
async fn gone(pid: i32) {
    let stat = format!("/proc/{pid}/stat");
    tokio::time::timeout(Duration::from_secs(5), async {
        while fs::read_to_string(&stat).is_ok_and(|stat| !stat.contains(") Z ")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the process {pid} is still running"));
}

/// The files under `dir` whose extension is `extension`.
fn files_named(dir: &Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(path);
            } else if path.extension().is_some_and(|found| found == extension) {
                found.push(path);
            }
        }
    }
    found
}

/// What a detacher saw when the run handed over: whether the run had announced its VM, and
/// whether the VM's boot file had been written, which its start does first.
#[derive(Debug)]
struct SeesTheVm {
    events: Arc<crate::common::Recorder>,
    boot_file: std::path::PathBuf,
    seen: std::sync::Mutex<Option<(bool, bool)>>,
}

impl Detacher for SeesTheVm {
    fn detach(&self, _started: Started<'_>, _stderr: fs::File) -> Result<(), DetachError> {
        let announced = self
            .events
            .events()
            .iter()
            .any(|event| matches!(event, Event::VmStarted { .. }));
        *self.seen.lock().expect("not poisoned") = Some((announced, self.boot_file.exists()));
        Ok(())
    }
}

#[tokio::test]
async fn a_detached_run_starts_its_vm_after_the_hand_over() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.")).await;
    let detacher = Arc::new(SeesTheVm {
        events: Arc::clone(f.recorder()),
        boot_file: guest.path().join("boot.json"),
        seen: std::sync::Mutex::new(None),
    });
    let detaching: Arc<dyn Detacher> = Arc::<SeesTheVm>::clone(&detacher);
    let cx = f.context(&[]).with_detacher(detaching);

    let outcome = f.run_in(&cx, vm_request()).await;

    f.assert_ok(&outcome);
    assert_eq!(f.answer_texts(), ["Done."]);
    assert_eq!(
        *detacher.seen.lock().expect("not poisoned"),
        Some((true, false)),
        "announced, and not started, at the hand-over"
    );
}

/// A VM session whose conversation is gone offers a new session on the VM too, which the step
/// as printed starts.
#[tokio::test]
async fn a_gone_conversation_offers_a_new_vm_session() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.").with_transcript()).await;
    let started = f.run(vm_request()).await;
    f.assert_ok(&started);
    let id = started.result.session_id.expect("a session");
    play_in_guest(&f, &Scenario::no_conversation());
    let identity = f.record(&id).agent.identity.to_string();
    let config = f.temp.path().join("config.toml");
    let resume_with = |id, cpus: u32, memory: &str| pandra_ops::session::ResumeRequest {
        options: pandra_ops::RunOptions {
            vm: pandra_ops::VmOptions {
                cpus: Some(cpus),
                memory: Some(memory.parse().expect("a size")),
                network: Some(pandra_protocol::NetworkPreset::Strict),
                allow_hosts: vec!["a.test".parse().expect("a destination")],
                ..pandra_ops::VmOptions::default()
            },
            ..pandra_ops::RunOptions::default()
        },
        ..resume_request(id)
    };
    let step = |cpus: &str, memory: &str| {
        pandra_protocol::CommandLine::new([
            "pandra",
            "--config-file",
            &config.to_string_lossy(),
            "run",
            &identity,
            "--backend",
            "vm",
            "--cpus",
            cpus,
            "--memory",
            memory,
            "--network-preset",
            "strict",
            "--allow-host",
            "a.test:443",
            "--prompt",
            "...",
        ])
        .render()
    };
    let steps = |error: &pandra_protocol::ErrorObject| -> Vec<Option<String>> {
        error
            .remediation
            .iter()
            .map(|step| step.command.clone())
            .collect()
    };

    f.resume(resume_with(&id, 2, "2GiB")).await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::SessionUnavailable);
    let printed = step("2", "2GiB");
    assert_eq!(steps(&error), [Some(printed.clone())]);

    // The step as printed, through the binary, starts a session on the VM with those resources.
    play_in_guest(&f, &Scenario::answer("Done."));
    let new = run_printed(&f, guest.path(), &printed);
    assert_eq!(run_resources(&f, &new), (2, "2GiB".to_owned()));

    // A package gone from the store offers the same new session, with the resume's resources.
    // The store makes a package read-only, which `fs::remove_dir_all` cannot empty.
    pandra_fs::remove_tree(&f.data_dir().join("store/packages")).expect("drop the packages");
    f.resume(resume_with(&new, 3, "3GiB")).await;
    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::PackageMissing);
    let printed = step("3", "3GiB");
    assert_eq!(steps(&error), [Some(printed.clone())]);
    let rebuilt = run_printed(&f, guest.path(), &printed);
    assert_eq!(run_resources(&f, &rebuilt), (3, "3GiB".to_owned()));
}

/// A VM that dies under a run ends it as `harness_exited` saying the VM stopped, with the
/// console's lines in the details only: while the harness works, and once it answered, when the
/// run closes its input.
#[tokio::test]
async fn a_lost_connection_is_harness_exited() {
    let rows: [(&str, DyingScenario); 2] = [
        ("while working", |died| {
            Scenario::claude_taking(dies_at(died))
        }),
        ("at the close", |died| {
            let mut scenario = Scenario::answer("Done.");
            scenario.steps.pop();
            scenario.steps.extend(dies_at(died));
            scenario
        }),
    ];
    for (name, scenario) in rows {
        let guest = TempDir::new();
        let died = guest.path().join("died");
        let f = vm_fixture(guest.path(), &scenario(&died)).await;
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

        let outcome = f.run_in(&f.context_with(dying, &[]), vm_request()).await;

        assert_eq!(outcome.exit_code(), 1, "{name}: {}", f.events());
        let error = f.last_error();
        assert_eq!(error.code, ErrorCode::HarnessExited, "{name}");
        assert!(
            error.message.contains("the VM stopped"),
            "{name}: {}",
            error.message
        );
        assert!(
            error
                .details
                .as_ref()
                .is_some_and(|details| details["console"].is_array()),
            "{name}: {:?}",
            error.details
        );
    }
}

/// The scenario of a row of [`a_lost_connection_is_harness_exited`], given the file that stops
/// its machine.
type DyingScenario = fn(&Path) -> Scenario;

/// The steps of a guest harness whose VM dies: it creates `died`, which stops the scripted
/// machine, and ends as ssh does when its connection is lost.
fn dies_at(died: &Path) -> [Step; 2] {
    [
        Step::WriteFile {
            path: died.to_string_lossy().into_owned(),
            contents: String::new(),
        },
        Step::Exit(255),
    ]
}

/// A stop that becomes hard while the VM's graceful stop waits for the machine cuts the wait
/// short: the machine never stops by itself, so only the hard stop ends the run before
/// `VM_STOP_GRACE`.
#[tokio::test]
async fn a_hard_stop_cuts_the_grace_short() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::slow_until_interrupt()).await;
    let harness = guest_harness(&f);
    let (stop, hard) = (CancelToken::new(), CancelToken::new());
    let options = ContextOptions {
        test_guest: Some(TestGuest {
            machine: Some(MachineScript {
                start: ScriptedStart::Running,
                stop: ScriptedStop::Stopped,
                dies_when: None,
            }),
            ..test_guest(guest.path())
        }),
        ..f.options()
    };
    let cx = f
        .context_with(options, &[])
        .with_cancel(stop.clone())
        .with_hard_cancel(hard.clone());
    let stopped = guest.path().join("stopped");
    let interrupt = async {
        prompted(&harness).await;
        stop.cancel();
        // The guest was asked to stop: the graceful stop now waits for the machine.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !stopped.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the guest was asked to stop");
        hard.cancel();
    };

    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(f.run_in(&cx, vm_request()), interrupt)
    })
    .await
    .expect("the hard stop ends the run before the VM's grace");

    assert_eq!(outcome.exit_code(), 130);
}

/// The CPUs and memory of the last run of `id`, a session on the VM backend.
fn run_resources(f: &RunFixture, id: &pandra_protocol::SessionId) -> (u32, String) {
    let record = f.record(id);
    assert_eq!(record.backend(), Backend::Vm, "session {id} runs on the VM");
    let run = f
        .sessions()
        .read_run(&record.runs.last().expect("a run").run_id)
        .expect("read the run")
        .expect("a run record");
    let vm = run.vm.expect("the run's VM");
    (vm.cpus, vm.memory.to_string())
}

/// A VM session whose target names another harness now offers a new session of the target on
/// the VM, with the resume's resources, and that step as printed starts the target's harness in
/// a VM with them.
#[tokio::test]
async fn a_target_mismatch_offers_a_new_vm_session() {
    const CODEX_VERSION: &str = "0.167.2";
    let guest = TempDir::new();
    let f = vm_fixture_with(
        guest.path(),
        &Scenario::answer("Done.").with_transcript(),
        ContextOptions::default(),
        "[targets.t]\nharness = \"claude-code\"\n",
    )
    .await;
    // The target's next harness, Codex, as a second Linux build beside the fake Claude Code.
    pandra_ops::testing::stage_vm(
        &f.context(&[]),
        (pandra_protocol::HarnessKind::Codex, CODEX_VERSION),
        &f.temp.path().join("vm-parts-codex"),
        &pandra_test_support::workspace_bin("pandra-fake-harness"),
    )
    .expect("stage Codex's Linux build");
    let codex = f
        .data_dir()
        .join("harnesses/codex")
        .join(format!("{CODEX_VERSION}-linux-arm64/bin"));
    fs::write(
        codex.join(format!("codex{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&Scenario::codex_headless("Done.")).expect("a scenario is JSON"),
    )
    .expect("write Codex's scenario");
    let started = f
        .run(pandra_ops::RunRequest {
            target: Some("t".to_owned()),
            ..vm_request()
        })
        .await;
    f.assert_ok(&started);
    let id = started.result.session_id.expect("a session");
    let config = f.temp.path().join("config.toml");
    let text = fs::read_to_string(&config).expect("the configuration");
    f.configure(&format!(
        "{}\n[harnesses.codex]\nversion = \"{CODEX_VERSION}\"\n",
        text.replace(
            "[targets.t]\nharness = \"claude-code\"",
            "[targets.t]\nharness = \"codex\"\nmodel = \"m\"",
        )
    ));

    f.resume(pandra_ops::session::ResumeRequest {
        options: pandra_ops::RunOptions {
            vm: pandra_ops::VmOptions {
                cpus: Some(2),
                memory: Some("3GiB".parse().expect("a size")),
                ..pandra_ops::VmOptions::default()
            },
            ..pandra_ops::RunOptions::default()
        },
        ..resume_request(&id)
    })
    .await;

    let error = f.last_error();
    assert_eq!(error.code, ErrorCode::TargetHarnessMismatch, "{error:?}");
    let identity = f.record(&id).agent.identity.to_string();
    let expected = pandra_protocol::CommandLine::new([
        "pandra",
        "--config-file",
        &config.to_string_lossy(),
        "run",
        &identity,
        "--target",
        "t",
        "--backend",
        "vm",
        "--cpus",
        "2",
        "--memory",
        "3GiB",
        "--prompt",
        "...",
    ])
    .render();
    let steps: Vec<Option<String>> = error
        .remediation
        .iter()
        .map(|step| step.command.clone())
        .collect();
    assert_eq!(steps, [Some(expected.clone())]);

    // The step as printed, through the binary, starts Codex in a VM with those resources.
    let new = run_printed(&f, guest.path(), &expected);
    assert_eq!(f.record(&new).harness, pandra_protocol::HarnessKind::Codex);
    assert_eq!(run_resources(&f, &new), (2, "3GiB".to_owned()));
}

/// What follows the `session` event of a run on the VM backend at once, and of the resume that
/// takes the session again.
fn after_session(events: &[Event]) -> Option<&'static str> {
    let at = events
        .iter()
        .position(|event| matches!(event, Event::Session { .. }))
        .expect("a session event");
    events.get(at + 1).map(|event| match event {
        Event::VmStarted { .. } => "vm_started",
        _ => "another event",
    })
}

/// The VM is reported right after its session's event, in a run and in the resume that takes
/// the session again.
#[tokio::test]
async fn the_vm_is_reported_right_after_its_session() {
    let guest = TempDir::new();
    let f = vm_fixture(guest.path(), &Scenario::answer("Done.").with_transcript()).await;
    let ran = f.run(vm_request()).await;
    f.assert_ok(&ran);
    let run_events = f.recorded();
    f.forget_events();

    let id = ran.result.session_id.expect("a session");
    let resumed = f.resume(resume_request(&id)).await;

    f.assert_ok(&resumed);
    assert_eq!(
        (after_session(&run_events), after_session(&f.recorded())),
        (Some("vm_started"), Some("vm_started"))
    );
}
