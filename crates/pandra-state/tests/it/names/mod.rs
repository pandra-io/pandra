//! Local names: binding, moving, and removing them, and releasing the packages that lose their last
//! identity, with a fake [`PackageUsers`] standing in for sessions.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use pandra_fs::StoreLock;
use pandra_package::Digest;
use pandra_protocol::{Identity, LocalName};
use pandra_state::{
    BindOutcome, BindRequest, ConfigUse, Force, NameChoice, NameInUseReason, NameOrigin,
    NameRecord, NoPackageUsers, PackageUser, PendingRemoval, Release, RemovedName, StoreError,
};
use serde_json::{Value, json};

use crate::common::{FixedUsers as Sessions, StoreFixture, package, time};

mod unusable;

const BUILDER: &str = "pandra 0.1.0";

fn name(name: &str) -> LocalName {
    LocalName::try_new(name).expect("a valid name")
}

/// The manifest name of `reviewer`, taken without `--name`.
fn from_manifest() -> NameChoice {
    NameChoice::FromManifest(name("reviewer"))
}

/// A build from `project_dir`, with nothing in the configuration.
fn build(choice: NameChoice, digest: Digest, project_dir: &str) -> BindRequest {
    BindRequest {
        manifest_name: "reviewer".parse().expect("a name"),
        name: choice,
        digest,
        origin: NameOrigin::Build {
            project_dir: project_dir.to_owned(),
        },
        config: ConfigUse::Unused,
        now: time("2026-11-09T06:00:00Z"),
        builder: BUILDER.to_owned(),
    }
}

/// A load of `file`, with nothing in the configuration.
fn load(choice: NameChoice, digest: Digest, file: &str) -> BindRequest {
    BindRequest {
        origin: NameOrigin::Load {
            file: file.to_owned(),
        },
        ..build(choice, digest, "")
    }
}

fn session(id: &str) -> PackageUser {
    PackageUser {
        session_id: id.to_owned(),
    }
}

/// The sessions `ids`, which use the package with `digest`.
fn sessions(digest: Digest, ids: &[&str]) -> Sessions {
    Sessions {
        digest,
        users: ids.iter().copied().map(session).collect(),
    }
}

/// A store in a fresh home directory.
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

    fn names_path(&self) -> PathBuf {
        self.data_dir().join("store/names.json")
    }

    /// The bytes of `names.json`, or `None` when there is none.
    fn names_json(&self) -> Option<Vec<u8>> {
        match fs::read(self.names_path()) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => panic!("cannot read names.json: {error}"),
        }
    }

    fn record(&self, local: &str) -> Option<NameRecord> {
        let names = self.store.names().expect("names");
        names.get(&name(local)).cloned()
    }

    fn is_stored(&self, digest: &Digest) -> bool {
        self.store.package(digest).expect("look up").is_some()
    }

    fn tmp_is_empty(&self) -> bool {
        fs::read_dir(self.data_dir().join("tmp"))
            .expect("list")
            .next()
            .is_none()
    }

    /// Binds each of `names`, given with `--name`, to the package with `digest`, each built by
    /// a project of its own so that no name renames another.
    fn name_package(&self, lock: &StoreLock<'_>, digest: Digest, names: &[&str]) {
        for local in names {
            let choice = NameChoice::Explicit(name(local));
            let project = format!("/p/{local}");
            self.store
                .bind_name(lock, &build(choice, digest, &project), &NoPackageUsers)
                .expect("bind");
        }
    }

    /// Checks that the package with `digest` is gone, and `pending` deletes its files, exactly
    /// when `release` is [`Release::Deleted`].
    fn assert_released(
        &self,
        digest: &Digest,
        release: &Release,
        pending: impl IntoIterator<Item = PendingRemoval>,
        what: &str,
    ) {
        let pending: Vec<PendingRemoval> = pending.into_iter().collect();
        let deleted = *release == Release::Deleted;
        assert_eq!(self.is_stored(digest), !deleted, "{what}");
        assert_eq!(pending.len(), usize::from(deleted), "{what}");
        for pending in pending {
            pending.finish().expect("finish");
            assert!(self.tmp_is_empty(), "{what}");
        }
    }
}

