//! Sessions and runs as records under the data directory.
//!
//! An agent runs as the user and can write these files, so every record read is checked: its
//! size before it is read, its version, its fields, the ID inside against the file's name, and
//! the rule that holds for its workspace path. A record that fails is reported, never trusted,
//! and never rewritten. Locations that destructive steps use come from validated IDs
//! ([`generated_workspace_dir`], [`home_dir`]), never from paths a record holds. A session record
//! is written only by the holder of its lock ([`SessionLock`]), a run record only by its run. A
//! session record is created under the store-wide lock, so that its name and its reference to a
//! package are taken while nothing else checks them ([`Sessions::create_session`], [`SessionPackageUsers`](users::SessionPackageUsers)).

pub(crate) mod locks;
pub(crate) mod quests;
pub(crate) mod record;
pub(crate) mod run_files;
pub(crate) mod run_record;
pub(crate) mod sockets;
pub(crate) mod unreadable;
pub(crate) mod users;
pub(crate) mod workspace;

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, Metadata};
use std::io::{self, Read as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use pandra_fs::{Dirs, FsError, OpenMode, Opened, StoreLock};
use pandra_package::Untrusted;
use pandra_protocol::{RunId, SessionId, SessionName};
use serde::de::DeserializeOwned;
use serde_json::Value;
use thiserror::Error;

pub(crate) use locks::{LockAttempt, QuestLock, SessionLock};
use record::WorkspaceKind;
pub(crate) use record::{SessionRecord, WorkspaceOwner, WorkspaceRecord, identity_form};
pub(crate) use run_record::RunRecord;
pub(crate) use workspace::{PendingDelete, take_out};

use crate::layout::{DIR_MODE, Layout};
use crate::record::{
    MAX_RECORD_BYTES, read_record_from, read_regular_object, read_regular_record, write_record,
    write_record_ordered,
};
use crate::store::sync_dir;
use crate::{PackageUsers, PendingRemoval, Release, Store, StoreError};

/// What is wrong with a record.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RecordProblem {
    /// It is larger than the most Pandra reads of a file of its kind.
    #[error("it is larger than {limit} bytes")]
    TooLarge {
        /// The most Pandra reads of a file of its kind.
        limit: u64,
    },
    /// It is not a regular file holding a JSON record of its kind; the reason can quote the file.
    #[error("{}", Untrusted(.0))]
    NotJson(String),
    /// It is a JSON record with its own ID, but another of its fields cannot be used: it is
    /// missing, or has another type or an old value; the reason can quote the file.
    #[error("{}", Untrusted(.0))]
    Fields(String),
    /// A newer Pandra wrote it.
    #[error("it was written by a newer version of pandra (record version {version})")]
    Newer {
        /// The version it has.
        version: u64,
    },
    /// The ID inside differs from the one its path names.
    #[error("its ID differs from the one its path names")]
    Mismatch,
    /// Its workspace path breaks the rule for its kind; the text names the rule in Pandra's
    /// words, never with the record's values.
    #[error("it is inconsistent: {0}")]
    Inconsistent(String),
}

impl RecordProblem {
    /// Whether the record is of an older form: JSON, with a version no newer than this Pandra's
    /// and the ID of its own session, but with a field that cannot be used or breaks a rule of
    /// the record. A prune removes only such a record.
    pub fn is_older_form(&self) -> bool {
        matches!(self, Self::Fields(_) | Self::Inconsistent(_))
    }

    /// Whether a forced removal may act on the record: every record but one that a newer Pandra
    /// wrote, which that Pandra may still use.
    pub fn is_removable(&self) -> bool {
        !matches!(self, Self::Newer { .. })
    }
}

/// A session or run operation failed.
#[derive(Debug, Error)]
pub enum SessionError {
    /// Reading or writing the data directory failed.
    #[error("cannot use the session records")]
    Io {
        /// The path the operation was on.
        path: PathBuf,
        /// The operating system's error.
        #[source]
        source: io::Error,
    },
    /// A record is invalid; it is left as it is.
    #[error("a record is invalid: {problem}")]
    Invalid {
        /// The record's file.
        path: PathBuf,
        /// What is wrong with it.
        problem: RecordProblem,
    },
    /// The lock file of a new session exists, so its ID is taken.
    #[error("the lock file of a new session exists")]
    LockExists {
        /// The lock file.
        path: PathBuf,
    },
    /// A record was to be written under the lock of another session.
    #[error("the lock held is not the lock of the record to write")]
    WrongLock,
    /// Another session has the name.
    #[error("the session name {name} is taken by session {session}")]
    NameTaken {
        /// The name.
        name: SessionName,
        /// The session that has it.
        session: SessionId,
    },
    /// The store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A resource sessions may share: each is named by the ID of the session or quest that owns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// The harness home, owned by [`SessionRecord::home_id`].
    Home,
    /// The generated workspace or worktree, owned by [`SessionRecord::workspace_owner`].
    Workspace,
}

