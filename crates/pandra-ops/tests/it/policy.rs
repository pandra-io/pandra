//! `pandra policy`: the destinations approved for a session's VM disk, reached at once by the run
//! that uses the disk and kept for every later run on it, and what a session's VM may reach.
//!
//! Each running row is a VM run on the test guest with a network, whose harness waits for the
//! test's `go` file: the guest's connections show what the rules allow, and the disk's policy
//! what was kept.

use std::net::SocketAddrV4;
use std::time::Duration;

use pandra_fs::remove_tree;
use pandra_ops::{
    ControlClient, OpError, PolicyAllowHost, SavePolicy, policy_allow_host_in, policy_ls_in,
};
use pandra_protocol::{ControlMethod, ErrorCode, PolicyDocument, RunId, SessionId};
use pandra_state::{DiskPolicy, Listed, VmStore};
use pandra_test_support::{DnsAnswer, GuestNet, TempDir};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::common::runs::RunFixture;

mod answers;
mod idle;
mod network;
mod remove;
mod save;
use crate::common::vm::{
    harness_started, linux_harness, networked, networked_runs, resume_request, step_command,
    vm_request, waiting,
};

/// A fixture whose VM runs have a network, and the guest's end of it once a run starts.
async fn fixture(guest: &TempDir, config: &str) -> (RunFixture, GuestNet) {
    let (f, device) = networked(guest, &waiting(), config).await;
    (f, GuestNet::start(device))
}

/// Lets the guest's harness answer, which ends the run.
fn go(f: &RunFixture) {
    std::fs::write(linux_harness(f).join("go"), "").expect("go");
}

/// The one session of `f`.
fn only_session(f: &RunFixture) -> SessionId {
    let listed = f.sessions().list().expect("listed");
    let [Listed::Record(record)] = listed.as_slice() else {
        panic!("one session: {listed:?}");
    };
    record.id
}

/// The policy of the VM disk of the session `id`.
fn disk_policy(f: &RunFixture, id: &SessionId) -> DiskPolicy {
    let record = f.record(id);
    let disk = record.vm_disk().expect("a VM session");
    VmStore::new(f.context(&[]).dirs(), pandra_image::WRITER_VERSION)
        .read_policy(disk)
        .expect("the disk's policy")
}

/// `policy allow host SESSION DESTINATION...` for the session only.
async fn allow(
    f: &RunFixture,
    session: &SessionId,
    destinations: &[&str],
) -> Result<PolicyDocument, OpError> {
    allow_in(f, &f.context(&[]), session, destinations).await
}

/// [`allow`] in `cx`.
async fn allow_in(
    f: &RunFixture,
    cx: &pandra_ops::Context,
    session: &SessionId,
    destinations: &[&str],
) -> Result<PolicyDocument, OpError> {
    let request = PolicyAllowHost {
        session: session.to_string(),
        destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
        save: SavePolicy::SessionOnly,
    };
    policy_allow_host_in(cx, request, f.temp.path()).await
}

/// `policy list SESSION`.
async fn list(f: &RunFixture, session: &SessionId) -> Result<PolicyDocument, OpError> {
    policy_ls_in(&f.context(&[]), &session.to_string(), f.temp.path()).await
}

/// Waits until the run of the one session of `f` takes policy calls, which it does once its VM
/// booted and its harness is ready, and returns the session.
async fn served(f: &RunFixture) -> SessionId {
    harness_started(f).await;
    let session = only_session(f);
    served_session(f, &session).await;
    session
}

