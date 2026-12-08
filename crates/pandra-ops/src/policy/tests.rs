use pandra_protocol::ErrorCode;

use super::*;

/// One request allows at most 1,000 distinct destinations, counted after each is parsed, so a
/// destination written twice counts once; one more is refused with what to allow instead.
#[test]
fn a_request_allows_at_most_a_disks_destinations() {
    let mut at_bound: Vec<String> = (0..1000).map(|i| format!("h{i}.example.test")).collect();
    at_bound.push("h0.example.test:443".to_owned());
    let mut past = at_bound.clone();
    past.push("one.more.test".to_owned());

    let parsed = parse_destinations(&at_bound).expect("1,000 distinct");
    let error = parse_destinations(&past).expect_err("1,001 distinct");

    assert_eq!(parsed.len(), 1000);
    assert_eq!(error.code(), ErrorCode::UsageError);
    assert_eq!(
        error.to_string(),
        "a session keeps at most 1000 approved destinations; allow a wildcard such as `*.example.com`, or a wider preset with `pandra policy network-preset`"
    );
}
