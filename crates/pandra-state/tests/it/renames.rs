//! What a bind of a local name does to the names the agent had: `--name` renames, a kept name
//! changes nothing, and an installed agent's short name is not free.

use std::collections::BTreeMap;

use pandra_fs::{Dirs, EnvVars};
use pandra_package::{Digest, FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{Identity, LocalName};
use pandra_state::{
    BindRequest, ConfigUse, FetchHolder, NameChoice, NameInUseReason, NameOrigin, NoPackageUsers,
    RecordedFetch, RemoteRef, Store, StoreError,
};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::store_lock;

/// A package whose bytes differ by `revision`.
fn package(revision: &str) -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
        "description": revision,
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        manifest,
        FileMode::Regular,
    )
    .expect("insert");
    Package::from_tree(tree).expect("package")
}

/// An origin written as `build DIR` or `load FILE`.
fn origin(text: &str) -> NameOrigin {
    match text.split_once(' ') {
        Some(("build", dir)) => NameOrigin::Build {
            project_dir: dir.to_owned(),
        },
        Some(("load", file)) => NameOrigin::Load {
            file: file.to_owned(),
        },
        _ => panic!("not an origin: {text}"),
    }
}

fn local(name: &str) -> LocalName {
    LocalName::try_new(name).expect("a name")
}

/// A bind of `choice` to the package `digest` from `from`, whose manifest `name` is `manifest`.
fn request(choice: NameChoice, digest: Digest, from: &str, manifest: &str) -> BindRequest {
    BindRequest {
        name: choice,
        digest,
        manifest_name: manifest.parse().expect("a name"),
        origin: origin(from),
        config: ConfigUse::Unused,
        now: "2026-12-02T09:00:00Z".parse().expect("a time"),
        builder: "pandra 0.1.0".to_owned(),
    }
}

