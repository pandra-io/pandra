//! Everything under Pandra's data directory. First the store: one read-only unpacked directory
//! per package, which is the package's only copy, published by one rename and checked
//! against its digest whenever its content is read; and the local names bound to packages. A
//! package that loses its last identity is deleted unless sessions use it
//! ([`SessionPackageUsers`]). Beside the store are the session and run records ([`Sessions`]),
//! and the agent environments and harness homes that sessions launch from ([`Environments`]).
//!
//! The store-wide lock ([`StoreLock`](pandra_fs::StoreLock)) is required by every change that
//! other processes must not interleave with. Messages never contain paths: they are carried in
//! fields for the caller to show escaped.

mod approvals;
mod environments;
mod layout;
mod listings;
mod names;
mod record;
mod references;
mod sessions;
mod sources;
mod store;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
mod users;
mod vm;

use std::path::{Path, PathBuf};
use std::{fs, io};

use pandra_fs::FsError;
use pandra_package::Digest;
use pandra_protocol::{Identity, LocalName};
use thiserror::Error;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    approvals::{
        ApprovalFacts, ApprovalRecord, ApprovalSubject, Approvals, Coverage, RemovedApproval,
        SkillTools, coverage,
    },
    environments::{
        EnvironmentError, EnvironmentId, EnvironmentRef, Environments, Generation, HomeItem,
        HomeSync, ParseEnvironmentRefError, TakenUnused, environment_id, generated_entries,
    },
    listings::{
        ListedSession, list_local_names, list_references, list_short_names, listed_sessions,
    },
    names::{
        BindOutcome, BindRequest, ConfigUse, Force, LocalNames, NameChoice, NameInUseReason,
        NameOrigin, NameRecord, Release, RemovedName, Renamed,
    },
    pandra_protocol::McpUse,
    references::{
        FetchHolder, FetchedPackage, Held, HeldBy, MovedFrom, PackageHolder, Pin, RecordedFetch,
        ReferenceRecord, RemoteRef, RemovedRemote, pins::Unpinned,
    },
    sessions::locks::{HomeLock, LockAttempt, QuestLock, SessionLock},
    sessions::quests::{CreatedQuest, ListedQuest, QuestDefinition, QuestInputFile, QuestRecord},
    sessions::record::{
        AgentRef, Lineage, LineageKind, NativeConversation, PackageApproval, RemovalIntent,
        SessionAncestry, SessionRecord, SessionRun, SessionVm, WorkspaceKind, WorkspaceOwner,
        WorkspaceRecord, WorktreeRecord,
    },
    sessions::run_files::MAX_KEPT_BYTES,
    sessions::run_record::{
        EffectiveConfig, LaunchRecord, NestedLimits, RunAncestry, RunRecord, SessionSkills,
    },
    sessions::sockets::{
        SOCKET_FALLBACK_ROOT, fallback_socket_dir, is_file_in, is_socket_path, socket_dir,
    },
    sessions::unreadable::UsersOfId,
    sessions::users::SessionPackageUsers,
    sessions::workspace::{PendingDelete, WorkspaceError, external_workspace, has_content},
    sessions::{
        FinishedRemoval, Listed, MayShare, RecordProblem, Resource, SessionError, SessionScan,
        Sessions, generated_workspace_dir, home_dir, launch_dir,
    },
    sources::{ContentKind, SourceStore},
    store::{PendingRemoval, Staged, Store, StoredPackage},
    users::{NoPackageUsers, PackageUser, PackageUsers, UnusableRecord},
    vm::{
        DiskId, DiskPolicy, ImageFacts, ImageReference, ParseDiskIdError, StagedPart, StoredPart,
        UnpackedImage, VmStore, VmStoreError,
    },
};

