//! `pandra system prune`: removes what nothing uses from the data and cache directories, in a fixed
//! order of steps, each under the lock that guards its kind, and continues after a removal that
//! fails, reporting it at the end.
//!
//! Prune deletes only inside Pandra's own directories and never through a link: every removal
//! renames or removes an entry itself, and the size walk that measures what was reclaimed never
//! enters a link. Managed harness installations, approvals, credentials, names, references, locks,
//! and the records and homes of existing sessions are never touched.

mod caches;
mod leftovers;
mod pins;
mod vm;

use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{FsError, StoreLock};
use pandra_package::Digest;
use pandra_protocol::{
    CommandLine, ErrorCode, Issue, IssueCode, PrunedCounts, SCHEMA_VERSION, SessionPruneDocument,
    SessionsKept, SystemPruneDocument,
};
use pandra_state::{
    Environments, PendingDelete, PendingRemoval, Release, SOCKET_FALLBACK_ROOT, Sessions,
    SourceStore, Store, StoreError, TakenUnused,
};
use serde_json::json;

use crate::remedy::pandra_command;
use crate::session::{
    PruneCandidates, confirm_removal, count, list_sessions, prune_candidates, remove_candidates,
};
use crate::store::{lock_store, package_users, unusable_store_records};
use crate::{Context, OpError, Remediation};

/// What `pandra system prune` is asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct PruneRequest {
    /// Also remove the sessions `pandra session prune` removes.
    pub sessions: bool,
}

/// Removes what nothing uses, after one confirmation (`--yes` answers it), and reports how many
/// things of each kind went and the bytes they took. With `sessions`, the sessions `pandra session
/// prune` removes go first, asked about in the same confirmation; without it, the document of a
/// prune that went ahead says how many sessions `--sessions` would remove. Declining removes
/// nothing. While a store record this Pandra cannot use is in the store, every package and pin
/// stays, with one `record_invalid` warning per record, as `agent list` gives it.
///
/// # Errors
///
/// `confirmation_required` when nobody can be asked and `--yes` was not given, before anything is
/// removed. `removal_incomplete` when a removal failed: the other steps still ran, and `details`
/// holds the document of what was done. The errors of listing the sessions, opening the store, and
/// taking its lock.
pub async fn system_prune(
    cx: &Context,
    request: PruneRequest,
) -> Result<SystemPruneDocument, OpError> {
    system_prune_in(cx, request, Path::new(SOCKET_FALLBACK_ROOT)).await
}