impl Resource {
    /// The short ID of the owner of this resource of `record`, which is all sharing compares.
    fn owner(self, record: &SessionRecord) -> String {
        match self {
            Self::Home => record.home_id().short(),
            Self::Workspace => record.workspace_owner().short(),
        }
    }
}

/// Whether another session may still use a resource of the session being checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MayShare {
    /// No other record names them, and every record could be read.
    Nobody,
    /// Another session shares them.
    Sessions,
    /// No readable record shares them, but these record files cannot be read.
    Unreadable(Vec<PathBuf>),
}

impl MayShare {
    /// Whether another record of `listed` than those of `record` and of the sessions `gone`
    /// shares `resource` with `record`, or may, as a record that cannot be read may.
    fn from_listing(
        listed: &[Listed],
        record: &SessionRecord,
        resource: Resource,
        gone: &BTreeSet<SessionId>,
    ) -> Self {
        let owner = resource.owner(record);
        let mut unreadable = Vec::new();
        for entry in listed {
            match entry {
                Listed::Record(other)
                    if other.id != record.id
                        && !gone.contains(&other.id)
                        && resource.owner(other) == owner =>
                {
                    return Self::Sessions;
                }
                Listed::Invalid { id, path, .. } if !gone.contains(id) => {
                    unreadable.push(path.clone());
                }
                Listed::Record(_) | Listed::Invalid { .. } => {}
            }
        }
        if unreadable.is_empty() {
            Self::Nobody
        } else {
            Self::Unreadable(unreadable)
        }
    }
}

/// A session record found by [`Sessions::list`].
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "nearly every entry is a record, so boxing it would only add an allocation per session"
)]
pub enum Listed {
    /// A valid record.
    Record(SessionRecord),
    /// A record that cannot be used.
    Invalid {
        /// The session whose directory holds it.
        id: SessionId,
        /// Its file.
        path: PathBuf,
        /// What is wrong with it.
        problem: RecordProblem,
    },
}

/// The session records [`Sessions::scan`] reads: the IDs of `sessions/`, read and sorted when it
/// starts, and one record read per item, a missing one skipped and an invalid one listed with
/// its problem.
#[derive(Debug)]
pub struct SessionScan<'a> {
    sessions: &'a Sessions,
    ids: std::vec::IntoIter<SessionId>,
}

impl Iterator for SessionScan<'_> {
    type Item = Result<Listed, SessionError>;

    fn next(&mut self) -> Option<Self::Item> {
        for id in self.ids.by_ref() {
            match self.sessions.read(&id) {
                Ok(Some(record)) => return Some(Ok(Listed::Record(record))),
                Ok(None) => {}
                Err(SessionError::Invalid { path, problem }) => {
                    return Some(Ok(Listed::Invalid { id, path, problem }));
                }
                Err(error) => return Some(Err(error)),
            }
        }
        None
    }
}

/// What [`Sessions::finish_removal`] leaves to its caller once the session's record is deleted.
#[derive(Debug)]
#[must_use = "a released package's files stay in tmp/ until its removal is finished"]
pub struct FinishedRemoval {
    /// The release of the session's package: what deletes its files after the store-wide lock is
    /// released, when it was deleted; or why it could not be released, in which case it stays in
    /// the store.
    pub release: Result<Option<PendingRemoval>, StoreError>,
}

/// The session and run records under one data directory.
#[derive(Debug)]
pub struct Sessions {
    layout: Layout,
    workspaces: PathBuf,
    /// The data directory with every link resolved, which canonical paths inside it start with.
    canonical_data: PathBuf,
}