/// Waits until the run that took `session` takes policy calls, and returns the policy it
/// reports.
pub(super) async fn served_session(f: &RunFixture, session: &SessionId) -> PolicyDocument {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            // Until the run took the session and its harness named the conversation, the session
            // is not active, and a listing plans the idle session's resume.
            if f.record(session).state != pandra_protocol::SessionState::Active {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            match list(f, session).await {
                Ok(document) if document.run_id.is_some() => return document,
                Ok(_) => {}
                Err(error) if error.code() == ErrorCode::SessionBusy => {}
                Err(error) => panic!(
                    "the policy of a starting run: {error}; the run's events:\n{}",
                    f.events()
                ),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run took policy calls")
}

/// Each destination of `document`'s network with its source.
fn sources(document: &PolicyDocument) -> Vec<(String, String)> {
    document
        .network
        .as_ref()
        .expect("a network")
        .destinations
        .iter()
        .map(|d| (d.destination.clone(), d.source.clone()))
        .collect()
}

/// A listener on the host's loopback that answers each connection with `from the host`, and its
/// port.
async fn host_listener() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let port = listener.local_addr().expect("its address").port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.write_all(b"from the host").await;
        }
    });
    port
}

/// What the guest reads from the host's loopback at `port`, or how its connection failed.
async fn reach(net: &GuestNet, port: u16) -> Result<String, std::io::ErrorKind> {
    let mut stream = net
        .connect(SocketAddrV4::new([127, 0, 0, 1].into(), port))
        .await
        .map_err(|error| error.kind())?;
    let mut text = String::new();
    stream
        .read_to_string(&mut text)
        .await
        .map_err(|error| error.kind())?;
    Ok(text)
}

/// A running session's approval reaches its VM at once, is kept in the disk's policy, and is
/// listed as approved: an address the rules refused is reached, and a name they refused is
/// looked up.
#[tokio::test]
async fn a_running_session_is_allowed_at_once() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let port = host_listener().await;
    let drive = async {
        let session = served(&f).await;
        let before = (
            reach(&net, port).await,
            net.resolve("api.example.test").await,
        );
        let address = format!("127.0.0.1:{port}");
        let document = allow(&f, &session, &[&address, "api.example.test"])
            .await
            .expect("allowed");
        let after = (
            reach(&net, port).await,
            net.resolve("api.example.test").await,
        );
        let kept = disk_policy(&f, &session);
        go(&f);
        (session, address, before, document, after, kept)
    };

    let (outcome, (session, address, before, document, after, kept)) =
        tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    assert_eq!(
        before,
        (
            Err(std::io::ErrorKind::ConnectionRefused),
            DnsAnswer::NoSuchName
        )
    );
    assert_eq!(after.0, Ok("from the host".to_owned()));
    assert_ne!(after.1, DnsAnswer::NoSuchName, "the name is looked up");
    assert_eq!(document.session_id, session);
    let approved: Vec<(String, String)> = sources(&document)
        .into_iter()
        .filter(|(_, source)| source == "approved for the session")
        .collect();
    assert_eq!(
        approved,
        [
            (address.clone(), "approved for the session".to_owned()),
            (
                "api.example.test:443".to_owned(),
                "approved for the session".to_owned()
            ),
        ]
    );
    assert_eq!(
        kept.allowed_hosts.into_iter().collect::<Vec<_>>(),
        [address, "api.example.test:443".to_owned()]
    );
}

