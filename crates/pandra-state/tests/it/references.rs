//! Reference records of remote packages: recording fetches, moving references, and removing
//! them, with a fake [`PackageUsers`] standing in for sessions.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use pandra_fs::StoreLock;
use pandra_package::Digest;
use pandra_protocol::{Identity, LocalName};
use pandra_state::{
    BindRequest, ConfigUse, FetchHolder, Force, Held, HeldBy, MovedFrom, NameChoice, NameOrigin,
    NoPackageUsers, OlderKind, PackageHolder, PackageUser, PackageUsers, Pin, RecordedFetch,
    ReferenceRecord, Release, RemoteRef, StoreError, StoreRecord,
};
use serde_json::{Value, json};

use crate::common::{FixedUsers as Sessions, StoreFixture, time};
use crate::{Read, read_of};

fn oci() -> Identity {
    Identity::Oci("ghcr.io/acme/x".to_owned())
}

fn tag(name: &str) -> RemoteRef {
    RemoteRef::Tag(name.to_owned())
}

struct Fixture {
    base: StoreFixture,
}

impl std::ops::Deref for Fixture {
    type Target = StoreFixture;

    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

impl Fixture {
    fn new() -> Self {
        Self {
            base: StoreFixture::new(),
        }
    }

    /// Records that `reference` of `identity` names `digest`, and finishes any removal.
    fn fetch(
        &self,
        lock: &StoreLock<'_>,
        identity: &Identity,
        reference: RemoteRef,
        digest: Digest,
        now: &str,
    ) -> bool {
        let fetch = recorded(identity, reference, digest, now, FetchHolder::Installed);
        self.record(lock, &fetch, &NoPackageUsers).1
    }

    /// Records `fetch` with `users` as the sessions, and finishes any removal; returns what it
    /// replaced and whether a package was deleted.
    fn record(
        &self,
        lock: &StoreLock<'_>,
        fetch: &RecordedFetch,
        users: &dyn PackageUsers,
    ) -> (Option<MovedFrom>, bool) {
        let (moved, pending) = self.store.record_fetch(lock, fetch, users).expect("record");
        let removed = pending.is_some();
        if let Some(pending) = pending {
            pending.finish().expect("finish");
        }
        (moved, removed)
    }

    /// Pins `digest` of `identity` by `lockfile` under its digest's key.
    fn pin(&self, lock: &StoreLock<'_>, identity: &Identity, lockfile: &str, digest: Digest) {
        let fetch = recorded(
            identity,
            RemoteRef::PinnedDigest(digest),
            digest,
            NOW,
            FetchHolder::Pin {
                lockfile: PathBuf::from(lockfile),
            },
        );
        self.record(lock, &fetch, &NoPackageUsers);
    }

    fn record_of(&self, identity: &Identity) -> ReferenceRecord {
        self.store
            .reference_record(identity)
            .expect("read")
            .expect("recorded")
    }

    fn is_stored(&self, digest: &Digest) -> bool {
        self.store.package(digest).expect("look up").is_some()
    }

    fn installed(&self, identity: &Identity) -> Option<Held> {
        self.store
            .reference_record(identity)
            .expect("read")
            .and_then(|record| record.installed)
    }
}

/// A fetch to record of `reference` of `identity`, naming `digest`, held by `holder`.
fn recorded(
    identity: &Identity,
    reference: RemoteRef,
    digest: Digest,
    now: &str,
    holder: FetchHolder,
) -> RecordedFetch {
    RecordedFetch {
        identity: identity.clone(),
        reference,
        digest,
        name: Some("reviewer".parse().expect("name")),
        commit: None,
        now: time(now),
        registry_names: BTreeMap::new(),
        holder,
    }
}

fn session_of(digest: Digest) -> Sessions {
    Sessions {
        digest,
        users: vec![PackageUser {
            session_id: "s1".to_owned(),
        }],
    }
}

#[test]
fn installing_another_reference_replaces_the_installed_one() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    fixture.fetch(lock, &oci(), tag("1.0.0"), a, NOW);

