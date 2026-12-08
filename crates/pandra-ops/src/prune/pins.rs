//! The pins that `system prune` drops: those whose lockfile is gone or no longer names their
//! package. A lockfile can sit in a cloned repository, so each is read as untrusted text, within
//! one budget for all of them, and one that cannot be read keeps its pins.

use std::collections::HashSet;
use std::path::Path;

use pandra_fs::{OpenMode, Opened, StoreLock, open_regular, read_capped};
use pandra_package::{Digest, Escaped};
use pandra_project::{GUILD_LOCKFILE, GuildLock, LOCKFILE, Lockfile, MAX_PROJECT_FILE_BYTES};
use pandra_protocol::{Identity, Issue, IssueCode};
use pandra_state::{PendingRemoval, Store};

use super::Pruned;
use crate::Context;
use crate::guild::lock::kept_members;
use crate::lock::kept_base;
use crate::store::package_users;

/// Drops each pin whose lockfile no longer names its package, reading the lockfiles in path order
/// within `OperationLimits::prune_lockfile_bytes`, counts the pins it drops, and returns the
/// removals of the packages that went with their last holder. A lockfile that is missing drops all its pins; one that cannot be
/// read, is not a regular file, does not parse, or lies past the budget keeps its pins, with a
/// `lockfile_invalid` warning naming it.
pub(super) fn prune_pins(
    cx: &Context,
    store: &Store,
    lock: &StoreLock<'_>,
    pruned: &mut Pruned,
) -> Vec<PendingRemoval> {
    let lockfiles = match store.lockfile_pins() {
        Ok(lockfiles) => lockfiles,
        Err(error) => {
            pruned.failures.push(error.into());
            return Vec::new();
        }
    };
    let users = package_users(cx);
    let mut left = cx.limits().prune_lockfile_bytes;
    let mut taken = Vec::new();
    for lockfile in lockfiles.into_keys() {
        let keep = match kept_pins(&lockfile, &mut left) {
            Ok(keep) => keep,
            Err(reason) => {
                pruned.warnings.push(Issue {
                    code: IssueCode::LockfileInvalid,
                    message: format!(
                        "cannot read {}, so its pins stay: {reason}",
                        Escaped(lockfile.display())
                    ),
                    details: None,
                });
                continue;
            }
        };
        match store.unpin_except(lock, &lockfile, &keep, &*users) {
            Ok((unpinned, pending)) => {
                // A lockfile pins an identity's package once, and its pin is gone even when the
                // package could not be released.
                pruned.removed.pins += u32::try_from(unpinned.len()).unwrap_or(u32::MAX);
                for (_, _, release) in unpinned {
                    if let Err(error) = release {
                        pruned.failures.push(error.into());
                    }
                }
                taken.extend(pending);
            }
            Err(error) => pruned.failures.push(error.into()),
        }
    }
    taken
}

/// The pins `lockfile` names, chosen by its file name; none for a missing one. A lockfile is
/// charged its size and one byte of `left` before it is read, and is read through the descriptor
/// that was measured, no further than that size; one whose charge passes what is left spends it
/// and is not read. The error is why the lockfile's pins stay.
fn kept_pins(lockfile: &Path, left: &mut u64) -> Result<HashSet<(Identity, Digest)>, String> {
    let file = match open_regular(lockfile, OpenMode::Read) {
        Ok(Opened::File(file)) => file,
        Ok(Opened::Missing) => return Ok(HashSet::new()),
        Ok(Opened::NotRegular) => return Err("it is not a regular file".to_owned()),
        Err(error) => return Err(error.to_string()),
    };
    let len = file.metadata().map_err(|error| error.to_string())?.len();
    if len > MAX_PROJECT_FILE_BYTES {
        return Err(format!(
            "it is larger than {MAX_PROJECT_FILE_BYTES} bytes, more than Pandra writes"
        ));
    }
    let charge = len + 1;
    if charge > *left {
        *left = 0;
        return Err("prune read as many bytes of lockfiles as it reads in one run".to_owned());
    }
    *left -= charge;
    let bytes = read_capped(&file, len)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "it grew while prune read it".to_owned())?;
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_owned())?;
    let name = lockfile.file_name().and_then(|name| name.to_str());
    match name {
        Some(GUILD_LOCKFILE) => GuildLock::parse(&text)
            .map(|lock| kept_members(&lock))
            .map_err(|error| error.to_string()),
        Some(LOCKFILE) => Lockfile::parse(&text)
            .map(|lock| kept_base(lock.base.as_ref()))
            .map_err(|error| error.to_string()),
        _ => Err("it is not a lockfile Pandra writes".to_owned()),
    }
}