/// The guest's end of the next run's network, once the run made it, without blocking the
/// runtime the run shares.
pub(super) async fn next_device(
    devices: &std::sync::mpsc::Receiver<std::os::fd::OwnedFd>,
) -> std::os::fd::OwnedFd {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(device) = devices.try_recv() {
                return device;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the run made its network")
}

/// A finished VM run of `f`, whose guest refuses nothing, and its session.
async fn finished_run(f: &RunFixture) -> SessionId {
    let drive = async {
        harness_started(f).await;
        go(f);
    };
    let (outcome, ()) = tokio::join!(f.run(vm_request()), drive);
    f.assert_ok(&outcome);
    // The next run's harness waits for its own.
    std::fs::remove_file(linux_harness(f).join("go")).expect("the go file");
    only_session(f)
}

/// An approval for an idle session is kept in its disk's policy, `policy list` shows it as what
/// a resume would start with, and the resume reaches it from its start.
#[tokio::test]
async fn an_idle_approval_is_kept_and_a_resume_reaches_it() {
    let guest = TempDir::new();
    let (f, devices) = networked_runs(&guest, &waiting(), "", None).await;
    let port = host_listener().await;
    let session = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    let address = format!("127.0.0.1:{port}");

    let document = allow(&f, &session, &[&address]).await.expect("allowed");
    let idle = list(&f, &session).await.expect("listed");

    assert_eq!((document.run_id, document.network), (None, None));
    assert_eq!(
        disk_policy(&f, &session)
            .allowed_hosts
            .into_iter()
            .collect::<Vec<_>>(),
        std::slice::from_ref(&address)
    );
    assert_eq!(idle.run_id, None);
    let approved = (address.clone(), "approved for the session".to_owned());
    assert!(sources(&idle).contains(&approved), "{idle:?}");

    let drive = async {
        let net = GuestNet::start(next_device(&devices).await);
        let reached = reach(&net, port).await;
        let running = served_session(&f, &session).await;
        go(&f);
        (reached, running)
    };
    let (outcome, (reached, running)) = tokio::join!(f.resume(resume_request(&session)), drive);

    f.assert_ok(&outcome);
    assert_eq!(reached, Ok("from the host".to_owned()));
    assert!(sources(&running).contains(&approved), "{running:?}");
}

/// An approval for an idle session needs no plan of its resume: one whose package is gone is
/// recorded, while `policy list`, which plans the resume, fails as the resume would.
#[tokio::test]
async fn an_idle_session_that_cannot_be_planned_is_recorded() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    remove_tree(&f.data_dir().join("store/packages")).expect("drop the read-only packages");

    allow(&f, &session, &["api.example.test"])
        .await
        .expect("allowed");
    let listed = list(&f, &session).await;

    assert_eq!(
        disk_policy(&f, &session)
            .allowed_hosts
            .into_iter()
            .collect::<Vec<_>>(),
        ["api.example.test:443"]
    );
    assert_eq!(
        listed.map(drop).map_err(|error| error.code()),
        Err(ErrorCode::PackageMissing)
    );
}

/// An approval allows exactly the destination given: a name is not its subdomains, and a
/// wildcard is not its own domain.
#[tokio::test]
async fn what_was_written_is_what_is_allowed() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let drive = async {
        let session = served(&f).await;
        allow(&f, &session, &["api.example.test"])
            .await
            .expect("allowed");
        let exact = net.resolve("www.example.test").await;
        allow(&f, &session, &["*.example.test"])
            .await
            .expect("allowed");
        let wildcard = (
            net.resolve("ftp.example.test").await,
            net.resolve("example.test").await,
        );
        go(&f);
        (exact, wildcard)
    };

    let (outcome, (exact, wildcard)) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    assert_eq!(exact, DnsAnswer::NoSuchName);
    assert_ne!(
        wildcard.0,
        DnsAnswer::NoSuchName,
        "a subdomain is looked up"
    );
    assert_eq!(wildcard.1, DnsAnswer::NoSuchName);
}

/// A session on the host backend has no policy to list or change.
#[tokio::test]
async fn a_host_session_has_no_policy() {
    let f = RunFixture::new().await;
    let outcome = f.run(crate::common::runs::request()).await;
    f.assert_ok(&outcome);
    let session = only_session(&f);

    let refusals = [
        allow(&f, &session, &["api.example.test"]).await,
        list(&f, &session).await,
    ];

    for refusal in refusals {
        let error = refusal.expect_err("a host session");
        assert_eq!(
            (error.code(), error.exit_code()),
            (ErrorCode::UsageError, 2)
        );
        assert_eq!(
            error.to_string(),
            format!(
                "session {} runs on the host backend and has no policy",
                session.short()
            )
        );
    }
}

