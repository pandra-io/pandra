//! `agent remove` of store records of an older form: `--force` removes the record without reading
//! it, and a record that reads stays refused beside one that does not.

use std::collections::BTreeMap;

use pandra_ops::{AgentRemoveRequest, Force, agent_rm};
use pandra_protocol::{ErrorCode, Identity, RemovedReference};
use pandra_state::{ApprovalRecord, ApprovalSubject, Approvals, FetchHolder, NameRecord, Store};

use super::unusable::{a_and_r1, edit_json, hold, install, remote};
use super::*;

fn remove(
    cx: &Context,
    reference: &str,
    force: Force,
) -> Result<Vec<RemovedReference>, pandra_ops::OpError> {
    block_on(agent_rm(
        cx,
        AgentRemoveRequest {
            references: vec![reference.to_owned()],
            force,
        },
    ))
    .map(|document| document.removed)
}

/// The record of the local name `name`.
fn name_record(cx: &Context, name: &str) -> NameRecord {
    Store::read_only(cx.dirs())
        .names()
        .expect("the names")
        .get(&LocalName::try_new(name).expect("a name"))
        .expect("stored")
        .clone()
}

/// A store with `a` valid and `b` of an older form: the context, the names' record, `a`'s record,
/// and `b`'s package.
fn a_and_older_b(temp: &TempDir) -> (Context, PathBuf, NameRecord, PathBuf) {
    stored_as(temp, "a");
    stored_as(temp, "b");
    let cx = context(temp, temp.path(), ContextOptions::default()).expect("a context");
    let a = name_record(&cx, "a");
    let b_package = stored_package_dir(&cx, &name_record(&cx, "b").digest);
    let names = cx.dirs().data_dir().join("store/names.json");
    edit_json(&names, |value| value["names"]["b"]["bound_at"] = json!(5));
    (cx, names, a, b_package)
}

#[test]
fn a_forced_removal_takes_an_older_entry_only() {
    let temp = TempDir::new();
    let (cx, _, a, b_package) = a_and_older_b(&temp);

    let removed = remove(&cx, "b", Force::Yes).expect("removed");

    assert_eq!(
        removed,
        [RemovedReference {
            reference: "b".to_owned(),
            agent: "b".to_owned(),
            name: "b".to_owned(),
            version: None,
            package_digest: None,
            package_deleted: false,
            approval_removed: None,
        }]
    );
    let names = Store::read_only(cx.dirs()).names().expect("the names read");
    let left: Vec<(String, NameRecord)> = names
        .iter()
        .map(|(name, record)| (name.to_string(), record.clone()))
        .collect();
    assert_eq!(left, [("a".to_owned(), a)]);
    assert!(b_package.is_dir(), "the package stays for a prune");
}

#[test]
fn a_forced_removal_takes_an_older_identity_record_whole() {
    let temp = TempDir::new();
    stored_as(&temp, "solo");
    let cx = context(&temp, temp.path(), ContextOptions::default()).expect("a context");
    // A package that only the remote agent's record holds, installed and pinned.
    let digest = name_record(&cx, "solo").digest;
    let identity = remote("r1");
    let r1 = install(&cx, &identity, digest);
    let lockfile = temp.path().join("project/pandra.lock");
    hold(&cx, &identity, digest, FetchHolder::Pin { lockfile });
    remove(&cx, "solo", Force::No).expect("the name goes");
    assert!(
        stored_package_dir(&cx, &digest).is_dir(),
        "the record holds the package"
    );
    let subject = ApprovalSubject::Source(identity);
    let store = Store::open(cx.dirs()).expect("the store");
    let locks = store.lock_dir().expect("the locks");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    Approvals::open(cx.dirs())
        .expect("approvals")
        .put(
            &lock,
            &ApprovalRecord {
                subject: subject.clone(),
                approved_digest: digest,
                servers: BTreeMap::new(),
                tools: BTreeMap::new(),
                hooks: Vec::new(),
                hook_dirs: BTreeMap::new(),
                approved_at: "2026-11-10T10:00:00Z".parse().expect("a timestamp"),
            },
        )
        .expect("approve");
    drop(lock);
    edit_json(&r1, |value| value["pins"] = json!("x"));

    let removed = remove(&cx, "ghcr.io/acme/r1", Force::Yes).expect("removed");

    assert_eq!(
        removed,
        [RemovedReference {
            reference: "ghcr.io/acme/r1".to_owned(),
            agent: "ghcr.io/acme/r1".to_owned(),
            name: "ghcr.io/acme/r1".to_owned(),
            version: None,
            package_digest: None,
            package_deleted: false,
            approval_removed: None,
        }]
    );
    assert!(!r1.exists(), "the record is deleted");
    assert!(
        stored_package_dir(&cx, &digest).is_dir(),
        "the package stays"
    );
    let approval = Approvals::read_only(cx.dirs())
        .get(&subject)
        .expect("the approval reads");
    assert_eq!(approval.map(|record| record.approved_digest), Some(digest));
}

#[test]
fn an_older_record_without_force_gives_one_step() {
    struct Row {
        label: &'static str,
        /// Makes the store and gives the context and the older record's file.
        plant: fn(&TempDir) -> (Context, PathBuf),
        input: &'static str,
        step: &'static str,
    }
    let rows = [
        Row {
            label: "a local name",
            plant: |temp| {
                let (cx, names, _, _) = a_and_older_b(temp);
                (cx, names)
            },
            input: "b",
            step: "pandra agent remove --force b",
        },
        Row {
            label: "a remote identity",
            plant: |temp| {
                let (cx, _, r1) = a_and_r1(temp);
                edit_json(&r1, |value| value["pins"] = json!("x"));
                (cx, r1)
            },
            input: "ghcr.io/acme/r1",
            step: "pandra agent remove --force ghcr.io/acme/r1",
        },
        Row {
            label: "a registry whose host has no dot",
            plant: |temp| {
                let (cx, _, _) = a_and_r1(temp);
                let digest = name_record(&cx, "a").digest;
                let record = install(&cx, &Identity::Oci("registry/acme/r1".to_owned()), digest);
                edit_json(&record, |value| value["pins"] = json!("x"));
                (cx, record)
            },
            input: "oci://registry/acme/r1",
            step: "pandra agent remove --force oci://registry/acme/r1",
        },
    ];
    for row in rows {
        let temp = TempDir::new();
        let (cx, record) = (row.plant)(&temp);
        let before = fs::read(&record).expect("read the record");

        let error = remove(&cx, row.input, Force::No).expect_err("refused");

        let object = error.to_error_object();
        let steps: Vec<Option<&str>> = object
            .remediation
            .iter()
            .map(|step| step.command.as_deref())
            .collect();
        assert_eq!(
            (error.code(), steps),
            (ErrorCode::RecordInvalid, vec![Some(row.step)]),
            "{}",
            row.label
        );
        assert_eq!(
            fs::read(&record).expect("read the record"),
            before,
            "{}",
            row.label
        );
        let reference = row.step.rsplit(' ').next().expect("a reference");
        remove(&cx, reference, Force::Yes)
            .unwrap_or_else(|error| panic!("{}: the step fails: {error:?}", row.label));
    }
}

#[test]
fn a_valid_name_beside_an_older_entry_is_refused() {
    let temp = TempDir::new();
    let (cx, names, _, _) = a_and_older_b(&temp);
    let before = fs::read(&names).expect("read the names");

    let error = remove(&cx, "a", Force::Yes).expect_err("refused");

    assert_eq!(error.code(), ErrorCode::RecordInvalid);
    assert_eq!(fs::read(&names).expect("read the names"), before);
}