/// The generated workspace of `owner`, a session or a quest: `<data>/workspaces/<short ID>`.
pub fn generated_workspace_dir(data_dir: &Path, owner: &WorkspaceOwner) -> PathBuf {
    Layout::new(data_dir).generated_workspace(owner)
}

/// The harness home of the session `id`: `<data>/environments/homes/<ID>`.
pub fn home_dir(data_dir: &Path, id: &SessionId) -> PathBuf {
    Layout::new(data_dir).home(id)
}

/// The private directory of the launch of the run `id`: `<data>/tmp/launch-<ID>`. Nothing may be
/// there before the launch creates it, and the run removes it when it ends.
pub fn launch_dir(data_dir: &Path, id: &RunId) -> PathBuf {
    Layout::new(data_dir).launch(id)
}

impl Sessions {
    /// Opens the records in the data directory of `dirs`, creating the directories sessions use
    /// with mode 0700 when they are missing.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when a directory cannot be created or the data directory resolved.
    pub fn open(dirs: &Dirs) -> Result<Sessions, SessionError> {
        let layout = Layout::new(dirs.data_dir());
        for dir in [
            layout.sessions(),
            layout.sockets(),
            layout.workspaces(),
            layout.locks(),
            layout.tmp(),
        ] {
            pandra_fs::create_private_dirs(&dir).map_err(io_error(&dir))?;
        }
        Self::at(layout)
    }

    /// The records in the data directory of `dirs` for reading only, as [`Sessions::open`] gives
    /// them but without creating anything; the data directory must exist.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the data directory cannot be resolved.
    pub fn read_only(dirs: &Dirs) -> Result<Sessions, SessionError> {
        Self::at(Layout::new(dirs.data_dir()))
    }

    /// The records in the data directory of `layout`, which must exist; nothing is created, so
    /// missing directories read as empty.
    fn at(layout: Layout) -> Result<Sessions, SessionError> {
        let canonical_data = fs::canonicalize(layout.data()).map_err(io_error(layout.data()))?;
        Ok(Self {
            workspaces: layout.workspaces(),
            layout,
            canonical_data,
        })
    }

    /// The data directory.
    pub fn data_dir(&self) -> &Path {
        self.layout.data()
    }

    /// The directory of the generated workspaces.
    pub fn workspaces_dir(&self) -> &Path {
        &self.workspaces
    }

    /// Reads the record of the session `id`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] for a record that cannot be used, and [`SessionError::Io`] when
    /// reading fails.
    pub fn read(&self, id: &SessionId) -> Result<Option<SessionRecord>, SessionError> {
        let path = self.layout.session_record(id);
        self.check_session_dir(id)?;
        read_own(path, id, |record: &SessionRecord| record.broken_rule(self))
    }

    /// Refuses `sessions/` when it, or a directory above it under the data directory, is a link or
    /// a file, or cannot be inspected: that is the store's problem, never one session's record's,
    /// so no removal by a session's ID alone acts beneath it.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when one of them is not a real directory or cannot be inspected.
    pub fn check_sessions_dir(&self) -> Result<(), SessionError> {
        pandra_fs::check_own_dir(self.layout.data(), &self.layout.sessions()).map_err(from_fs)?;
        Ok(())
    }

    /// Refuses the session `id` when its directory, or `sessions/` above it, is a link or a file:
    /// a removal would otherwise rewrite and delete the record wherever the link points.
    /// Removals check again right before they write or delete, since a check expires.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] when the session's directory is not a real directory, a problem
    /// of its record, and [`SessionError::Io`] when `sessions/` or a directory above it is not
    /// one or cannot be inspected, a problem of the store as [`Sessions::check_sessions_dir`]
    /// gives it.
    pub fn check_session_dir(&self, id: &SessionId) -> Result<(), SessionError> {
        self.check_sessions_dir()?;
        let dir = self.layout.session_dir(id);
        match pandra_fs::check_own_dir(self.layout.data(), &dir) {
            Ok(_) => Ok(()),
            Err(_) => Err(SessionError::Invalid {
                path: self.layout.session_record(id),
                problem: RecordProblem::NotJson(
                    "its session directory is not a directory".to_owned(),
                ),
            }),
        }
    }