    let fetch = recorded(&oci(), tag("2.0.0"), b, NOW, FetchHolder::Installed);
    let (moved, removed) = fixture.record(lock, &fetch, &NoPackageUsers);

    assert_eq!(
        fixture.installed(&oci()),
        Some(Held {
            key: "tag:2.0.0".to_owned(),
            digest: b,
        })
    );
    assert_eq!(
        moved,
        Some(MovedFrom {
            previous: a,
            previous_key: "tag:1.0.0".to_owned(),
            release: Some(Release::Deleted),
        })
    );
    assert!(removed);
    assert!(!fixture.is_stored(&a));
}

#[test]
fn installing_a_digest_of_the_installed_package_moves_the_key() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.fetch(lock, &oci(), tag("1.0.0"), a, NOW);

    let fetch = recorded(
        &oci(),
        RemoteRef::PinnedDigest(a),
        a,
        NOW,
        FetchHolder::Installed,
    );
    let (moved, removed) = fixture.record(lock, &fetch, &NoPackageUsers);

    assert_eq!(
        fixture.installed(&oci()).map(|held| held.key),
        Some(format!("digest:{a}"))
    );
    assert_eq!(
        moved,
        Some(MovedFrom {
            previous: a,
            previous_key: "tag:1.0.0".to_owned(),
            release: None,
        })
    );
    assert!(!removed);
    assert!(fixture.is_stored(&a));
}

#[test]
fn a_pin_keeps_the_package_the_install_replaced() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    fixture.pin(lock, &oci(), "/w1/pandra-guild.lock", a);
    fixture.fetch(lock, &oci(), tag("1.0.0"), a, NOW);

    let fetch = recorded(&oci(), tag("2.0.0"), b, NOW, FetchHolder::Installed);
    let (moved, removed) = fixture.record(lock, &fetch, &NoPackageUsers);

    assert_eq!(
        moved.and_then(|moved| moved.release),
        Some(Release::KeptByIdentities)
    );
    assert!(!removed);
    assert!(fixture.is_stored(&a));
}

#[test]
fn two_pins_of_one_lockfile_and_identity_stay() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    let lockfile = "/w1/pandra-guild.lock";
    fixture.pin(lock, &oci(), lockfile, a);
    fixture.pin(lock, &oci(), lockfile, b);

    let digests: Vec<Digest> = fixture
        .record_of(&oci())
        .pins
        .iter()
        .map(|pin| pin.digest)
        .collect();
    let mut expected = vec![a, b];
    expected.sort();
    assert_eq!(digests, expected);
    assert!(fixture.is_stored(&a) && fixture.is_stored(&b));

    let keep = HashSet::from([(oci(), b)]);
    let (released, pending) = fixture
        .store
        .unpin_except(lock, Path::new(lockfile), &keep, &NoPackageUsers)
        .expect("unpin");
    for pending in pending {
        pending.finish().expect("finish");
    }
    let released: Vec<(Identity, Digest, Release)> = released
        .into_iter()
        .map(|(identity, digest, release)| (identity, digest, release.expect("released")))
        .collect();
    assert_eq!(released, vec![(oci(), a, Release::Deleted)]);
    assert_eq!(
        fixture.record_of(&oci()).pins,
        vec![Pin {
            lockfile: PathBuf::from(lockfile),
            key: format!("digest:{b}"),
            digest: b,
        }]
    );
    assert!(!fixture.is_stored(&a));
    assert!(fixture.is_stored(&b));
}

/// A lockfile pins each package once: recording it again under another reference, as a guild
/// lock records a branch and a guild pull its commit, keeps one pin under the later reference.
#[test]
fn a_lockfile_pins_a_package_once() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let lockfile = "/w1/pandra-guild.lock";
    let holder = FetchHolder::Pin {
        lockfile: PathBuf::from(lockfile),
    };
    let by_tag = recorded(&oci(), tag("main"), a, NOW, holder.clone());
    fixture.record(lock, &by_tag, &NoPackageUsers);
    let by_digest = recorded(&oci(), RemoteRef::PinnedDigest(a), a, NOW, holder);

    fixture.record(lock, &by_digest, &NoPackageUsers);

    assert_eq!(
        fixture.record_of(&oci()).pins,
        vec![Pin {
            lockfile: PathBuf::from(lockfile),
            key: format!("digest:{a}"),
            digest: a,
        }]
    );
}