#[test]
fn manifest_name_is_assigned_when_free() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    let request = BindRequest {
        now: time("2026-11-09T06:12:03Z"),
        ..build(from_manifest(), digest, "/p")
    };

    let (outcome, _, pending) = fixture
        .store
        .bind_name(&lock, &request, &NoPackageUsers)
        .expect("bind");
    assert_eq!(outcome, BindOutcome::Assigned);
    assert!(pending.is_empty());
    let written: Value =
        serde_json::from_slice(&fixture.names_json().expect("names.json")).expect("JSON");
    assert_eq!(
        written,
        json!({
            "version": 1,
            "names": {
                "reviewer": {
                    "digest": digest.to_string(),
                    "origin": {"kind": "build", "project_dir": "/p"},
                    "manifest_name": "reviewer",
                    "bound_at": "2026-11-09T06:12:03Z",
                    "builder": BUILDER,
                },
            },
        })
    );
}

#[test]
fn configuration_use_blocks_the_manifest_name() {
    for (config, reason) in [
        (ConfigUse::Used, NameInUseReason::Configuration),
        (
            ConfigUse::Unreadable,
            NameInUseReason::ConfigurationUnreadable,
        ),
    ] {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let digest = fixture.publish(&lock, "one");

        let refused = BindRequest {
            config,
            ..build(from_manifest(), digest, "/p")
        };
        let error = fixture
            .store
            .bind_name(&lock, &refused, &NoPackageUsers)
            .expect_err("the configuration uses the name");
        assert!(
            matches!(
                &error,
                StoreError::NameInUse { name: refused, reason: found }
                    if *refused == name("reviewer") && *found == reason
            ),
            "{config:?}: {error:?}"
        );
        assert_eq!(fixture.names_json(), None, "{config:?}");

        let explicit = BindRequest {
            config,
            ..build(NameChoice::Explicit(name("reviewer")), digest, "/p")
        };
        let (outcome, _, _) = fixture
            .store
            .bind_name(&lock, &explicit, &NoPackageUsers)
            .expect("--name ignores the configuration");
        assert_eq!(outcome, BindOutcome::Assigned, "{config:?}");
    }
}

#[test]
fn same_project_moves_its_name() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let first = fixture.publish(&lock, "one");
    let second = fixture.publish(&lock, "two");
    fixture
        .store
        .bind_name(&lock, &build(from_manifest(), first, "/p"), &NoPackageUsers)
        .expect("bind");

    // By now the configuration has settings for the agent, which never stop its own project.
    let rebuild = BindRequest {
        config: ConfigUse::Used,
        now: time("2026-11-10T00:00:00Z"),
        ..build(from_manifest(), second, "/p")
    };
    let (outcome, _, pending) = fixture
        .store
        .bind_name(&lock, &rebuild, &NoPackageUsers)
        .expect("move");
    assert_eq!(
        outcome,
        BindOutcome::Moved {
            previous: first,
            release: Release::Deleted,
        }
    );
    assert!(!fixture.is_stored(&first), "renamed away at once");
    pending
        .into_iter()
        .next()
        .expect("the first package is deleted")
        .finish()
        .expect("finish");
    assert!(fixture.tmp_is_empty());
    assert_eq!(
        fixture.record("reviewer"),
        Some(NameRecord {
            manifest_name: Some("reviewer".parse().expect("a name")),
            digest: second,
            origin: rebuild.origin,
            bound_at: rebuild.now,
            builder: BUILDER.to_owned(),
        })
    );
}

#[test]
fn other_project_cannot_take_the_name() {
    // (what, the request that bound the name, the request that is refused)
    type Request = fn(NameChoice, Digest) -> BindRequest;
    let rows: [(&str, Request, Request); 2] = [
        (
            "another project",
            |choice, digest| build(choice, digest, "/p"),
            |choice, digest| build(choice, digest, "/q"),
        ),
        (
            "a load, which never moves a name, even from the same file",
            |choice, digest| load(choice, digest, "/f/reviewer.agent.tar"),
            |choice, digest| load(choice, digest, "/f/reviewer.agent.tar"),
        ),
    ];
    for (what, bound, refused) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let first = fixture.publish(&lock, "one");
        let second = fixture.publish(&lock, "two");
        fixture
            .store
            .bind_name(&lock, &bound(from_manifest(), first), &NoPackageUsers)
            .expect("bind");
        let before = fixture.names_json();

        let error = fixture
            .store
            .bind_name(&lock, &refused(from_manifest(), second), &NoPackageUsers)
            .expect_err("the name is taken");
        assert!(
            matches!(
                &error,
                StoreError::NameInUse {
                    reason: NameInUseReason::Store { digest },
                    ..
                } if *digest == first
            ),
            "{what}: {error:?}"
        );
        assert_eq!(fixture.names_json(), before, "{what}");
    }
}

