//! `policy network-preset`: a running session's preset is widened at once with its approvals kept and
//! never narrowed, an idle session's is recorded whatever it is, and a resume starts from the
//! recorded preset unless `--network-preset` says otherwise.

use pandra_ops::{PolicyNetworkRequest, policy_network_in};
use pandra_protocol::{ErrorCode, IssueCode, NetworkPreset, PolicyDocument, SessionId};
use pandra_test_support::{DnsAnswer, GuestNet, TempDir};

use pandra_ops::{ControlClient, ControlError};

use super::{
    allow, disk_policy, finished_run, fixture, go, host_listener, list, owner_of, reach, served,
    sources,
};
use crate::common::runs::RunFixture;
use crate::common::vm::{networked, step_command, vm_request, waiting};

/// `policy network-preset SESSION PRESET`.
pub(super) async fn set(
    f: &RunFixture,
    session: &SessionId,
    preset: NetworkPreset,
) -> Result<PolicyDocument, pandra_ops::OpError> {
    let request = PolicyNetworkRequest {
        session: session.to_string(),
        preset,
    };
    policy_network_in(&f.context(&[]), request, f.temp.path()).await
}

/// A run under `preset`.
fn under(preset: NetworkPreset) -> pandra_ops::RunRequest {
    let mut request = vm_request();
    request.options.vm.network = Some(preset);
    request
}

/// Widening a running session to `open` reaches a name its preset refused, keeps what was
/// approved, and records the preset for the disk.
#[tokio::test]
async fn open_reaches_what_was_refused() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let port = host_listener().await;
    let drive = async {
        let session = served(&f).await;
        allow(&f, &session, &[&format!("127.0.0.1:{port}")])
            .await
            .expect("allowed");
        let before = net.resolve("public.example.test").await;
        let document = set(&f, &session, NetworkPreset::Open).await;
        let after = net.resolve("public.example.test").await;
        let reached = reach(&net, port).await;
        let kept = disk_policy(&f, &session);
        go(&f);
        (before, document, after, reached, kept)
    };

    let (outcome, (before, document, after, reached, kept)) =
        tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    assert_eq!(before, DnsAnswer::NoSuchName);
    let document = document.expect("widened");
    assert_eq!(
        document.network.map(|network| network.preset),
        Some(NetworkPreset::Open)
    );
    assert_ne!(after, DnsAnswer::NoSuchName, "the name is looked up");
    assert_eq!(reached, Ok("from the host".to_owned()));
    assert_eq!(kept.network, Some(NetworkPreset::Open));
}

/// A preset widened while running lists every destination approved before as approved.
#[tokio::test]
async fn approvals_survive_a_rebuild() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let drive = async {
        let session = served(&f).await;
        allow(&f, &session, &["api.example.test"])
            .await
            .expect("allowed");
        let document = set(&f, &session, NetworkPreset::Balanced).await;
        go(&f);
        document
    };

    let (outcome, document) = tokio::join!(f.run(vm_request()), drive);

    f.assert_ok(&outcome);
    let document = document.expect("widened");
    assert_eq!(
        document.network.as_ref().map(|network| network.preset),
        Some(NetworkPreset::Balanced)
    );
    let shown = sources(&document);
    assert!(
        shown.contains(&(
            "api.example.test:443".to_owned(),
            "approved for the session".to_owned()
        )),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|(_, source)| source == "balanced"),
        "{shown:?}"
    );
}

/// A wider preset whose network cannot be planned, here for an agent's server at an IPv6
/// address, answers the plan's error, running or idle, and changes nothing.
#[tokio::test]
async fn a_wider_preset_that_cannot_be_planned_answers_its_error() {
    let scenario = waiting().with_mcp_status(vec![vec![
        serde_json::json!({"name": "v6", "status": "connected"}),
    ]]);
    let guest = TempDir::new();
    let (f, device) = networked(&guest, &scenario, "").await;
    let _net = GuestNet::start(device);
    f.define("\n[mcp-servers.v6]\nurl = \"https://[2001:db8::1]:8443/mcp\"\n");
    let drive = async {
        let session = served(&f).await;
        let refused = set(&f, &session, NetworkPreset::Minimal).await;
        let listed = list(&f, &session).await.expect("listed");
        go(&f);
        (session, refused, listed)
    };

    let (outcome, (session, running, listed)) =
        tokio::join!(f.run(under(NetworkPreset::Strict)), drive);
    let idle = set(&f, &session, NetworkPreset::Minimal).await;

    f.assert_ok(&outcome);
    for (row, refused) in [("running", running), ("idle", idle)] {
        let error = refused.expect_err(row).to_error_object();
        assert_eq!(error.code, ErrorCode::PreflightFailed, "{row}");
        assert_eq!(
            error
                .issues
                .iter()
                .map(|issue| issue.code)
                .collect::<Vec<_>>(),
            [IssueCode::ValueInvalid],
            "{row}"
        );
    }
    assert_eq!(
        listed.network.map(|network| network.preset),
        Some(NetworkPreset::Strict)
    );
    assert_eq!(disk_policy(&f, &session).network, None);
}