#[test]
fn two_lockfiles_pin_one_identity_apart() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    let c = fixture.publish(lock, "c");
    let (w1, w2) = ("/w1/pandra-guild.lock", "/w2/pandra-guild.lock");
    fixture.pin(lock, &oci(), w1, a);
    fixture.pin(lock, &oci(), w2, b);
    fixture.pin(lock, &oci(), w1, c);

    let keep = HashSet::from([(oci(), c)]);
    let (_, pending) = fixture
        .store
        .unpin_except(lock, Path::new(w1), &keep, &NoPackageUsers)
        .expect("unpin");
    for pending in pending {
        pending.finish().expect("finish");
    }

    let pins: Vec<(PathBuf, Digest)> = fixture
        .record_of(&oci())
        .pins
        .into_iter()
        .map(|pin| (pin.lockfile, pin.digest))
        .collect();
    assert_eq!(pins, vec![(PathBuf::from(w1), c), (PathBuf::from(w2), b)]);
    assert!(!fixture.is_stored(&a));
    assert!(fixture.is_stored(&b));
}

#[test]
fn removing_a_pinned_digest_spares_the_pins() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.pin(lock, &oci(), "/w1/pandra-guild.lock", a);
    fixture.fetch(lock, &oci(), tag("1.0.0"), a, NOW);

    let (removed, pending) = fixture
        .store
        .remove_pinned_package(lock, &a, Force::No, &NoPackageUsers)
        .expect("remove");

    assert!(pending.is_none());
    assert_eq!(removed.release, Release::KeptByIdentities);
    let record = fixture.record_of(&oci());
    assert_eq!(record.installed, None);
    assert_eq!(record.pins.len(), 1);
    assert!(fixture.is_stored(&a));
}

#[test]
fn a_pin_past_the_record_limit_is_refused() {
    const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.pin(lock, &oci(), "/w/pandra-guild.lock", a);
    let path = std::fs::read_dir(fixture.data_dir().join("store/references"))
        .expect("list")
        .next()
        .expect("one record")
        .expect("entry")
        .path();
    // Grows the record with pins of long lockfile paths, then one whose path takes it to 200
    // bytes under the limit; the paths sort in the order they are added.
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
    let size =
        |record: &serde_json::Value| serde_json::to_vec_pretty(record).expect("json").len() + 1;
    let target = MAX_RECORD_BYTES - 200;
    let long_pin = |n: usize| {
        json!({
            "lockfile": format!("/x{n:06}/{}", "p".repeat(4000)),
            "key": format!("digest:{a}"),
            "digest": a.to_string(),
        })
    };
    // Every long pin adds the same number of bytes, measured once.
    let before = size(&record);
    record["pins"]
        .as_array_mut()
        .expect("pins")
        .push(long_pin(0));
    let each = size(&record) - before;
    let count = (target - 5000 - before) / each;
    for n in 1..count {
        record["pins"]
            .as_array_mut()
            .expect("pins")
            .push(long_pin(n));
    }
    record["pins"].as_array_mut().expect("pins").push(json!({
        "lockfile": "/y", "key": format!("digest:{a}"), "digest": a.to_string(),
    }));
    let fill = target - size(&record);
    let last = count + 1;
    record["pins"][last]["lockfile"] = format!("/y{}", "q".repeat(fill)).into();
    let mut bytes = serde_json::to_vec_pretty(&record).expect("json");
    bytes.push(b'\n');
    assert_eq!(bytes.len(), target);
    std::fs::write(&path, &bytes).expect("plant");

    let long = recorded(
        &oci(),
        tag("1"),
        a,
        NOW,
        FetchHolder::Pin {
            lockfile: PathBuf::from(format!("/z{}", "r".repeat(298))),
        },
    );
    let error = fixture
        .store
        .record_fetch(lock, &long, &NoPackageUsers)
        .expect_err("too large");
    assert!(
        matches!(error, StoreError::RecordTooLarge { .. }),
        "{error:?}"
    );
    assert!(matches!(
        fixture.store.check_fetch(lock, &long),
        Err(StoreError::RecordTooLarge { .. })
    ));
    assert_eq!(std::fs::read(&path).expect("read"), bytes);

    let short = recorded(
        &oci(),
        tag("1"),
        a,
        NOW,
        FetchHolder::Pin {
            lockfile: PathBuf::from(format!("/z{}", "r".repeat(48))),
        },
    );
    fixture
        .store
        .record_fetch(lock, &short, &NoPackageUsers)
        .expect("accepted");
}