/// A destination that does not parse refuses the whole request before anything is written.
#[tokio::test]
async fn an_invalid_destination_changes_nothing() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;

    let error = allow(&f, &session, &["ok.example.test", "*.com"])
        .await
        .expect_err("*.com is no destination");

    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(disk_policy(&f, &session), DiskPolicy::default());
}

/// A nested invocation cannot change a session's policy, and gets the command for the user;
/// it can list it.
#[tokio::test]
async fn a_nested_invocation_is_refused() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    // The agent's environment chose the configuration file, which the user's shell may not.
    let file = f.options().config_file.expect("a configuration file");
    let nested = f.context_with(
        pandra_ops::ContextOptions {
            config_file: None,
            ..f.options()
        },
        &[
            (
                "PANDRA_RUN_ID",
                "0123456789abcdef0123456789abcdef".to_owned(),
            ),
            ("PANDRA_CONFIG_FILE", file.display().to_string()),
        ],
    );

    let error = allow_in(&f, &nested, &session, &["api.example.test"])
        .await
        .expect_err("nested");
    let listed = policy_ls_in(&nested, &session.to_string(), f.temp.path()).await;

    assert_eq!(
        (error.code(), error.exit_code()),
        (ErrorCode::NestedRefused, 1)
    );
    let steps = error.to_error_object().remediation;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].needs_user);
    let command = steps[0].command.clone().expect("a command");
    assert!(
        command.ends_with(&format!(
            "--config-file {} policy allow host {session} api.example.test",
            file.display()
        )),
        "{command}"
    );
    assert_eq!(disk_policy(&f, &session), DiskPolicy::default());
    assert!(listed.is_ok(), "{listed:?}");

    // The user runs the step as printed, outside the run.
    let out = step_command(&f, guest.path(), &command)
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        disk_policy(&f, &session)
            .allowed_hosts
            .into_iter()
            .collect::<Vec<_>>(),
        ["api.example.test:443"]
    );
}

/// The run that owns `session`, and its owner's socket.
fn owner_of(f: &RunFixture, session: &SessionId) -> (RunId, std::path::PathBuf) {
    let run = f.record(session).owner.expect("an owner");
    let record = f
        .sessions()
        .read_run(&run)
        .expect("readable")
        .expect("the run's record");
    (run, record.socket.expect("a socket").into())
}

/// The disk's policy is written before the rules change: a write that fails allows nothing.
#[tokio::test]
async fn the_policy_is_written_first() {
    use std::os::unix::fs::PermissionsExt as _;
    if pandra_test_support::skip_as_root() {
        return;
    }
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let port = host_listener().await;
    let drive = async {
        let session = served(&f).await;
        let disk = f.record(&session).vm_disk().expect("a disk").clone();
        let dir = f.data_dir().join("vm/disks").join(disk.as_str());
        let mode = std::fs::metadata(&dir)
            .expect("the disk's directory")
            .permissions();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("read-only");
        let refused = allow(&f, &session, &[&format!("127.0.0.1:{port}")]).await;
        std::fs::set_permissions(&dir, mode).expect("restored");
        let reached = reach(&net, port).await;
        let kept = disk_policy(&f, &session);
        go(&f);
        (refused, reached, kept)
    };

    let (outcome, (refused, reached, kept)) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(reached, Err(std::io::ErrorKind::ConnectionRefused));
    assert_eq!(kept, DiskPolicy::default());
}

/// `count` distinct destinations, for a disk at its bound.
fn many(count: usize) -> std::collections::BTreeSet<String> {
    (0..count)
        .map(|i| format!("h{i}.example.test:443"))
        .collect()
}