/// A running session's preset is never narrowed, and the refusal's step, run once the session
/// is idle, records the narrower preset; the same preset is accepted.
#[tokio::test]
async fn narrowing_a_running_session_is_refused() {
    let guest = TempDir::new();
    let (f, net) = fixture(&guest, "").await;
    let drive = async {
        let session = served(&f).await;
        let narrowed = set(&f, &session, NetworkPreset::Minimal).await;
        // The owner checks again what a client asks of it directly.
        let (run, socket) = owner_of(&f, &session);
        let mut client = ControlClient::connect(&socket).await.expect("connect");
        let direct = client.set_network(&run, NetworkPreset::Minimal).await;
        // Seen after both refusals and before the same preset is set again, which would hide a
        // narrowing written.
        let lookup = net.resolve("public.example.test").await;
        let kept = disk_policy(&f, &session);
        let same = set(&f, &session, NetworkPreset::Open).await;
        go(&f);
        (session, narrowed, direct, same, lookup, kept)
    };

    let (outcome, (session, narrowed, direct, same, lookup, kept)) =
        tokio::join!(f.run(under(NetworkPreset::Open)), drive);

    f.assert_ok(&outcome);
    let error = narrowed.expect_err("narrower");
    assert_eq!(
        (error.code(), error.exit_code()),
        (ErrorCode::UsageError, 2)
    );
    assert_eq!(
        error.to_string(),
        format!(
            "session {} is running with network open; while it runs the preset can only be widened (strict, minimal, balanced, open)",
            session.short()
        )
    );
    let Err(ControlError::Failed(owners)) = direct else {
        panic!("the owner refused it: {direct:?}");
    };
    assert_eq!(owners.code, ErrorCode::UsageError);
    assert!(same.is_ok(), "{same:?}");
    assert_ne!(lookup, DnsAnswer::NoSuchName, "the rules stayed open");
    assert_eq!(kept.network, None, "the refused preset was not recorded");
    let steps = error.to_error_object().remediation;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(
        steps[0].description,
        "Run it again when the session is not running"
    );
    let command = steps[0].command.clone().expect("a command");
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
        String::from_utf8_lossy(&out.stdout),
        "network-preset minimal\n"
    );
    assert_eq!(
        disk_policy(&f, &session).network,
        Some(NetworkPreset::Minimal)
    );
}

/// An idle session takes any preset, a narrower one included, and a resume starts from the one
/// recorded unless `--network-preset` says otherwise, which records nothing.
#[tokio::test]
async fn an_idle_session_takes_any_preset_and_a_resume_uses_it() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "[policy]\nnetwork-preset = \"balanced\"\n").await;
    let session = finished_run(&f).await;

    let narrowed = set(&f, &session, NetworkPreset::Strict)
        .await
        .expect("recorded");
    let opened = set(&f, &session, NetworkPreset::Open)
        .await
        .expect("recorded");
    let resumed = list(&f, &session).await.expect("listed");
    let mut flagged = crate::common::vm::resume_request(&session);
    flagged.options.vm.network = Some(NetworkPreset::Minimal);
    let flagged = pandra_ops::dry_run_resume(&f.context(&[]), flagged)
        .await
        .expect("planned");

    let preset = |document: &PolicyDocument| document.network.as_ref().map(|n| n.preset);
    assert_eq!(preset(&narrowed), Some(NetworkPreset::Strict));
    assert_eq!(preset(&opened), Some(NetworkPreset::Open));
    assert_eq!(preset(&resumed), Some(NetworkPreset::Open));
    assert_eq!(
        flagged.plan.network.map(|network| network.preset),
        Some(NetworkPreset::Minimal)
    );
    assert_eq!(disk_policy(&f, &session).network, Some(NetworkPreset::Open));
}
