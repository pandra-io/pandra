//! The session, quest, and harness home locks, which are only ever tried, never waited for.
//!
//! A session's lock file is created exclusively before its record exists, so creation and locking
//! an existing record are separate paths. Locking an existing one never creates its file: a lock
//! file goes only when the record it guards was removed, so a missing file, like a missing record
//! under a held lock, means the session is gone. Removal deletes a lock file after the record it
//! guards, while holding the lock. The one exception is the forced removal of a session or quest
//! whose record cannot be used, whose directory may have been made by hand without a lock file:
//! its lock is created when missing.

use std::path::Path;

use pandra_fs::{FsError, HeldLock};
use pandra_protocol::{QuestId, SessionId};

use super::{SessionError, Sessions, from_fs, record_metadata, remove_file};

/// The permissions of a lock file, which has no content: the owner's only.
const LOCK_FILE_MODE: u32 = 0o600;

/// The lock of a session, held by the run that owns it; released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct SessionLock {
    id: SessionId,
    _lock: HeldLock,
}

impl SessionLock {
    /// The session it locks.
    pub fn id(&self) -> &SessionId {
        &self.id
    }
}

/// The lock of a quest, held by the process that carries it out; released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct QuestLock {
    id: QuestId,
    _lock: HeldLock,
}

impl QuestLock {
    /// The quest it locks.
    pub fn id(&self) -> &QuestId {
        &self.id
    }
}

/// The lock of a session's writable harness home; released when dropped.
#[derive(Debug)]
#[must_use = "the lock is released when it is dropped"]
pub struct HomeLock {
    id: SessionId,
    _lock: HeldLock,
}

impl HomeLock {
    /// The session whose home it locks.
    pub fn id(&self) -> &SessionId {
        &self.id
    }
}

/// The result of trying the lock of an existing session.
#[derive(Debug)]
#[must_use = "an acquired lock is released when it is dropped"]
pub enum LockAttempt<L> {
    /// The lock is held now, and the record exists.
    Acquired(L),
    /// Another holder has the lock.
    Busy,
    /// The session no longer exists; no lock is held.
    Gone,
}

impl<L> LockAttempt<L> {
    fn map<M>(self, f: impl FnOnce(L) -> M) -> LockAttempt<M> {
        match self {
            Self::Acquired(lock) => LockAttempt::Acquired(f(lock)),
            Self::Busy => LockAttempt::Busy,
            Self::Gone => LockAttempt::Gone,
        }
    }
}

impl Sessions {
    /// Creates and locks the lock file of a new session, before its record exists.
    ///
    /// # Errors
    ///
    /// [`SessionError::LockExists`] when the session's lock file exists, and
    /// [`SessionError::Io`] when it cannot be created or locked.
    pub fn lock_new_session(&self, id: &SessionId) -> Result<SessionLock, SessionError> {
        let lock = lock_new(&self.layout.session_lock(id))?;
        Ok(SessionLock {
            id: *id,
            _lock: lock,
        })
    }

    /// Tries the lock of the existing session `id` without waiting, and checks that its record
    /// still exists once the lock is held.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the lock file cannot be opened or locked, or the record's
    /// existence cannot be checked.
    pub fn try_lock_session(
        &self,
        id: &SessionId,
    ) -> Result<LockAttempt<SessionLock>, SessionError> {
        let attempt = try_lock_record(
            &self.layout.session_lock(id),
            &self.layout.session_record(id),
        )?;
        Ok(attempt.map(|lock| SessionLock {
            id: *id,
            _lock: lock,
        }))
    }

    /// Tries the lock of the session `id`, whose record cannot be used, without waiting: as
    /// [`try_lock_session`](Self::try_lock_session) does, except that a missing lock file is
    /// created, as a session directory made by hand has none, and the session is there while its
    /// directory's place holds an entry of any kind, a link or a file included.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the lock file cannot be opened or locked, or the entry cannot be
    /// inspected.
    pub fn lock_unusable_session(
        &self,
        id: &SessionId,
    ) -> Result<LockAttempt<SessionLock>, SessionError> {
        let attempt = lock_unusable(&self.layout.session_lock(id), &self.layout.session_dir(id))?;
        Ok(attempt.map(|lock| SessionLock {
            id: *id,
            _lock: lock,
        }))
    }

    /// Deletes the lock file of the session that `lock` locks, whose record is gone, and then
    /// releases the lock.
    pub(super) fn delete_session_lock(&self, lock: SessionLock) -> Result<(), SessionError> {
        let deleted = remove_file(&self.layout.session_lock(lock.id()));
        drop(lock);
        deleted
    }