#[test]
fn same_digest_is_unchanged() {
    for choice in [from_manifest(), NameChoice::Explicit(name("reviewer"))] {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let digest = fixture.publish(&lock, "one");
        let file = "/f/reviewer.agent.tar";
        fixture
            .store
            .bind_name(&lock, &load(from_manifest(), digest, file), &NoPackageUsers)
            .expect("bind");
        let before = fixture.names_json();

        let again = BindRequest {
            now: time("2026-11-10T00:00:00Z"),
            ..load(choice.clone(), digest, file)
        };
        let (outcome, _, pending) = fixture
            .store
            .bind_name(&lock, &again, &NoPackageUsers)
            .expect("bind again");
        assert_eq!(outcome, BindOutcome::Unchanged, "{choice:?}");
        assert!(pending.is_empty());
        assert_eq!(fixture.names_json(), before, "{choice:?}");
    }
}

#[test]
fn building_the_same_digest_moves_the_record_to_the_build() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    let loaded_at = time("2026-11-09T06:00:00Z");
    let file = "/f/reviewer.agent.tar";
    fixture
        .store
        .bind_name(&lock, &load(from_manifest(), digest, file), &NoPackageUsers)
        .expect("load");

    for project_dir in ["/p", "/q"] {
        let rebuild = BindRequest {
            now: time("2026-11-10T00:00:00Z"),
            builder: "pandra 0.2.0".to_owned(),
            ..build(from_manifest(), digest, project_dir)
        };
        let (outcome, _, pending) = fixture
            .store
            .bind_name(&lock, &rebuild, &NoPackageUsers)
            .expect("build");
        assert_eq!(outcome, BindOutcome::OriginMoved, "{project_dir}");
        assert!(pending.is_empty());
        // The name has had the digest since the load.
        assert_eq!(
            fixture.record("reviewer"),
            Some(NameRecord {
                manifest_name: Some("reviewer".parse().expect("a name")),
                digest,
                origin: rebuild.origin,
                bound_at: loaded_at,
                builder: "pandra 0.2.0".to_owned(),
            }),
            "{project_dir}"
        );
    }

    // Neither loading the file again nor building again from the same project changes the record.
    let before = fixture.names_json();
    for again in [
        load(from_manifest(), digest, file),
        build(from_manifest(), digest, "/q"),
    ] {
        let (outcome, _, _) = fixture
            .store
            .bind_name(&lock, &again, &NoPackageUsers)
            .expect("bind again");
        assert_eq!(outcome, BindOutcome::Unchanged, "{:?}", again.origin);
        assert_eq!(fixture.names_json(), before, "{:?}", again.origin);
    }
}

#[test]
fn check_bind_agrees_with_bind_name() {
    type Request = fn(Digest) -> BindRequest;
    // The refusal expected, given the digest of the package the earlier binding named.
    type Refusal = fn(Digest) -> Option<NameInUseReason>;
    // (what, the earlier binding of the package "one", the request for the package "two", the
    // refusal)
    let rows: [(&str, Option<Request>, Request, Refusal); 3] = [
        (
            "the configuration uses the name",
            None,
            |digest| BindRequest {
                config: ConfigUse::Used,
                ..build(from_manifest(), digest, "/p")
            },
            |_| Some(NameInUseReason::Configuration),
        ),
        (
            "another project has the name",
            Some(|digest| build(from_manifest(), digest, "/p")),
            |digest| build(from_manifest(), digest, "/q"),
            |first| Some(NameInUseReason::Store { digest: first }),
        ),
        (
            "the same project has the name",
            Some(|digest| build(from_manifest(), digest, "/p")),
            |digest| build(from_manifest(), digest, "/p"),
            |_| None,
        ),
    ];
    for (what, bound, request, refusal) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let first = fixture.publish(&lock, "one");
        let second = fixture.publish(&lock, "two");
        if let Some(bound) = bound {
            fixture
                .store
                .bind_name(&lock, &bound(first), &NoPackageUsers)
                .expect("bind");
        }
        let request = request(second);
        let before = fixture.names_json();

        let checked = fixture.store.check_bind(&lock, &request);
        assert_eq!(fixture.names_json(), before, "{what}: check_bind wrote");
        let bound = fixture.store.bind_name(&lock, &request, &NoPackageUsers);
        if let Some(reason) = refusal(first) {
            for result in [checked.map(drop), bound.map(drop)] {
                assert!(
                    matches!(
                        &result,
                        Err(StoreError::NameInUse { reason: found, .. }) if *found == reason
                    ),
                    "{what}: {result:?}"
                );
            }
            assert_eq!(fixture.names_json(), before, "{what}: bind_name wrote");
        } else {
            assert!(checked.is_ok(), "{what}: {checked:?}");
            assert!(bound.is_ok(), "{what}: {bound:?}");
        }
    }
}

