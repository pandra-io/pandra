use pandra_protocol::{ErrorCode, Issue, IssueCode};

use super::*;

/// A `failed` answer past one control message loses its details, then its issues, then its
/// message, and keeps its code and the request's ID.
#[test]
fn a_failure_past_one_message_is_cut_and_keeps_its_code() {
    let issue = Issue {
        code: IssueCode::ValueInvalid,
        message: "i".repeat(100),
        details: None,
    };
    let rows = [
        (
            "many issues",
            OpError::usage("m").with_issues(vec![issue.clone(); 20_000]),
            "m",
        ),
        (
            "a long message",
            OpError::usage("m".repeat(MAX_CONTROL_MESSAGE_BYTES)),
            "the run's answer did not fit one control message",
        ),
    ];
    let id = RequestKey::String("r".repeat(MAX_POLICY_REQUEST_ID_BYTES));
    for (row, error, message) in rows {
        let envelope = fit_failure(Some(&id), &error);

        assert!(
            envelope.to_line().len() <= MAX_CONTROL_MESSAGE_BYTES,
            "{row}"
        );
        assert_eq!(envelope.id.as_ref(), Some(&id), "{row}");
        let failure = envelope.outcome.expect_err(row);
        let object = failure.error.expect("the operation's error");
        assert_eq!(
            (object.code, object.issues.len(), object.message.as_str()),
            (ErrorCode::UsageError, 0, message),
            "{row}"
        );
    }
    // One that fits keeps everything.
    let fits = fit_failure(Some(&id), &OpError::usage("m").with_issue(issue.clone()));
    let object = fits
        .outcome
        .expect_err("a failure")
        .error
        .expect("the operation's error");
    assert_eq!(object.issues, [issue]);
}

/// An answer at every bound that is never cut, an ID of 128 bytes that JSON writes as 768 and
/// 256 published ports, keeps them all and fits one control message, its destinations cut and
/// counted.
#[test]
fn the_part_never_cut_fits_with_the_most_published_ports() {
    use pandra_protocol::{NetworkDestination, NetworkPreset, NetworkSection, PolicyRefused};
    let destination = NetworkDestination {
        destination: format!("{}:443", "d".repeat(250)),
        source: "config".to_owned(),
        origin: None,
    };
    let publish: Vec<pandra_protocol::PublishSpec> = (1_u16..=256)
        .map(|port| format!("{}:{port}", 40_000 + port).parse().expect("a port"))
        .collect();
    let mut document = PolicyDocument {
        schema_version: "1.0".to_owned(),
        session_id: "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6".parse().expect("an ID"),
        run_id: None,
        network: Some(NetworkSection {
            preset: NetworkPreset::Minimal,
            destinations: vec![destination; 5_000],
            publish,
        }),
        destinations_beyond_limit: 0,
        refused: PolicyRefused::default(),
        saved: None,
        warnings: Vec::new(),
    };
    let id = RequestKey::String("\u{1}".repeat(MAX_POLICY_REQUEST_ID_BYTES));

    fit_answer(Some(&id), &mut document);

    let network = document.network.as_ref().expect("a network");
    assert_eq!(network.publish.len(), 256);
    assert_eq!(
        u64::try_from(network.destinations.len()).expect("a count")
            + document.destinations_beyond_limit,
        5_000
    );
    let line = ResponseEnvelope {
        id: Some(id),
        outcome: Ok(ControlResponse::Policy(Box::new(document))),
    }
    .to_line();
    assert!(line.len() <= MAX_CONTROL_MESSAGE_BYTES, "{}", line.len());
}
