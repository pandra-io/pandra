//! Approving a package with hooks: what a source approval covers when the files its hooks run
//! change, and when the approval was recorded before approvals listed hooks.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use pandra_config::ConfigRead;
use pandra_ops::{BuildOutput, MemberLayers, StoredAgent, readiness};
use pandra_protocol::IssueCode;
use pandra_state::{RemoteRef, Store};
use pandra_test_support::TempDir;

use super::{build_to, context, oci, project, replace_remote, store_remote, trust};

/// A source approved by `agent trust` covers a later revision only while the files its hooks run
/// stay the same: one byte changed in a hook's script asks again.
#[test]
fn a_changed_hook_file_needs_approval_again() {
    let temp = TempDir::new();
    let dir = project(
        &temp,
        "\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n",
    );
    let script = dir.join("hooks/deny.sh");
    fs::create_dir(dir.join("hooks")).expect("create hooks/");
    fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write the hook");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let tag = |tag: &str| RemoteRef::Tag(tag.to_owned());
    store_remote(&cx, &dir, "reviewer.agent.tar", &oci(), tag("1.0.0"));
    trust(&cx, "ghcr.io/acme/reviewer:1.0.0").expect("trust");
    fs::write(&script, "#!/bin/sh\nexit 1\n").expect("change the hook");
    build_to(&cx, BuildOutput::File("other.agent.tar".into()));
    let later = replace_remote(&cx, &dir, "other.agent.tar", &oci(), tag("2.0.0"));
    let store = Store::open(cx.dirs()).expect("store");
    let agent = StoredAgent {
        identity: oci(),
        reference: format!("ghcr.io/acme/reviewer@{later}"),
        package: store.package(&later).expect("look up").expect("stored"),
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
    let details = ready.blockers[0].details.as_ref().expect("details");
    assert_eq!(
        (
            &details["changes"][0]["kind"],
            &details["changes"][0]["directory"]
        ),
        (
            &serde_json::json!("hook_files_changed"),
            &serde_json::json!("hooks/agents/reviewer")
        ),
        "{details}"
    );
}

/// A source approval recorded before approvals listed hooks reads as one that approved none, so a
/// later revision that adds a hook needs approval again.
#[test]
fn an_approval_recorded_before_hooks_does_not_cover_a_revision_with_hooks() {
    let temp = TempDir::new();
    let dir = project(&temp, "");
    let cx = context(&temp, &dir);
    build_to(&cx, BuildOutput::File("reviewer.agent.tar".into()));
    let tag = |tag: &str| RemoteRef::Tag(tag.to_owned());
    store_remote(&cx, &dir, "reviewer.agent.tar", &oci(), tag("1.0.0"));
    trust(&cx, "ghcr.io/acme/reviewer:1.0.0").expect("trust");
    let sources = cx.dirs().data_dir().join("approvals/sources");
    let records: Vec<_> = fs::read_dir(&sources)
        .expect("the source approvals")
        .map(|entry| entry.expect("an approval").path())
        .collect();
    let [record] = records.as_slice() else {
        panic!("one source approval: {records:?}");
    };
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(record).expect("read the approval")).expect("JSON");
    let object = value.as_object_mut().expect("an object");
    assert!(object.remove("hooks").is_some(), "{object:?}");
    assert!(object.remove("hook_dirs").is_some(), "{object:?}");
    fs::write(record, serde_json::to_vec(&value).expect("JSON")).expect("write the approval");
    let definition = dir.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str("\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n");
    fs::write(&definition, text).expect("add a hook");
    let script = dir.join("hooks/deny.sh");
    fs::create_dir(dir.join("hooks")).expect("create hooks/");
    fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write the hook");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("make it executable");
    build_to(&cx, BuildOutput::File("other.agent.tar".into()));
    let later = replace_remote(&cx, &dir, "other.agent.tar", &oci(), tag("2.0.0"));
    let store = Store::open(cx.dirs()).expect("store");
    let agent = StoredAgent {
        identity: oci(),
        reference: format!("ghcr.io/acme/reviewer@{later}"),
        package: store.package(&later).expect("look up").expect("stored"),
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
    assert_eq!(codes, [IssueCode::PackageChanged], "{:?}", ready.blockers);
    let details = ready.blockers[0].details.as_ref().expect("details");
    assert_eq!(
        details["changes"][0]["kind"],
        serde_json::json!("hook_added"),
        "{details}"
    );
}