#[test]
fn a_fetch_entry_stays_while_sessions_hold_its_package() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    let sessions = session_of(a);
    let mut first = recorded(&oci(), tag("1.0.0"), a, NOW, FetchHolder::Installed);
    first.commit = Some("1".repeat(40));
    fixture.record(lock, &first, &sessions);

    let second = recorded(&oci(), tag("2.0.0"), b, NOW, FetchHolder::Installed);
    let (moved, _) = fixture.record(lock, &second, &sessions);

    assert_eq!(
        moved.and_then(|moved| moved.release),
        Some(Release::KeptBySessions(sessions.users))
    );
    assert!(fixture.is_stored(&a));
    let record = fixture.record_of(&oci());
    assert_eq!(record.packages[&a].commit, Some("1".repeat(40)));
    assert_eq!(
        fixture.store.remote_identities(&a).expect("identities"),
        Vec::<Identity>::new()
    );
}

#[test]
fn a_gone_package_loses_its_entry_at_the_next_write() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    let c = fixture.publish(lock, "c");
    let sessions = session_of(a);
    fixture.record(
        lock,
        &recorded(&oci(), tag("1.0.0"), a, NOW, FetchHolder::Installed),
        &sessions,
    );
    fixture.record(
        lock,
        &recorded(&oci(), tag("2.0.0"), b, NOW, FetchHolder::Installed),
        &sessions,
    );
    let (release, pending) = fixture
        .store
        .release_package(lock, &a, &NoPackageUsers)
        .expect("release");
    assert_eq!(release, Release::Deleted);
    pending.expect("deleted").finish().expect("finish");

    fixture.fetch(lock, &oci(), tag("3.0.0"), c, NOW);

    let entries: Vec<Digest> = fixture.record_of(&oci()).packages.into_keys().collect();
    let mut expected = vec![b, c];
    expected.sort();
    assert_eq!(entries, expected);
}

#[test]
fn identities_merge_remote_and_local() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let a = fixture.publish(&lock, "a");
    let now = "2026-11-10T12:00:00Z";
    let git = Identity::Git("github.com/acme/agents//x".to_owned());
    fixture.fetch(&lock, &oci(), tag("1"), a, now);
    fixture.fetch(&lock, &git, RemoteRef::DefaultBranch, a, now);
    let request = BindRequest {
        manifest_name: "reviewer".parse().expect("a name"),
        name: NameChoice::Explicit(LocalName::try_new("x").expect("name")),
        digest: a,
        origin: NameOrigin::Load {
            file: "/x.agent.tar".to_owned(),
        },
        config: ConfigUse::Unused,
        now: time(now),
        builder: "pandra 0.1.0".to_owned(),
    };
    fixture
        .store
        .bind_name(&lock, &request, &NoPackageUsers)
        .expect("bind");

    assert_eq!(
        fixture.store.identities(&a).expect("identities"),
        vec![
            oci(),
            git,
            Identity::LocalName(LocalName::try_new("x").expect("name")),
        ]
    );
}

const NOW: &str = "2026-11-10T12:00:00Z";