/// A disk keeps at most 1,000 approved destinations, whether the session is idle or running; a
/// destination it lists already is accepted at the bound.
#[tokio::test]
async fn the_cap_is_kept() {
    let guest = TempDir::new();
    let (f, devices) = networked_runs(&guest, &waiting(), "", None).await;
    let session = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    let full = DiskPolicy {
        allowed_hosts: many(1000),
        network: None,
    };
    let disk = f.record(&session).vm_disk().expect("a disk").clone();
    VmStore::new(f.context(&[]).dirs(), pandra_image::WRITER_VERSION)
        .write_policy(&disk, &full)
        .expect("a full policy");
    let message = format!(
        "session {} keeps at most 1000 approved destinations; allow a wildcard such as `*.example.com`, or a wider preset with `pandra policy network-preset`",
        session.short()
    );

    let idle = allow(&f, &session, &["one.more.test"]).await;
    let listed_again = allow(&f, &session, &["h7.example.test"]).await;
    let drive = async {
        drop(next_device(&devices).await);
        served_session(&f, &session).await;
        let running = allow(&f, &session, &["one.more.test"]).await;
        go(&f);
        running
    };
    let (outcome, running) = tokio::join!(f.resume(resume_request(&session)), drive);

    f.assert_ok(&outcome);
    for (row, refused) in [("idle", idle), ("running", running)] {
        let error = refused.expect_err(row);
        assert_eq!(
            (error.code(), error.exit_code()),
            (ErrorCode::UsageError, 2),
            "{row}"
        );
        assert_eq!(error.to_string(), message, "{row}");
    }
    assert!(listed_again.is_ok(), "{listed_again:?}");
    assert_eq!(disk_policy(&f, &session), full);
}

