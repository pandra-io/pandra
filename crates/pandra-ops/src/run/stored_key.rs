//! The key a run's harness keeps in the user's files outside the run's home, such as Claude Code's
//! Console key, read on the host for a run without a target credential.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _};

use pandra_fs::{EnvVars, FsError};
use pandra_harness::{HostFile, StoredFile, StoredKeyInput, StoredKeyLookup};
use rustix::fs::{Mode, OFlags};
use rustix::io::Errno;

use super::plan::RunPlan;
use crate::{Context, OpError};

/// The key `plan`'s harness keeps in the user's files, on the host, without a target credential:
/// [`StoredKeyLookup::None`] for a VM run, for a run whose target has a credential, and, without
/// reading a file, beside a login the harness takes first in `merged`, the run's environment,
/// which the adapter also gets as [`StoredKeyInput::env`].
///
/// # Errors
///
/// `io_error` when a file cannot be read for another reason than its absence.
pub(crate) fn stored_key(
    cx: &Context,
    plan: &RunPlan,
    merged: &EnvVars,
) -> Result<StoredKeyLookup, OpError> {
    if plan.backend.vm().is_some() || plan.settings.credential.is_some() {
        return Ok(StoredKeyLookup::None);
    }
    let adapter = plan.harness.adapter;
    let paths = adapter.stored_key_files(cx.env_vars(), merged, cx.dirs().home());
    if paths.is_empty() {
        return Ok(StoredKeyLookup::None);
    }
    let files = read_stored_files(&paths)?;
    Ok(adapter.stored_key(&StoredKeyInput {
        files: &files,
        paths: &paths,
        env: merged,
    }))
}

/// The files, each opened through links, as Claude Code follows them, and read up to one byte
/// past its bound: a missing file and one that is not regular have no entry, a longer one is
/// [`StoredFile::PastBound`], and no more than the bound and one byte is kept. Each buffer is
/// reserved at the file's length, capped at the bound and one byte, and shrunk to what it holds,
/// so its capacity is not the doubling of a growing `Vec`.
///
/// # Errors
///
/// `io_error` naming the file when it cannot be opened or read for another reason than its
/// absence.
pub(crate) fn read_stored_files(
    files: &[HostFile],
) -> Result<BTreeMap<&'static str, StoredFile>, OpError> {
    let mut read = BTreeMap::new();
    for file in files {
        if let Some(stored) = read_stored_file(file)? {
            read.insert(file.id, stored);
        }
    }
    Ok(read)
}

fn read_stored_file(file: &HostFile) -> Result<Option<StoredFile>, OpError> {
    let failed = |source: io::Error| {
        OpError::from(FsError::Io {
            operation: "read the host file",
            path: file.path.clone(),
            source,
        })
    };
    // A FIFO is not waited on, and the type is read from the opened file.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = match rustix::fs::open(&file.path, flags, Mode::empty()) {
        Ok(descriptor) => File::from(descriptor),
        Err(Errno::NOENT) => return Ok(None),
        Err(errno) => return Err(failed(errno.into())),
    };
    let metadata = opened.metadata().map_err(failed)?;
    if !metadata.is_file() {
        return Ok(None);
    }
    read_bounded(opened, file.max_bytes)
        .map(Some)
        .map_err(failed)
}

/// The regular file `opened`, read up to one byte past `max`: [`StoredFile::PastBound`] when it
/// is longer, its contents otherwise, in a buffer reserved at the file's length and shrunk to what
/// it holds.
pub(crate) fn read_bounded(opened: File, max: u64) -> io::Result<StoredFile> {
    let cap = max.saturating_add(1);
    let length = opened.metadata()?.len();
    let reserved = usize::try_from(length.min(cap)).unwrap_or(usize::MAX);
    let mut bytes = Vec::with_capacity(reserved);
    opened.take(cap).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |len| len > max) {
        return Ok(StoredFile::PastBound);
    }
    bytes.shrink_to_fit();
    Ok(StoredFile::Contents(bytes))
}
