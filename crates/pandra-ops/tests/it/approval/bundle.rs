//! The approval of a package whose bundled server's code changed.

use std::fs;

use pandra_config::ConfigRead;
use pandra_ops::{BuildOutput, MemberLayers, StoredAgent, readiness};
use pandra_protocol::IssueCode;
use pandra_state::{RemoteRef, Store};
use pandra_test_support::TempDir;

use super::{build_to, context, oci, project, replace_remote, store_remote, trust};

/// A pulled revision whose bundled server's code changed in one file needs approval, and says
/// which code it ran before and runs now.
#[test]
fn a_changed_bundle_needs_approval() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let definition = dir.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(&crate::common::bundle::notes(&dir, "binary"));
    fs::write(&definition, text).expect("write pandra.toml");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("first.agent.tar".into()));
    store_remote(
        &cx,
        &dir,
        "first.agent.tar",
        &oci(),
        RemoteRef::Tag("1.0.0".to_owned()),
    );
    trust(&cx, "ghcr.io/acme/reviewer:1.0.0").expect("approve the first revision");
    fs::write(dir.join("servers/notes/bin/notes"), "changed\n").expect("change the code");
    build_to(&cx, BuildOutput::File("second.agent.tar".into()));
    let second = replace_remote(
        &cx,
        &dir,
        "second.agent.tar",
        &oci(),
        RemoteRef::Tag("1.1.0".to_owned()),
    );
    let package = Store::open(cx.dirs())
        .expect("store")
        .package(&second)
        .expect("look up")
        .expect("stored");
    let agent = StoredAgent {
        identity: oci(),
        reference: format!("ghcr.io/acme/reviewer@{second}"),
        package,
        held_by: pandra_state::HeldBy::Installed,
    };

    let ready = readiness(
        &cx,
        &agent,
        None,
        &ConfigRead::Missing,
        MemberLayers::default(),
    );

    let codes: Vec<IssueCode> = ready.blockers.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::PackageChanged]);
    let message = &ready.blockers[0].message;
    let (_, changed) = message
        .split_once("server notes changed (bundled code sha256:")
        .unwrap_or_else(|| panic!("the server's change: {message}"));
    let (before, after) = changed.split_at(12);
    let after = after
        .strip_prefix(" -> sha256:")
        .and_then(|after| after.get(..13))
        .unwrap_or_else(|| panic!("the new digest: {message}"));
    assert!(
        before.bytes().all(|b| b.is_ascii_hexdigit())
            && after[..12].bytes().all(|b| b.is_ascii_hexdigit())
            && after.ends_with(')')
            && before != &after[..12],
        "{message}"
    );
}