/// Removing references keeps a package while anything holds it.
#[test]
fn the_last_key_of_a_used_package_needs_force() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let now = NOW;
    let d = fixture.publish(lock, "d");
    fixture.fetch(lock, &oci(), tag("1"), d, now);
    let sessions = Sessions {
        digest: d,
        users: vec![PackageUser {
            session_id: "s1".to_owned(),
        }],
    };
    let error = fixture
        .store
        .remove_remote_reference(lock, &oci(), &tag("1"), Force::No, &sessions)
        .expect_err("in use");
    assert!(matches!(error, StoreError::InUse { .. }), "{error:?}");
    assert_eq!(
        fixture.installed(&oci()),
        Some(Held {
            key: "tag:1".to_owned(),
            digest: d,
        })
    );
    let (removed, pending) = fixture
        .store
        .remove_remote_reference(lock, &oci(), &tag("1"), Force::Yes, &sessions)
        .expect("forced");
    assert!(pending.is_none());
    assert_eq!(removed.release, Release::KeptBySessions(sessions.users));
    assert_eq!(fixture.installed(&oci()), None);
}

/// Removing references keeps a package while anything holds it.
#[test]
fn unknown_keys_and_absent_digests_are_not_found() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let now = NOW;
    let d = fixture.publish(lock, "d");
    fixture.fetch(lock, &oci(), tag("2"), d, now);
    let error = fixture
        .store
        .remove_remote_reference(lock, &oci(), &tag("9"), Force::No, &NoPackageUsers)
        .expect_err("unknown key");
    assert!(
        matches!(error, StoreError::ReferenceNotFound { .. }),
        "{error:?}"
    );
    let absent = Digest::sha256(b"absent");
    let error = fixture
        .store
        .remove_pinned_package(lock, &absent, Force::No, &NoPackageUsers)
        .expect_err("absent digest");
    assert!(
        matches!(error, StoreError::ReferenceNotFound { .. }),
        "{error:?}"
    );
}

/// A record that is a FIFO fails at once instead of blocking every command that reads the store.
#[test]
fn a_fifo_record_does_not_block() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.fetch(lock, &oci(), tag("1"), a, NOW);
    let dir = fixture.data_dir().join("store/references");
    let real = std::fs::read_dir(&dir)
        .expect("list")
        .next()
        .expect("one record")
        .expect("entry")
        .path();
    std::fs::remove_file(&real).expect("remove the record");
    let status = std::process::Command::new("mkfifo")
        .arg(&real)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    // With nobody writing to it, a read that waited would never return.
    for error in [
        fixture.store.reference_record(&oci()).expect_err("a FIFO"),
        fixture.store.reference_records().expect_err("a FIFO"),
    ] {
        assert!(
            matches!(error, StoreError::Damaged(ref damaged) if damaged.path == real),
            "{error:?}"
        );
    }
}

/// A pinned removal of a package that sessions use is refused before anything is written.
#[test]
fn pinned_removals_of_a_used_package_need_force() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.fetch(lock, &oci(), RemoteRef::PinnedDigest(a), a, NOW);
    let sessions = Sessions {
        digest: a,
        users: vec![PackageUser {
            session_id: "s1".to_owned(),
        }],
    };

    let error = fixture
        .store
        .remove_pinned_package(lock, &a, Force::No, &sessions)
        .expect_err("in use");
    assert!(matches!(error, StoreError::InUse { .. }), "{error:?}");
    assert_eq!(
        fixture.installed(&oci()),
        Some(Held {
            key: format!("digest:{a}"),
            digest: a,
        }),
        "nothing was written"
    );

    let (removed, pending) = fixture
        .store
        .remove_pinned_package(lock, &a, Force::Yes, &sessions)
        .expect("forced");
    assert!(pending.is_none());
    assert_eq!(removed.release, Release::KeptBySessions(sessions.users));
    assert_eq!(fixture.installed(&oci()), None);
}

/// A pinned removal names the last of the loaded names among the holders it removed, in name
/// order, never a built one.
#[test]
fn a_pinned_removal_names_the_last_loaded_name_it_removed() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.fetch(lock, &oci(), RemoteRef::PinnedDigest(a), a, NOW);
    let built = NameOrigin::Build {
        project_dir: "/p".to_owned(),
    };
    let loaded = NameOrigin::Load {
        file: "/x.agent.tar".to_owned(),
    };
    // The built name sorts after the loaded one.
    for (local, origin, now) in [("copy", loaded, NOW), ("reviewer", built, NOW)] {
        let request = BindRequest {
            manifest_name: "reviewer".parse().expect("a name"),
            name: NameChoice::Explicit(LocalName::try_new(local).expect("name")),
            digest: a,
            origin,
            config: ConfigUse::Unused,
            now: time(now),
            builder: "pandra 0.1.0".to_owned(),
        };
        fixture
            .store
            .bind_name(lock, &request, &NoPackageUsers)
            .expect("bind");
    }

    let (removed, _) = fixture
        .store
        .remove_pinned_package(lock, &a, Force::Yes, &NoPackageUsers)
        .expect("removed");

    assert_eq!(
        removed.last_loaded_name,
        Some(LocalName::try_new("copy").expect("name"))
    );
}