#[test]
fn moved_package_used_by_a_session_is_kept() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let first = fixture.publish(&lock, "one");
    let second = fixture.publish(&lock, "two");
    fixture
        .store
        .bind_name(&lock, &build(from_manifest(), first, "/p"), &NoPackageUsers)
        .expect("bind");
    let (outcome, _, pending) = fixture
        .store
        .bind_name(
            &lock,
            &build(from_manifest(), second, "/p"),
            &sessions(first, &["s1"]),
        )
        .expect("move");
    assert_eq!(
        outcome,
        BindOutcome::Moved {
            previous: first,
            release: Release::KeptBySessions(vec![session("s1")]),
        }
    );
    assert!(pending.is_empty());
    assert!(fixture.is_stored(&first));
    assert_eq!(fixture.store.identities(&first).expect("identities"), []);
}

#[test]
fn second_name_keeps_the_package() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let first = fixture.publish(&lock, "one");
    let second = fixture.publish(&lock, "two");
    // Another project names the same package, so the move leaves it a name.
    for (choice, project) in [
        (from_manifest(), "/p"),
        (NameChoice::Explicit(name("reviewer-old")), "/q"),
    ] {
        fixture
            .store
            .bind_name(&lock, &build(choice, first, project), &NoPackageUsers)
            .expect("bind");
    }
    assert_eq!(
        fixture.store.identities(&first).expect("identities"),
        [
            Identity::LocalName(name("reviewer")),
            Identity::LocalName(name("reviewer-old")),
        ]
    );

    let (outcome, _, pending) = fixture
        .store
        .bind_name(
            &lock,
            &build(from_manifest(), second, "/p"),
            &NoPackageUsers,
        )
        .expect("move");
    assert_eq!(
        outcome,
        BindOutcome::Moved {
            previous: first,
            release: Release::KeptByIdentities,
        }
    );
    assert!(pending.is_empty());
    assert!(fixture.is_stored(&first));
    assert_eq!(
        fixture.store.identities(&first).expect("identities"),
        [Identity::LocalName(name("reviewer-old"))]
    );
}

#[test]
fn remove_name_follows_decision_35() {
    // (what, the package's names, sessions that use it, force, whether the removed name is
    // pinned to the package's digest, the release)
    type Row = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        Force,
        bool,
        Release,
    );
    let rows: [Row; 3] = [
        (
            "the last name, pinned to its digest",
            &["reviewer"],
            &[],
            Force::No,
            true,
            Release::Deleted,
        ),
        (
            "another name remains",
            &["reviewer", "reviewer-old"],
            &[],
            Force::No,
            false,
            Release::KeptByIdentities,
        ),
        (
            "the last name of a package sessions use, forced",
            &["reviewer"],
            &["s1"],
            Force::Yes,
            false,
            Release::KeptBySessions(vec![session("s1")]),
        ),
    ];
    for (what, names, users, force, pinned, release) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let digest = fixture.publish(&lock, "one");
        fixture.name_package(&lock, digest, names);

        let expected = pinned.then_some(&digest);
        let users = sessions(digest, users);
        let (removed, pending) = fixture
            .store
            .remove_name(&lock, &name("reviewer"), expected, force, &users)
            .expect("remove");
        assert_eq!(
            removed,
            RemovedName {
                digest,
                origin: NameOrigin::Build {
                    project_dir: "/p/reviewer".to_owned(),
                },
                release: release.clone(),
            },
            "{what}"
        );
        assert_eq!(fixture.record("reviewer"), None, "{what}");
        fixture.assert_released(&digest, &release, pending, what);
    }
}