    /// The other sessions that use `resource` of the session of `record`: those whose ID for it
    /// ([`home_id`](SessionRecord::home_id) or [`workspace_owner`](SessionRecord::workspace_owner)) has
    /// the same short ID, which names the generated workspace and the worktree's branch, so a
    /// record whose ID only shares another's prefix never takes that one's resource. The harness
    /// home is named by the full ID: a caller that needs exactly the sessions in one home keeps
    /// those whose `home_id` is the same. A record that cannot be read is not one: such a session
    /// can be neither resumed nor shown with its resources.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn sharing(
        &self,
        record: &SessionRecord,
        resource: Resource,
    ) -> Result<Vec<SessionRecord>, SessionError> {
        let owner = resource.owner(record);
        Ok(self
            .list()?
            .into_iter()
            .filter_map(|listed| match listed {
                Listed::Record(other)
                    if other.id != record.id && resource.owner(&other) == owner =>
                {
                    Some(other)
                }
                Listed::Record(_) | Listed::Invalid { .. } => None,
            })
            .collect())
    }

    /// Whether `resource` of `record` may still be another session's, for a caller about to
    /// delete it: a session shares it, or a record cannot be read and so may (an invalid record
    /// grants nothing, here not the right to delete what it may use).
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn may_share(
        &self,
        record: &SessionRecord,
        resource: Resource,
    ) -> Result<MayShare, SessionError> {
        self.may_share_once_gone(record, resource, &BTreeSet::new())
    }

    /// Whether `resource` of `record` may still be another session's, as [`Self::may_share`]
    /// says, once the sessions `gone` are removed too, for a caller that plans their removals.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn may_share_once_gone(
        &self,
        record: &SessionRecord,
        resource: Resource,
        gone: &BTreeSet<SessionId>,
    ) -> Result<MayShare, SessionError> {
        Ok(MayShare::from_listing(
            &self.list()?,
            record,
            resource,
            gone,
        ))
    }

    /// Checks the workspace and harness home, in that order, before removing them.
    /// Both decisions use one listing read while the caller holds the store-wide lock.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn workspace_and_home_sharing(
        &self,
        _lock: &StoreLock<'_>,
        record: &SessionRecord,
    ) -> Result<(MayShare, MayShare), SessionError> {
        let listed = self.list()?;
        Ok((
            MayShare::from_listing(&listed, record, Resource::Workspace, &BTreeSet::new()),
            MayShare::from_listing(&listed, record, Resource::Home, &BTreeSet::new()),
        ))
    }

    /// Reads every session record, in ID order; invalid ones are listed with their problem.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed or one cannot be read.
    pub fn list(&self) -> Result<Vec<Listed>, SessionError> {
        self.scan()?.collect()
    }

    /// Reads the session records one at a time, in ID order, as [`Sessions::list`] reads them,
    /// holding only their IDs between reads.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn scan(&self) -> Result<SessionScan<'_>, SessionError> {
        Ok(SessionScan {
            sessions: self,
            ids: sorted_ids::<SessionId>(&self.layout.sessions())?.into_iter(),
        })
    }

    /// Reads the record of the run `id`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`SessionError::Invalid`] for a record that cannot be used, and [`SessionError::Io`] when
    /// reading fails.
    pub fn read_run(&self, id: &RunId) -> Result<Option<RunRecord>, SessionError> {
        read_valid(
            self.layout.run_record(id),
            |record: &RunRecord| record.id == *id,
            RunRecord::broken_rule,
        )
    }

    /// Reads the record of the run `id` as [`Sessions::read_run`] does, opened once and read up to
    /// the size it had when it was opened, which is charged to `budget` before the read, so a file
    /// that grows meanwhile is neither read nor uncharged. `None` when there is none.
    ///
    /// # Errors
    ///
    /// As for [`Sessions::read_run`], and [`SessionError::Invalid`] with
    /// [`RecordProblem::TooLarge`] naming what `budget` has left, having read and charged
    /// nothing, when the record is larger than that.
    pub fn read_run_within(
        &self,
        id: &RunId,
        budget: &mut u64,
    ) -> Result<Option<RunRecord>, SessionError> {
        let path = self.layout.run_record(id);
        let file = match pandra_fs::open_regular(&path, OpenMode::Read).map_err(from_fs)? {
            Opened::File(file) => file,
            Opened::Missing => return Ok(None),
            Opened::NotRegular => return Err(run_files::not_regular(&path)),
        };
        let size = file.metadata().map_err(io_error(&path))?.len();
        let limit = MAX_RECORD_BYTES.min(*budget);
        if size > limit {
            return Err(SessionError::Invalid {
                path,
                problem: RecordProblem::TooLarge { limit },
            });
        }
        *budget -= size;
        let record: RunRecord = read_record_from(&path, file.take(size)).map_err(from_store)?;
        checked_record(
            path,
            record,
            |record: &RunRecord| record.id == *id,
            RunRecord::broken_rule,
        )
    }

    /// Checks that no session has the name `name`, under the store-wide lock so that no session
    /// takes it meanwhile.
    ///
    /// A record that cannot be read is not counted: no selector finds a session by its name.
    ///
    /// # Errors
    ///
    /// [`SessionError::NameTaken`] when a session has the name, and [`SessionError::Io`] when the
    /// records cannot be listed.
    pub fn check_name(
        &self,
        _store_lock: &StoreLock<'_>,
        name: &SessionName,
    ) -> Result<(), SessionError> {
        let taken = self.list()?.into_iter().find_map(|listed| match listed {
            Listed::Record(record) if record.name.as_ref() == Some(name) => Some(record.id),
            _ => None,
        });
        match taken {
            Some(session) => Err(SessionError::NameTaken {
                name: name.clone(),
                session,
            }),
            None => Ok(()),
        }
    }

    /// Writes the record of a new session, whose lock `session_lock` must be, under the
    /// store-wide lock, after checking its name again: the package and the name it records are
    /// then taken where package releases and other creations look for them.
    ///
    /// # Errors
    ///
    /// [`SessionError::WrongLock`] when `session_lock` is another session's, the errors of
    /// [`Sessions::check_name`], and [`SessionError::Io`] when the session exists or writing
    /// fails; none of them writes anything.
    pub fn create_session(
        &self,
        store_lock: &StoreLock<'_>,
        session_lock: &SessionLock,
        record: &SessionRecord,
    ) -> Result<(), SessionError> {
        self.create(store_lock, session_lock, record, None)
    }

    /// [`create_session`](Self::create_session) for a session that preloads skills: `preload`,
    /// their text, is kept beside the record, written before it, so the record never names a
    /// text that is missing.
    ///
    /// # Errors
    ///
    /// Those of [`create_session`](Self::create_session). After a failed write, what was written
    /// is removed as far as removal succeeds, and the text never goes before the record.
    pub fn create_session_preloading(
        &self,
        store_lock: &StoreLock<'_>,
        session_lock: &SessionLock,
        record: &SessionRecord,
        preload: &str,
    ) -> Result<(), SessionError> {
        self.create(store_lock, session_lock, record, Some(preload))
    }

    fn create(
        &self,
        store_lock: &StoreLock<'_>,
        session_lock: &SessionLock,
        record: &SessionRecord,
        preload: Option<&str>,
    ) -> Result<(), SessionError> {
        if *session_lock.id() != record.id {
            return Err(SessionError::WrongLock);
        }
        if let Some(name) = &record.name {
            self.check_name(store_lock, name)?;
        }
        self.insert(record, preload)
    }

    /// Writes `preload` and then the record of a new session, failing when the session exists.
    /// An interruption leaves at most a directory without a record, which is no session to any
    /// reader. A failed write removes what it wrote as far as it can, the record first, and keeps
    /// the text while the record's removal is not synced.
    fn insert(&self, record: &SessionRecord, preload: Option<&str>) -> Result<(), SessionError> {
        // A new directory cannot hold a record yet, so creating it is the check that the session
        // is new.
        let dir = self.layout.session_dir(&record.id);
        DirBuilder::new()
            .mode(DIR_MODE)
            .create(&dir)
            .map_err(io_error(&dir))?;
        let preload_path = self.layout.session_preload(&record.id);
        let record_path = self.layout.session_record(&record.id);
        let written = preload
            .map_or(Ok(()), |text| {
                pandra_fs::create_new(&preload_path, text.as_bytes(), run_files::FILE_MODE)
                    .map_err(from_fs)
            })
            .and_then(|()| write_record(&record_path, record).map_err(from_store));
        if written.is_err() {
            // Best effort: the write error is the one to report. The record can be in place when
            // only the directory's sync failed, so it goes first, and the text it names stays
            // unless the record's removal is durable: a crash cannot bring the record back alone.
            let record_gone = match fs::remove_file(&record_path) {
                Ok(()) => sync_dir(&dir).is_ok(),
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            };
            if record_gone {
                if preload.is_some() {
                    let _ = fs::remove_file(&preload_path);
                }
                let _ = fs::remove_dir(&dir);
            }
        }
        written
    }

    /// Replaces the record of an existing session, whose lock `lock` must be, durable once it
    /// returns: for a write outside a live run, such as a removal's intent.
    ///
    /// # Errors
    ///
    /// [`SessionError::WrongLock`] when `lock` is another session's, and [`SessionError::Io`]
    /// when writing fails.
    pub fn update(&self, lock: &SessionLock, record: &SessionRecord) -> Result<(), SessionError> {
        if *lock.id() != record.id {
            return Err(SessionError::WrongLock);
        }
        write_record(&self.layout.session_record(&record.id), record).map_err(from_store)
    }

    /// Replaces the record of an existing session as [`Sessions::update`] does, but ordered after
    /// the writes before it rather than durable at once: for a live run's writes, which the run
    /// makes durable with [`Sessions::flush`].
    ///
    /// # Errors
    ///
    /// As [`Sessions::update`].
    pub fn update_ordered(
        &self,
        lock: &SessionLock,
        record: &SessionRecord,
    ) -> Result<(), SessionError> {
        if *lock.id() != record.id {
            return Err(SessionError::WrongLock);
        }
        write_record_ordered(&self.layout.session_record(&record.id), record).map_err(from_store)
    }

    /// Makes durable every record written before it on the device of the data directory, the
    /// ordered ones of a live run included ([`pandra_fs::flush_device`]).
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the flush fails.
    pub fn flush(&self) -> Result<(), SessionError> {
        pandra_fs::flush_device(self.data_dir()).map_err(from_fs)
    }

    /// Deletes the record of the session `id`, then its directory; a missing one is deleted.
    fn delete_session(&self, id: &SessionId) -> Result<(), SessionError> {
        remove_file(&self.layout.session_record(id))?;
        // Best effort: the session is gone with its record, and a directory without one is no
        // session to any reader.
        let _ = pandra_fs::remove_tree(&self.layout.session_dir(id));
        Ok(())
    }

    /// Writes the record of a run, which only the live run that owns it does, ordered after the
    /// writes before it: on the device of the data directory, it is durable once a later
    /// [`Sessions::flush`] returns.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when writing fails.
    pub fn write_run(&self, record: &RunRecord) -> Result<(), SessionError> {
        write_record_ordered(&self.layout.run_record(&record.id), record).map_err(from_store)
    }

    /// Deletes the record of the run `id`; a missing one is deleted.
    fn delete_run(&self, id: &RunId) -> Result<(), SessionError> {
        remove_file(&self.layout.run_record(id))
    }

    /// Ends the removal of the session that `session` locks, under the store-wide lock, once its
    /// workspace was taken: deletes the records of its runs that no other session names, then
    /// its record, then releases its package, and deletes the session's lock file last, while it
    /// is still held, so a process that tries the lock afterwards finds the session gone.
    ///
    /// `record` is the record read under `session` ([`Sessions::read`]). Only its
    /// package digest and run IDs are used, and neither is taken on trust: the package is deleted
    /// only when no identity and no remaining session refers to it (`users`), and a run's record
    /// only when no other session names it. No run record is deleted while another session record
    /// that could name it cannot be read.
    ///
    /// Once the record is deleted the session is removed, so a package that cannot be released
    /// then is reported in [`FinishedRemoval::release`] rather than as an error: it stays in the
    /// store for a later release.
    ///
    /// # Errors
    ///
    /// [`SessionError::WrongLock`] when `session` is another session's lock, and
    /// [`SessionError::Io`] when the records cannot be listed or a run's record or the session's
    /// record cannot be deleted. Every error leaves the session's record in place,
    /// so a later removal finishes the work.
    pub fn finish_removal(
        &self,
        lock: &StoreLock<'_>,
        session: SessionLock,
        record: &SessionRecord,
        store: &Store,
        users: &dyn PackageUsers,
    ) -> Result<FinishedRemoval, SessionError> {
        if *session.id() != record.id {
            return Err(SessionError::WrongLock);
        }
        let runs: BTreeSet<RunId> = record.runs.iter().map(|run| run.run_id).collect();
        self.delete_unnamed_runs(&record.id, &runs)?;
        self.delete_session(&record.id)?;
        let release = store
            .release_package(lock, &record.agent.package_digest, users)
            .and_then(|(release, pending)| match release {
                Release::KeptForUnusableRecord(record) => {
                    Err(StoreError::SessionsUnreadable(record))
                }
                _ => Ok(pending),
            });
        // Best effort: a lock file left behind is harmless, since whoever locks it finds no record
        // and takes the session for gone.
        let _ = self.delete_session_lock(session);
        Ok(FinishedRemoval { release })
    }

    /// Deletes the records of the runs in `runs` that no session record other than the one of
    /// `session` names.
    fn delete_unnamed_runs(
        &self,
        session: &SessionId,
        runs: &BTreeSet<RunId>,
    ) -> Result<(), SessionError> {
        let mut named = BTreeSet::new();
        for listed in self.list()? {
            match listed {
                Listed::Record(record) if record.id == *session => {}
                Listed::Record(record) => named.extend(record.runs.iter().map(|run| run.run_id)),
                // It could name any of the runs, so every run record is kept.
                Listed::Invalid { .. } => return Ok(()),
            }
        }
        for id in runs.difference(&named) {
            self.delete_run(id)?;
        }
        Ok(())
    }

    /// The rule the path of `workspace`, owned by `owner`, breaks, or `None`: removal and the
    /// picker use the path, so one that is not what its kind allows is not trusted.
    pub(super) fn broken_workspace_rule(
        &self,
        workspace: &WorkspaceRecord,
        owner: &WorkspaceOwner,
    ) -> Option<&'static str> {
        let path = Path::new(&workspace.path);
        match workspace.kind {
            WorkspaceKind::Generated | WorkspaceKind::Worktree(_) => (path
                != self.layout.generated_workspace(owner))
            .then_some("a generated workspace is not its owner's own directory"),
            WorkspaceKind::External => (!path.is_absolute() || self.is_inside_data_dir(path))
                .then_some(
                    "an external workspace is not an absolute path outside the data directory",
                ),
        }
    }

    /// Whether `path` is in the data directory, by its path as given or as resolved.
    fn is_inside_data_dir(&self, path: &Path) -> bool {
        path.starts_with(self.layout.data()) || path.starts_with(&self.canonical_data)
    }
}