/// Prunes as [`system_prune`] does, looking for the control sockets that fell back to a directory
/// under `fallback_root`, as [`RunOwner::start_in`](crate::RunOwner::start_in) puts them for
/// tests.
///
/// # Errors
///
/// As for [`system_prune`].
pub async fn system_prune_in(
    cx: &Context,
    request: PruneRequest,
    fallback_root: &Path,
) -> Result<SystemPruneDocument, OpError> {
    let candidates = request.sessions.then(|| prune_candidates(cx)).transpose()?;
    let mut pruned = Pruned::default();
    if !confirmed(cx, request, candidates.as_ref())? {
        pruned.sessions = candidates.map(PruneCandidates::into_document);
        return pruned.into_result();
    }
    if !request.sessions {
        // After the question, since listing creates the session store's directories; a count
        // that cannot be had, whatever the error, is not shown.
        pruned.sessions_kept = prune_candidates(cx)
            .ok()
            .and_then(|kept| sessions_kept(cx, &kept));
    }
    let data = cx.dirs().data_dir();
    if let Some(candidates) = candidates {
        let session_dirs = [
            "sessions",
            "workspaces",
            "environments/homes",
            "tmp",
            "locks",
            "quests",
        ];
        if pruned.own(data, &session_dirs) {
            // A removal releases the session's environment and package, which the steps below
            // then find unused.
            let removals = remove_candidates(cx, candidates).await;
            pruned.sessions = Some(removals.document);
            pruned.failures.extend(removals.error);
        } else {
            pruned.sessions = Some(candidates.into_document());
        }
    }
    // A record that cannot be read could name any package or environment, so steps 2 and 3 keep
    // them all, which the warnings say.
    let listing = list_sessions(cx)?;
    if !listing.warnings.is_empty() {
        // The sessions' own document carries them already.
        if pruned.sessions.is_none() {
            pruned.warnings.extend(listing.warnings);
        }
        pruned.warnings.push(Issue {
            code: IssueCode::RecordInvalid,
            message: "unused packages, agent environments, MCP server environments, and VM \
                      disks and images are kept while a session record cannot be read"
                .to_owned(),
            details: None,
        });
    }
    let store = Store::open(cx.dirs())?;
    let locks = store.lock_dir()?;
    let lock = lock_store(cx, &locks).await?;
    // Read under the lock, so a record another command rewrites while this one waits is seen.
    let records_kept = store_records_kept(cx, &mut pruned)?;
    let packages = if !records_kept && pruned.own(data, &["store/packages/sha256", "tmp"]) {
        // The stale pins first, so the packages only they held go with the unused ones.
        let mut taken = pins::prune_pins(cx, &store, &lock, &mut pruned);
        taken.extend(prune_packages(cx, &store, &lock, &mut pruned));
        taken
    } else {
        Vec::new()
    };
    let environments = if pruned.own(data, &["environments/agents", "tmp"]) {
        take_environments(cx, &lock, &mut pruned)
    } else {
        TakenUnused::default()
    };
    if pruned.own(data, &["sources/sha256"]) {
        prune_sources(cx, &store, &lock, &mut pruned);
    }
    let vm_dirs = ["vm/disks", "vm/images", "vm/kernel", "vm/guest", "tmp"];
    let vm_parts = if pruned.own(data, &vm_dirs) {
        vm::take_vm_parts(cx, &lock, &mut pruned)
    } else {
        Vec::new()
    };
    let mcp_environments = caches::take_mcp_environments(cx, &store, &lock, &mut pruned);
    drop(lock);
    for pending in packages {
        let bytes = tree_size(pending.dir());
        if pruned.record(bytes, pending.finish().map_err(OpError::from)) {
            pruned.removed.packages += 1;
        }
    }
    for pending in environments.environments {
        if pruned.finish(pending) {
            pruned.removed.environments += 1;
        }
    }
    for pending in environments.generations {
        if pruned.finish(pending) {
            pruned.removed.generations += 1;
        }
    }
    for pending in vm_parts {
        // A disk's length is 64 GiB whatever it holds, so what it frees is its blocks.
        let bytes = walk_size(pending.dir(), |metadata| metadata.blocks() * 512);
        if pruned.record(bytes, pending.finish().map_err(OpError::from)) {
            pruned.removed.vm_parts += 1;
        }
    }
    // After the steps above finished their own removals, which wait in `tmp/` meanwhile.
    leftovers::prune_leftovers(cx, fallback_root, &mut pruned).await;
    caches::finish_mcp_environments(&mut pruned, mcp_environments);
    caches::prune_caches(cx, &mut pruned);
    pruned.into_result()
}

/// What the steps removed so far, and what they skipped or could not remove.
#[derive(Debug, Default)]
struct Pruned {
    removed: PrunedCounts,
    reclaimed_bytes: u64,
    sessions: Option<SessionPruneDocument>,
    sessions_kept: Option<SessionsKept>,
    skipped: Vec<Issue>,
    warnings: Vec<Issue>,
    failures: Vec<OpError>,
}

impl Pruned {
    /// Whether each of `dirs` below `root`, and every directory between, is a real directory or
    /// missing, so a step may look into and remove in them; when one is a link or a file, the
    /// step is refused before it changes anything and the refusal is recorded.
    fn own(&mut self, root: &Path, dirs: &[&str]) -> bool {
        dirs.iter().all(|dir| self.own_dir(root, &root.join(dir)))
    }

    /// As [`Pruned::own`] for the one directory `dir` below `root`.
    fn own_dir(&mut self, root: &Path, dir: &Path) -> bool {
        match pandra_fs::check_own_dir(root, dir) {
            Ok(_) => true,
            Err(error) => {
                self.failures.push(error.into());
                false
            }
        }
    }

    /// Counts the `bytes` of a removal that succeeded, or keeps the error of one that failed, so
    /// prune goes on with the rest; whether it succeeded.
    fn record(&mut self, bytes: u64, result: Result<(), OpError>) -> bool {
        match result {
            Ok(()) => {
                self.reclaimed_bytes += bytes;
                true
            }
            Err(error) => {
                self.failures.push(error);
                false
            }
        }
    }

    /// Deletes what `pending` took out of place, counting its bytes; whether it succeeded.
    fn finish(&mut self, pending: PendingDelete) -> bool {
        let bytes = tree_size(pending.dir());
        self.record(bytes, pending.finish().map_err(OpError::from))
    }