/// The owner of a VM run lists the policy methods in its `hello`; a host run's owner does not.
#[tokio::test]
async fn hello_lists_the_policy_methods_with_a_vm() {
    let methods = [
        ControlMethod::AllowHosts,
        ControlMethod::RemoveHosts,
        ControlMethod::SetNetwork,
        ControlMethod::Policy,
    ];
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let drive = async {
        let session = served(&f).await;
        let (_, socket) = owner_of(&f, &session);
        let client = ControlClient::connect(&socket).await.expect("connect");
        let served = methods.map(|method| client.serves(method));
        go(&f);
        served
    };
    let (outcome, vm) = tokio::join!(f.run(vm_request()), drive);
    f.assert_ok(&outcome);

    let host = RunFixture::with_scenario(&waiting()).await;
    let drive = async {
        let session = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(Listed::Record(record)) =
                    host.sessions().list().expect("listed").first()
                    && record.owner.is_some()
                {
                    return record.id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("a run owns the session");
        let (_, socket) = owner_of(&host, &session);
        let client = ControlClient::connect(&socket).await.expect("connect");
        let served = methods.map(|method| client.serves(method));
        std::fs::write(host.harness().path_dir().join("go"), "").expect("go");
        served
    };
    let (outcome, on_host) = tokio::join!(host.run(crate::common::runs::request()), drive);
    host.assert_ok(&outcome);

    assert_eq!((vm, on_host), ([true; 4], [false; 4]));
}

/// A run that waits for its harness's background work still answers a change at once.
#[tokio::test]
async fn a_change_during_the_background_wait() {
    use pandra_test_support::{Scenario, Step, background_tasks, follow_up, local_agent};
    let mut steps = vec![
        Step::WaitFile("go".to_owned()),
        Step::Emit(background_tasks(&[])),
    ];
    steps.extend(follow_up("DONE", serde_json::json!({})));
    let scenario = Scenario::background(&[background_tasks(&[local_agent("a")])], "NONE", steps);
    let guest = TempDir::new();
    let (f, device) = networked(&guest, &scenario, "").await;
    let net = GuestNet::start(device);
    let port = host_listener().await;
    let drive = async {
        harness_started(&f).await;
        f.waiting_for_background().await;
        let session = only_session(&f);
        let allowed = allow(&f, &session, &[&format!("127.0.0.1:{port}")]).await;
        let reached = reach(&net, port).await;
        go(&f);
        (allowed, reached)
    };

    let (outcome, (allowed, reached)) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    assert!(allowed.is_ok(), "{allowed:?}");
    assert_eq!(reached, Ok("from the host".to_owned()));
}

/// While a resume's VM is still starting, a change is `session_busy` with the command to run
/// again, which then succeeds.
#[tokio::test]
async fn a_starting_vm_is_busy() {
    let guest = TempDir::new();
    let gate = guest.path().join("answer");
    std::fs::write(&gate, "").expect("the guest answers");
    let (f, devices) = networked_runs(&guest, &waiting(), "", Some(&gate)).await;
    let port = host_listener().await;
    let session = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    std::fs::remove_file(&gate).expect("the guest stops answering");
    let address = format!("127.0.0.1:{port}");
    let drive = async {
        let net = GuestNet::start(next_device(&devices).await);
        // The resume takes the session before its VM boots; until then the disk reads as busy.
        let busy = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                // Until the resume takes the session, a change is the idle session's.
                if f.record(&session).owner.is_none() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                match allow(&f, &session, &[&address]).await {
                    Err(error) if !error.to_error_object().remediation.is_empty() => {
                        return error;
                    }
                    Err(error) if error.code() == ErrorCode::SessionBusy => {}
                    other => panic!("busy while starting: {other:?}"),
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the starting VM was seen");
        std::fs::write(&gate, "").expect("the guest answers");
        served_session(&f, &session).await;
        // The step as printed, through the binary.
        let step = busy.to_error_object().remediation[0]
            .command
            .clone()
            .expect("a command");
        let again = tokio::process::Command::from(step_command(&f, guest.path(), &step))
            .output()
            .await
            .expect("the step ran");
        let reached = reach(&net, port).await;
        go(&f);
        (busy, again, reached)
    };

    let (outcome, (busy, again, reached)) = tokio::join!(f.resume(resume_request(&session)), drive);

    f.assert_ok(&outcome);
    assert_eq!((busy.code(), busy.exit_code()), (ErrorCode::SessionBusy, 1));
    assert_eq!(
        busy.to_string(),
        format!("the VM of session {} is still starting", session.short())
    );
    let steps = busy.to_error_object().remediation;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0].description, "Run it again in a moment");
    let command = steps[0].command.clone().expect("a command");
    assert!(
        command.ends_with(&format!("policy allow host {session} {address}")),
        "{command}"
    );
    assert_eq!(
        again.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&again.stdout),
        format!("allowed {address}\n")
    );
    assert_eq!(reached, Ok("from the host".to_owned()));
}

/// Creates two sessions that share the home, the workspace, and the VM disk of `first`, each
/// with a conversation to resume, in a run of their own that ends.
async fn sharing_sessions(f: &RunFixture, first: &SessionId) -> [SessionId; 2] {
    sharing_many(f, first, 2)
        .await
        .try_into()
        .expect("two sessions")
}

