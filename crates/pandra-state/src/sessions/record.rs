//! Session records: the facts of one session, at `<data>/sessions/<ID>/session.json`.

use pandra_package::Digest;
use pandra_protocol::{
    Backend, GuildLabel, HarnessKind, Identity, InstructionsMode, LocalName, QuestId,
    RecordedInstructions, RecordedPreload, RunId, SessionId, SessionName, SessionState, Timestamp,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::Sessions;
use crate::{DiskId, Force};

/// The record of one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// The session's ID, which must match its directory's name.
    pub id: SessionId,
    /// The name the user gave it.
    pub name: Option<SessionName>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last active: a run started or ended.
    pub updated_at: Timestamp,
    /// Where it is in its life.
    pub state: SessionState,
    /// The removal that started, set by the writer while the state is `removing`.
    pub removal: Option<RemovalIntent>,
    /// The run that owns it, set by the writer while the state is `creating` or `active`.
    pub owner: Option<RunId>,
    /// The agent it runs.
    pub agent: AgentRef,
    /// The name of the target selected at creation, or `None` when none was.
    pub target: Option<String>,
    /// The harness it runs on.
    pub harness: HarnessKind,
    /// The mode the session was created with when its instructions replace the harness's
    /// built-in instructions; absent for `append`. A resume uses it, not the configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions_mode: Option<InstructionsMode>,
    /// The added instructions its first launch passed, one entry per source that gave text; a
    /// resume on a harness that keeps its first launch's instructions records them again.
    pub added_instructions: Vec<RecordedInstructions>,
    /// The skills it preloads, whose text is kept beside the record and passed at every launch;
    /// absent when it preloads none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preload: Option<RecordedPreload>,
    /// The agent environment it launches from.
    pub environment: Option<String>,
    /// The generation of that environment.
    pub generation: Option<String>,
    /// The harness's own conversation, once the harness reported it.
    pub conversation: Option<NativeConversation>,
    /// Whether the harness confirmed a conversation that can be resumed.
    pub resumable: bool,
    /// The directory the agent works in.
    pub workspace: WorkspaceRecord,
    /// The session it continues or was forked from.
    pub lineage: Option<Lineage>,
    /// For a session a nested invocation created, the run and session that started it.
    pub ancestry: Option<SessionAncestry>,
    /// The runs it took part in, in order.
    pub runs: Vec<SessionRun>,
    /// The session whose harness home this one uses, as the sessions a TUI run creates use the
    /// launch session's, and whose generated workspace or worktree too unless
    /// [`workspace_quest`](Self::workspace_quest) is set; absent when it uses its own. It never
    /// names a session that itself has `shares_with`, and it stays when that session is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shares_with: Option<SessionId>,
    /// The quest whose workspace this session works in, as every session of a quest that created
    /// its workspace does, and a session a TUI conversation switch creates from one of them;
    /// absent when the workspace is its own or [`shares_with`](Self::shares_with)'s. It stays
    /// when the quest's record is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_quest: Option<QuestId>,
    /// For a session on the VM backend, its disk and the image it was created from; absent for a
    /// host session. The sessions that share its harness home share the disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm: Option<SessionVm>,
    /// The guild file and member, and the quest, of the `guild run` or `quest run` that
    /// created the session; absent for any other session. Written when the session is created
    /// and never changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild: Option<GuildLabel>,
}

/// What a session on the VM backend recorded when it was created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionVm {
    /// Its disk.
    pub disk: DiskId,
    /// The image's reference as the run named it.
    pub image: String,
    /// The digest of the image's platform manifest.
    pub image_digest: Digest,
    /// The image's environment variables, in its order, so a resume needs neither the registry
    /// nor the unpacked image.
    pub image_env: Vec<(String, String)>,
}

impl SessionRecord {
    /// The disk of a session on the VM backend.
    pub fn vm_disk(&self) -> Option<&DiskId> {
        self.vm.as_ref().map(|vm| &vm.disk)
    }

    /// The backend the session runs on: `vm` exactly when it has a VM disk.
    pub fn backend(&self) -> Backend {
        if self.vm.is_some() {
            Backend::Vm
        } else {
            Backend::Host
        }
    }

    /// The session whose ID names this one's harness home: [`shares_with`](Self::shares_with),
    /// or its own.
    pub fn home_id(&self) -> &SessionId {
        self.shares_with.as_ref().unwrap_or(&self.id)
    }

    /// The owner whose ID names this one's generated workspace or worktree: the quest of
    /// [`workspace_quest`](Self::workspace_quest), else the session
    /// [`shares_with`](Self::shares_with) names, else its own.
    pub fn workspace_owner(&self) -> WorkspaceOwner {
        match self.workspace_quest {
            Some(quest) => WorkspaceOwner::Quest(quest),
            None => WorkspaceOwner::Session(*self.home_id()),
        }
    }

    /// The rule this record's workspace path breaks, or `None`: removal and the picker use the
    /// path, so one that is not what its kind allows is not trusted.
    ///
    /// The paths a record may name depend on the data directory of `sessions`.
    pub(super) fn broken_rule(&self, sessions: &Sessions) -> Option<&'static str> {
        sessions.broken_workspace_rule(&self.workspace, &self.workspace_owner())
    }
}

/// What owns a generated workspace or worktree, and names its directory and branch by its short
/// ID: a session, or a quest that created its own workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WorkspaceOwner {
    /// A session, which removes it with the last session that uses it.
    Session(SessionId),
    /// A quest, which removes it with the last of its users.
    Quest(QuestId),
}