/// The IDs that name entries of the directory `dir`, sorted; none when it is missing.
///
/// Only entries named by an ID hold records; anything else in the directory is not one.
fn sorted_ids<I: FromStr + Ord>(dir: &Path) -> Result<Vec<I>, SessionError> {
    let mut ids = crate::entries(dir, |name| name.parse().ok()).map_err(io_error(dir))?;
    ids.sort_unstable();
    Ok(ids)
}

/// Reads the record at `path`, the record of `id`, as a `T` and checks it with `broken_rule`, or
/// `None` when there is none. The ID is read first, so that a record whose other fields cannot be
/// used is of `id`'s older form ([`RecordProblem::Fields`]) only when it is `id`'s own: a missing
/// or another ID is [`RecordProblem::Mismatch`].
fn read_own<T: DeserializeOwned, I: DeserializeOwned + PartialEq>(
    path: PathBuf,
    id: &I,
    broken_rule: impl FnOnce(&T) -> Option<&'static str>,
) -> Result<Option<T>, SessionError> {
    let Some(fields) = read_checked(&path, read_regular_object)? else {
        return Ok(None);
    };
    let own = fields
        .get("id")
        .and_then(|value| I::deserialize(value).ok())
        .is_some_and(|found| found == *id);
    let problem = if own {
        match T::deserialize(Value::Object(fields)) {
            Ok(record) => match broken_rule(&record) {
                Some(rule) => inconsistent(rule),
                None => return Ok(Some(record)),
            },
            Err(error) => RecordProblem::Fields(error.to_string()),
        }
    } else {
        RecordProblem::Mismatch
    };
    Err(SessionError::Invalid { path, problem })
}