    fn into_result(self) -> Result<SystemPruneDocument, OpError> {
        let document = SystemPruneDocument {
            schema_version: SCHEMA_VERSION.to_owned(),
            removed: self.removed,
            reclaimed_bytes: self.reclaimed_bytes,
            sessions: self.sessions,
            sessions_kept: self.sessions_kept,
            skipped: self.skipped,
            warnings: self.warnings,
        };
        if self.failures.is_empty() {
            return Ok(document);
        }
        let messages: Vec<String> = self.failures.iter().map(ToString::to_string).collect();
        let entries = if messages.len() == 1 {
            "entry"
        } else {
            "entries"
        };
        Err(OpError::new(
            ErrorCode::RemovalIncomplete,
            format!(
                "{} {entries} could not be removed: {}",
                messages.len(),
                messages.join("; ")
            ),
        )
        .with_details(json!({ "document": document })))
    }
}

/// Whether to prune: `--yes` answers it, else the person is asked once, with the kinds that go and,
/// with `--sessions`, how many sessions and workspaces with content go with them.
fn confirmed(
    cx: &Context,
    request: PruneRequest,
    sessions: Option<&PruneCandidates>,
) -> Result<bool, OpError> {
    let mut kinds = vec![
        "stored packages and agent environments that nothing uses".to_owned(),
        "pins whose lockfile no longer pins them".to_owned(),
        "materialized sources that no stored package refers to".to_owned(),
        "cached downloads, Git caches, and tool versions Pandra no longer pins".to_owned(),
        "environments of bundled MCP servers that no session's agent carries".to_owned(),
        "leftovers of interrupted writes".to_owned(),
        "VM disks, images, kernels, and guest binaries that nothing uses".to_owned(),
    ];
    if let Some(sessions) = sessions {
        kinds.push(format!(
            "{}, with {} with content",
            sessions.what_goes(),
            count(sessions.with_content, "workspace"),
        ));
    }
    let mut command = vec!["pandra", "system", "prune"];
    if request.sessions {
        command.push("--sessions");
    }
    command.push("--yes");
    confirm_removal(
        cx,
        format!("This will remove:\n  - {}\nContinue?", kinds.join("\n  - ")),
        "pruning removes what nothing uses and needs a confirmation, and nobody can be asked",
        Remediation {
            command: CommandLine::new(command),
            needs_user: true,
            description: "prune without asking".to_owned(),
        },
    )
}

/// How many sessions `--sessions` would remove of `candidates`, with the step that removes them;
/// none when it would remove no session, or when a session record cannot be used, so the count is
/// unknown.
fn sessions_kept(cx: &Context, candidates: &PruneCandidates) -> Option<SessionsKept> {
    let count = candidates.session_count();
    if !candidates.known || count == 0 {
        return None;
    }
    let step = Remediation {
        command: pandra_command(cx, ["system", "prune", "--sessions"]),
        needs_user: true,
        description: if count == 1 {
            "remove it too"
        } else {
            "remove them too"
        }
        .to_owned(),
    };
    Some(SessionsKept {
        sessions: u32::try_from(count).unwrap_or(u32::MAX),
        remediation: vec![step.step()],
    })
}

/// Warns about each store record this Pandra cannot use once, unless the sessions' document
/// already does, and says whether there is one: such a record could hold any package or pin, so the
/// pins and the packages stay.
fn store_records_kept(cx: &Context, pruned: &mut Pruned) -> Result<bool, OpError> {
    let warnings = unusable_store_records(cx)?;
    let any = !warnings.is_empty();
    for warning in warnings {
        let warned = pruned
            .sessions
            .as_ref()
            .is_some_and(|sessions| sessions.warnings.contains(&warning));
        if !warned {
            pruned.warnings.push(warning);
        }
    }
    Ok(any)
}

/// Renames out of the store every package that no local name, reference, or session holds.
fn prune_packages(
    cx: &Context,
    store: &Store,
    lock: &StoreLock<'_>,
    pruned: &mut Pruned,
) -> Vec<PendingRemoval> {
    let digests = match store.digests(lock) {
        Ok(digests) => digests,
        Err(error) => {
            pruned.failures.push(error.into());
            return Vec::new();
        }
    };
    let users = package_users(cx);
    let mut taken = Vec::new();
    for released in store.release_packages(lock, &digests, &*users) {
        match released {
            Ok((Release::Deleted, Some(pending))) => taken.push(pending),
            // Kept, or whether sessions use it is unknown, so it stays.
            Ok(_) | Err(StoreError::SessionsUnreadable { .. }) => {}
            Err(error) => pruned.failures.push(error.into()),
        }
    }
    taken
}

