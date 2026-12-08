//! The source store: content kept and found by the digest the lockfile pins.

use pandra_fs::{Dirs, EnvVars};
use pandra_package::{Digest, FileMode, Limits, Materialized, PackagePath, Tree};
use pandra_state::{ContentKind, SourceStore};
use pandra_test_support::TempDir;

#[test]
fn sources_round_trip_by_digest() {
    let home = TempDir::new();
    let dirs = Dirs::from_env(&EnvVars::from_vars([("HOME".into(), home.path().into())]))
        .expect("directories");
    let store = SourceStore::open(&dirs);
    let mut tree = Tree::new();
    tree.insert_file(
        PackagePath::try_new("SKILL.md").expect("path"),
        b"---\nname: x\n---\n".to_vec(),
        FileMode::Executable,
    )
    .expect("insert");
    let file = Materialized::File(b"Review.\n".to_vec());
    let dir = Materialized::Dir(tree);
    let limits = Limits::default();

    for (content, kind) in [(file, ContentKind::File), (dir, ContentKind::Dir)] {
        let digest = store.put(&content).expect("kept");
        assert_eq!(digest, content.digest(), "{kind:?}");
        assert_eq!(
            store.get(&digest, kind, &limits).expect("read"),
            Some(content),
            "{kind:?}"
        );
    }
    assert_eq!(
        store
            .get(&Digest::sha256(b"unknown"), ContentKind::File, &limits)
            .expect("read"),
        None
    );
}
