//! `agent list` beside store records this version cannot use.

use std::collections::BTreeMap;

use pandra_package::Digest;
use pandra_protocol::{Identity, Issue};
use pandra_state::{FetchHolder, NoPackageUsers, RecordedFetch, RemoteRef, Store};
use serde_json::Value;

use super::*;

/// Records that `identity` installed `digest` under the tag `1`, and returns its record's file.
pub(super) fn install(cx: &Context, identity: &Identity, digest: Digest) -> PathBuf {
    hold(cx, identity, digest, FetchHolder::Installed)
}

/// Records that `holder` holds `digest`, fetched as `identity` under the tag `1`, and returns the
/// identity's record's file.
pub(super) fn hold(
    cx: &Context,
    identity: &Identity,
    digest: Digest,
    holder: FetchHolder,
) -> PathBuf {
    let store = Store::open(cx.dirs()).expect("the store");
    let locks = store.lock_dir().expect("the locks");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let fetch = RecordedFetch {
        identity: identity.clone(),
        reference: RemoteRef::Tag("1".to_owned()),
        digest,
        name: None,
        commit: None,
        now: "2026-12-04T00:00:00Z".parse().expect("a time"),
        registry_names: BTreeMap::new(),
        holder,
    };
    store
        .record_fetch(&lock, &fetch, &NoPackageUsers)
        .expect("record the fetch");
    let name = Digest::sha256(identity.kind_key().as_bytes()).hex();
    cx.dirs()
        .data_dir()
        .join(format!("store/references/{name}.json"))
}

/// Rewrites the JSON record at `path` with `edit`.
pub(super) fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_slice(&fs::read(path).expect("read")).expect("JSON");
    edit(&mut value);
    fs::write(path, serde_json::to_vec(&value).expect("JSON")).expect("write");
}

pub(super) fn remote(name: &str) -> Identity {
    Identity::Oci(format!("ghcr.io/acme/{name}"))
}

/// A warning as the tests compare it: its code, the record it names, and its steps' commands.
fn warning(issue: &Issue) -> (IssueCode, String, Vec<String>) {
    let details = issue.details.as_ref().expect("details");
    let steps = details["remediation"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| step["command"].as_str().expect("a command").to_owned())
        .collect();
    (
        issue.code,
        details["record"].as_str().expect("the record").to_owned(),
        steps,
    )
}

fn record_warning(path: &Path, steps: &[&str]) -> (IssueCode, String, Vec<String>) {
    (
        IssueCode::RecordInvalid,
        path.to_str().expect("a UTF-8 path").to_owned(),
        steps.iter().map(ToString::to_string).collect(),
    )
}

/// The references the listing's entries are held by.
fn listed_references(agents: &[AgentEntry]) -> Vec<&str> {
    agents
        .iter()
        .flat_map(|entry| &entry.references)
        .map(|held| held.reference.as_str())
        .collect()
}

#[test]
fn unusable_store_records_are_warned_about_and_left_out() {
    let temp = TempDir::new();
    stored_as(&temp, "a");
    stored_as(&temp, "b");
    let cx = context(&temp, temp.path(), ContextOptions::default()).expect("a context");
    let digest = Store::read_only(cx.dirs())
        .names()
        .expect("the names")
        .get(&LocalName::try_new("a").expect("a name"))
        .expect("a is stored")
        .digest;
    let names = cx.dirs().data_dir().join("store/names.json");
    edit_json(&names, |value| value["names"]["b"]["bound_at"] = json!(5));
    let [r1, r2, r3, r4] = ["r1", "r2", "r3", "r4"].map(remote);
    install(&cx, &r1, digest);
    let older = install(&cx, &r2, digest);
    edit_json(&older, |value| value["pins"] = json!("x"));
    let damaged = install(&cx, &r3, digest);
    fs::write(&damaged, "not json").expect("damage the record");
    let newer = install(&cx, &r4, digest);
    edit_json(&newer, |value| value["version"] = json!(2));

    let document = block_on(agent_ls(&cx, pandra_ops::ListScope::Held)).expect("listed");

    assert_eq!(listed_references(&document.agents), ["ghcr.io/acme/r1:1"]);
    // The others in the order of their files, then those of an older form with one step.
    let mut others = vec![
        record_warning(&damaged, &[&format!("rm -- {}", damaged.display())]),
        record_warning(&newer, &[]),
    ];
    others.sort_by(|a, b| a.1.cmp(&b.1));
    let expected: Vec<_> = others
        .into_iter()
        .chain([
            record_warning(&names, &[]),
            record_warning(&older, &["pandra agent remove --force b ghcr.io/acme/r2"]),
        ])
        .collect();
    let warnings: Vec<_> = document.warnings.iter().map(warning).collect();
    assert_eq!(warnings, expected);
}

/// A store with the local name `a` and the remote identity `r1` installed with `a`'s package: the
/// context, the local names' record, and `r1`'s record.
pub(super) fn a_and_r1(temp: &TempDir) -> (Context, PathBuf, PathBuf) {
    stored_as(temp, "a");
    let cx = context(temp, temp.path(), ContextOptions::default()).expect("a context");
    let digest = Store::read_only(cx.dirs())
        .names()
        .expect("the names")
        .get(&LocalName::try_new("a").expect("a name"))
        .expect("a is stored")
        .digest;
    let r1 = install(&cx, &remote("r1"), digest);
    let names = cx.dirs().data_dir().join("store/names.json");
    (cx, names, r1)
}

