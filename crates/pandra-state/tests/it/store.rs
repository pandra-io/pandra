//! The store's packages: publication by one rename, read-only modes, reading back, and corruption.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvVars};
use std::collections::BTreeMap;

use pandra_package::bundle::{self, BundleSpec, Runtime};
use pandra_package::{
    FileMode, MethodBody, Package, PackagePath, ServerName, Tree, to_canonical_vec,
};
use pandra_state::{Store, StoreError, StoredPackage};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::store_lock;

const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

const SKILL_MD: &str = "---\nname: review\ndescription: Reviews code\n---\nBody\n";

/// A package whose skill holds a nested, executable script.
fn package() -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": SCHEMA,
        "name": "reviewer",
        "skills": ["review"],
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    for (path, contents, mode) in [
        ("agent.json", manifest, FileMode::Regular),
        (
            "skills/review/SKILL.md",
            SKILL_MD.as_bytes().to_vec(),
            FileMode::Regular,
        ),
        (
            "skills/review/scripts/check.sh",
            b"#!/bin/sh\n".to_vec(),
            FileMode::Executable,
        ),
    ] {
        tree.insert_file(PackagePath::try_new(path).expect("path"), contents, mode)
            .expect("insert");
    }
    Package::from_tree(tree).expect("package")
}

/// A store in a fresh home directory, which the returned `TempDir` removes, and its data
/// directory.
fn store() -> (TempDir, PathBuf, Store) {
    let home = TempDir::new();
    let dirs =
        Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())])).expect("dirs");
    let store = Store::open(&dirs).expect("open");
    let data = dirs.data_dir().to_path_buf();
    (home, data, store)
}

fn publish(store: &Store, package: &Package) -> StoredPackage {
    let staged = store.stage(package).expect("stage");
    let locks = store.lock_dir().expect("lock directory");
    store.publish(&store_lock(&locks), staged).expect("publish")
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("list")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    names.sort();
    names
}

/// Every entry below `root`, and `root` itself as `""`, with its permission bits.
fn modes(root: &Path) -> Vec<(String, u32)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).expect("metadata");
        if metadata.is_dir() {
            pending.extend(
                fs::read_dir(&path)
                    .expect("list")
                    .map(|e| e.expect("entry").path()),
            );
        }
        let relative = path.strip_prefix(root).expect("below the root");
        let relative = relative.to_str().expect("UTF-8").to_owned();
        found.push((relative, metadata.permissions().mode() & 0o777));
    }
    found.sort();
    found
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

#[test]
fn publish_makes_a_readable_package() {
    let (_home, data, store) = store();
    let package = package();
    let digest = package.to_oci().digest();
    publish(&store, &package);

    let stored = store.package(&digest).expect("look up").expect("stored");
    assert_eq!(stored.digest(), &digest);
    let artifact = stored.artifact().expect("artifact");
    assert_eq!(
        stored.dir(),
        data.join("store/packages/sha256")
            .join(artifact.digest().hex())
    );
    assert_eq!(stored.read().expect("read"), package);
    assert_eq!(&stored.manifest().expect("manifest"), package.manifest());
    assert_eq!(
        modes(stored.dir()),
        [
            ("", 0o555),
            ("agent.json", 0o444),
            ("skills", 0o555),
            ("skills/review", 0o555),
            ("skills/review/SKILL.md", 0o444),
            ("skills/review/scripts", 0o555),
            ("skills/review/scripts/check.sh", 0o555),
        ]
        .map(|(path, mode)| (path.to_owned(), mode))
    );
}

#[test]
fn publishing_the_same_digest_twice_keeps_one() {
    let (_home, data, store) = store();
    let package = package();
    let first = store.stage(&package).expect("stage");
    let second = store.stage(&package).expect("stage again");
    let locks = store.lock_dir().expect("lock directory");
    let lock = store_lock(&locks);
    let stored = store.publish(&lock, first).expect("publish");
    let again = store.publish(&lock, second).expect("publish again");

    assert_eq!(again.dir(), stored.dir());
    assert_eq!(again.read().expect("read"), package);
    assert_eq!(
        entries(&data.join("store/packages/sha256")),
        [stored.digest().hex()]
    );
    assert_eq!(entries(&data.join("tmp")), Vec::<String>::new());
}

#[test]
fn staged_but_unpublished_leaves_nothing() {
    let (_home, data, store) = store();
    let package = package();
    let staged = store.stage(&package).expect("stage");
    assert_eq!(entries(&data.join("tmp")).len(), 1);

    drop(staged);
    assert_eq!(entries(&data.join("tmp")), Vec::<String>::new());
    let digest = package.to_oci().digest();
    assert!(store.package(&digest).expect("look up").is_none());
}

#[test]
fn staging_a_stored_package_writes_nothing() {
    let (_home, data, store) = store();
    let package = package();
    let stored = publish(&store, &package);

    let staged = store.stage(&package).expect("stage again");
    assert_eq!(entries(&data.join("tmp")), Vec::<String>::new());
    assert_eq!(staged.package(), stored);
    let locks = store.lock_dir().expect("lock directory");
    let again = store
        .publish(&store_lock(&locks), staged)
        .expect("publish again");
    assert_eq!(again, stored);
    assert_eq!(entries(&data.join("tmp")), Vec::<String>::new());
}

