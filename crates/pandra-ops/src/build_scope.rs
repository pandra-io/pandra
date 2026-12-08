//! The builds that share what `git` found and the packages built, while a command prepares: a
//! project and the bases of its chain, and the members of `guild sync` and of a quest's checks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_fs::EnvVars;
use pandra_git::Repositories;
use pandra_package::{Limits, Node};
use pandra_protocol::Issue;

use crate::project::BuiltProject;

/// What the builds of one scope share. It never outlives the preparation before a run: an agent
/// can edit a project, and a later build must read it again.
#[derive(Debug)]
pub(crate) struct BuildScope {
    /// What `git` found, which the scope of a lock resolution shares.
    repositories: Arc<Mutex<Repositories>>,
    /// The bound of what the scope keeps, the operation's read budget; `None` for a scope that
    /// keeps no build, as one project's chain, which builds each directory once, needs none.
    keeps_within: Option<Limits>,
    kept: Mutex<Kept>,
}

/// The builds a scope keeps, and what they take together.
#[derive(Debug, Default)]
struct Kept {
    /// Each build by its canonical project directory.
    builds: HashMap<PathBuf, KeptBuild>,
    bytes: u64,
    entries: usize,
}

/// A kept build: the package without its reports, and the warnings its build gave, none of its
/// fetch's, as JSON, whose bytes are what they take while kept, since a parsed warning takes
/// several times its text. Why it records no source and what its base contributes are not kept:
/// only `push` and `agent inspect` read them, which keep no build.
#[derive(Debug)]
struct KeptBuild {
    built: BuiltProject,
    warnings: Box<[u8]>,
}

impl BuildScope {
    /// A scope that finds repositories in `env` and keeps no build.
    pub(crate) fn new(env: &EnvVars) -> Self {
        Self {
            repositories: Arc::new(Mutex::new(Repositories::new(env))),
            keeps_within: None,
            kept: Mutex::default(),
        }
    }

    /// A scope that finds repositories in `env` and keeps builds within `limits`, for the builds
    /// of several members.
    pub(crate) fn keeping(env: &EnvVars, limits: Limits) -> Self {
        Self {
            keeps_within: Some(limits),
            ..Self::new(env)
        }
    }

    /// A scope that shares what this one's `git` found and keeps no build.
    pub(crate) fn sharing_lookups(&self) -> Self {
        Self {
            repositories: Arc::clone(&self.repositories),
            keeps_within: None,
            kept: Mutex::default(),
        }
    }

    /// A copy of the build kept for the canonical project directory `dir`, whose reads were
    /// charged when it was built.
    pub(crate) fn built(&self, dir: &Path) -> Option<BuiltProject> {
        let kept = self.kept.lock().expect("the kept builds are not poisoned");
        let KeptBuild { built, warnings } = kept.builds.get(dir)?;
        let warnings: Vec<Issue> =
            serde_json::from_slice(warnings).expect("the scope reads back the warnings it wrote");
        Some(BuiltProject {
            warnings,
            ..built.clone()
        })
    }

    /// Runs `build` with what the scope's `git` found.
    pub(crate) fn build<T>(&self, build: impl FnOnce(&Repositories) -> T) -> T {
        let repositories = self
            .repositories
            .lock()
            .expect("the repositories are not poisoned");
        build(&repositories)
    }

    /// Keeps `built`, with `warnings` as the warnings its build gave, in a scope that keeps
    /// builds, unless what it keeps would then take more than its limits: such a build is built
    /// again at its next use.
    pub(crate) fn keep(&self, built: &BuiltProject, warnings: &[Issue]) {
        let Some(limits) = self.keeps_within else {
            return;
        };
        // Sized before anything is copied, so a build past the bound costs no copy.
        let json: Box<[u8]> = serde_json::to_vec(warnings)
            .expect("the warnings are JSON")
            .into_boxed_slice();
        let (bytes, entries) = size_of(built);
        let bytes = bytes.saturating_add(u64::try_from(json.len()).unwrap_or(u64::MAX));
        let entries = entries.saturating_add(warnings.len());
        let mut kept = self.kept.lock().expect("the kept builds are not poisoned");
        let total_bytes = kept.bytes.saturating_add(bytes);
        let total_entries = kept.entries.saturating_add(entries);
        if total_bytes > limits.max_bytes || total_entries > limits.max_entries {
            return;
        }
        let copy = BuiltProject {
            project_dir: built.project_dir.clone(),
            package: built.package.clone(),
            artifact: built.artifact.clone(),
            warnings: Vec::new(),
            provenance_omitted: None,
            packaged: built.packaged.clone(),
            base: None,
            local_read: (0, 0),
        };
        kept.builds.insert(
            built.project_dir.clone(),
            KeptBuild {
                built: copy,
                warnings: json,
            },
        );
        kept.bytes = total_bytes;
        kept.entries = total_entries;
    }

    /// Forgets every build and everything `git` found, as after a lockfile was written.
    pub(crate) fn clear(&self) {
        let mut repositories = self
            .repositories
            .lock()
            .expect("the repositories are not poisoned");
        *repositories = Repositories::new(&repositories.env().clone());
        drop(repositories);
        *self.kept.lock().expect("the kept builds are not poisoned") = Kept::default();
    }
}

/// What a kept package takes, in bytes and entries: its archive, its tree's files and paths, and
/// the paths it was built from, which an `exclude-` key may leave out of the tree.
fn size_of(built: &BuiltProject) -> (u64, usize) {
    let artifact = &built.artifact;
    let mut bytes =
        artifact.manifest_bytes().len() + artifact.config().len() + artifact.layer().len();
    let mut entries = 0_usize;
    for (path, node) in built.package.tree().iter() {
        entries += 1;
        bytes = bytes.saturating_add(path.as_str().len());
        if let Node::File(file) = node {
            bytes = bytes.saturating_add(file.contents().len());
        }
    }
    for path in &built.packaged {
        entries += 1;
        bytes = bytes.saturating_add(path.as_os_str().len());
    }
    (u64::try_from(bytes).unwrap_or(u64::MAX), entries)
}
