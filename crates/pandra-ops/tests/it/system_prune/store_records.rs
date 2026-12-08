//! Prune beside a store record this version cannot use: it keeps every package and pin, warns once
//! with the record's step, and still does the rest.

use pandra_http::DownloadCache;
use pandra_ops::PruneRequest;
use pandra_protocol::{Event, Issue, IssueCode, LockKind};

use crate::common::Recorder;

use super::pins::IDENTITY;
use super::*;

/// Makes the store record that a row damages unusable, and returns its file.
type Damage = fn(&Fixture) -> PathBuf;

/// A warning as the test compares it: its code, the record it names, and its steps' commands.
fn warning(issue: &Issue) -> (IssueCode, Option<String>, Vec<String>) {
    let details = issue.details.as_ref();
    let record = details
        .and_then(|details| details["record"].as_str())
        .map(ToOwned::to_owned);
    let steps = details
        .and_then(|details| details["remediation"].as_array())
        .into_iter()
        .flatten()
        .map(|step| step["command"].as_str().expect("a command").to_owned())
        .collect();
    (issue.code, record, steps)
}

/// Makes the entry of the local name `b` one of an older form.
fn older_names(fixture: &Fixture) -> PathBuf {
    let names = fixture.data().join("store/names.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&names).expect("read")).expect("JSON");
    value["names"]["b"]["bound_at"] = json!(5);
    fs::write(&names, serde_json::to_vec(&value).expect("JSON")).expect("write");
    names
}

/// Plants a damaged remote agent's record.
fn damaged_reference(fixture: &Fixture) -> PathBuf {
    let record = fixture.data().join("store/references/damaged.json");
    fs::write(&record, "not json").expect("damage a record");
    record
}

#[tokio::test]
async fn an_unusable_store_record_keeps_packages_with_one_warning() {
    struct Row {
        label: &'static str,
        damage: Damage,
        /// The step of the warning, with `FILE` for the record's file.
        step: &'static str,
    }
    let rows = [
        Row {
            label: "a local name of an older form",
            damage: older_names,
            step: "pandra agent remove --force b",
        },
        Row {
            label: "a damaged remote agent's record",
            damage: damaged_reference,
            step: "rm -- FILE",
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        fixture.bind("a", fixture.publish(&package("a")));
        fixture.bind("b", fixture.publish(&package("b")));
        // Two packages that only the sessions hold, and one only a stale pin holds.
        let (one, two) = (
            fixture.publish(&package("one")),
            fixture.publish(&package("two")),
        );
        fixture.session(1, one, None);
        fixture.session(2, two, None);
        let pinned = fixture.publish(&package("pinned"));
        fixture.pin(&fixture.data().join("gone/pandra.lock"), pinned);
        let identity = Identity::Oci(IDENTITY.to_owned());
        let pins = || {
            fixture
                .store
                .reference_record(&identity)
                .expect("the record reads")
                .expect("a record")
                .pins
        };
        let pinned_before = pins();
        DownloadCache::new(fixture.cx.dirs())
            .put(b"an archive")
            .expect("cache a download");
        let file = (row.damage)(&fixture);
        let bytes = fs::read(&file).expect("read the record");

        let document = system_prune_in(
            &fixture.cx,
            PruneRequest { sessions: true },
            fixture.fallback_root.path(),
        )
        .await
        .unwrap_or_else(|error| panic!("{}: {error:?}", row.label));

        let sessions = document.sessions.as_ref().expect("the sessions' document");
        assert_eq!(
            (
                document.removed.packages,
                document.removed.pins,
                document.removed.cached_downloads,
                sessions.removed.len()
            ),
            (0, 0, 1, 2),
            "{}",
            row.label
        );
        assert_eq!(
            fs::read(&file).expect("read the record"),
            bytes,
            "{}",
            row.label
        );
        assert_eq!(pins(), pinned_before, "{}: the stale pin stays", row.label);
        for digest in [one, two, pinned] {
            assert!(
                package_dir(fixture.data(), &digest).is_dir(),
                "{}: {digest} stays",
                row.label
            );
        }
        let warnings: Vec<_> = document
            .warnings
            .iter()
            .chain(&sessions.warnings)
            .map(warning)
            .collect();
        let path = file.to_str().expect("a UTF-8 path");
        assert_eq!(
            warnings,
            [(
                IssueCode::RecordInvalid,
                Some(path.to_owned()),
                vec![row.step.replace("FILE", path)]
            )],
            "{}",
            row.label
        );
    }
}

#[tokio::test]
async fn a_record_that_turns_older_while_prune_waits_for_the_lock_keeps_the_pins() {
    let fixture = Fixture::new();
    fixture.bind("b", fixture.publish(&package("b")));
    let pinned = fixture.publish(&package("pinned"));
    fixture.pin(&fixture.data().join("gone/pandra.lock"), pinned);
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .cx
        .clone()
        .with_events(Arc::<Recorder>::clone(&events));
    let lock = fixture.lock();
    let waits = || {
        events.events().iter().any(|event| {
            matches!(
                event,
                Event::LockWait {
                    lock: LockKind::Store
                }
            )
        })
    };

    let (document, names) = tokio::join!(
        system_prune_in(&cx, PruneRequest::default(), fixture.fallback_root.path()),
        async {
            for _ in 0..1000 {
                if waits() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(waits(), "prune waits for the store lock");
            // As a command of an older Pandra rewrites the names while prune waits.
            let names = older_names(&fixture);
            drop(lock);
            names
        }
    );

    let document = document.expect("pruned");
    assert_eq!((document.removed.packages, document.removed.pins), (0, 0));
    assert!(
        package_dir(fixture.data(), &pinned).is_dir(),
        "the package stays"
    );
    let warnings: Vec<_> = document.warnings.iter().map(warning).collect();
    let path = names.to_str().expect("a UTF-8 path");
    assert_eq!(
        warnings,
        [(
            IssueCode::RecordInvalid,
            Some(path.to_owned()),
            vec!["pandra agent remove --force b".to_owned()]
        )]
    );
}
