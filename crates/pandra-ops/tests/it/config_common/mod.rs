//! The setup of the tests of the `config` commands: a scratch home whose default configuration
//! file the test writes, and contexts on it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, ContextOptions};
use pandra_package::{FileMode, Package, PackagePath, Tree, to_canonical_vec};
use pandra_protocol::{ErrorObject, Identity, Timestamp};
use pandra_state::{NoPackageUsers, RecordedFetch, RemoteRef, Store};
use pandra_test_support::{TempDir, hermetic_env};
use serde_json::json;

/// The configuration specification's example.
pub(crate) const EXAMPLE: &str = include_str!("../../../../pandra-config/tests/example.toml");

pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

/// A scratch home whose default configuration file holds `text`.
pub(crate) struct Setup {
    pub(crate) temp: TempDir,
}

impl Setup {
    pub(crate) fn new(text: &str) -> Self {
        let setup = Self {
            temp: TempDir::new(),
        };
        let file = setup.file();
        fs::create_dir_all(file.parent().expect("a directory")).expect("mkdir");
        fs::write(&file, text).expect("write");
        setup
    }

    pub(crate) fn file(&self) -> PathBuf {
        self.temp.path().join("home/.config/pandra/config.toml")
    }

    pub(crate) fn text(&self) -> String {
        fs::read_to_string(self.file()).expect("read")
    }

    /// Every path under the scratch directory, sorted: what a command that changes nothing leaves
    /// as it found it.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut pending = vec![self.temp.path().to_owned()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).expect("read the directory") {
                let path = entry.expect("an entry").path();
                if path.is_dir() {
                    pending.push(path.clone());
                }
                paths.push(path);
            }
        }
        paths.sort();
        paths
    }

    pub(crate) fn cx_with(&self, extra: &[(&str, &str)], options: ContextOptions) -> Context {
        self.cx_in(Path::new("/work"), extra, options)
    }

    /// A context started in `current_dir`, with `extra` variables beside `HOME`.
    pub(crate) fn cx_in(
        &self,
        current_dir: &Path,
        extra: &[(&str, &str)],
        options: ContextOptions,
    ) -> Context {
        ContextBuilder::new(current_dir)
            .vars(hermetic_env(self.temp.path()))
            .vars(extra.iter().copied())
            .options(options)
            .build()
            .expect("a context")
    }

    pub(crate) fn cx(&self) -> Context {
        self.cx_with(&[], ContextOptions::default())
    }

    /// Records a package under each remote identity in the store, as a pull of its tag `1.0.0`
    /// or its default branch would.
    pub(crate) fn hold(&self, identities: &[Identity]) {
        for identity in identities {
            self.hold_one(identity);
        }
    }

    fn hold_one(&self, identity: &Identity) {
        self.hold_as(identity, None, pandra_state::FetchHolder::Installed);
    }

    /// Records a package named `held`, of `version` when given, under `identity`, held by
    /// `holder`, as a pull of its tag `1.0.0` or its default branch would; returns its digest.
    pub(crate) fn hold_as(
        &self,
        identity: &Identity,
        version: Option<&str>,
        holder: pandra_state::FetchHolder,
    ) -> pandra_package::Digest {
        hold_in(&self.cx(), identity, version, holder)
    }
}

/// [`Setup::hold_as`] in the store of `cx`.
pub(crate) fn hold_in(
    cx: &Context,
    identity: &Identity,
    version: Option<&str>,
    holder: pandra_state::FetchHolder,
) -> pandra_package::Digest {
    let mut tree = Tree::new();
    let mut manifest = json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "held",
    });
    if let Some(version) = version {
        manifest["version"] = version.into();
    }
    tree.insert_file(
        PackagePath::try_new("agent.json").expect("path"),
        to_canonical_vec(&manifest).expect("manifest"),
        FileMode::Regular,
    )
    .expect("insert");
    let package = Package::from_tree(tree).expect("package");
    let (reference, commit) = match identity {
        Identity::Git(_) => (RemoteRef::DefaultBranch, Some("a".repeat(40))),
        _ => (RemoteRef::Tag(version.unwrap_or("1.0.0").to_owned()), None),
    };
    let store = Store::open(cx.dirs()).expect("store");
    let locks = store.lock_dir().expect("locks");
    let lock = block_on(locks.store(|| panic!("nothing else holds the lock"))).expect("lock");
    let staged = store.stage(&package).expect("stage");
    let digest = *store.publish(&lock, staged).expect("publish").digest();
    let fetch = RecordedFetch {
        name: Some(package.manifest().name.clone()),
        holder,
        identity: identity.clone(),
        reference,
        digest,
        commit,
        now: Timestamp::from_system_time(std::time::UNIX_EPOCH),
        registry_names: BTreeMap::new(),
    };
    store
        .record_fetch(&lock, &fetch, &NoPackageUsers)
        .expect("record");
    digest
}

/// `EXAMPLE` with `old` replaced by `new` once.
pub(crate) fn example_with(old: &str, new: &str) -> String {
    assert!(EXAMPLE.contains(old), "{old:?}");
    EXAMPLE.replacen(old, new, 1)
}

/// The remediation of `error` as `(command, needs_user, description)`.
pub(crate) fn steps(error: &ErrorObject) -> Vec<(String, bool, String)> {
    error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.clone().unwrap_or_default(),
                step.needs_user,
                step.description.clone(),
            )
        })
        .collect()
}

/// The remediation of the refusal of a part in use, whose one step is `command`.
pub(crate) fn force_step(command: &str) -> Vec<(String, bool, String)> {
    vec![(
        command.to_owned(),
        true,
        "remove it and every key that names it".to_owned(),
    )]
}
