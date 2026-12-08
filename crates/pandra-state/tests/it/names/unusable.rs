//! Local names' records that this version cannot use: entries of an older form, and their removal.

use pandra_state::{OlderKind, StoreRecord};

use super::*;
use crate::{Read, read_of};

impl Fixture {
    /// Rewrites `names.json` with `edit`, compact, as a hand edit or an earlier Pandra might.
    fn edit_names(&self, edit: impl FnOnce(&mut Value)) {
        let mut value: Value =
            serde_json::from_slice(&self.names_json().expect("a record")).expect("JSON");
        edit(&mut value);
        fs::write(self.names_path(), serde_json::to_vec(&value).expect("JSON")).expect("write");
    }
}

/// `names.json` with the valid names `a`, `b`, and `c`, each bound to its own package.
fn three_names() -> Fixture {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    for local in ["a", "b", "c"] {
        let digest = fixture.publish(&lock, local);
        fixture.name_package(&lock, digest, &[local]);
    }
    drop(lock);
    fixture
}

fn older_names(fixture: &Fixture, names: &[&str]) -> Read {
    Read::Older(
        fixture.names_path(),
        OlderKind::Names(names.iter().map(|local| name(local)).collect()),
    )
}

#[test]
fn an_entry_of_an_older_form_names_its_name() {
    struct Row {
        name: &'static str,
        edit: fn(&mut Value),
        older: Option<&'static [&'static str]>,
    }
    let rows = [
        Row {
            name: "one entry of an older form",
            edit: |value| value["names"]["b"]["bound_at"] = json!(5),
            older: Some(&["b"]),
        },
        Row {
            name: "two entries of an older form",
            edit: |value| {
                value["names"]["b"]["bound_at"] = json!(5);
                value["names"]["c"]["digest"] = json!(5);
            },
            older: Some(&["b", "c"]),
        },
        Row {
            name: "a key that is no local name beside an older entry",
            edit: |value| {
                value["names"]["b"]["bound_at"] = json!(5);
                value["names"]["Not A Name"] = value["names"]["a"].clone();
            },
            older: None,
        },
        Row {
            name: "names that are no object",
            edit: |value| value["names"] = json!([]),
            older: None,
        },
    ];
    for row in rows {
        let fixture = three_names();
        fixture.edit_names(row.edit);

        let expected = match row.older {
            Some(names) => older_names(&fixture, names),
            None => Read::Damaged(fixture.names_path(), StoreRecord::Names),
        };
        assert_eq!(read_of(&fixture.store.names()), expected, "{}", row.name);
    }

    let fixture = three_names();
    fixture.edit_names(|value| value["version"] = json!(2));
    assert_eq!(
        read_of(&fixture.store.names()),
        Read::Newer(fixture.names_path()),
        "a newer record"
    );
}

#[test]
fn removing_older_names_keeps_the_other_entries() {
    let fixture = three_names();
    fixture.edit_names(|value| {
        value["names"]["b"]["bound_at"] = json!(5);
        // A field this version does not know, which a rewrite from parsed entries would drop.
        value["names"]["a"]["added_later"] = json!(1);
    });
    let entry = |name: &str| {
        let value: Value =
            serde_json::from_slice(&fixture.names_json().expect("a record")).expect("JSON");
        value["names"][name].clone()
    };
    let (a, c) = (entry("a"), entry("c"));
    let before = fixture.names_json();
    let lock = fixture.lock();

    let refused = fixture.store.remove_older_names(&lock, &[name("a")]);
    assert_eq!(read_of(&refused), older_names(&fixture, &["b"]));
    assert_eq!(fixture.names_json(), before);

    fixture
        .store
        .remove_older_names(&lock, &[name("b")])
        .expect("remove");
    let names = fixture.store.names().expect("the record reads");
    let listed: Vec<&str> = names.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(listed, ["a", "c"]);
    assert_eq!((entry("a"), entry("c")), (a, c));
}