/// Reads the record at `path` as a `T` and checks it, or `None` when there is none: a record that
/// is not the one `is_named` looks for, or that breaks the rule `broken_rule` finds, is
/// [`SessionError::Invalid`].
fn read_valid<T: DeserializeOwned>(
    path: PathBuf,
    is_named: impl FnOnce(&T) -> bool,
    broken_rule: impl FnOnce(&T) -> Option<&'static str>,
) -> Result<Option<T>, SessionError> {
    let Some(record) = read_checked(&path, read_regular_record::<T>)? else {
        return Ok(None);
    };
    checked_record(path, record, is_named, broken_rule)
}

/// `record`, read from `path`, when it is the one `is_named` looks for and breaks no rule that
/// `broken_rule` finds; [`SessionError::Invalid`] otherwise.
fn checked_record<T>(
    path: PathBuf,
    record: T,
    is_named: impl FnOnce(&T) -> bool,
    broken_rule: impl FnOnce(&T) -> Option<&'static str>,
) -> Result<Option<T>, SessionError> {
    let problem = if is_named(&record) {
        broken_rule(&record).map(inconsistent)
    } else {
        Some(RecordProblem::Mismatch)
    };
    match problem {
        Some(problem) => Err(SessionError::Invalid { path, problem }),
        None => Ok(Some(record)),
    }
}

