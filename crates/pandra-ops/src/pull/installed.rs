//! Recording a fetch, and the installed reference that it replaces with another one.

use pandra_protocol::{Issue, Replaced};
use pandra_state::{FetchHolder, PendingRemoval, RecordedFetch, Release, Store};

use super::kept_warning;
use crate::resolve::installed_reference;
use crate::store::package_users;
use crate::{Context, OpError};
use pandra_fs::StoreLock;

/// What recording a fetch did besides writing the record.
pub(super) struct Recorded {
    /// The installed reference it replaced with another one.
    pub(super) replaced: Option<Replaced>,
    /// The `package_kept` warning when the replaced reference's package stays for a session
    /// record that cannot be used.
    pub(super) warning: Option<Issue>,
    /// The package it released, which the caller deletes with `finish`.
    pub(super) pending: Option<PendingRemoval>,
}

/// Records `fetch`, whose package the store holds, under the store-wide `lock`. The version of
/// the installed package that it replaces is read first, while the store still holds it, and is
/// `None` when that read fails, since the replacement goes ahead either way.
///
/// # Errors
///
/// The errors of reading and writing the record and of releasing the replaced package.
pub(super) fn record(
    cx: &Context,
    store: &Store,
    lock: &StoreLock<'_>,
    fetch: &RecordedFetch,
) -> Result<Recorded, OpError> {
    let key = fetch.reference.key();
    let before = match fetch.holder {
        FetchHolder::Installed => store
            .reference_record(&fetch.identity)?
            .and_then(|record| record.installed)
            .filter(|held| held.key != key),
        FetchHolder::Pin { .. } => None,
    };
    let version = before.as_ref().and_then(|held| {
        let manifest = store.package(&held.digest).ok()??.manifest().ok()?;
        manifest.version
    });
    let (moved, pending) = store.record_fetch(lock, fetch, &*package_users(cx))?;
    let warning = kept_warning(moved.as_ref());
    // A tag or branch that moved to another package replaces no reference of its own.
    let replaced = moved
        .filter(|moved| moved.previous_key != key)
        .map(|moved| Replaced {
            reference: installed_reference(&fetch.identity, &moved.previous_key),
            version,
            package_digest: moved.previous,
            package_deleted: moved.release == Some(Release::Deleted),
        });
    Ok(Recorded {
        replaced,
        warning,
        pending,
    })
}

/// The line that says which installed reference was replaced, as `pull` prints its row.
pub(crate) fn replaced_line(replaced: &Replaced) -> String {
    format!("Replaced: {}", replaced.shown())
}
