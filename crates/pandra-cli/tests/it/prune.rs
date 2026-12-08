//! The prune command removes idle sessions with the global confirmation option.

use crate::common;
use crate::runs;
use common::text;
use pandra_test_support::Scenario;
use runs::RunFixture;

#[test]
fn prune_with_yes() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    for _ in 0..2 {
        let out = fixture.pandra(["run", ".", "--prompt", "x"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }
    let sessions = fixture.sessions();
    let out = fixture.pandra(["session", "prune", "-y"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert_eq!(stdout.lines().count(), 2);
    for session in sessions {
        assert!(
            stdout.contains(session["session_id"].as_str().expect("session ID")),
            "{stdout}"
        );
    }
    assert_eq!(fixture.sessions(), Vec::<serde_json::Value>::new());
}