/// Reads the record at `path` with `read`, one of the readers of [`crate::record`], or `None`
/// when there is none.
///
/// The file's type and length are checked before it is opened, so a planted link, FIFO,
/// directory, or oversized file is reported instead of read; `read` then opens it without
/// following a link or waiting on a FIFO, so one swapped in after the check is refused too.
fn read_checked<R>(
    path: &Path,
    read: impl FnOnce(&Path) -> Result<Option<R>, StoreError>,
) -> Result<Option<R>, SessionError> {
    let invalid = |problem| SessionError::Invalid {
        path: path.to_path_buf(),
        problem,
    };
    let Some(metadata) = record_metadata(path)? else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Err(invalid(RecordProblem::NotJson(
            "it is not a regular file".to_owned(),
        )));
    }
    if metadata.len() > MAX_RECORD_BYTES {
        return Err(invalid(RecordProblem::TooLarge {
            limit: MAX_RECORD_BYTES,
        }));
    }
    read(path).map_err(from_store)
}

/// The metadata of the record at `path` itself, or `None` when there is none.
///
/// A link in the record's place is not followed: Pandra never writes one, and a dangling link
/// read through would look like a missing record, so a scan that must fail closed on unreadable
/// records would skip it.
fn record_metadata(path: &Path) -> Result<Option<Metadata>, SessionError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(io_error(path)(error)),
    }
}