/// A name the store holds before the row's bind: the name, the package's label, and the origin.
type Bound = (&'static str, &'static str, &'static str);

/// A row's names after the bind, in name order, and the names it took away.
type Names = (Vec<(String, String, String)>, Vec<String>);

struct Row {
    name: &'static str,
    installed: bool,
    before: Vec<Bound>,
    choice: NameChoice,
    package: &'static str,
    from: &'static str,
    manifest: &'static str,
    expected: Result<Names, NameInUseReason>,
}

fn names(pairs: &[Bound]) -> Vec<(String, String, String)> {
    pairs
        .iter()
        .map(|(name, label, from)| ((*name).to_owned(), (*label).to_owned(), (*from).to_owned()))
        .collect()
}

fn renamed(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of binds and their outcomes"
)]
fn bind_outcomes() {
    let installed = vec!["host.example/acme/r:1.0.0".to_owned()];
    let rows = vec![
        Row {
            name: "build_with_a_new_name_renames",
            installed: false,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::Explicit(local("c")),
            package: "C",
            from: "build /p",
            manifest: "reviewer",
            expected: Ok((
                names(&[("b", "B", "build /q"), ("c", "C", "build /p")]),
                renamed(&["a"]),
            )),
        },
        Row {
            name: "load_with_a_new_name_renames_by_digest",
            installed: false,
            before: vec![("a", "A", "load /x"), ("b", "B", "build /q")],
            choice: NameChoice::Explicit(local("c")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((
                names(&[("b", "B", "build /q"), ("c", "A", "load /y")]),
                renamed(&["a"]),
            )),
        },
        Row {
            name: "load_onto_its_own_name_takes_the_origin_of_a_build",
            installed: false,
            before: vec![("a", "A", "load /x"), ("b", "A", "build /q")],
            choice: NameChoice::Explicit(local("a")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((names(&[("a", "A", "build /q")]), renamed(&["b"]))),
        },
        Row {
            name: "load_onto_its_own_built_name_keeps_the_first_build",
            installed: false,
            before: vec![("a", "A", "build /p"), ("b", "A", "build /q")],
            choice: NameChoice::Explicit(local("a")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((names(&[("a", "A", "build /p")]), renamed(&["b"]))),
        },
        Row {
            name: "load_with_a_new_name_renames_every_name_of_the_digest",
            installed: false,
            before: vec![
                ("a", "A", "build /p"),
                ("b", "A", "build /q"),
                ("z", "B", "build /r"),
            ],
            choice: NameChoice::Explicit(local("c")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((
                names(&[("c", "A", "build /p"), ("z", "B", "build /r")]),
                renamed(&["a", "b"]),
            )),
        },
        Row {
            name: "a_load_keeps_the_build_origin",
            installed: false,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::Explicit(local("c")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((
                names(&[("b", "B", "build /q"), ("c", "A", "build /p")]),
                renamed(&["a"]),
            )),
        },
        Row {
            name: "a_load_without_a_name_keeps_the_digests_name",
            installed: false,
            before: vec![("b", "A", "load /x"), ("reviewer", "B", "build /q")],
            choice: NameChoice::Kept(local("b")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((
                names(&[("b", "A", "load /x"), ("reviewer", "B", "build /q")]),
                renamed(&[]),
            )),
        },
        Row {
            name: "a_load_without_a_name_keeps_every_name_of_the_digest",
            installed: false,
            before: vec![
                ("b", "A", "load /x"),
                ("c", "A", "build /p"),
                ("z", "B", "build /q"),
            ],
            choice: NameChoice::Kept(local("b")),
            package: "A",
            from: "load /y",
            manifest: "reviewer",
            expected: Ok((
                names(&[
                    ("b", "A", "load /x"),
                    ("c", "A", "build /p"),
                    ("z", "B", "build /q"),
                ]),
                renamed(&[]),
            )),
        },
        Row {
            name: "a_rebuild_keeps_its_name",
            installed: false,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::Kept(local("a")),
            package: "C",
            from: "build /p",
            manifest: "reviewer",
            expected: Ok((
                names(&[("a", "C", "build /p"), ("b", "B", "build /q")]),
                renamed(&[]),
            )),
        },
        Row {
            name: "a_changed_manifest_name_takes_the_new_name",
            installed: false,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::FromManifest(local("writer")),
            package: "C",
            from: "build /p",
            manifest: "writer",
            expected: Ok((
                names(&[("b", "B", "build /q"), ("writer", "C", "build /p")]),
                renamed(&["a"]),
            )),
        },
        Row {
            name: "an_installed_short_name_is_not_free",
            installed: true,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::FromManifest(local("reviewer")),
            package: "C",
            from: "build /s",
            manifest: "reviewer",
            expected: Err(NameInUseReason::Installed {
                references: installed,
            }),
        },
        Row {
            name: "an_explicit_name_takes_an_installed_short_name",
            installed: true,
            before: vec![("a", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::Explicit(local("reviewer")),
            package: "C",
            from: "build /s",
            manifest: "reviewer",
            expected: Ok((
                names(&[
                    ("a", "A", "build /p"),
                    ("b", "B", "build /q"),
                    ("reviewer", "C", "build /s"),
                ]),
                renamed(&[]),
            )),
        },
        Row {
            name: "a_kept_name_is_not_refused_for_an_installed_short_name",
            installed: true,
            before: vec![("reviewer", "A", "build /p"), ("b", "B", "build /q")],
            choice: NameChoice::Kept(local("reviewer")),
            package: "C",
            from: "build /p",
            manifest: "reviewer",
            expected: Ok((
                names(&[("b", "B", "build /q"), ("reviewer", "C", "build /p")]),
                renamed(&[]),
            )),
        },
    ];
    for row in rows {
        let home = TempDir::new();
        let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
        let store = Store::open(&Dirs::from_env(&env).expect("dirs")).expect("open");
        let locks = store.lock_dir().expect("lock directory");
        let lock = store_lock(&locks);
        let mut labels = BTreeMap::new();
        for label in ["A", "B", "C", "D"] {
            let staged = store.stage(&package(label)).expect("stage");
            let digest = *store.publish(&lock, staged).expect("publish").digest();
            labels.insert(label, digest);
        }
        let label_of = |digest: &Digest| {
            labels
                .iter()
                .find(|(_, known)| *known == digest)
                .map(|(label, _)| (*label).to_owned())
                .expect("a known package")
        };
        if row.installed {
            let fetch = RecordedFetch {
                name: Some("reviewer".parse().expect("a name")),
                holder: FetchHolder::Installed,
                identity: Identity::Oci("host.example/acme/r".to_owned()),
                reference: RemoteRef::Tag("1.0.0".to_owned()),
                digest: labels["D"],
                commit: None,
                now: "2026-12-01T09:00:00Z".parse().expect("a time"),
                registry_names: BTreeMap::new(),
            };
            store
                .record_fetch(&lock, &fetch, &NoPackageUsers)
                .expect("install");
        }
        for (name, label, from) in &row.before {
            let bind = request(
                NameChoice::Explicit(local(name)),
                labels[label],
                from,
                "reviewer",
            );
            store
                .bind_name(&lock, &bind, &NoPackageUsers)
                .expect("bind before");
        }

        let bind = request(row.choice, labels[row.package], row.from, row.manifest);
        let bound = store.bind_name(&lock, &bind, &NoPackageUsers);

        let got = match bound {
            Ok((_, renamed, _)) => {
                let after = store.names().expect("names");
                let listed = after
                    .iter()
                    .map(|(name, record)| {
                        let from = match &record.origin {
                            NameOrigin::Build { project_dir } => format!("build {project_dir}"),
                            NameOrigin::Load { file } => format!("load {file}"),
                        };
                        (name.to_string(), label_of(&record.digest), from)
                    })
                    .collect();
                let gone = renamed
                    .iter()
                    .map(|renamed| renamed.previous_name.to_string())
                    .collect();
                Ok((listed, gone))
            }
            Err(StoreError::NameInUse { reason, .. }) => Err(reason),
            Err(error) => panic!("{}: {error:?}", row.name),
        };
        assert_eq!(got, row.expected, "{}", row.name);
    }
}
