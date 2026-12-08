//! A session whose record is of an older form, taken by its ID alone: Pandra reads nothing of
//! such a record but its version and ID, so every location comes from the ID.

use pandra_fs::StoreLock;
use pandra_protocol::SessionId;

use super::{
    Listed, PendingDelete, SessionError, SessionLock, Sessions, from_fs, from_store,
    remove_unless_dir, take_out,
};
use crate::WorkspaceKind;

/// The prefix of the directory in `tmp/` a session's directory is moved to.
const SESSION_REMOVE_PREFIX: &str = "session-remove";

/// Which resources that a session's ID names are used by sessions whose records can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsersOfId {
    /// Another session's harness home is the one the full ID names.
    pub home: bool,
    /// Another session's generated workspace or worktree is the one the short ID names.
    pub workspace: bool,
}

impl Sessions {
    /// Which resources that `id` names readable sessions other than `id`'s use: its harness home,
    /// which the full ID names, and its generated workspace, which the short ID names. A record
    /// that cannot be read counts for nothing.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when the records cannot be listed.
    pub fn users_of_id(&self, id: &SessionId) -> Result<UsersOfId, SessionError> {
        let mut users = UsersOfId {
            home: false,
            workspace: false,
        };
        for listed in self.list()? {
            let Listed::Record(record) = listed else {
                continue;
            };
            if record.id == *id {
                continue;
            }
            users.home |= record.home_id() == id;
            users.workspace |= !matches!(record.workspace.kind, WorkspaceKind::External)
                && record.workspace_owner().short() == id.short();
        }
        Ok(users)
    }

    /// Moves the directory of the session that `lock` locks into `tmp/`, then deletes its lock
    /// file, best effort, and returns what deletes the directory; `None` when it is already gone,
    /// or when a link or a file stood in its place, which is deleted itself, never what a link
    /// points to.
    ///
    /// Once the directory is gone the session is removed, so a lock file that cannot be deleted
    /// is left, as [`finish_removal`](Self::finish_removal) leaves it.
    ///
    /// # Errors
    ///
    /// [`SessionError::Io`] when `sessions/` is a link or a file, or the directory cannot be
    /// moved or the entry in its place deleted.
    pub fn take_unreadable(
        &self,
        _store_lock: &StoreLock<'_>,
        lock: SessionLock,
    ) -> Result<Option<PendingDelete>, SessionError> {
        pandra_fs::check_own_dir(self.layout.data(), &self.layout.sessions()).map_err(from_fs)?;
        let dir = self.layout.session_dir(lock.id());
        let taken = if remove_unless_dir(&dir)? {
            None
        } else {
            take_out(&dir, &self.layout.tmp(), SESSION_REMOVE_PREFIX).map_err(from_store)?
        };
        // Best effort: a lock file left behind is harmless, since whoever locks it finds no record
        // and takes the session for gone.
        let _ = self.delete_session_lock(lock);
        Ok(taken)
    }
}
