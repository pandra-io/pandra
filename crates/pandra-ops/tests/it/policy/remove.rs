//! `pandra policy remove host`: the approvals of a session's VM disk taken back, at once in the
//! run that uses the disk and for every later run on it.

use pandra_ops::{
    PolicyNetworkRequest, PolicyRemoveHost, policy_network_in, policy_remove_host_in,
};
use pandra_protocol::NetworkPreset;

use super::*;

/// `policy remove host SESSION DESTINATION...` in `cx`.
async fn remove_in(
    f: &RunFixture,
    cx: &pandra_ops::Context,
    session: &SessionId,
    destinations: &[&str],
) -> Result<PolicyDocument, OpError> {
    let request = PolicyRemoveHost {
        session: session.to_string(),
        destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
    };
    policy_remove_host_in(cx, request, f.temp.path()).await
}

/// [`remove_in`] in the fixture's own context.
async fn remove(
    f: &RunFixture,
    session: &SessionId,
    destinations: &[&str],
) -> Result<PolicyDocument, OpError> {
    remove_in(f, &f.context(&[]), session, destinations).await
}

/// The destinations the disk of `session` keeps approved.
fn kept(f: &RunFixture, session: &SessionId) -> Vec<String> {
    disk_policy(f, session).allowed_hosts.into_iter().collect()
}

/// A running session's removal is refused at the next lookup and connection, for a destination
/// approved before the run started and one approved while it runs, also after the preset is
/// widened, and leaves the disk's policy without them.
#[tokio::test]
async fn a_removed_destination_is_refused_at_once() {
    let guest = TempDir::new();
    let (f, devices) = networked_runs(&guest, &waiting(), "", None).await;
    let port = host_listener().await;
    let session = finished_run(&f).await;
    drop(devices.recv().expect("the first run's device"));
    let address = format!("127.0.0.1:{port}");
    allow(&f, &session, &[&address, "before.example.test"])
        .await
        .expect("allowed while idle");

    let drive = async {
        let net = GuestNet::start(next_device(&devices).await);
        served_session(&f, &session).await;
        allow(&f, &session, &["during.example.test"])
            .await
            .expect("allowed while running");
        let allowed = (
            reach(&net, port).await,
            net.resolve("before.example.test").await,
            net.resolve("during.example.test").await,
        );
        let document = remove(
            &f,
            &session,
            &[&address, "before.example.test", "during.example.test"],
        )
        .await
        .expect("removed");
        let removed = (
            reach(&net, port).await,
            net.resolve("before.example.test").await,
            net.resolve("during.example.test").await,
        );
        // A wider preset, planned when the run started, does not bring a removal back.
        let request = PolicyNetworkRequest {
            session: session.to_string(),
            preset: NetworkPreset::Balanced,
        };
        policy_network_in(&f.context(&[]), request, f.temp.path())
            .await
            .expect("widened");
        let widened = net.resolve("before.example.test").await;
        let left = kept(&f, &session);
        go(&f);
        (allowed, document, (removed, widened), left)
    };
    let (outcome, (allowed, document, (removed, widened), left)) =
        tokio::join!(f.resume(resume_request(&session)), drive);

    f.assert_ok(&outcome);
    assert_eq!(allowed.0, Ok("from the host".to_owned()));
    assert_ne!(allowed.1, DnsAnswer::NoSuchName, "looked up before");
    assert_ne!(allowed.2, DnsAnswer::NoSuchName, "looked up during");
    assert_eq!(
        removed,
        (
            Err(std::io::ErrorKind::ConnectionRefused),
            DnsAnswer::NoSuchName,
            DnsAnswer::NoSuchName
        )
    );
    assert_eq!(widened, DnsAnswer::NoSuchName, "after widening");
    let approved: Vec<(String, String)> = sources(&document)
        .into_iter()
        .filter(|(_, source)| source == "approved for the session")
        .collect();
    assert_eq!(approved, []);
    assert_eq!(left, Vec::<String>::new());
}

/// Only what the session approved is taken back, matched as written: a destination it did not
/// approve, such as a name under an approved wildcard, refuses the whole request, naming each,
/// and a name written without its port is the same destination as with 443.
#[tokio::test]
async fn only_an_approval_is_removed_as_written() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    allow(&f, &session, &["a.example.test", "*.example.test"])
        .await
        .expect("allowed");

    let refused = remove(
        &f,
        &session,
        &["a.example.test", "b.example.test", "c.example.test:8443"],
    )
    .await
    .expect_err("b and c were not approved");
    let after_refusal = kept(&f, &session);
    let document = remove(&f, &session, &["a.example.test:443"])
        .await
        .expect("removed");

    assert_eq!(
        (refused.code(), refused.to_string()),
        (
            ErrorCode::UsageError,
            format!(
                "session {} has no approval of b.example.test:443, c.example.test:8443; only a destination approved for the session can be removed",
                session.short()
            )
        )
    );
    assert_eq!(after_refusal, ["*.example.test:443", "a.example.test:443"]);
    assert_eq!(kept(&f, &session), ["*.example.test:443"]);
    // As an idle allow's: the session alone, without a network.
    assert_eq!((document.run_id, document.network), (None, None));
}

/// A nested invocation cannot take an approval back, and gets the command for the user, which
/// takes it back when run as printed.
#[tokio::test]
async fn a_nested_removal_is_refused() {
    let guest = TempDir::new();
    let (f, _net) = fixture(&guest, "").await;
    let session = finished_run(&f).await;
    allow(&f, &session, &["api.example.test"])
        .await
        .expect("allowed");
    let nested = f.context(&[(
        "PANDRA_RUN_ID",
        "0123456789abcdef0123456789abcdef".to_owned(),
    )]);

    let error = remove_in(&f, &nested, &session, &["api.example.test"])
        .await
        .expect_err("nested");

    assert_eq!(
        (error.code(), error.exit_code()),
        (ErrorCode::NestedRefused, 1)
    );
    assert_eq!(kept(&f, &session), ["api.example.test:443"]);
    let steps = error.to_error_object().remediation;
    let command = steps[0].command.clone().expect("a command");
    assert!(
        command.ends_with(&format!("policy remove host {session} api.example.test")),
        "{command}"
    );
    let out = step_command(&f, guest.path(), &command)
        .output()
        .expect("the step ran");
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(kept(&f, &session), Vec::<String>::new());
}
