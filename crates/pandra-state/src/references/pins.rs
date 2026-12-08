//! The lockfiles' pins across the reference records: dropping those a rewritten lockfile no
//! longer names, and listing them by lockfile for `system prune`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use pandra_fs::StoreLock;
use pandra_package::Digest;
use pandra_protocol::Identity;

use super::Pin;
use crate::StoreError;
use crate::names::Release;
use crate::store::{PendingRemoval, Store};
use crate::users::PackageUsers;

/// The packages [`Store::unpin_except`] dropped pins of, each with its identity and what became
/// of it, or why it could not be released.
pub type Unpinned = Vec<(Identity, Digest, Result<Release, StoreError>)>;

impl Store {
    /// Drops each pin of `lockfile` whose identity and digest `keep` lacks, and releases the
    /// packages they held, each once, after every record is written. Returns each dropped
    /// package with its identity and its release, or the error that kept it from being released,
    /// since its pin is gone either way, and the removals to finish once the lock is released.
    ///
    /// # Errors
    ///
    /// The errors of reading and writing the records.
    pub fn unpin_except(
        &self,
        lock: &StoreLock<'_>,
        lockfile: &Path,
        keep: &HashSet<(Identity, Digest)>,
        users: &dyn PackageUsers,
    ) -> Result<(Unpinned, Vec<PendingRemoval>), StoreError> {
        let mut dropped = Vec::new();
        for mut record in self.reference_records()? {
            let before = record.pins.len();
            let identity = record.identity.clone();
            record.pins.retain(|pin| {
                let stays =
                    pin.lockfile != lockfile || keep.contains(&(identity.clone(), pin.digest));
                if !stays && !dropped.contains(&(identity.clone(), pin.digest)) {
                    dropped.push((identity.clone(), pin.digest));
                }
                stays
            });
            if record.pins.len() != before {
                self.write_reference_record(&record)?;
            }
        }
        let digests: Vec<Digest> = dropped.iter().map(|(_, digest)| *digest).collect();
        let mut released = Vec::new();
        let mut pending = Vec::new();
        for ((identity, digest), result) in dropped
            .into_iter()
            .zip(self.release_packages(lock, &digests, users))
        {
            let release = result.map(|(release, removal)| {
                pending.extend(removal);
                release
            });
            released.push((identity, digest, release));
        }
        Ok((released, pending))
    }

    /// Every pin, by the lockfile that holds it, with its identity.
    ///
    /// # Errors
    ///
    /// The errors of [`Store::reference_records`].
    pub fn lockfile_pins(&self) -> Result<BTreeMap<PathBuf, Vec<(Identity, Pin)>>, StoreError> {
        let mut by_lockfile: BTreeMap<PathBuf, Vec<(Identity, Pin)>> = BTreeMap::new();
        for record in self.reference_records()? {
            for pin in record.pins {
                by_lockfile
                    .entry(pin.lockfile.clone())
                    .or_default()
                    .push((record.identity.clone(), pin));
            }
        }
        Ok(by_lockfile)
    }
}