/// Takes out every agent environment and generation that no session uses.
fn take_environments(cx: &Context, lock: &StoreLock<'_>, pruned: &mut Pruned) -> TakenUnused {
    let taken = Environments::open(cx.dirs()).and_then(|environments| {
        let sessions = Sessions::open(cx.dirs())?;
        environments.take_unused(lock, &sessions)
    });
    taken.unwrap_or_else(|error| {
        pruned.failures.push(error.into());
        TakenUnused::default()
    })
}

/// Removes every materialized source that no stored package refers to, under the store-wide lock
/// so that no package is published meanwhile. A build that fetched a source but has not published
/// its package yet loses it, and fetches it again the next time it is online. When a stored
/// package's manifest cannot be read, it could refer to any source, so none is removed.
fn prune_sources(cx: &Context, store: &Store, lock: &StoreLock<'_>, pruned: &mut Pruned) {
    let sources = SourceStore::open(cx.dirs());
    let referenced = match referenced_sources(store, lock) {
        Ok(referenced) => referenced,
        Err(error) => {
            pruned.warnings.push(Issue {
                code: IssueCode::RecordInvalid,
                message: format!("materialized sources are kept: {error}"),
                details: None,
            });
            return;
        }
    };
    let digests = match sources.digests() {
        Ok(digests) => digests,
        Err(error) => {
            pruned.failures.push(error.into());
            return;
        }
    };
    for digest in digests.iter().filter(|digest| !referenced.contains(digest)) {
        match sources.remove(digest) {
            Ok(bytes) => {
                pruned.removed.sources += 1;
                pruned.reclaimed_bytes += bytes;
            }
            Err(error) => pruned.failures.push(error.into()),
        }
    }
}

/// The digests of the sources stored packages refer to: their dependencies' content and the
/// registry entries of their MCP servers.
fn referenced_sources(store: &Store, lock: &StoreLock<'_>) -> Result<BTreeSet<Digest>, StoreError> {
    let mut referenced = BTreeSet::new();
    for digest in store.digests(lock)? {
        let Some(package) = store.package(&digest)? else {
            continue;
        };
        let manifest = package.manifest()?;
        let dependencies = manifest.provenance.iter().flat_map(|provenance| {
            provenance
                .dependencies
                .iter()
                .map(|dependency| dependency.digest)
        });
        let registry = manifest
            .mcp_servers
            .values()
            .filter_map(|server| server.registry.as_ref().map(|registry| registry.digest));
        referenced.extend(dependencies.chain(registry));
    }
    Ok(referenced)
}

/// The bytes of the regular files under `path`, never entering a link.
fn tree_size(path: &Path) -> u64 {
    walk_size(path, Metadata::len)
}

/// The sum of `size` over the regular files under `path`, never entering a link. The walk keeps
/// its own list of directories instead of recursing, since an agent may have made the tree as deep
/// as it likes.
fn walk_size(path: &Path, size: impl Fn(&Metadata) -> u64) -> u64 {
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(path) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_file() {
            total += size(&metadata);
        } else if metadata.is_dir()
            && let Ok(entries) = fs::read_dir(&path)
        {
            pending.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    total
}

/// The entries of `dir`; none when it cannot be listed.
fn entries(dir: &Path) -> Vec<PathBuf> {
    // A directory replaced by a link is not looked into: its target is outside Pandra's own.
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
        return Vec::new();
    }
    fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |entries| entries.flatten().map(|entry| entry.path()).collect(),
    )
}

/// The directories in `dir`, not links to them, none when it does not exist; a listing that fails
/// is recorded in `pruned`, and what it could not list is left alone.
fn listed_directories(pruned: &mut Pruned, dir: &Path) -> Vec<PathBuf> {
    let io = |source| -> OpError {
        FsError::Io {
            operation: "list the directory",
            path: dir.to_path_buf(),
            source,
        }
        .into()
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            pruned.failures.push(io(error));
            return Vec::new();
        }
    };
    let mut directories = Vec::new();
    for entry in entries {
        match entry.and_then(|entry| Ok((entry.file_type()?, entry.path()))) {
            Ok((kind, path)) if kind.is_dir() => directories.push(path),
            Ok(_) => {}
            Err(error) => pruned.failures.push(io(error)),
        }
    }
    directories
}

/// The directories in `dir`, not links to them.
fn directories(dir: &Path) -> Vec<PathBuf> {
    entries(dir)
        .into_iter()
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()))
        .collect()
}
