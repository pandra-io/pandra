//! The package file (specification section 10).

use pandra_package::{
    Digest, FileMode, LayoutError, Limits, MAX_JSON_BYTES, OciArtifact, Package, PackagePath, Tree,
    read_package_file, to_canonical_vec, write_package_file,
};
use serde_json::json;

const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

fn package_with(extra_file: Option<(&str, Vec<u8>)>) -> Package {
    let agent = to_canonical_vec(&json!({"$schema": SCHEMA, "name": "reviewer"})).expect("json");
    let mut tree = Tree::new();
    let mut put = |path: &str, bytes: Vec<u8>| {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            bytes,
            FileMode::Regular,
        )
        .expect("insert");
    };
    put("agent.json", agent);
    if let Some((path, bytes)) = extra_file {
        put(path, bytes);
    }
    Package::from_tree(tree).expect("package")
}

fn artifact() -> OciArtifact {
    package_with(None).to_oci()
}

#[test]
fn invalid_tags_are_rejected_when_writing() {
    let too_long = "a".repeat(129);
    for tag in ["", "-x", ".x", "a b", too_long.as_str()] {
        assert!(
            matches!(
                write_package_file(&artifact(), Some(tag)),
                Err(LayoutError::Tag { .. })
            ),
            "{tag:?}"
        );
    }
    let longest = "a".repeat(128);
    for tag in [longest.as_str(), "_x"] {
        write_package_file(&artifact(), Some(tag)).expect(tag);
    }
}

type Edit = Option<Vec<u8>>;
type Matches = fn(&LayoutError) -> bool;

#[test]
fn rejects_what_is_not_a_package_file() {
    let oci = artifact();
    let written = write_package_file(&oci, None).expect("writes");
    let canonical = Tree::from_archive(&written, &Limits::default()).expect("canonical");
    let layer = format!("blobs/sha256/{}", Digest::sha256(oci.layer()).hex());

    // The canonical entries, each file's contents passed through `edit`, which drops it on `None`.
    let rebuilt = |edit: &dyn Fn(&str, Vec<u8>) -> Edit| {
        let mut tree = Tree::new();
        for (path, _) in canonical.iter() {
            let Some(file) = canonical.file(path.as_str()) else {
                continue;
            };
            if let Some(contents) = edit(path.as_str(), file.contents().to_vec()) {
                tree.insert_file(path.clone(), contents, file.mode())
                    .expect("insert");
            }
        }
        tree.to_archive()
    };
    let missing = rebuilt(&|path, contents| (path != layer).then_some(contents));
    let huge_index = rebuilt(&|path, contents| {
        Some(if path == "index.json" {
            vec![b'x'; MAX_JSON_BYTES + 1]
        } else {
            contents
        })
    });

    let cases: Vec<(&str, Vec<u8>, Matches)> = vec![
        ("missing blob", missing, |e| {
            matches!(e, LayoutError::Missing { .. })
        }),
        ("index.json over the JSON limit", huge_index, |e| {
            matches!(e, LayoutError::IndexTooLarge { .. })
        }),
    ];
    for (name, bytes, matches) in cases {
        let error = read_package_file(&bytes, &Limits::default()).expect_err(name);
        assert!(matches(&error), "{name}: {error}");
    }
}

#[test]
fn a_package_at_the_content_limit_round_trips_under_the_same_limit() {
    let package = package_with(Some(("NOTICE", vec![b'x'; 6000])));
    let layer_len = u64::try_from(package.to_archive().len()).expect("fits");
    let limits = Limits {
        max_bytes: layer_len,
        ..Limits::default()
    };
    let bytes = write_package_file(&package.to_oci(), None).expect("writes");
    let read = read_package_file(&bytes, &limits).expect("reads");
    assert_eq!(read.package, package);
}
