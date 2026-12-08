//! `pandra policy` through the binary: the usage error of a host session, and the refusal of a
//! change in a nested invocation, each with its exit code and its stream.

use pandra_test_support::Scenario;

use crate::common::text;
use crate::runs::RunFixture;

/// A host session of a finished run, and the fixture.
fn host_session() -> (RunFixture, String) {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["build", "--name", "reviewer"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = fixture.pandra(["run", "reviewer", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    (fixture, id)
}

#[test]
fn a_host_session_is_a_usage_error() {
    let (fixture, id) = host_session();

    let out = fixture.pandra(["policy", "list", &id]);

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains(&format!(
            "session {} runs on the host backend and has no policy",
            &id[..12]
        )),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_nested_change_is_refused_with_a_step_for_the_user() {
    let (fixture, id) = host_session();

    let out = fixture.pandra_with(
        ["policy", "allow", "host", &id, "example.com"],
        &[("PANDRA_RUN_ID", "0123456789abcdef0123456789abcdef")],
    );

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("a nested run cannot change a session's policy"),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("policy allow host {id} example.com")),
        "{stderr}"
    );
}

/// With `--no-config`, a nested `--save` is the usage error it is anywhere, before a step that
/// would save into another file, and a nested change's step keeps `--no-config`.
#[test]
fn a_nested_change_without_configuration_keeps_it() {
    let (fixture, id) = host_session();
    let nested = [("PANDRA_RUN_ID", "0123456789abcdef0123456789abcdef")];

    let saved = fixture.pandra_with(
        [
            "--no-config",
            "policy",
            "allow",
            "host",
            &id,
            "example.com",
            "--save",
        ],
        &nested,
    );
    let network = fixture.pandra_with(
        ["--no-config", "policy", "network-preset", &id, "open"],
        &nested,
    );

    assert_eq!(saved.status.code(), Some(2), "{}", text(&saved.stderr));
    assert!(
        text(&saved.stderr).contains("--no-config cannot be combined with"),
        "{}",
        text(&saved.stderr)
    );
    assert_eq!(network.status.code(), Some(1), "{}", text(&network.stderr));
    assert!(
        text(&network.stderr).contains(&format!(
            "pandra --no-config policy network-preset {id} open"
        )),
        "{}",
        text(&network.stderr)
    );
}