/// A store operation failed.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Reading or writing the data directory failed.
    #[error("cannot use the data directory")]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A record was written by a newer Pandra; it is never rewritten.
    #[error("a record was written by a newer version of pandra (record version {version})")]
    Newer {
        /// The record's file.
        record: PathBuf,
        /// The version the record has.
        version: u64,
    },
    /// A record is not valid JSON of its kind.
    #[error("a record is invalid: {reason}")]
    InvalidRecord {
        /// The record's file.
        record: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// Something that is not a regular file is in a record's place: a directory, or a link, a FIFO,
    /// or a socket, which is neither followed nor waited on.
    #[error(
        "the record cannot be used: {}",
        if *.directory { "it is a directory, which Pandra did not write" } else { "it is not a regular file" }
    )]
    NotRegular {
        /// The record's file.
        record: PathBuf,
        /// Whether it is a directory, which Pandra never writes in a record's place.
        directory: bool,
    },
    /// A store record that is not a JSON record of its kind, names another identity or subject
    /// than its file is for, or is a link, a FIFO, or a socket; deleting its file removes it.
    #[error("the record cannot be used: {}", .0.reason)]
    Damaged(DamagedRecord),
    /// A store record names what it is for, but another of its fields cannot be used: a record of
    /// an older form, which the step that [`OlderKind`] gives removes.
    #[error("the record cannot be used: {}", .0.reason)]
    OlderForm(OlderRecord),
    /// A stored package is not the package its digest names.
    #[error("the stored package {digest} is corrupt: {reason}")]
    Corrupt {
        /// The digest the package is stored under.
        digest: Digest,
        /// What is wrong with it.
        reason: String,
    },
    /// Writing a package's files failed, for example because the file system treats two of its
    /// names as one.
    #[error("cannot write the package's files")]
    Unpack {
        /// The file system path that could not be created.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A session record cannot be read, so whether sessions use a package is unknown and the
    /// package is kept.
    #[error("a session record cannot be read")]
    SessionsUnreadable(UnusableRecord),
    /// A name taken from the manifest is in use, so no name is assigned.
    #[error("the local name {name} is in use: {reason}")]
    NameInUse {
        /// The name.
        name: LocalName,
        /// Who uses it.
        reason: NameInUseReason,
    },
    /// No stored package has the name.
    #[error("no stored package has the local name {name}")]
    NameNotFound {
        /// The name.
        name: LocalName,
    },
    /// A pinned name names another digest by now.
    #[error("the local name {name} now names {now}")]
    NameMoved {
        /// The name.
        name: LocalName,
        /// The digest it names.
        now: Digest,
    },
    /// The identity is the last of a package that sessions use, and removing it was not forced.
    #[error("sessions use the package, and this is its last reference or local name")]
    InUse {
        /// The sessions.
        users: Vec<PackageUser>,
    },
    /// Several references or local names hold the package, and none was forced.
    #[error("several references hold the package")]
    SeveralReferences {
        /// Each holder as a command names it, such as `ghcr.io/acme/x:1.2.0` or a local name.
        references: Vec<String>,
    },
    /// The reference record would be larger than Pandra reads back.
    #[error("the record of {identity} would be too large")]
    RecordTooLarge {
        /// The identity whose record it is.
        identity: String,
    },
    /// No reference record holds the reference.
    #[error("no reference record holds it")]
    ReferenceNotFound {
        /// The identity or digest looked up.
        reference: String,
    },
}

impl StoreError {
    /// Whether the error is about one store record that this Pandra cannot use, which a listing
    /// goes on without: a damaged one, one of an older form, one a newer Pandra wrote, or
    /// something else in its place.
    pub fn is_unusable_record(&self) -> bool {
        matches!(
            self,
            Self::InvalidRecord { .. }
                | Self::Damaged(_)
                | Self::NotRegular { .. }
                | Self::OlderForm(_)
                | Self::Newer { .. }
        )
    }
}

/// A damaged store record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamagedRecord {
    /// The record's file.
    pub path: PathBuf,
    /// What is wrong with it.
    pub reason: String,
    /// The kind of record, which says what deleting its file loses.
    pub kind: StoreRecord,
}

/// A kind of store record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreRecord {
    /// The local names' record.
    Names,
    /// A remote identity's record.
    Reference,
    /// An approval.
    Approval,
}

/// A store record of an older form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OlderRecord {
    /// The record's file.
    pub path: PathBuf,
    /// Why the record cannot be used.
    pub reason: String,
    /// What the record is for.
    pub kind: OlderKind,
}

/// What a store record of an older form is for, which names what removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OlderKind {
    /// The local names whose entries cannot be used, in name order.
    Names(Vec<LocalName>),
    /// A remote identity's record.
    Reference(Identity),
    /// An approval.
    Approval(ApprovalSubject),
}

/// The records of a kind, read one by one: those that read, and the error of each that cannot be
/// used.
#[derive(Debug)]
pub struct RecordScan<T> {
    /// The records that read.
    pub usable: Vec<T>,
    /// The error of each record that cannot be used, in the order of their files' paths.
    pub unusable: Vec<StoreError>,
}

impl From<FsError> for StoreError {
    fn from(error: FsError) -> Self {
        let path = error.path().to_path_buf();
        Self::Io {
            path,
            source: os_error(error),
        }
    }
}

/// The operating system's error that `error` reports.
fn os_error(error: FsError) -> io::Error {
    match error {
        FsError::Exists { .. } => io::ErrorKind::AlreadyExists.into(),
        FsError::Io { source, .. } => source,
    }
}

/// Wraps an operating system error on `path` in [`StoreError::Io`].
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> StoreError {
    let path = path.to_path_buf();
    move |source| StoreError::Io { path, source }
}

/// The entries of the directory `dir` whose names `parse` accepts; none when it is missing.
fn entries<T>(dir: &Path, parse: impl Fn(&str) -> Option<T>) -> io::Result<Vec<T>> {
    let listing = match fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in listing {
        if let Some(value) = entry?.file_name().to_str().and_then(&parse) {
            found.push(value);
        }
    }
    Ok(found)
}