/// A holder is named as a command names it, and by what `agent list`'s `REF` column shows.
#[test]
fn holders_are_named_as_commands_name_them() {
    struct Row {
        name: &'static str,
        holder: PackageHolder,
        command_text: String,
        short_ref: &'static str,
    }
    let git = Identity::Git("github.com/acme/agents//x".to_owned());
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let digest = format!("sha256:{}{}", "0123456789ab", "f".repeat(52));
    let remote = |identity: &Identity, key: &str| PackageHolder {
        identity: identity.clone(),
        key: Some(key.to_owned()),
        held_by: HeldBy::Installed,
    };
    let rows = [
        Row {
            name: "an OCI tag",
            holder: remote(&oci(), "tag:1.2.0"),
            command_text: "ghcr.io/acme/x:1.2.0".to_owned(),
            short_ref: "1.2.0",
        },
        Row {
            name: "a Git ref",
            holder: remote(&git, "ref:v1"),
            command_text: "github.com/acme/agents/x@v1".to_owned(),
            short_ref: "v1",
        },
        Row {
            name: "a Git default branch",
            holder: remote(&git, "default"),
            command_text: "github.com/acme/agents/x".to_owned(),
            short_ref: "<default branch>",
        },
        Row {
            name: "a pinned commit",
            holder: remote(&git, &format!("commit:{commit}")),
            command_text: format!("github.com/acme/agents/x@{commit}"),
            short_ref: "0123456789ab",
        },
        Row {
            name: "a pinned digest",
            holder: remote(&oci(), &format!("digest:{digest}")),
            command_text: format!("ghcr.io/acme/x@{digest}"),
            short_ref: "0123456789ab",
        },
        Row {
            name: "a local name",
            holder: PackageHolder {
                identity: Identity::LocalName(LocalName::try_new("copy").expect("name")),
                key: None,
                held_by: HeldBy::LocalName,
            },
            command_text: "copy".to_owned(),
            short_ref: "-",
        },
    ];
    for row in rows {
        assert_eq!(row.holder.command_text(), row.command_text, "{}", row.name);
        assert_eq!(row.holder.short_ref(), row.short_ref, "{}", row.name);
    }
}

#[test]
fn a_record_with_unknown_fields_reads_as_without_them() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let b = fixture.publish(lock, "b");
    fixture.pin(lock, &oci(), "/w/pandra-guild.lock", a);
    fixture.fetch(lock, &oci(), tag("2"), b, NOW);
    let before = fixture.store.reference_records().expect("read");
    let file = std::fs::read_dir(fixture.data_dir().join("store/references"))
        .expect("list")
        .next()
        .expect("one record")
        .expect("entry")
        .path();

    pandra_test_support::add_unknown_fields(
        &file,
        &[
            "",
            "/installed",
            "/pins/0",
            &format!("/packages/{a}"),
            &format!("/packages/{b}"),
        ],
    );

    assert_eq!(fixture.store.reference_records().expect("read"), before);
}

impl Fixture {
    /// The file of `identity`'s record: the SHA-256 of its kind key, under `store/references`.
    fn record_file(&self, identity: &Identity) -> PathBuf {
        let name = Digest::sha256(identity.kind_key().as_bytes()).hex();
        self.data_dir()
            .join(format!("store/references/{name}.json"))
    }
}

/// Rewrites the JSON record at `path` with `edit`, compact, as a hand edit might.
fn edit_record(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut value: Value =
        serde_json::from_slice(&std::fs::read(path).expect("read")).expect("JSON");
    edit(&mut value);
    std::fs::write(path, serde_json::to_vec(&value).expect("JSON")).expect("write");
}