/// A compact record near the size its reader takes grows when it is written pretty-printed, so a
/// removal that would write it past that size is refused before it writes.
#[test]
fn removing_older_names_never_writes_a_record_its_reader_refuses() {
    // The limit of the names record's reader, 4 MiB.
    const LIMIT: usize = 4 * 1024 * 1024;
    let fixture = Fixture::new();
    let entry = |builder: &str| {
        json!({
            "digest": Digest::sha256(b"x").to_string(),
            "origin": {"kind": "build", "project_dir": "/p"},
            "bound_at": "2026-11-09T06:00:00Z",
            "builder": builder,
        })
    };
    let record_of = |count: usize, builder: &str| {
        let mut names: serde_json::Map<String, Value> = (0..count)
            .map(|index| (format!("n{index:05}"), entry(BUILDER)))
            .collect();
        names.insert("n00000".to_owned(), entry(builder));
        let mut older = entry(BUILDER);
        older["bound_at"] = json!(5);
        names.insert("older".to_owned(), older);
        serde_json::to_vec(&json!({"version": 1, "names": names})).expect("serialize")
    };
    let (one, two) = (record_of(1, BUILDER).len(), record_of(2, BUILDER).len());
    let count = (LIMIT - 1 - one) / (two - one) + 1;
    let short = record_of(count, BUILDER).len();
    let padded = format!("{BUILDER}{}", "x".repeat(LIMIT - 1 - short));
    let record = record_of(count, &padded);
    assert_eq!(record.len(), LIMIT - 1);
    fs::write(fixture.names_path(), &record).expect("plant");

    let refused = fixture
        .store
        .remove_older_names(&fixture.lock(), &[name("older")]);

    assert_eq!(read_of(&refused), Read::Invalid(fixture.names_path()));
    assert_eq!(fixture.names_json(), Some(record));
    assert_eq!(
        fixture.store.older_names().expect("the record still reads"),
        [name("older")]
    );
}

#[test]
fn a_damaged_record_is_told_from_one_that_is_not_a_file() {
    struct Row {
        name: &'static str,
        plant: fn(&Fixture),
        expected: fn(&Fixture) -> Read,
    }
    let damaged = |fixture: &Fixture| Read::Damaged(fixture.names_path(), StoreRecord::Names);
    let directory = |fixture: &Fixture| Read::NotRegular(fixture.names_path(), true);
    let rows = [
        Row {
            name: "not JSON",
            plant: |fixture| fs::write(fixture.names_path(), "not json").expect("damage"),
            expected: damaged,
        },
        Row {
            name: "a link to a valid record elsewhere",
            plant: |fixture| {
                let elsewhere = fixture.data_dir().join("names-elsewhere.json");
                fs::rename(fixture.names_path(), &elsewhere).expect("move the record");
                std::os::unix::fs::symlink(&elsewhere, fixture.names_path()).expect("link");
            },
            expected: damaged,
        },
        Row {
            name: "a FIFO, read without waiting",
            plant: |fixture| {
                fs::remove_file(fixture.names_path()).expect("remove the record");
                let status = std::process::Command::new("mkfifo")
                    .arg(fixture.names_path())
                    .status()
                    .expect("run mkfifo");
                assert!(status.success(), "mkfifo failed");
            },
            expected: damaged,
        },
        Row {
            name: "a directory",
            plant: |fixture| {
                fs::remove_file(fixture.names_path()).expect("remove the record");
                fs::create_dir(fixture.names_path()).expect("a directory");
            },
            expected: directory,
        },
        Row {
            name: "a newer record",
            plant: |fixture| {
                fixture.edit_names(|value| value["version"] = json!(2));
            },
            expected: |fixture| Read::Newer(fixture.names_path()),
        },
    ];
    for row in rows {
        let fixture = three_names();
        (row.plant)(&fixture);

        assert_eq!(
            read_of(&fixture.store.names()),
            (row.expected)(&fixture),
            "{}",
            row.name
        );
    }
}

/// A directory the user cannot open in the record's place is a directory too, not a failure to
/// read the data directory.
#[test]
fn a_directory_that_cannot_be_opened_is_one_pandra_did_not_write() {
    if pandra_test_support::skip_as_root() {
        return;
    }
    let fixture = three_names();
    fs::remove_file(fixture.names_path()).expect("remove the record");
    fs::create_dir(fixture.names_path()).expect("a directory");
    fs::set_permissions(fixture.names_path(), fs::Permissions::from_mode(0o000))
        .expect("close the directory");

    let read = read_of(&fixture.store.names());

    fs::set_permissions(fixture.names_path(), fs::Permissions::from_mode(0o700))
        .expect("open the directory again");
    assert_eq!(read, Read::NotRegular(fixture.names_path(), true));
}
