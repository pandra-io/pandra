//! The crate's integration tests, one module per area, built as one test binary.

use std::pin::pin;
use std::task::{Context, Poll, Waker};

use std::path::PathBuf;

use pandra_fs::{LockDir, StoreLock};
use pandra_state::{OlderKind, StoreError, StoreRecord};

mod approvals;
mod common;
mod earlier_records;
mod environments;
mod listings;
mod locks;
mod names;
mod quests;
mod references;
mod renames;
mod sessions;
mod sources;
mod store;
mod users;
mod vm_store;
mod workspaces;

/// Takes the store-wide lock, which nothing else holds in a test's own data directory.
fn store_lock(locks: &LockDir) -> StoreLock<'_> {
    let future = pin!(locks.store(|| panic!("nothing else holds the lock")));
    match future.poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(lock) => lock.expect("lock"),
        Poll::Pending => panic!("the lock is free, so it is taken at once"),
    }
}

/// What a read of a store record gave, as the tests that tell records apart compare it.
#[derive(Debug, PartialEq, Eq)]
enum Read {
    Usable,
    /// A record of an older form, at its file, naming what it is for.
    Older(PathBuf, OlderKind),
    /// A record that is not one of its kind, at its file, outside the store's records.
    Invalid(PathBuf),
    /// A damaged store record of a kind, at its file.
    Damaged(PathBuf, StoreRecord),
    /// Something that is not a regular file in a record's place, and whether it is a directory.
    NotRegular(PathBuf, bool),
    /// A record a newer Pandra wrote, at its file.
    Newer(PathBuf),
    /// Any other error, by its message.
    Other(String),
}

fn read_of<T>(result: &Result<T, StoreError>) -> Read {
    match result {
        Ok(_) => Read::Usable,
        Err(StoreError::OlderForm(older)) => Read::Older(older.path.clone(), older.kind.clone()),
        Err(StoreError::InvalidRecord { record, .. }) => Read::Invalid(record.clone()),
        Err(StoreError::Damaged(damaged)) => Read::Damaged(damaged.path.clone(), damaged.kind),
        Err(StoreError::NotRegular { record, directory }) => {
            Read::NotRegular(record.clone(), *directory)
        }
        Err(StoreError::Newer { record, .. }) => Read::Newer(record.clone()),
        Err(error) => Read::Other(error.to_string()),
    }
}
