//! What can be downloaded again: the cached downloads, the cached Git repositories, the versions
//! of Pandra's own fnox that this Pandra no longer pins, and the environments uv built for bundled
//! MCP servers that no session's package carries. Managed harness installations are never removed
//! here; `pandra harness remove` removes them.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::{FsError, StoreLock};
use pandra_http::DownloadCache;
use pandra_protocol::{Issue, IssueCode};
use pandra_state::{Listed, Sessions, Store};
use serde_json::json;

use super::{Pruned, listed_directories, tree_size};
use crate::net::{GIT_CACHE_DIR, LOCKS_DIR};
use crate::run::mcp::UV_ENVIRONMENTS;
use crate::{Context, OpError};

/// Where the fnox versions are, one directory each, under the data directory.
const FNOX_DIR: &str = "tools/fnox";

/// Removes the cached downloads, every Git cache no fetch holds, and the fnox versions other than
/// the pinned one.
pub(super) fn prune_caches(cx: &Context, pruned: &mut Pruned) {
    let (data, cache) = (cx.dirs().data_dir(), cx.dirs().cache_dir());
    if pruned.own(cache, &["downloads/sha256"]) {
        match DownloadCache::new(cx.dirs()).clear() {
            Ok((count, bytes)) => {
                pruned.removed.cached_downloads += count;
                pruned.reclaimed_bytes += bytes;
            }
            Err(error) => pruned.failures.push(error.into()),
        }
    }
    let locks = data.join(LOCKS_DIR);
    let repositories = if pruned.own(cache, &[GIT_CACHE_DIR]) && pruned.own(data, &[LOCKS_DIR]) {
        listed_directories(pruned, &cache.join(GIT_CACHE_DIR))
    } else {
        Vec::new()
    };
    for repository in repositories {
        let Some(name) = repository.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        // A fetch holds the cache's lock while it uses the repository; holding it here keeps a
        // fetch out until the repository is gone.
        let lock = match pandra_fs::try_lock_existing(&locks.join(format!("git-{name}.lock"))) {
            Ok(Some(None)) => {
                pruned.skipped.push(Issue {
                    code: IssueCode::CacheInUse,
                    message: "a Git cache is being fetched by another process".to_owned(),
                    details: Some(json!({ "path": repository.to_string_lossy() })),
                });
                continue;
            }
            Ok(lock) => lock,
            Err(error) => {
                pruned.failures.push(error.into());
                continue;
            }
        };
        if remove_dir(pruned, &repository) {
            pruned.removed.git_caches += 1;
        }
        drop(lock);
    }
    let fnox = data.join(FNOX_DIR);
    let versions = if pruned.own(data, &[FNOX_DIR]) {
        listed_directories(pruned, &fnox)
    } else {
        Vec::new()
    };
    for version in versions {
        if version.file_name() != Some(OsStr::new(pandra_secrets::FNOX_VERSION))
            && remove_dir(pruned, &version)
        {
            pruned.removed.tool_versions += 1;
        }
    }
}

/// Takes out of use every uv environment of a bundled server whose code no session's package
/// carries, as an agent environment goes once no session uses it: a session's run, live or resumed
/// later, starts its servers from its package, and the next start of any other builds its
/// environment again. Under the store-wide `lock`, which a run holds while it creates its session,
/// each one is renamed to a name no run uses, so that a run whose session is created once the lock
/// is released builds its environment again; the caller removes what it returns after the lock.
pub(super) fn take_mcp_environments(
    cx: &Context,
    store: &Store,
    _lock: &StoreLock<'_>,
    pruned: &mut Pruned,
) -> Vec<PathBuf> {
    let cache = cx.dirs().cache_dir();
    if !pruned.own(cache, &[UV_ENVIRONMENTS]) {
        return Vec::new();
    }
    let environments = listed_directories(pruned, &cache.join(UV_ENVIRONMENTS));
    if environments.is_empty() {
        return Vec::new();
    }
    let Some(kept) = sessions_bundles(cx, store, pruned) else {
        return Vec::new();
    };
    let mut taken = Vec::new();
    for environment in environments {
        let Some(name) = environment.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if kept.contains(name) {
            continue;
        }
        // A name with a dot is one an earlier prune renamed and could not remove.
        if name.starts_with('.') {
            taken.push(environment);
            continue;
        }
        let aside = environment.with_file_name(format!(".{name}.{}.remove", std::process::id()));
        match fs::rename(&environment, &aside) {
            Ok(()) => taken.push(aside),
            Err(source) => pruned.failures.push(
                FsError::Io {
                    operation: "move the environment aside",
                    path: environment,
                    source,
                }
                .into(),
            ),
        }
    }
    taken
}

/// Removes the environments [`take_mcp_environments`] took, counting each one removed.
pub(super) fn finish_mcp_environments(pruned: &mut Pruned, taken: Vec<PathBuf>) {
    for environment in taken {
        if remove_dir(pruned, &environment) {
            pruned.removed.mcp_environments += 1;
        }
    }
}

/// The digests, in hex, of the bundled servers' code in every session's package; `None` while a
/// session record or one of those packages cannot be read, since what it carries is unknown.
fn sessions_bundles(cx: &Context, store: &Store, pruned: &mut Pruned) -> Option<BTreeSet<String>> {
    let listed = match Sessions::open(cx.dirs()).and_then(|sessions| sessions.list()) {
        Ok(listed) => listed,
        Err(error) => {
            pruned.failures.push(error.into());
            return None;
        }
    };
    let mut packages = BTreeSet::new();
    for listed in listed {
        // The record's warning says that the environments are kept.
        let Listed::Record(record) = listed else {
            return None;
        };
        packages.insert(record.agent.package_digest);
    }
    let mut bundles = BTreeSet::new();
    for digest in packages {
        let manifest = store
            .package(&digest)
            .and_then(|package| package.map(|package| package.manifest()).transpose());
        let why = match manifest {
            Ok(Some(manifest)) => {
                bundles.extend(
                    manifest
                        .mcp_servers
                        .into_values()
                        .filter_map(|server| server.bundle.map(|bundle| bundle.digest.hex())),
                );
                continue;
            }
            // What the package carries is unknown, so nothing is taken for absent.
            Ok(None) => format!("the package {digest} that a session uses is not stored"),
            Err(error) => error.to_string(),
        };
        pruned.warnings.push(Issue {
            code: IssueCode::RecordInvalid,
            message: format!("MCP server environments are kept: {why}"),
            details: None,
        });
        return None;
    }
    Some(bundles)
}

/// Removes the directory `dir`, counting its bytes; whether it is gone.
fn remove_dir(pruned: &mut Pruned, dir: &Path) -> bool {
    let bytes = tree_size(dir);
    pruned.record(bytes, pandra_fs::remove_tree(dir).map_err(OpError::from))
}