#[test]
fn refused_removals_change_nothing() {
    // The refusal expected, given the digest the name `reviewer` has.
    type Refusal = fn(&StoreError, &Digest) -> bool;
    // (what, the name removed, the digest it is pinned to, sessions that use the package, the
    // refusal)
    type Row = (
        &'static str,
        &'static str,
        Option<Digest>,
        &'static [&'static str],
        Refusal,
    );
    let rows: [Row; 3] = [
        (
            "the last name of a package sessions use, not forced",
            "reviewer",
            None,
            &["s1"],
            |error, _| matches!(error, StoreError::InUse { users } if *users == [session("s1")]),
        ),
        (
            "pinned to a digest the name no longer has",
            "reviewer",
            Some(package("two").to_oci().digest()),
            &[],
            |error, digest| {
                matches!(
                    error,
                    StoreError::NameMoved { name: moved, now }
                        if *moved == name("reviewer") && now == digest
                )
            },
        ),
        (
            "an unknown name",
            "tester",
            None,
            &[],
            |error, _| matches!(error, StoreError::NameNotFound { name: unknown } if *unknown == name("tester")),
        ),
    ];
    for (what, local, expected, users, refusal) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let digest = fixture.publish(&lock, "one");
        fixture.name_package(&lock, digest, &["reviewer"]);
        let before = fixture.names_json();

        let error = fixture
            .store
            .remove_name(
                &lock,
                &name(local),
                expected.as_ref(),
                Force::No,
                &sessions(digest, users),
            )
            .expect_err("refused");
        assert!(refusal(&error, &digest), "{what}: {error:?}");
        assert_eq!(fixture.names_json(), before, "{what}");
        assert!(fixture.is_stored(&digest), "{what}");
    }
}

#[test]
fn a_package_directory_already_gone_counts_as_removed() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    fixture.name_package(&lock, digest, &["reviewer"]);
    let stored = fixture
        .store
        .package(&digest)
        .expect("look up")
        .expect("stored");
    fs::set_permissions(stored.dir(), fs::Permissions::from_mode(0o755)).expect("chmod");
    fs::remove_dir_all(stored.dir()).expect("delete by hand");

    let (removed, pending) = fixture
        .store
        .remove_name(&lock, &name("reviewer"), None, Force::No, &NoPackageUsers)
        .expect("remove");
    assert_eq!(
        removed,
        RemovedName {
            digest,
            origin: NameOrigin::Build {
                project_dir: "/p/reviewer".to_owned(),
            },
            release: Release::Deleted,
        }
    );
    assert!(pending.is_none());
    assert_eq!(fixture.record("reviewer"), None);
}

/// A removed name reports where its package came from: a loaded name as the file it was loaded
/// from.
#[test]
fn a_removed_loaded_name_reports_its_file() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    let choice = NameChoice::Explicit(name("copy"));
    fixture
        .store
        .bind_name(
            &lock,
            &load(choice, digest, "/copy.agent.tar"),
            &NoPackageUsers,
        )
        .expect("bind");

    let (removed, _) = fixture
        .store
        .remove_name(&lock, &name("copy"), None, Force::No, &NoPackageUsers)
        .expect("remove");

    assert_eq!(
        removed.origin,
        NameOrigin::Load {
            file: "/copy.agent.tar".to_owned()
        }
    );
}

#[test]
fn release_deletes_only_unreferenced_packages() {
    // (what, the package's names, sessions that use it, the release)
    let rows: [(&str, &[&str], &[&str], Release); 3] = [
        ("no name and no session", &[], &[], Release::Deleted),
        ("a name", &["reviewer"], &[], Release::KeptByIdentities),
        (
            "no name, but a session",
            &[],
            &["s1"],
            Release::KeptBySessions(vec![session("s1")]),
        ),
    ];
    for (what, names, users, release) in rows {
        let fixture = Fixture::new();
        let lock = fixture.lock();
        let digest = fixture.publish(&lock, "one");
        fixture.name_package(&lock, digest, names);

        let (released, pending) = fixture
            .store
            .release_package(&lock, &digest, &sessions(digest, users))
            .expect("release");
        assert_eq!(released, release, "{what}");
        fixture.assert_released(&digest, &release, pending, what);
    }
}

