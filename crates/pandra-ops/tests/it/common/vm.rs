//! Runs on the VM backend in tests: the test guest, a real `sshd -i` on this machine, stands for
//! the VM, and the parts a run needs are staged through the stores' own functions.

#![cfg_attr(
    not(target_os = "linux"),
    expect(
        dead_code,
        reason = "the helpers of the tests that start sshd, which run on Linux only"
    )
)]

use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::testing::{stage_vm, test_guest};
use pandra_ops::{ContextOptions, RunRequest};
use pandra_protocol::{Backend, HarnessKind};
use pandra_test_support::{TempDir, workspace_bin};

use super::runs::{RunFixture, request};

/// The version the fake harness reports, which the staged Linux build has.
pub(crate) const FAKE_VERSION: &str = "2.1.285";

/// [`request`] on the VM backend.
pub(crate) fn vm_request() -> RunRequest {
    RunRequest {
        options: pandra_ops::RunOptions {
            backend: Some(Backend::Vm),
            ..pandra_ops::RunOptions::default()
        },
        ..request()
    }
}

/// `options` with the test guest of `dir`.
pub(crate) fn with_guest(dir: &Path, options: ContextOptions) -> ContextOptions {
    ContextOptions {
        test_guest: Some(test_guest(dir)),
        keychain_program: options
            .keychain_program
            .clone()
            .or_else(|| Some(empty_keychain(dir))),
        ..options
    }
}

/// A fake keychain in `dir` without any item, as on a Mac whose Claude Code has no login there,
/// so a VM run's login is read from Claude Code's file, or is absent; the same one each time.
pub(crate) fn empty_keychain(dir: &Path) -> PathBuf {
    let bin = dir.join("keychain");
    let program = bin.join("security");
    if !program.exists() {
        fs::create_dir_all(&bin).expect("the keychain's directory");
        pandra_test_support::FakeTool::install(
            &bin,
            "security",
            &pandra_test_support::ToolScenario::new([pandra_test_support::ToolAnswer::fail(
                &["find-generic-password"],
                "security: SecKeychainSearchCopyNext: The specified item could not be found in the keychain.\n",
                44,
            )]),
        );
    }
    program
}

/// Stages a VM run's parts for `f`, with the fake harness as Claude Code's Linux build, and
/// returns the configuration's lines that name them.
pub(crate) fn stage(f: &RunFixture) -> String {
    stage_vm(
        &f.context(&[]),
        (HarnessKind::ClaudeCode, FAKE_VERSION),
        &f.temp.path().join("vm-parts"),
        &workspace_bin("pandra-fake-harness"),
    )
    .expect("stage the VM's parts")
}

/// What a refused run must not have written: the session directories, the run records, and the
/// VM disks under `data`.
pub(crate) fn written(data: &Path) -> Vec<PathBuf> {
    ["sessions", "run", "vm/disks"]
        .into_iter()
        .flat_map(|dir| {
            fs::read_dir(data.join(dir))
                .into_iter()
                .flatten()
                .map(|entry| entry.expect("an entry").path())
        })
        // The owner's socket directory and the store's lock files are no record.
        .filter(|path| {
            path.extension().is_none_or(|extension| extension != "lock")
                && !path.ends_with("run/sock")
        })
        .collect()
}

/// A fixture whose VM runs are served by the test guest in `guest` and whose parts are staged,
/// with the Linux build of the fake harness playing `scenario`.
pub(crate) async fn vm_fixture(
    guest: &Path,
    scenario: &pandra_test_support::Scenario,
) -> RunFixture {
    vm_fixture_with(guest, scenario, ContextOptions::default(), "").await
}

/// [`vm_fixture`] with `options` beside the test guest, and `config` after the lines that name
/// the staged parts.
pub(crate) async fn vm_fixture_with(
    guest: &Path,
    scenario: &pandra_test_support::Scenario,
    options: ContextOptions,
    config: &str,
) -> RunFixture {
    let f = RunFixture::builder()
        .config_file("")
        .options(with_guest(guest, options))
        .build()
        .await;
    f.configure(&format!("{}\n{config}", stage(&f)));
    play_in_guest(&f, scenario);
    f
}