impl WorkspaceOwner {
    /// The first 12 characters of the owner's ID, which name its directory and branch.
    pub fn short(&self) -> String {
        match self {
            Self::Session(id) => id.short(),
            Self::Quest(id) => id.short(),
        }
    }
}

/// The agent a session runs: how it was referenced, and the package that reference resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRef {
    /// The agent's identity, stored with its kind because the text alone can be read as more than
    /// one kind.
    #[serde(with = "identity_form")]
    pub identity: Identity,
    /// The package's digest.
    pub package_digest: Digest,
    /// What approves the package when the session is resumed, decided when it was created.
    #[serde(default, skip_serializing_if = "PackageApproval::is_from_identity")]
    pub approval: PackageApproval,
}

/// What approves a session's package when the session is resumed. It is recorded when the session
/// is created, because what a local name stands for can change afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageApproval {
    /// What the identity decides now: the source of a remote identity, and for a local name its
    /// current origin. Records written before the field existed read as this.
    #[default]
    FromIdentity,
    /// The package's digest: a loaded package or a package file.
    Digest,
    /// Nothing: a package built from a local project.
    NotNeeded,
}

impl PackageApproval {
    /// Whether this is the default, which records leave out.
    #[must_use]
    pub fn is_from_identity(&self) -> bool {
        *self == Self::FromIdentity
    }
}

/// An identity as a record holds it: `{"kind": "oci", "key": "ghcr.io/acme/reviewer"}`.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
enum IdentityRecord {
    LocalName(LocalName),
    LocalPath(String),
    Oci(String),
    Git(String),
}

impl From<&Identity> for IdentityRecord {
    fn from(identity: &Identity) -> Self {
        match identity {
            Identity::LocalName(name) => Self::LocalName(name.clone()),
            Identity::LocalPath(key) => Self::LocalPath(key.clone()),
            Identity::Oci(key) => Self::Oci(key.clone()),
            Identity::Git(key) => Self::Git(key.clone()),
        }
    }
}

impl From<IdentityRecord> for Identity {
    fn from(record: IdentityRecord) -> Self {
        match record {
            IdentityRecord::LocalName(name) => Self::LocalName(name),
            IdentityRecord::LocalPath(key) => Self::LocalPath(key),
            IdentityRecord::Oci(key) => Self::Oci(key),
            IdentityRecord::Git(key) => Self::Git(key),
        }
    }
}

/// Reads and writes [`AgentRef::identity`] in its record form.
pub(crate) mod identity_form {
    use super::{
        Deserialize as _, Deserializer, Identity, IdentityRecord, Serialize as _, Serializer,
    };

    pub(crate) fn serialize<S: Serializer>(
        identity: &Identity,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        IdentityRecord::from(identity).serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Identity, D::Error> {
        IdentityRecord::deserialize(deserializer).map(Identity::from)
    }
}

/// A removal that started: the session stays `removing` until the removal finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RemovalForm", into = "RemovalForm")]
pub struct RemovalIntent {
    /// When it started.
    pub started_at: Timestamp,
    /// Whether it was forced, which a later attempt to finish it repeats.
    pub force: Force,
}

/// A [`RemovalIntent`] as a record holds it, with `forced` as a boolean.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct RemovalForm {
    started_at: Timestamp,
    forced: bool,
}

impl From<RemovalIntent> for RemovalForm {
    fn from(intent: RemovalIntent) -> Self {
        Self {
            started_at: intent.started_at,
            forced: intent.force == Force::Yes,
        }
    }
}

impl From<RemovalForm> for RemovalIntent {
    fn from(form: RemovalForm) -> Self {
        Self {
            started_at: form.started_at,
            force: if form.forced { Force::Yes } else { Force::No },
        }
    }
}

/// The harness's own conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeConversation {
    /// The harness's ID for it.
    pub id: String,
    /// Where the harness keeps its transcript, when known.
    pub path: Option<String>,
}

/// The directory a session's agent works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    /// Its path: `<data>/workspaces/<short ID>` for a generated workspace or a worktree, the
    /// canonical path for an external one.
    pub path: String,
    /// What it is, which decides whether removing the session removes it.
    pub kind: WorkspaceKind,
}

/// What a workspace is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// An empty directory Pandra created for the session, removed with it.
    Generated,
    /// A directory the user named, never removed.
    External,
    /// A Git worktree Pandra created for the session, removed with it unless it holds work.
    Worktree(WorktreeRecord),
}

/// The facts needed to check a worktree for work and remove it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    /// The repository's common Git directory.
    pub common_dir: String,
    /// The branch created for it.
    pub branch: String,
    /// The commit the branch started at.
    pub start_commit: String,
}

/// The session a session continues or was forked from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lineage {
    /// How the two are related.
    pub kind: LineageKind,
    /// The other session.
    pub session: SessionId,
}

/// How a session relates to the one in its [`Lineage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageKind {
    /// It continues the other session's conversation.
    Successor,
    /// It branched from the other session's conversation.
    Fork,
}

/// For a session a nested invocation created, the run and session that started it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAncestry {
    /// The run whose agent ran Pandra.
    pub parent_run: RunId,
    /// The session that run had active then.
    pub parent_session: Option<SessionId>,
    /// The run at the root of the tree.
    pub root_run: RunId,
}

/// A run a session took part in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRun {
    /// The run.
    pub run_id: RunId,
    /// When the run took the session.
    pub activated_at: Timestamp,
}

#[cfg(test)]
mod tests;
