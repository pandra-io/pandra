//! What a new session is made of, decided before the run creates it.

use std::path::PathBuf;

use pandra_fs::StoreLock;
use pandra_protocol::{
    HarnessKind, InstructionsMode, QuestId, RecordedInstructions, RecordedPreload, SessionId,
    SessionName,
};
use pandra_state::{
    AgentRef, EnvironmentRef, Lineage, SessionError, SessionLock, SessionRecord, SessionVm,
    Sessions, Staged, WorktreeRecord,
};

/// A session to create, decided before creation starts.
#[derive(Debug)]
pub struct NewSession {
    /// Its ID, allocated with [`allocate_session_id`](super::allocate_session_id).
    pub id: SessionId,
    /// The name the user gave it, unique among sessions.
    pub name: Option<SessionName>,
    /// The agent it runs. For [`SessionPackage::Publish`], `package_digest` is the staged
    /// package's digest.
    pub agent: AgentRef,
    /// The target selected at creation, which a resume reads again.
    pub target: Option<String>,
    /// The harness it runs on.
    pub harness: HarnessKind,
    /// Where its agent works; unused when [`shares_with`](Self::shares_with) names a session,
    /// whose workspace it works in.
    pub workspace: PlannedWorkspace,
    /// How its package gets into the store.
    pub package: SessionPackage,
    /// The session it continues or was forked from.
    pub lineage: Option<Lineage>,
    /// The mode to record: `Some(Replace)`, or `None` for `append`.
    pub instructions_mode: Option<InstructionsMode>,
    /// The added instructions its first launch passes, one entry per source, which a resume on a
    /// harness that keeps them reads back.
    pub added_instructions: Vec<RecordedInstructions>,
    /// The agent environment and generation it launches from.
    pub environment: Option<EnvironmentRef>,
    /// A session the run owns whose harness home and workspace it shares, as a session a TUI run
    /// creates shares the launch session's; `None` for its own.
    pub shares_with: Option<SessionId>,
    /// The skills it preloads and their text, which it keeps; `None` when it preloads none.
    pub preload: Option<NewPreload>,
    /// The VM disk of a session on the VM backend, cloned before its record is written.
    pub vm: Option<SessionVm>,
}

/// The preloaded skills of a new session: what its record says of them, and their text, which
/// the session keeps and passes at every launch.
#[derive(Debug, Clone)]
pub struct NewPreload {
    /// What the record says.
    pub record: RecordedPreload,
    /// The text.
    pub text: String,
}

/// Writes the record of a new session, with the text of `preload` kept beside it.
pub(super) fn write_new(
    sessions: &Sessions,
    store_lock: &StoreLock<'_>,
    session_lock: &SessionLock,
    record: &SessionRecord,
    preload: Option<&NewPreload>,
) -> Result<(), SessionError> {
    match preload {
        Some(preload) => {
            sessions.create_session_preloading(store_lock, session_lock, record, &preload.text)
        }
        None => sessions.create_session(store_lock, session_lock, record),
    }
}

/// How the package of a new session gets into the store.
#[derive(Debug)]
pub enum SessionPackage {
    /// A package built for the run, published when the session's record is created; it stays as
    /// long as a session uses it.
    Publish(Staged),
    /// A package already in the store under the agent's identity. It is checked again when the
    /// record is created, since a build or `agent remove` may have changed the store since the agent
    /// was resolved.
    Stored,
}

/// Where the agent of a new session works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedWorkspace {
    /// A new, empty directory of the session's own, created after the session is reported.
    Generated,
    /// A directory the user named, already checked and canonical.
    External(PathBuf),
    /// A Git worktree, at the path of a generated workspace.
    Worktree {
        /// The worktree's path.
        path: PathBuf,
        /// Its repository, branch, and start commit.
        worktree: WorktreeRecord,
    },
    /// The generated workspace or worktree the quest created, checked again when the session is
    /// created.
    Quest(QuestId),
}