/// The directory of the staged Linux build of the fake harness.
pub(crate) fn linux_harness(f: &RunFixture) -> PathBuf {
    f.data_dir()
        .join("harnesses/claude-code")
        .join(format!("{FAKE_VERSION}-linux-arm64"))
}

/// The Linux build of the fake harness, whose record says what each start received.
pub(crate) fn guest_harness(f: &RunFixture) -> pandra_test_support::HarnessFixture {
    pandra_test_support::HarnessFixture::at(&linux_harness(f), "claude")
}

/// Makes the Linux build of the fake harness play `scenario` from its next start.
pub(crate) fn play_in_guest(f: &RunFixture, scenario: &pandra_test_support::Scenario) {
    fs::write(
        linux_harness(f).join(format!("claude{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(scenario).expect("a scenario is JSON"),
    )
    .expect("write the scenario");
}

/// A resume of `id` with one prompt.
pub(crate) fn resume_request(
    id: &pandra_protocol::SessionId,
) -> pandra_ops::session::ResumeRequest {
    use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice};
    ResumeRequest {
        session: SessionChoice::Named(id.to_string()),
        prompt: ResumePrompt::Text("Go on.".to_owned()),
        output_schema: None,
        interaction: pandra_protocol::InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

/// Runs `printed`, a `pandra` command, through the binary with the test guest of `guest`, and
/// returns the session it created.
pub(crate) fn run_printed(
    f: &RunFixture,
    guest: &Path,
    printed: &str,
) -> pandra_protocol::SessionId {
    let before: Vec<pandra_protocol::SessionId> = f
        .sessions()
        .list()
        .expect("listed")
        .into_iter()
        .filter_map(|listed| match listed {
            pandra_state::Listed::Record(record) => Some(record.id),
            pandra_state::Listed::Invalid { .. } => None,
        })
        .collect();
    let out = run_step(f, guest, printed);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sessions = f.sessions().list().expect("listed");
    sessions
        .iter()
        .find_map(|listed| match listed {
            pandra_state::Listed::Record(record) if !before.contains(&record.id) => Some(record.id),
            _ => None,
        })
        .expect("a new session")
}

/// Runs the step `printed` through the binary, with the test guest of `guest`.
pub(crate) fn run_step(f: &RunFixture, guest: &Path, printed: &str) -> std::process::Output {
    step_command(f, guest, printed)
        .output()
        .expect("the step ran")
}

/// The step `printed` as a command of the binary, with the test guest of `guest`.
pub(crate) fn step_command(f: &RunFixture, guest: &Path, printed: &str) -> std::process::Command {
    let mut words = shlex::split(printed).expect("a shell command line");
    words[0] = workspace_bin("pandra").to_string_lossy().into_owned();
    let cx = f.context(&[]);
    let mut command = crate::common::command_with_env(&words[0], cx.env_vars());
    command
        .env("PANDRA_TEST_GUEST", guest)
        .env("PANDRA_TEST_KEYCHAIN_PROGRAM", empty_keychain(guest))
        .args(&words[1..])
        .current_dir(cx.current_dir());
    command
}

/// A scenario that waits for the test's `go` file before it answers.
pub(crate) fn waiting() -> pandra_test_support::Scenario {
    use pandra_test_support::claude_steps::{assistant_text, named_result};
    use pandra_test_support::{Scenario, Step};
    Scenario::claude_taking([
        Step::WaitFile("go".to_owned()),
        Step::Emit(assistant_text("Done.")),
        Step::Emit(named_result("Done.", &["${prompt}"])),
    ])
}

/// A fixture with staged parts whose test guest hands its network device's other end, the
/// returned one, to the run's stack, and whose guest harness plays `scenario`.
pub(crate) async fn networked(
    guest: &TempDir,
    scenario: &pandra_test_support::Scenario,
    config: &str,
) -> (RunFixture, std::os::fd::OwnedFd) {
    networked_with(guest, scenario, config, Contexts::default()).await
}

/// What every context of a networked fixture gets beside the test guest.
#[derive(Default)]
pub(crate) struct Contexts<'a> {
    /// Variables, each with its value.
    pub(crate) vars: &'a [(&'a str, &'a str)],
    /// Options, whose test guest the fixture replaces.
    pub(crate) options: ContextOptions,
    /// A clock in place of the system's.
    pub(crate) clock: Option<std::sync::Arc<dyn pandra_fs::Clock>>,
}

/// [`networked`] with `contexts`.
pub(crate) async fn networked_with(
    guest: &TempDir,
    scenario: &pandra_test_support::Scenario,
    config: &str,
    contexts: Contexts<'_>,
) -> (RunFixture, std::os::fd::OwnedFd) {
    let (host_end, guest_end) = pandra_test_support::socket_pair().expect("a socket pair");
    let device = std::sync::Mutex::new(Some(host_end));
    let network = std::sync::Arc::new(move || {
        device
            .lock()
            .expect("the device's lock")
            .take()
            .expect("one start takes the device")
    });
    let f = with_network(guest, scenario, config, contexts, (network, None)).await;
    (f, guest_end)
}

/// [`networked`] for several runs: each start gets a network device of its own, whose other
/// end goes to the returned receiver. With a `gate`, the guest's SSH server answers only while
/// that file exists, so a VM stays starting until the test makes it.
pub(crate) async fn networked_runs(
    guest: &TempDir,
    scenario: &pandra_test_support::Scenario,
    config: &str,
    gate: Option<&Path>,
) -> (RunFixture, std::sync::mpsc::Receiver<std::os::fd::OwnedFd>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let sender = std::sync::Mutex::new(sender);
    let network = std::sync::Arc::new(move || {
        let (host_end, guest_end) = pandra_test_support::socket_pair().expect("a socket pair");
        sender
            .lock()
            .expect("the sender's lock")
            .send(guest_end)
            .expect("the test takes the guest's end");
        host_end
    });
    let f = with_network(
        guest,
        scenario,
        config,
        Contexts::default(),
        (network, gate),
    )
    .await;
    (f, receiver)
}

/// The network device of each start of a test guest.
type Network = std::sync::Arc<dyn Fn() -> std::os::fd::OwnedFd + Send + Sync>;

/// A fixture with staged parts whose test guest gets its network device from `network`, and
/// whose SSH server waits for `gate` when there is one.
async fn with_network(
    guest: &TempDir,
    scenario: &pandra_test_support::Scenario,
    config: &str,
    contexts: Contexts<'_>,
    (network, gate): (Network, Option<&Path>),
) -> RunFixture {
    let mut test_guest = pandra_ops::testing::test_guest(guest.path());
    if let Some(gate) = gate {
        let connect = std::sync::Arc::clone(&test_guest.connect);
        let gate = gate.to_owned();
        test_guest.connect = std::sync::Arc::new(move |boot: &Path| {
            let (connect, gate, boot) = (
                std::sync::Arc::clone(&connect),
                gate.clone(),
                boot.to_owned(),
            );
            Box::pin(async move {
                while !gate.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                connect(&boot).await
            })
        });
    }
    let keychain = contexts
        .options
        .keychain_program
        .clone()
        .unwrap_or_else(|| empty_keychain(guest.path()));
    test_guest.network = Some(network);
    let mut builder = RunFixture::builder()
        .config_file("")
        .vars(contexts.vars)
        .options(ContextOptions {
            test_guest: Some(test_guest),
            keychain_program: Some(keychain),
            ..contexts.options
        });
    if let Some(clock) = contexts.clock {
        builder = builder.clock(clock);
    }
    let f = builder.build().await;
    f.configure(&format!("{}\n{config}", stage(&f)));
    play_in_guest(&f, scenario);
    f
}

/// Waits until the guest's harness started, which its network precedes.
pub(crate) async fn harness_started(f: &RunFixture) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while guest_harness(f).invocations().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the guest's harness started");
}

/// Every file named `name` under `dir`.
pub(crate) fn find(dir: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            found.extend(find(&path, name));
        } else if path.file_name().is_some_and(|file| file == name) {
            found.push(path);
        }
    }
    found
}