fn other() -> Identity {
    Identity::Oci("ghcr.io/acme/other".to_owned())
}

#[test]
fn a_record_of_an_older_form_names_its_identity() {
    struct Row {
        name: &'static str,
        edit: fn(&mut Value),
        /// The identity whose file holds the edited record.
        filed_as: fn() -> Identity,
        older: bool,
    }
    let rows = [
        Row {
            name: "pins of an older form",
            edit: |value| value["pins"] = json!("x"),
            filed_as: oci,
            older: true,
        },
        Row {
            name: "in the file of another identity",
            edit: |value| value["pins"] = json!("x"),
            filed_as: other,
            older: false,
        },
        Row {
            name: "a whole record in the file of another identity",
            edit: |_| {},
            filed_as: other,
            older: false,
        },
        Row {
            name: "without its identity",
            edit: |value| {
                value["pins"] = json!("x");
                value.as_object_mut().expect("an object").remove("identity");
            },
            filed_as: oci,
            older: false,
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        let lock = &fixture.lock();
        let a = fixture.publish(lock, "a");
        fixture.fetch(lock, &oci(), tag("1"), a, NOW);
        let file = fixture.record_file(&oci());
        edit_record(&file, row.edit);
        let filed_as = (row.filed_as)();
        let target = fixture.record_file(&filed_as);
        std::fs::rename(&file, &target).expect("file the record");

        let expected = if row.older {
            Read::Older(target.clone(), OlderKind::Reference(oci()))
        } else {
            Read::Damaged(target.clone(), StoreRecord::Reference)
        };
        assert_eq!(
            read_of(&fixture.store.reference_record(&filed_as)),
            expected,
            "{}",
            row.name
        );
        let scan = fixture.store.scan_reference_records().expect("scan");
        let unusable: Vec<Read> = scan
            .unusable
            .into_iter()
            .map(|error| read_of::<()>(&Err(error)))
            .collect();
        assert_eq!(unusable, [expected], "{}: the scan", row.name);
        assert!(target.exists(), "{}: the file stays", row.name);
    }
}

#[test]
fn a_scan_reports_each_unusable_record() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    let [valid, older, damaged] =
        ["valid", "older", "damaged"].map(|name| Identity::Oci(format!("ghcr.io/acme/{name}")));
    for identity in [&valid, &older, &damaged] {
        fixture.fetch(lock, identity, tag("1"), a, NOW);
    }
    edit_record(&fixture.record_file(&older), |value| {
        value["pins"] = json!("x");
    });
    std::fs::write(fixture.record_file(&damaged), "not json").expect("damage");

    let scan = fixture.store.scan_reference_records().expect("scan");

    let usable: Vec<&Identity> = scan.usable.iter().map(|record| &record.identity).collect();
    assert_eq!(usable, [&valid]);
    let mut expected = vec![
        Read::Older(fixture.record_file(&older), OlderKind::Reference(older)),
        Read::Damaged(fixture.record_file(&damaged), StoreRecord::Reference),
    ];
    // In the order of their files' paths.
    expected.sort_by_key(|read| match read {
        Read::Older(path, _) | Read::Damaged(path, _) => path.clone(),
        _ => PathBuf::new(),
    });
    let unusable: Vec<Read> = scan
        .unusable
        .into_iter()
        .map(|error| read_of::<()>(&Err(error)))
        .collect();
    assert_eq!(unusable, expected);
}

#[test]
fn removing_an_older_reference_keeps_a_readable_one() {
    let fixture = Fixture::new();
    let lock = &fixture.lock();
    let a = fixture.publish(lock, "a");
    fixture.fetch(lock, &oci(), tag("1"), a, NOW);
    let before = std::fs::read(fixture.record_file(&oci())).expect("read");

    let refused = fixture.store.remove_older_reference(lock, &oci());

    assert!(
        matches!(refused, Err(StoreError::ReferenceNotFound { .. })),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read(fixture.record_file(&oci())).expect("read"),
        before
    );
}