/// `count` sessions that share the home, the workspace, and the VM disk of `first`, as
/// [`sharing_sessions`] makes them.
pub(super) async fn sharing_many(
    f: &RunFixture,
    first: &SessionId,
    count: usize,
) -> Vec<SessionId> {
    use pandra_ops::testing::begin_root;
    use pandra_ops::{NewSession, PlannedWorkspace, RunOwner, SessionPackage, allocate_session_id};
    use pandra_protocol::InteractionMode;
    use pandra_state::{LockAttempt, NativeConversation};

    let cx = f.context(&[]);
    let owner = RunOwner::start_in(&cx, f.temp.path()).expect("an owner");
    let mut run = begin_root(&cx, &owner, InteractionMode::Tui, None).expect("begin");
    let LockAttempt::Acquired(lock) = f.sessions().try_lock_session(first).expect("tried") else {
        panic!("session {first} is free");
    };
    run.activate_session(&cx, first, lock).expect("activated");
    let mut created = Vec::new();
    for _ in 0..count {
        let shared = run.session(first).clone();
        let new = NewSession {
            id: allocate_session_id().expect("an ID"),
            name: None,
            agent: shared.agent.clone(),
            target: None,
            harness: shared.harness,
            workspace: PlannedWorkspace::Generated,
            package: SessionPackage::Stored,
            lineage: None,
            instructions_mode: None,
            added_instructions: Vec::new(),
            environment: None,
            shares_with: Some(*first),
            preload: None,
            vm: shared.vm.clone(),
        };
        let id = run.create_session(&cx, new).await.expect("created");
        run.update_session(&cx, &id, |record| {
            record.conversation = Some(NativeConversation {
                id: id.as_uuid(),
                path: None,
            });
            record.resumable = true;
        })
        .expect("a conversation");
        created.push(id);
    }
    run.finish(&cx, crate::common::sessions::COMPLETED)
        .expect("finished");
    created
}

/// Sessions that share a VM disk share its approvals: a change named for any of them reaches
/// the run that uses the disk, and removing the session the approvals were made in, while
/// another runs, keeps them for the others without stopping it.
#[tokio::test]
async fn removing_a_session_keeps_the_disks_approvals() {
    let guest = TempDir::new();
    let (f, devices) = networked_runs(&guest, &waiting(), "", None).await;
    let (first, second) = (host_listener().await, host_listener().await);
    let a = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    let [b, c] = sharing_sessions(&f, &a).await;
    let (to_first, to_second) = (format!("127.0.0.1:{first}"), format!("127.0.0.1:{second}"));
    let drive = async {
        let net = GuestNet::start(next_device(&devices).await);
        let running = served_session(&f, &c).await;
        let named_a = allow(&f, &a, &[&to_first]).await.expect("allowed for A");
        let named_b = allow(&f, &b, &[&to_second]).await.expect("allowed for B");
        let removed = pandra_ops::session::remove_session_in(
            &f.context(&[]),
            &a,
            pandra_ops::Force::No,
            f.temp.path(),
        )
        .await;
        let reached = (reach(&net, first).await, reach(&net, second).await);
        let listed = list(&f, &b).await.expect("B's policy");
        go(&f);
        (running, named_a, named_b, removed, reached, listed)
    };

    let (outcome, (running, named_a, named_b, removed, reached, listed)) =
        tokio::join!(f.resume(resume_request(&c)), drive);

    f.assert_ok(&outcome);
    let run = running.run_id;
    assert_eq!((named_a.session_id, named_a.run_id), (a, run));
    assert_eq!((named_b.session_id, named_b.run_id), (b, run));
    assert!(removed.is_ok(), "{removed:?}");
    let ok = Ok("from the host".to_owned());
    assert_eq!(reached, (ok.clone(), ok));
    let approved = |address: &str| (address.to_owned(), "approved for the session".to_owned());
    for document in [listed, list(&f, &b).await.expect("B's policy, idle")] {
        let shown = sources(&document);
        assert!(
            shown.contains(&approved(&to_first)) && shown.contains(&approved(&to_second)),
            "{document:?}"
        );
    }
}

