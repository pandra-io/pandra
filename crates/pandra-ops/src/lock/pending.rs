//! Writing a resolved lockfile, after the definition an edit changed, and holding its base by
//! the lockfile's pin.

use std::collections::HashSet;
use std::mem;
use std::path::PathBuf;

use pandra_fs::write_atomic;
use pandra_package::{Digest, Materialized};
use pandra_project::{LockedBase, Plugin};
use pandra_protocol::{Event, Identity};
use pandra_state::{SourceStore, Store};

use super::LockUpdate;
use crate::guild::remote_identity;
use crate::plugin::store_plugin;
use crate::project::FILE_MODE;
use crate::pull::DeferredRecord;
use crate::store::{StalePins, finish, lock_store};
use crate::{Context, OpError};

/// A lockfile resolved and not written yet, with the definition an edit writes before it.
pub(crate) struct PendingLock {
    /// The lockfile's path, in the project's canonical directory, as its pins record it.
    pub(super) path: PathBuf,
    pub(super) text: String,
    pub(super) write: bool,
    /// The edited `pandra.toml` and its text, written before the lockfile.
    pub(super) definition: Option<(PathBuf, String)>,
    /// The base the lockfile pins, whose pin of the lockfile stays.
    pub(super) keep: HashSet<(Identity, Digest)>,
    pub(super) update: LockUpdate,
    /// The base's fetch, recorded once the lockfile that pins it is written.
    pub(super) base_record: Option<DeferredRecord>,
    /// What the rewrite of an older lockfile fetched, kept after the update's last refusals.
    pub(super) rewritten: Vec<Materialized>,
    /// The plugins the rewrite read again, kept the same way.
    pub(super) rewritten_plugins: Vec<Plugin>,
}

impl PendingLock {
    /// The lockfile with `text`, the edited definition at `path`, to write first.
    pub(crate) fn with_definition(self, path: PathBuf, text: String) -> Self {
        Self {
            definition: Some((path, text)),
            ..self
        }
    }

    /// Writes the definition when an edit changed it, then the lockfile when it changed, then
    /// pins the base's fetch and drops the lockfile's other pins, which releases the package the
    /// lockfile pinned before. The records are read for those pins, and a base's fetch is checked
    /// under the store-wide lock, before either file is written, so a record that cannot be read or
    /// would be too large changes nothing, and a failed write records nothing. What the rewrite of
    /// an older lockfile fetched is kept in the source store after those checks and before the
    /// files are written, so a refusal anywhere in the update keeps none of it.
    ///
    /// # Errors
    ///
    /// `record_too_large`, the errors of reading the records, of writing the files, and those of
    /// recording the fetch and dropping the pins.
    pub(crate) async fn write(mut self, cx: &Context) -> Result<LockUpdate, OpError> {
        let stale = StalePins::scan(cx, self.path.clone(), mem::take(&mut self.keep))?;
        let Some(record) = self.base_record.take() else {
            self.keep_rewritten(cx)?;
            self.write_files()?;
            for warning in stale.drop(cx).await? {
                cx.emit(Event::Warning(warning));
            }
            return Ok(self.update);
        };
        let store = Store::open(cx.dirs())?;
        let locks = store.lock_dir()?;
        let lock = lock_store(cx, &locks).await?;
        record.check(&store, &lock)?;
        self.keep_rewritten(cx)?;
        self.write_files()?;
        let mut pending = Vec::from_iter(record.record_locked(cx, &store, &lock)?);
        let (unpinned, warnings) = stale.drop_locked(cx, &store, &lock)?;
        pending.extend(unpinned);
        drop(lock);
        for pending in pending {
            finish(Some(pending));
        }
        // The command that writes the lockfile has no document for the warning.
        for warning in warnings {
            cx.emit(Event::Warning(warning));
        }
        Ok(self.update)
    }

    /// Keeps what the rewrite of an older lockfile fetched in the source store.
    fn keep_rewritten(&self, cx: &Context) -> Result<(), OpError> {
        let store = SourceStore::open(cx.dirs());
        for content in &self.rewritten {
            store.put(content)?;
        }
        for plugin in &self.rewritten_plugins {
            store_plugin(cx, plugin)?;
        }
        Ok(())
    }

    /// Writes the definition, when an edit changed it, then the lockfile, when it changed.
    fn write_files(&self) -> Result<(), OpError> {
        if let Some((path, text)) = &self.definition {
            write_atomic(path, text.as_bytes(), FILE_MODE)?;
        }
        if self.write {
            write_atomic(&self.path, self.text.as_bytes(), FILE_MODE)?;
        }
        Ok(())
    }
}

/// The pin of `pandra.lock` that its base entry `locked` keeps: none without one, as for a local
/// base.
pub(crate) fn kept_base(locked: Option<&LockedBase>) -> HashSet<(Identity, Digest)> {
    locked
        .iter()
        .map(|locked| (remote_identity(&locked.source), locked.digest))
        .collect()
}