#[test]
fn releasing_packages_together_releases_each_as_alone() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let named = fixture.publish(&lock, "one");
    let used = fixture.publish(&lock, "two");
    let free = fixture.publish(&lock, "three");
    fixture.name_package(&lock, named, &["reviewer"]);

    let released =
        fixture
            .store
            .release_packages(&lock, &[named, used, free], &sessions(used, &["s1"]));
    let expected = [
        (named, Release::KeptByIdentities),
        (used, Release::KeptBySessions(vec![session("s1")])),
        (free, Release::Deleted),
    ];
    assert_eq!(released.len(), expected.len());
    for (result, (digest, release)) in released.into_iter().zip(expected) {
        let (released, pending) = result.expect("release");
        assert_eq!(released, release);
        fixture.assert_released(&digest, &release, pending, "together");
    }
}

#[test]
fn releasing_packages_together_reports_unreadable_names_for_each() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let one = fixture.publish(&lock, "one");
    let two = fixture.publish(&lock, "two");
    let newer = "{\n  \"version\": 2,\n  \"names\": {}\n}\n";
    fs::write(fixture.names_path(), newer).expect("plant");

    let released = fixture
        .store
        .release_packages(&lock, &[one, two], &NoPackageUsers);
    assert_eq!(released.len(), 2);
    for result in released {
        assert!(
            matches!(result, Err(StoreError::Newer { version: 2, .. })),
            "{result:?}"
        );
    }
    assert!(fixture.is_stored(&one) && fixture.is_stored(&two));
}

#[test]
fn newer_names_are_never_rewritten() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    let newer = "{\n  \"version\": 2,\n  \"names\": {}\n}\n";
    fs::write(fixture.names_path(), newer).expect("plant");

    let error = fixture
        .store
        .bind_name(
            &lock,
            &build(from_manifest(), digest, "/p"),
            &NoPackageUsers,
        )
        .expect_err("newer");
    assert!(
        matches!(error, StoreError::Newer { version: 2, .. }),
        "{error:?}"
    );
    assert_eq!(fixture.names_json().as_deref(), Some(newer.as_bytes()));
}

#[test]
fn a_record_with_unknown_fields_reads_as_without_them() {
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let built = fixture.publish(&lock, "built");
    let loaded = fixture.publish(&lock, "loaded");
    for request in [
        build(NameChoice::Explicit(name("built")), built, "/p"),
        load(NameChoice::Explicit(name("loaded")), loaded, "/p.pandra"),
    ] {
        fixture
            .store
            .bind_name(&lock, &request, &NoPackageUsers)
            .expect("bind");
    }
    let before = fixture.store.names().expect("names");

    pandra_test_support::add_unknown_fields(
        &fixture.names_path(),
        &[
            "",
            "/names/built",
            "/names/built/origin",
            "/names/loaded",
            "/names/loaded/origin",
        ],
    );

    assert_eq!(fixture.store.names().expect("names"), before);
}

/// A record an earlier Pandra wrote without `manifest_name`, which a removal rewrites, is written
/// again without it: a rewrite that added it to every entry would pass the size its reader takes.
#[test]
fn a_rewrite_keeps_an_unknown_manifest_name_out_of_the_record() {
    // The limit of the names record's reader, 4 MiB.
    const LIMIT: usize = 4 * 1024 * 1024;
    let fixture = Fixture::new();
    let lock = fixture.lock();
    let digest = fixture.publish(&lock, "one");
    let entry = json!({
        "digest": digest.to_string(),
        "origin": {"kind": "build", "project_dir": "/p"},
        "bound_at": "2026-11-09T06:00:00Z",
        "builder": BUILDER,
    });
    let record_of = |count: usize| {
        let names: serde_json::Map<String, Value> = (0..count)
            .map(|index| (format!("n{index:05}"), entry.clone()))
            .collect();
        serde_json::to_vec_pretty(&json!({"version": 1, "names": names})).expect("serialize")
    };
    let (one, two) = (record_of(1).len(), record_of(2).len());
    // As many entries as keep the record, as an earlier Pandra wrote it, 50 KB under the limit,
    // which an added `"manifest_name": null` per entry passes.
    let record = record_of((LIMIT - 50_000 - one) / (two - one));
    fs::write(fixture.names_path(), &record).expect("plant");

    fixture
        .store
        .remove_name(&lock, &name("n00000"), None, Force::No, &NoPackageUsers)
        .expect("remove");

    let names = fixture.store.names().expect("the record still reads");
    assert_eq!(
        (
            names.get(&name("n00000")),
            names.get(&name("n00001")).is_some()
        ),
        (None, true)
    );
    assert!(fixture.names_json().expect("a record").len() < record.len());
}