/// Deletes the entry at `path` when it is a link or a file rather than a directory, never what a
/// link points to; `true` when it did, `false` for a directory or no entry.
fn remove_unless_dir(path: &Path) -> Result<bool, SessionError> {
    match record_metadata(path)? {
        Some(metadata) if !metadata.is_dir() => remove_file(path).map(|()| true),
        _ => Ok(false),
    }
}

/// The problem of a record that breaks `rule`.
fn inconsistent(rule: &str) -> RecordProblem {
    RecordProblem::Inconsistent(rule.to_owned())
}

/// Removes the file at `path`; a missing one is removed.
fn remove_file(path: &Path) -> Result<(), SessionError> {
    pandra_fs::remove_file_if_present(path).map_err(io_error(path))?;
    Ok(())
}

/// The session error for a failure of the record functions shared with the store.
fn from_store(error: StoreError) -> SessionError {
    match error {
        StoreError::Io { path, source } => SessionError::Io { path, source },
        StoreError::Newer { record, version } => SessionError::Invalid {
            path: record,
            problem: RecordProblem::Newer { version },
        },
        StoreError::InvalidRecord { record, reason } => SessionError::Invalid {
            path: record,
            problem: RecordProblem::NotJson(reason),
        },
        // Swapped in after the record's own check, it is still the session's damaged record.
        StoreError::NotRegular { record, .. } => SessionError::Invalid {
            path: record,
            problem: RecordProblem::NotJson("it is not a regular file".to_owned()),
        },
        other => SessionError::Store(other),
    }
}

/// The session error for a failure of a file operation.
fn from_fs(error: FsError) -> SessionError {
    from_store(error.into())
}

/// Wraps an operating system error on `path` in [`SessionError::Io`].
fn io_error(path: &Path) -> impl FnOnce(io::Error) -> SessionError {
    let path = path.to_path_buf();
    move |source| SessionError::Io { path, source }
}