    /// Creates and locks the lock file of a new quest, before its record exists.
    pub(super) fn lock_new_quest(&self, id: &QuestId) -> Result<QuestLock, SessionError> {
        let lock = lock_new(&self.layout.quest_lock(id))?;
        Ok(QuestLock {
            id: *id,
            _lock: lock,
        })
    }

    /// Tries the lock of the quest `id` without waiting, and checks that its record still exists
    /// once the lock is held: busy while the quest's owner carries it out.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the lock file cannot be opened or locked, or the record's
    /// existence cannot be checked.
    pub fn try_lock_quest(&self, id: &QuestId) -> Result<LockAttempt<QuestLock>, SessionError> {
        let attempt = try_lock_record(&self.layout.quest_lock(id), &self.layout.quest_record(id))?;
        Ok(attempt.map(|lock| QuestLock {
            id: *id,
            _lock: lock,
        }))
    }

    /// Tries the lock of the quest `id`, whose record cannot be used, without waiting, as
    /// [`lock_unusable_session`](Self::lock_unusable_session) tries a session's.
    ///
    /// # Errors
    ///
    /// As for [`lock_unusable_session`](Self::lock_unusable_session).
    pub fn lock_unusable_quest(
        &self,
        id: &QuestId,
    ) -> Result<LockAttempt<QuestLock>, SessionError> {
        let attempt = lock_unusable(&self.layout.quest_lock(id), &self.layout.quest_dir(id))?;
        Ok(attempt.map(|lock| QuestLock {
            id: *id,
            _lock: lock,
        }))
    }

    /// Deletes the lock file of the quest that `lock` locks, whose directory is gone, and then
    /// releases the lock.
    pub(super) fn delete_quest_lock(&self, lock: QuestLock) -> Result<(), SessionError> {
        let deleted = remove_file(&self.layout.quest_lock(lock.id()));
        drop(lock);
        deleted
    }

    /// Tries the lock of the harness home of the session `id` without waiting, creating its lock
    /// file when needed; `None` when another holder has it.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the lock file cannot be opened or locked.
    pub fn try_lock_home(&self, id: &SessionId) -> Result<Option<HomeLock>, SessionError> {
        let lock = pandra_fs::try_lock_file(&self.layout.home_lock(id)).map_err(from_fs)?;
        Ok(lock.map(|lock| HomeLock {
            id: *id,
            _lock: lock,
        }))
    }
}

/// Creates the lock file at `path`, failing when it exists, and locks it.
fn lock_new(path: &Path) -> Result<HeldLock, SessionError> {
    pandra_fs::create_new(path, b"", LOCK_FILE_MODE).map_err(|error| match error {
        FsError::Exists { path } => SessionError::LockExists { path },
        error @ FsError::Io { .. } => from_fs(error),
    })?;
    // IDs are 128 random bits, so only an attempt that guessed the new ID could hold the lock
    // already; the ID is then as good as taken.
    pandra_fs::try_lock_file(path)
        .map_err(from_fs)?
        .ok_or_else(|| SessionError::LockExists {
            path: path.to_path_buf(),
        })
}

/// Tries the existing lock file at `lock_path` and, once it is held, checks that the record at
/// `record_path` exists; whether the record is valid is for its next read to say.
fn try_lock_record(
    lock_path: &Path,
    record_path: &Path,
) -> Result<LockAttempt<HeldLock>, SessionError> {
    let lock = match pandra_fs::try_lock_existing(lock_path).map_err(from_fs)? {
        None => return Ok(LockAttempt::Gone),
        Some(None) => return Ok(LockAttempt::Busy),
        Some(Some(lock)) => lock,
    };
    Ok(match record_metadata(record_path)? {
        Some(_) => LockAttempt::Acquired(lock),
        None => LockAttempt::Gone,
    })
}

/// Tries the lock file at `lock_path`, creating it when it is missing, and, once it is held,
/// checks that `dir`'s place holds an entry of any kind; when it holds none, deletes the lock file
/// again, so the attempt leaves nothing behind.
fn lock_unusable(lock_path: &Path, dir: &Path) -> Result<LockAttempt<HeldLock>, SessionError> {
    let Some(lock) = pandra_fs::try_lock_file(lock_path).map_err(from_fs)? else {
        return Ok(LockAttempt::Busy);
    };
    if record_metadata(dir)?.is_some() {
        return Ok(LockAttempt::Acquired(lock));
    }
    let deleted = remove_file(lock_path);
    drop(lock);
    deleted.map(|()| LockAttempt::Gone)
}