/// `policy list` of a running session shows its preset, each destination with what put it there,
/// and the refused destinations with the command that allows each, none for the guest's own
/// network.
#[tokio::test]
async fn policy_list_of_a_running_session() {
    let guest = TempDir::new();
    let (f, net) = fixture(
        &guest,
        "[policy]\nallow-hosts = [\"config.example.test\"]\n",
    )
    .await;
    let drive = async {
        let session = served(&f).await;
        let lookup = net.resolve("refused.example.test").await;
        let gateway = net
            .connect(SocketAddrV4::new([192, 168, 127, 1].into(), 22))
            .await
            .map(drop)
            .map_err(|error| error.kind());
        let listed = list(&f, &session).await.expect("listed");
        go(&f);
        (session, lookup, gateway, listed)
    };
    let mut request = vm_request();
    request.options.vm.allow_hosts = vec!["flag.example.test:8443".parse().expect("a host")];

    let (outcome, (session, lookup, gateway, listed)) = tokio::join!(f.run(request), drive);

    f.assert_ok(&outcome);
    assert_eq!(lookup, DnsAnswer::NoSuchName);
    assert!(gateway.is_err(), "{gateway:?}");
    let network = listed.network.as_ref().expect("a network");
    assert_eq!(network.preset, pandra_protocol::NetworkPreset::Minimal);
    assert_eq!(
        sources(&listed),
        [
            ("api.anthropic.com:443".to_owned(), "login".to_owned()),
            ("config.example.test:443".to_owned(), "config".to_owned()),
            (
                "flag.example.test:8443".to_owned(),
                "--allow-host".to_owned()
            ),
        ]
    );
    let refused: Vec<(String, Option<u16>, Option<String>)> = listed
        .refused
        .destinations
        .iter()
        .map(|d| (d.host.clone(), d.port, d.allow_command.clone()))
        .collect();
    let [(name, None, Some(command)), (address, Some(22), None)] = refused.as_slice() else {
        panic!("a refused name and the gateway: {refused:?}");
    };
    assert_eq!(
        (name.as_str(), address.as_str()),
        ("refused.example.test", "192.168.127.1")
    );
    assert!(
        command.ends_with(&format!("policy allow host {session} refused.example.test")),
        "{command}"
    );
}

/// `policy list` of an idle session that has no conversation yet shows what a resume would
/// start with: it reads neither the session's state nor its conversation.
#[tokio::test]
async fn policy_list_of_a_session_without_a_conversation() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    let sessions = f.sessions();
    let pandra_state::LockAttempt::Acquired(lock) =
        sessions.try_lock_session(&session).expect("tried")
    else {
        panic!("the session is free");
    };
    let mut record = f.record(&session);
    record.conversation = None;
    sessions.update(&lock, &record).expect("rewritten");
    drop(lock);

    let listed = list(&f, &session).await.expect("listed");

    assert_eq!(listed.run_id, None);
    assert_eq!(
        listed.network.map(|network| network.preset),
        Some(pandra_protocol::NetworkPreset::Minimal)
    );
}

/// `session inspect` shows the destinations approved for a session's VM disk and the preset
/// recorded for it, for the session and for one that shares its disk.
#[tokio::test]
async fn inspect_shows_the_approvals() {
    use pandra_ops::session::{InspectSessionsRequest, session_inspect};
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    let [sharing, _] = sharing_sessions(&f, &session).await;
    allow(&f, &session, &["example.com"])
        .await
        .expect("allowed");
    let disk = f.record(&session).vm_disk().expect("a disk").clone();
    let store = VmStore::new(f.context(&[]).dirs(), pandra_image::WRITER_VERSION);
    let mut policy = store.read_policy(&disk).expect("the policy");
    policy.network = Some(pandra_protocol::NetworkPreset::Open);
    store
        .write_policy(&disk, &policy)
        .expect("a recorded preset");

    let inspected = session_inspect(
        &f.context(&[]),
        InspectSessionsRequest {
            sessions: vec![session.to_string(), sharing.to_string()],
            run: None,
        },
    )
    .await
    .expect("inspected");

    let shown: Vec<(Vec<String>, Option<pandra_protocol::NetworkPreset>)> = inspected
        .sessions
        .iter()
        .map(|detail| {
            (
                detail.backend.approved_hosts.clone(),
                detail.backend.recorded_network,
            )
        })
        .collect();
    let expected = (
        vec!["example.com:443".to_owned()],
        Some(pandra_protocol::NetworkPreset::Open),
    );
    assert_eq!(shown, [expected.clone(), expected]);
}