#[test]
fn a_package_removed_after_staging_is_published_again() {
    let (_home, data, store) = store();
    let package = package();
    let stored = publish(&store, &package);
    let staged = store.stage(&package).expect("stage while stored");

    // As `agent remove` or a prune in another process would remove it before the publish.
    let dir = stored.dir();
    for (path, _) in modes(dir) {
        let path = dir.join(path);
        if path.is_dir() {
            set_mode(&path, 0o755);
        }
    }
    fs::remove_dir_all(dir).expect("remove the stored package");

    let locks = store.lock_dir().expect("lock directory");
    let again = store.publish(&store_lock(&locks), staged).expect("publish");
    assert_eq!(again, stored);
    assert_eq!(again.read().expect("read"), package);
    assert_eq!(entries(&data.join("tmp")), Vec::<String>::new());
}

#[test]
fn corrupt_packages_are_detected() {
    type Tamper = fn(&Path);
    let rows: [(&str, Tamper); 3] = [
        ("a stored file changed", |dir| {
            let file = dir.join("skills/review/SKILL.md");
            set_mode(&file, 0o644);
            fs::write(&file, SKILL_MD.replace("Body", "Edited")).expect("edit");
        }),
        ("agent.json removed", |dir| {
            set_mode(dir, 0o755);
            fs::remove_file(dir.join("agent.json")).expect("remove");
        }),
        ("an extra file", |dir| {
            let skill = dir.join("skills/review");
            set_mode(&skill, 0o755);
            fs::write(skill.join("notes.md"), "notes\n").expect("add");
        }),
    ];
    let package = package();
    let expected = package.to_oci().digest();
    for (what, tamper) in rows {
        let (_home, _data, store) = store();
        let stored = publish(&store, &package);
        tamper(stored.dir());
        for result in [stored.read().map(drop), stored.artifact().map(drop)] {
            assert!(
                matches!(&result, Err(StoreError::Corrupt { digest, .. }) if *digest == expected),
                "{what}: {result:?}"
            );
        }
    }
}

/// A package with a bundled `node` server of each of `names`, whose entry point is `index.js`.
fn bundled_package(names: &[&str]) -> Package {
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("index.js").expect("entry");
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &[],
        env: &[],
        inputs: &BTreeMap::new(),
    })
    .expect("written");
    let mut files = Tree::new();
    for (path, contents) in [("manifest.json", manifest), ("index.js", b"1".to_vec())] {
        files
            .insert_file(
                PackagePath::try_new(path).expect("path"),
                contents,
                FileMode::Regular,
            )
            .expect("insert");
    }
    let servers: serde_json::Map<String, serde_json::Value> = names
        .iter()
        .map(|name| {
            let server = json!({"bundle": {"digest": files.digest().to_string()}});
            ((*name).to_owned(), server)
        })
        .collect();
    let agent = to_canonical_vec(&json!({
        "$schema": SCHEMA,
        "mcpServers": servers,
        "name": "reviewer",
    }))
    .expect("manifest");
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        agent,
        FileMode::Regular,
    )
    .expect("insert");
    for name in names {
        for (path, node) in files.iter() {
            let path = PackagePath::try_new(&format!("mcp/{name}/{path}")).expect("path");
            tree.insert_node(path, node).expect("insert");
        }
    }
    Package::from_tree(tree).expect("package")
}

#[test]
fn a_stored_manifest_has_its_bundled_methods() {
    let package = bundled_package(&["notes"]);
    let notes: ServerName = "notes".parse().expect("name");

    let (_home, _data, attached) = store();
    let stored = publish(&attached, &package);
    let manifest = stored.manifest().expect("manifest");
    let method = manifest.mcp_servers[&notes]
        .select(None)
        .expect("the bundle method");
    let MethodBody::Bundle(execution) = &method.body else {
        panic!("not a bundle: {:?}", method.body);
    };
    assert_eq!(execution.manifest().entry().as_str(), "index.js");

    let (_home, _data, missing) = store();
    let stored = publish(&missing, &package);
    let dir = stored.dir().join("mcp/notes");
    set_mode(&dir, 0o755);
    fs::remove_file(dir.join("manifest.json")).expect("remove");
    assert!(
        matches!(stored.manifest(), Err(StoreError::Corrupt { .. })),
        "{:?}",
        stored.manifest()
    );
}

#[test]
fn a_stored_manifest_charges_its_bundles_together_for_what_they_keep() {
    // Each manifest is under 4 MiB of JSON and keeps 24 bytes or more for each of its 1,300,000
    // empty arguments: about 31 MiB alone, under the 128 MiB of a package, and over it as five.
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("index.js").expect("entry");
    let large = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &vec![String::new(); 1_300_000],
        env: &[],
        inputs: &BTreeMap::new(),
    })
    .expect("written");
    let names = ["s1", "s2", "s3", "s4", "s5"];
    let (_home, _data, store) = store();
    let stored = publish(&store, &bundled_package(&names));
    let replace = |name: &str| {
        let dir = stored.dir().join("mcp").join(name);
        set_mode(&dir, 0o755);
        fs::remove_file(dir.join("manifest.json")).expect("remove");
        fs::write(dir.join("manifest.json"), &large).expect("write");
    };
    replace("s1");
    stored
        .manifest()
        .expect("one large bundle is under the bound");
    for name in &names[1..] {
        replace(name);
    }
    let result = stored.manifest();
    let expected =
        "the manifests of the bundled MCP servers keep more than 134217728 bytes in memory";
    assert!(
        matches!(&result, Err(StoreError::Corrupt { reason, .. }) if reason == expected),
        "{result:?}"
    );
}