/// A local names' record that cannot be used, damaged or a directory in its place, leaves the
/// remote agents listed, and only the damaged one's warning gives the step that deletes it.
#[test]
fn a_damaged_names_record_leaves_the_remote_agents_listed() {
    struct Row {
        label: &'static str,
        plant: fn(&Path),
        deleted: bool,
    }
    let rows = [
        Row {
            label: "not JSON",
            plant: |names| fs::write(names, "not json").expect("damage the record"),
            deleted: true,
        },
        Row {
            label: "a directory",
            plant: |names| {
                fs::remove_file(names).expect("remove the record");
                fs::create_dir(names).expect("a directory");
            },
            deleted: false,
        },
    ];
    for row in rows {
        let temp = TempDir::new();
        let (cx, names, _) = a_and_r1(&temp);
        (row.plant)(&names);

        let document = block_on(agent_ls(&cx, pandra_ops::ListScope::Held)).expect("listed");

        assert_eq!(
            listed_references(&document.agents),
            ["ghcr.io/acme/r1:1"],
            "{}",
            row.label
        );
        let step = format!("rm -- {}", names.display());
        let steps: &[&str] = if row.deleted { &[&step] } else { &[] };
        let warnings: Vec<_> = document.warnings.iter().map(warning).collect();
        assert_eq!(warnings, [record_warning(&names, steps)], "{}", row.label);
    }
}

/// The one step of the records of an older form says what it removes.
#[test]
fn the_step_of_older_records_says_what_it_removes() {
    struct Row {
        names: bool,
        reference: bool,
        description: &'static str,
    }
    let rows = [
        Row {
            names: true,
            reference: false,
            description: "remove the local names whose entries this version cannot use",
        },
        Row {
            names: false,
            reference: true,
            description: "remove the remote agents whose records this version cannot use",
        },
        Row {
            names: true,
            reference: true,
            description: "remove the local names and remote agents whose records this version cannot use",
        },
    ];
    for row in rows {
        let temp = TempDir::new();
        let (cx, names, r1) = a_and_r1(&temp);
        if row.names {
            edit_json(&names, |value| value["names"]["a"]["bound_at"] = json!(5));
        }
        if row.reference {
            edit_json(&r1, |value| value["pins"] = json!("x"));
        }

        let document = block_on(agent_ls(&cx, pandra_ops::ListScope::Held)).expect("listed");

        let last = document.warnings.last().expect("a warning");
        let details = last.details.as_ref().expect("details");
        assert_eq!(
            details["remediation"][0]["description"].as_str(),
            Some(row.description)
        );
    }
}

/// An approval record that cannot be used blocks its agent with `record_invalid` and the record's
/// step, as it fails a run's preflight, while an agent without an approval stays unapproved.
#[test]
fn an_unusable_approval_blocks_its_agent_with_its_record() {
    let temp = TempDir::new();
    stored_as(&temp, "a");
    let cx = context(&temp, temp.path(), ContextOptions::default()).expect("a context");
    let digest = Store::read_only(cx.dirs())
        .names()
        .expect("the names")
        .get(&LocalName::try_new("a").expect("a name"))
        .expect("a is stored")
        .digest;
    let [damaged, absent] = ["damaged", "absent"].map(remote);
    install(&cx, &damaged, digest);
    install(&cx, &absent, digest);
    let approval = cx.dirs().data_dir().join(format!(
        "approvals/sources/{}.json",
        Digest::sha256(damaged.kind_key().as_bytes()).hex()
    ));
    fs::create_dir_all(approval.parent().expect("a parent")).expect("the approvals");
    fs::write(&approval, "not json").expect("damage the approval");

    let document = block_on(agent_ls(&cx, pandra_ops::ListScope::Held)).expect("listed");

    let approvals: Vec<(&str, Vec<IssueCode>)> = document
        .agents
        .iter()
        .filter(|entry| entry.name != "a")
        .map(|entry| {
            let codes = entry
                .blockers
                .iter()
                .map(|issue| issue.code)
                .filter(|code| {
                    matches!(
                        code,
                        IssueCode::RecordInvalid | IssueCode::PackageNotApproved
                    )
                })
                .collect();
            (entry.name.as_str(), codes)
        })
        .collect();
    assert_eq!(
        approvals,
        [
            ("ghcr.io/acme/absent", vec![IssueCode::PackageNotApproved]),
            ("ghcr.io/acme/damaged", vec![IssueCode::RecordInvalid]),
        ]
    );
    let blocker = document
        .agents
        .iter()
        .find(|entry| entry.name == "ghcr.io/acme/damaged")
        .map(|entry| warning(&entry.blockers[0]));
    assert_eq!(
        blocker,
        Some(record_warning(
            &approval,
            &[&format!("rm -- {}", approval.display())]
        ))
    );
}
