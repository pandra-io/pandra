//! The leftovers of interrupted writes and of runs whose owner is gone.
//!
//! Entries already taken out for deletion are removed always. Anything a writer may still be
//! filling (a staging directory, an atomic write's temporary file) is removed only once it is a
//! day old, as git prunes its temporary files, so a concurrent writer is never hit. A run's
//! launch directory and a control socket go once their owner no longer answers on its socket.
//! Only Pandra's own directories are looked into, never a workspace or a harness home, whose
//! files belong to agents, and no link is followed.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use pandra_fs::check_own_dir;
use pandra_protocol::RunId;
use pandra_state::{Sessions, fallback_socket_dir, is_socket_path, socket_dir};
use tokio::net::UnixStream;
use tokio::time::timeout;

use super::{Pruned, directories, entries, tree_size};
use crate::{Context, OpError};

/// How old a staging entry or a temporary file must be to count as a leftover: no writer takes a
/// day.
const LEFTOVER_AGE: Duration = Duration::from_hours(24);

/// How long an owner may take to accept a connection before it counts as alive anyway.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The prefixes of the entries in `tmp/` that writers are filling: packages, generations, pulled
/// checkouts, the secret helper's call directories, configuration copies, harness downloads, and
/// the VM backend's parts.
const STAGING_PREFIXES: [&str; 7] = [
    "stage-",
    "generation-",
    "pull-",
    "call-",
    "config-edit-",
    "harness-",
    "vm-",
];

/// The prefix of a run's launch directory in `tmp/`.
const LAUNCH_PREFIX: &str = "launch-";

/// Removes the leftovers under the data directory.
pub(super) async fn prune_leftovers(cx: &Context, fallback_root: &Path, pruned: &mut Pruned) {
    let data = cx.dirs().data_dir();
    let now = cx.clock().now();
    let sessions = Sessions::read_only(cx.dirs()).ok();
    let tmp = if pruned.own(data, &["tmp"]) {
        entries(&data.join("tmp"))
    } else {
        Vec::new()
    };
    for entry in tmp {
        let Some(name) = entry.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let leftover = if name.starts_with("remove-") || name.contains("-remove-") {
            true
        } else if let Some(id) = name.strip_prefix(LAUNCH_PREFIX) {
            launch_is_left(cx, fallback_root, sessions.as_ref(), id, &entry, now).await
        } else {
            STAGING_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
                && is_old(&entry, now)
        };
        if leftover {
            remove(pruned, &entry);
        }
    }
    let sockets = if pruned.own(data, &["run/sock"]) {
        sockets(cx, fallback_root)
    } else {
        Vec::new()
    };
    for socket in sockets {
        if !answers(&socket).await {
            remove(pruned, &socket);
        }
    }
    for (root, dir) in record_dirs(data, cx.dirs().cache_dir()) {
        if !pruned.own_dir(root, &dir) {
            continue;
        }
        for entry in entries(&dir) {
            if is_temporary_file(&entry) && is_old(&entry, now) {
                remove(pruned, &entry);
            }
        }
    }
}

/// Whether the launch directory `dir` of the run `id` is left over: its run record names a
/// socket that no longer answers, or there is no usable record and the directory is a day old.
async fn launch_is_left(
    cx: &Context,
    fallback_root: &Path,
    sessions: Option<&Sessions>,
    id: &str,
    dir: &Path,
    now: SystemTime,
) -> bool {
    let record = id
        .parse::<RunId>()
        .ok()
        .and_then(|id| sessions?.read_run(&id).ok().flatten());
    // A path an agent could have written is checked before anything connects to it; one that is
    // not where owners put sockets, as when the owner spelled the data directory another way,
    // leaves the age rule to decide.
    let socket = record
        .and_then(|record| record.socket)
        .map(PathBuf::from)
        .filter(|socket| is_socket_path(cx.dirs().data_dir(), fallback_root, socket));
    match socket {
        Some(socket) => !answers(&socket).await,
        None => is_old(dir, now),
    }
}

/// Whether something accepts a connection on the socket at `path`. One that is slow to accept
/// counts as alive.
async fn answers(path: &Path) -> bool {
    match timeout(CONNECT_TIMEOUT, UnixStream::connect(path)).await {
        Ok(Ok(_)) | Err(_) => true,
        Ok(Err(error)) => !matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
        ),
    }
}

/// The control sockets in the socket directories, as [`is_socket_path`] accepts them.
fn sockets(cx: &Context, fallback_root: &Path) -> Vec<PathBuf> {
    let data = cx.dirs().data_dir();
    let mut dirs = vec![socket_dir(data)];
    dirs.extend(fallback_socket_dir(data, fallback_root).ok());
    dirs.iter()
        .flat_map(|dir| entries(dir))
        .filter(|path| is_socket_path(data, fallback_root, path))
        .collect()
}

/// The directories that hold Pandra's own records and blobs, where an atomic write may have left
/// its temporary file: the store with its names and references, the approvals, the sources, the
/// run records, each session's directory, and the cached downloads.
/// Each with the data or cache directory it is below.
fn record_dirs<'a>(data: &'a Path, cache: &'a Path) -> Vec<(&'a Path, PathBuf)> {
    let mut dirs: Vec<(&Path, PathBuf)> = [
        "store",
        "store/references",
        "approvals/sources",
        "approvals/digests",
        "sources/sha256",
        "run",
        "vm/images/refs",
    ]
    .into_iter()
    .map(|dir| (data, data.join(dir)))
    .collect();
    dirs.push((cache, cache.join("downloads/sha256")));
    if check_own_dir(data, &data.join("sessions")).unwrap_or(false) {
        dirs.extend(
            directories(&data.join("sessions"))
                .into_iter()
                .map(|dir| (data, dir)),
        );
    }
    dirs
}

/// Whether `path` is an atomic write's temporary file: `.<name>.<pid>.<n>.tmp`, a regular file.
fn is_temporary_file(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with('.'))
        && path.extension().is_some_and(|extension| extension == "tmp")
        && fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Whether the entry at `path` itself was last changed more than [`LEFTOVER_AGE`] before `now`.
pub(super) fn is_old(path: &Path, now: SystemTime) -> bool {
    fs::symlink_metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            now.duration_since(modified)
                .is_ok_and(|age| age > LEFTOVER_AGE)
        })
}

/// Removes the leftover at `path`, a link as a link, counting it and its bytes. Another process
/// that removed it first leaves nothing to do.
fn remove(pruned: &mut Pruned, path: &Path) {
    let bytes = tree_size(path);
    let removed = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => pandra_fs::remove_tree(path).map_err(OpError::from),
        Ok(_) => fs::remove_file(path).map_err(|source| {
            OpError::from(pandra_fs::FsError::Io {
                operation: "remove the leftover",
                path: path.to_path_buf(),
                source,
            })
        }),
        Err(_) => return,
    };
    if pruned.record(bytes, removed) {
        pruned.removed.leftovers += 1;
    } else if fs::symlink_metadata(path).is_err() {
        // Removed meanwhile by its owner.
        pruned.failures.pop();
    }
}
