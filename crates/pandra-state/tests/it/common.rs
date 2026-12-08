//! Shared store fixture and helpers for `pandra-state` integration tests.

use std::path::Path;

use pandra_fs::{Dirs, EnvVars, LockDir, StoreLock};
use pandra_package::{Digest, FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::Timestamp;
use pandra_state::{Approvals, PackageUser, PackageUsers, Sessions, Store, StoreError};
use pandra_test_support::TempDir;
use serde_json::json;

use crate::store_lock;

const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";

/// A minimal valid package named `reviewer` whose description distinguishes revisions.
pub(crate) fn package(revision: &str) -> Package {
    let manifest = to_canonical_vec(&json!({
        "$schema": SCHEMA,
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

pub(crate) fn time(text: &str) -> Timestamp {
    text.parse().expect("a valid time")
}

/// Package users that report `users` for `digest` and no users for any other digest.
pub(crate) struct FixedUsers {
    pub(crate) digest: Digest,
    pub(crate) users: Vec<PackageUser>,
}

impl PackageUsers for FixedUsers {
    fn users_of(
        &self,
        _lock: &StoreLock<'_>,
        digest: &Digest,
    ) -> Result<Vec<PackageUser>, StoreError> {
        Ok(if *digest == self.digest {
            self.users.clone()
        } else {
            Vec::new()
        })
    }
}

/// A fresh home directory and its resolved Pandra directories, without opening a store.
pub(crate) fn fresh_dirs() -> (TempDir, Dirs) {
    let home = TempDir::new();
    let env = EnvVars::from_vars([("HOME".into(), home.path().into())]);
    let dirs = Dirs::from_env(&env).expect("dirs");
    (home, dirs)
}

/// A fresh home directory with an open store and its lock directory.
pub(crate) struct StoreFixture {
    pub(crate) _home: TempDir,
    pub(crate) dirs: Dirs,
    pub(crate) store: Store,
    pub(crate) locks: LockDir,
}

impl StoreFixture {
    pub(crate) fn new() -> Self {
        let (home, dirs) = fresh_dirs();
        let store = Store::open(&dirs).expect("open");
        let locks = store.lock_dir().expect("lock directory");
        Self {
            _home: home,
            dirs,
            store,
            locks,
        }
    }

    pub(crate) fn data_dir(&self) -> &Path {
        self.dirs.data_dir()
    }

    /// Takes the store-wide lock, which nothing else holds in a test's own data directory.
    pub(crate) fn lock(&self) -> StoreLock<'_> {
        store_lock(&self.locks)
    }

    /// Publishes [`package`] with `revision` and returns its digest.
    pub(crate) fn publish(&self, lock: &StoreLock<'_>, revision: &str) -> Digest {
        let staged = self.store.stage(&package(revision)).expect("stage");
        *self.store.publish(lock, staged).expect("publish").digest()
    }

    pub(crate) fn open_sessions(&self) -> Sessions {
        Sessions::open(&self.dirs).expect("open the sessions")
    }

    pub(crate) fn open_approvals(&self) -> Approvals {
        Approvals::open(&self.dirs).expect("open the approvals")
    }
}
