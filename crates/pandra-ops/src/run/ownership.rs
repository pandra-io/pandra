//! The run object: everything one run owns while it lives, and the only writer of its records.
//!
//! A run records itself first, then takes sessions by creating or activating them, and at its end
//! records how it ended before it releases each session. A session record is written under the
//! lock the run holds, and a session is created in an order that leaves no resource without a
//! record naming it, so a crash at any point leaves records that readers show as the run would
//! have left the sessions, and the next run that takes a session rewrites its record. The run's
//! writes after a session's creation are ordered rather than durable at once, and the run flushes
//! them when a new session becomes resumable and at its end, so a power loss leaves the records
//! that a crash at an earlier point of the run would.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_protocol::{
    AddedRun, ErrorCode, GuildLabel, Identity, InteractionMode, Outcome, QuestId, RunGuildLabel,
    RunId, RuntimeMcpServer, SessionId, SessionState, Timestamp, Usage,
};
use pandra_state::{
    AgentRef, EffectiveConfig, EnvironmentRef, HomeLock, LaunchRecord, NestedLimits, RunAncestry,
    RunRecord, SOCKET_FALLBACK_ROOT, SessionAncestry, SessionLock, SessionRecord, SessionRun,
    SessionSkills, Sessions, Store, WorkspaceKind, WorkspaceOwner, WorkspaceRecord,
    generated_workspace_dir,
};

use super::children::Children;
use super::control::ControlServer;
use super::message::{Inbox, MessageWaits};
use super::registry::{RunControl, RunRegistry};
use super::skill_report::SkillSet;
use super::workspace::quest_workspace;
use crate::context::failpoint::{self, Failpoint};
use crate::error::require_utf8;
use crate::resolve::by_name;
use crate::session::unavailable_error;
use crate::session::worktree::owned_worktree;
use crate::skill::PandraSkill;
use crate::store::{finish as finish_removal, lock_store, package_users};
use crate::{Context, OpError};
use serde_json::json;

pub(crate) mod new_session;
mod vm;

use new_session::{NewSession, PlannedWorkspace, SessionPackage, write_new};

/// The Pandra that a run record names as its writer and the control socket reports.
pub(super) const PANDRA_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a run used before the harness reports anything: nothing is known.
const UNKNOWN_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

/// Allocates the ID of a new run. The operation does so before its checks, so the checks, the
/// ancestry, the environment of nested invocations, and the records all use the same ID.
///
/// # Errors
///
/// `io_error` when the operating system's random source cannot be read.
pub fn allocate_run_id() -> Result<RunId, OpError> {
    Ok(RunId::from_random_bytes(pandra_fs::random_bytes()?))
}

/// Allocates the ID of a new session, before the operation's checks, as
/// [`allocate_run_id`] does for the run.
///
/// # Errors
///
/// `io_error` when the operating system's random source cannot be read.
pub fn allocate_session_id() -> Result<SessionId, OpError> {
    Ok(SessionId::from_random_bytes(pandra_fs::random_bytes()?))
}

/// The process's runs and the control socket other processes reach them through.
#[derive(Debug)]
pub struct RunOwner {
    registry: Arc<RunRegistry>,
    server: ControlServer,
}

impl RunOwner {
    /// Starts owning runs in this process: an empty registry and the control socket that serves
    /// it, on a task of the current tokio runtime, until the owner is dropped. The socket goes
    /// where [`socket_path`](super::control::socket_path) says, with the fallback directory under
    /// [`SOCKET_FALLBACK_ROOT`].
    ///
    /// # Errors
    ///
    /// `path_invalid` when the socket's directory cannot be trusted, and `io_error` when the data
    /// directory cannot be prepared or the socket cannot be bound.
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub fn start(cx: &Context) -> Result<RunOwner, OpError> {
        Self::start_in(cx, Path::new(SOCKET_FALLBACK_ROOT))
    }

    /// Starts owning runs as [`start`](Self::start) does, with the fallback socket directory
    /// under `fallback_root`, so that tests never write outside their own directories.
    ///
    /// # Errors
    ///
    /// As for [`start`](Self::start).
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub fn start_in(cx: &Context, fallback_root: &Path) -> Result<RunOwner, OpError> {
        Self::start_with(cx, fallback_root, MessageWaits::PRODUCTION)
    }

    /// Starts owning runs as [`start_in`](Self::start_in) does, with the control socket waiting
    /// `waits` for a message instead of 60 seconds each.
    ///
    /// # Errors
    ///
    /// As for [`start`](Self::start).
    ///
    /// # Panics
    ///
    /// When called outside a tokio runtime.
    pub(crate) fn start_with(
        cx: &Context,
        fallback_root: &Path,
        waits: MessageWaits,
    ) -> Result<RunOwner, OpError> {
        // Creates the socket directory under the data directory.
        let sessions = Sessions::open(cx.dirs())?;
        let registry = RunRegistry::new();
        let server = ControlServer::start(
            cx,
            sessions.data_dir(),
            fallback_root,
            Arc::clone(&registry),
            waits,
        )?;
        Ok(Self { registry, server })
    }

    /// The live runs of this process.
    pub fn registry(&self) -> &RunRegistry {
        &self.registry
    }

    /// The control socket, which run records name.
    pub fn socket_path(&self) -> &Path {
        self.server.path()
    }
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub struct RunEnd {
    /// The outcome, from the harness's report of its turn.
    pub outcome: Outcome,
    /// The harness's exit code, when it was seen to exit.
    pub exit_code: Option<i32>,
    /// What the run used, as the harness reported it.
    pub usage: Usage,
    /// The skills of each session's conversation whose lists are known and fit the record.
    pub skills: Vec<SessionSkills>,
}

/// One run while it lives: its record, and the sessions it owns with their locks.
///
/// Dropping it without [`finish`](Run::finish) leaves its records as a crash would, for
/// readers to show as interrupted.
#[derive(Debug)]
pub struct Run {
    id: RunId,
    sessions: Sessions,
    record: RunRecord,
    control: Arc<RunControl>,
    registry: Arc<RunRegistry>,
    /// The locks of the harness homes it prepared, one for each home however many of its
    /// sessions share it: a second lock of the same file in one process would fail. Declared
    /// before the sessions' locks, so they are released first: a forced removal that has a
    /// session's lock then finds its home free.
    homes: Vec<HomeLock>,
    owned: Vec<OwnedSession>,
    /// The messages sent to a headless run, until its conversation takes them.
    inbox: Option<Inbox>,
    /// The skills installed for the run, once its assets are prepared, which its end reports.
    skill_set: Option<SkillSet>,
    /// The VM of a run on the VM backend, from the moment its machine was asked to start until
    /// the entry point stops it.
    vm: Option<Arc<crate::run::vm::start::VmRun>>,
}

/// A session a run owns.
#[derive(Debug)]
struct OwnedSession {
    /// Its record as last written.
    record: SessionRecord,
    lock: SessionLock,
}

/// How a run took a session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Taking {
    Created,
    Activated,
}

impl Run {
    /// Starts the run `id` of `owner`: writes its record, with the guild label it carries out,
    /// and registers it so the control socket reaches it. The sessions it creates take the label
    /// without the turn.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written, and `path_invalid` when the
    /// owner's socket path is not UTF-8.
    pub(crate) fn begin(
        cx: &Context,
        owner: &RunOwner,
        id: RunId,
        interaction: InteractionMode,
        ancestry: RunAncestry,
        nested: NestedLimits,
        guild: Option<RunGuildLabel>,
    ) -> Result<Run, OpError> {
        let socket = require_utf8(owner.socket_path())?.to_owned();
        let sessions = Sessions::open(cx.dirs())?;
        let record = RunRecord {
            id,
            interaction,
            started_at: now(cx),
            ended_at: None,
            outcome: None,
            exit_code: None,
            usage: UNKNOWN_USAGE,
            owner_pid: std::process::id(),
            socket: Some(socket),
            launch: None,
            ancestry,
            active_session: None,
            sessions_created: Vec::new(),
            sessions_activated: Vec::new(),
            pandra_skill: false,
            effective: EffectiveConfig::default(),
            nested,
            runtime_mcp_servers: Vec::new(),
            // Written with the effective configuration once the run's assets are prepared.
            added: AddedRun::default(),
            pandra_version: PANDRA_VERSION.to_owned(),
            guild,
            skills: Vec::new(),
            vm: None,
        };
        let mut control = RunControl::new(id, cx.cancel().child());
        let mut inbox = None;
        if interaction == InteractionMode::Headless {
            // Stopping the run closes its children's links.
            let children = Children::new(control.stop_token().child());
            let (taken, sender) = Inbox::new(record.ancestry.parent_run, Arc::clone(&children));
            control = control.with_messages(sender, children);
            inbox = Some(taken);
        }
        sessions.write_run(&record)?;
        let control = Arc::new(control);
        owner.registry().insert(Arc::clone(&control));
        Ok(Self {
            id,
            sessions,
            record,
            control,
            registry: Arc::clone(&owner.registry),
            owned: Vec::new(),
            homes: Vec::new(),
            inbox,
            skill_set: None,
            vm: None,
        })
    }

    /// Takes the inbox of a headless run, the first time; a run that is not headless has none.
    /// Dropping it answers every call that waits in it as if the run had ended.
    pub(crate) fn take_inbox(&mut self) -> Option<Inbox> {
        self.inbox.take()
    }

    /// The run's ID.
    pub fn id(&self) -> &RunId {
        &self.id
    }

    /// What the control socket sees of the run.
    pub fn control(&self) -> &RunControl {
        &self.control
    }

    /// The run's record as last written.
    pub fn record(&self) -> &RunRecord {
        &self.record
    }

    /// Records the MCP servers an ACP client added to the run.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    pub(crate) fn set_runtime_mcp_servers(
        &mut self,
        servers: Vec<RuntimeMcpServer>,
    ) -> Result<(), OpError> {
        self.write_run(|run| run.runtime_mcp_servers = servers)
    }

    /// Records the configuration the run uses, whether its harness home has Pandra's own skill,
    /// and the Pandra-level instructions and skills it got, in one write.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    pub(crate) fn set_effective(
        &mut self,
        effective: EffectiveConfig,
        skill: PandraSkill,
        added: AddedRun,
    ) -> Result<(), OpError> {
        self.write_run(|run| {
            run.effective = effective;
            run.pandra_skill = skill == PandraSkill::Include;
            run.added = added;
        })
    }

    /// Keeps the skills installed for the run, which its end reports.
    pub(crate) fn set_skill_set(&mut self, set: SkillSet) {
        self.skill_set = Some(set);
    }

    /// The skills installed for the run, once its assets are prepared.
    pub(crate) fn skill_set(&self) -> Option<&SkillSet> {
        self.skill_set.as_ref()
    }

    /// Records the process of the launched harness.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    pub fn record_launch(&mut self, launch: LaunchRecord) -> Result<(), OpError> {
        self.write_run(|run| run.launch = Some(launch))
    }

    /// The workspace record of new session `id`, the session whose harness home it shares, and
    /// the quest whose workspace it works in, read under the store-wide lock. A session that
    /// shares the launch session's home and directory points at the owner of the home, and works
    /// in the launch session's quest's workspace when that one does, so a chain is never longer
    /// than one.
    fn new_workspace(
        &self,
        id: &SessionId,
        shares_with: Option<&SessionId>,
        planned: PlannedWorkspace,
    ) -> Result<NewWorkspace, OpError> {
        if let Some(shared) = shares_with {
            let shared = &owned(&self.owned, shared).record;
            return Ok(NewWorkspace {
                record: shared.workspace.clone(),
                shares_with: Some(*shared.home_id()),
                workspace_quest: shared.workspace_quest,
            });
        }
        let (path, kind) = match planned {
            PlannedWorkspace::Quest(quest) => {
                // Checked again: the quest's record may have been removed since the preflight.
                let record = quest_workspace(&self.sessions, &quest)?;
                return Ok(NewWorkspace {
                    record: record.workspace,
                    shares_with: None,
                    workspace_quest: Some(quest),
                });
            }
            PlannedWorkspace::Generated => (
                generated_workspace_dir(self.sessions.data_dir(), &WorkspaceOwner::Session(*id)),
                WorkspaceKind::Generated,
            ),
            PlannedWorkspace::External(path) => (path, WorkspaceKind::External),
            PlannedWorkspace::Worktree { path, worktree } => {
                (path, WorkspaceKind::Worktree(worktree))
            }
        };
        Ok(NewWorkspace {
            record: WorkspaceRecord {
                path: require_utf8(&path)?.to_owned(),
                kind,
            },
            shares_with: None,
            workspace_quest: None,
        })
    }

    /// Creates the session `new` and takes it: the run owns it until its end and works on it now.
    ///
    /// The session's lock comes first. Then, under the store-wide lock, its name is checked, its
    /// package is published or checked again, and its record is written in `creating`; a package
    /// published for a record that cannot be written is released under the same lock. Nothing is
    /// reported and no workspace is made: the caller reports the session, then calls
    /// [`make_workspace`](Run::make_workspace).
    ///
    /// # Errors
    ///
    /// `session_name_taken` when another session has the name; for a stored package, `name_moved`
    /// when its local name names another package by now and `agent_not_found` when the name or the
    /// package is gone; for a session in a quest's workspace, `quest_id_not_found` when the
    /// quest's record is gone and `path_invalid` when its workspace is external; `path_invalid`
    /// for a workspace path that is not UTF-8; and `io_error` and `record_invalid` for the store
    /// and the records, the quest's included.
    /// A failure after the record is written leaves the session owned, so
    /// [`finish`](Run::finish) releases it.
    ///
    /// # Panics
    ///
    /// When `new.shares_with` names a session the run does not own.
    pub async fn create_session(
        &mut self,
        cx: &Context,
        new: NewSession,
    ) -> Result<SessionId, OpError> {
        let id = new.id;
        let session_lock = self.sessions.lock_new_session(&id)?;
        let store = Store::open(cx.dirs())?;
        let locks = store.lock_dir()?;
        let store_lock = lock_store(cx, &locks).await?;
        if let Some(name) = &new.name {
            self.sessions.check_name(&store_lock, name)?;
        }
        let NewWorkspace {
            record: workspace,
            shares_with,
            workspace_quest,
        } = self.new_workspace(&id, new.shares_with.as_ref(), new.workspace)?;
        let published = match new.package {
            SessionPackage::Publish(staged) => {
                debug_assert_eq!(
                    *staged.digest(),
                    new.agent.package_digest,
                    "the session records the package it publishes"
                );
                store.publish(&store_lock, staged)?;
                true
            }
            SessionPackage::Stored => {
                still_stored(&store, &new.agent)?;
                false
            }
        };
        let now = now(cx);
        let digest = new.agent.package_digest;
        let (environment, generation) = new
            .environment
            .as_ref()
            .map(|reference| {
                (
                    reference.environment.to_string(),
                    reference.generation.to_string(),
                )
            })
            .unzip();
        let record = SessionRecord {
            id,
            name: new.name,
            created_at: now,
            updated_at: now,
            state: SessionState::Creating,
            removal: None,
            owner: Some(self.id),
            agent: new.agent,
            target: new.target,
            harness: new.harness,
            instructions_mode: new.instructions_mode,
            added_instructions: new.added_instructions,
            preload: new.preload.as_ref().map(|preload| preload.record.clone()),
            environment,
            generation,
            conversation: None,
            resumable: false,
            workspace,
            lineage: new.lineage,
            ancestry: session_ancestry(&self.record.ancestry),
            runs: vec![joined(self.id, now)],
            shares_with,
            workspace_quest,
            vm: new.vm,
            guild: self.record.guild.as_ref().map(GuildLabel::from),
        };
        let preload = new.preload.as_ref();
        let written = failpoint::error_at(cx, Failpoint::SessionRecordFails).and_then(|()| {
            write_new(&self.sessions, &store_lock, &session_lock, &record, preload)
                .map_err(OpError::from)
        });
        if let Err(error) = written {
            // A package published for this record has lost its only new reference. Best effort:
            // the record's error is the one to report.
            let pending = if published {
                store
                    .release_package(&store_lock, &digest, &*package_users(cx))
                    .ok()
                    .and_then(|(_, pending)| pending)
            } else {
                None
            };
            drop(store_lock);
            finish_removal(pending);
            return Err(error);
        }
        failpoint::hit(cx, Failpoint::AfterSessionRecord);
        drop(store_lock);
        failpoint::error_at(cx, Failpoint::TakeAfterSessionRecord)?;
        self.take(
            OwnedSession {
                record,
                lock: session_lock,
            },
            Taking::Created,
        )?;
        Ok(id)
    }

    /// Records a change to the environment of the owned session `session` before launch.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn set_environment(
        &mut self,
        cx: &Context,
        session: &SessionId,
        environment: &EnvironmentRef,
    ) -> Result<(), OpError> {
        let environment_id = environment.environment.to_string();
        let generation = environment.generation.to_string();
        let record = self.session(session);
        if record.environment.as_ref() == Some(&environment_id)
            && record.generation.as_ref() == Some(&generation)
        {
            return Ok(());
        }
        self.update_session(cx, session, |record| {
            record.environment = Some(environment_id);
            record.generation = Some(generation);
        })
    }

    /// Makes the workspace of the new session `session`, after the caller reported the session:
    /// creates a generated workspace or the worktree its record names, or returns the external
    /// directory it records, or the workspace of the quest it works in, which the quest made.
    ///
    /// # Errors
    ///
    /// `io_error` when the workspace cannot be created, including when its directory exists, and
    /// for a worktree, when `git` is missing or fails.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn make_workspace(
        &mut self,
        cx: &Context,
        session: &SessionId,
    ) -> Result<PathBuf, OpError> {
        let record = &owned(&self.owned, session).record;
        let workspace = &record.workspace;
        if record.workspace_quest.is_some() {
            // The quest's workspace, which the quest made.
            return Ok(PathBuf::from(&workspace.path));
        }
        match &workspace.kind {
            WorkspaceKind::Generated => Ok(self
                .sessions
                .create_generated(&WorkspaceOwner::Session(*session))?),
            WorkspaceKind::External => Ok(PathBuf::from(&workspace.path)),
            WorkspaceKind::Worktree(worktree) => {
                let owner = WorkspaceOwner::Session(*session);
                let worktree = owned_worktree(self.sessions.data_dir(), &owner, worktree)?;
                worktree.create(cx.env_vars())?;
                Ok(worktree.path)
            }
        }
    }

    /// Takes the existing session `id`, whose lock `lock` the caller took, to resume it: the run
    /// owns it until its end and works on it now.
    ///
    /// # Errors
    ///
    /// `session_not_found` when the session was removed, `session_unavailable` or
    /// `session_removing` when it cannot be resumed, `session_busy` when its record still names
    /// an owner, and `io_error` and `record_invalid` for the record.
    pub fn activate_session(
        &mut self,
        cx: &Context,
        id: &SessionId,
        lock: SessionLock,
    ) -> Result<(), OpError> {
        debug_assert_eq!(lock.id(), id, "the lock is the session's");
        let mut record = read_idle(cx, &self.sessions, &lock)?;
        let now = now(cx);
        record.state = SessionState::Active;
        record.owner = Some(self.id);
        record.updated_at = now;
        record.runs.push(joined(self.id, now));
        self.sessions.update_ordered(&lock, &record)?;
        self.take(OwnedSession { record, lock }, Taking::Activated)
    }

    /// Makes `session`, which the run owns already, the one it works on now, as a TUI that switched
    /// back to its conversation does.
    ///
    /// # Errors
    ///
    /// `io_error` when the run's record cannot be written.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn set_active(&mut self, session: &SessionId) -> Result<(), OpError> {
        let id = owned(&self.owned, session).record.id;
        self.control.set_active(Some(id));
        self.write_run(|run| run.active_session = Some(id))
    }

    /// Takes the lock of the harness home of `session`, which is its
    /// [`home_id`](SessionRecord::home_id)'s, held until the run ends, and returns it
    /// for preparing the home; the lock the run holds already when another of its sessions
    /// shares the home.
    ///
    /// # Errors
    ///
    /// `session_busy` when another run holds it, and `io_error` when it cannot be tried.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn take_home_lock(&mut self, session: &SessionId) -> Result<&HomeLock, OpError> {
        let home = *owned(&self.owned, session).record.home_id();
        if let Some(index) = self.homes.iter().position(|lock| *lock.id() == home) {
            return Ok(&self.homes[index]);
        }
        let Some(lock) = self.sessions.try_lock_home(&home)? else {
            return Err(OpError::new(
                ErrorCode::SessionBusy,
                format!("the harness home of session {session} is in use by another run"),
            ));
        };
        self.homes.push(lock);
        Ok(self.homes.last().expect("pushed"))
    }

    /// How many sessions the run holds, created or taken, each with its lock, also when the run's
    /// record could not be written to name one.
    pub(crate) fn held_sessions(&self) -> usize {
        self.owned.len()
    }

    /// The record of `session` as last written.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn session(&self, session: &SessionId) -> &SessionRecord {
        &owned(&self.owned, session).record
    }

    /// Changes the record of `session` with `change` and writes it, with the last activity set to
    /// now. The write that makes a new session resumable is durable once this returns.
    ///
    /// # Errors
    ///
    /// `io_error` when the record cannot be written, and the run keeps the record as it was; or
    /// when the flush after the write that makes the session resumable fails, and the run keeps
    /// the new record.
    ///
    /// # Panics
    ///
    /// When the run does not own `session`.
    pub fn update_session(
        &mut self,
        cx: &Context,
        session: &SessionId,
        change: impl FnOnce(&mut SessionRecord),
    ) -> Result<(), OpError> {
        let now = now(cx);
        self.write_session(cx, session, |record| {
            change(record);
            record.updated_at = now;
        })
    }

    /// Ends the run: records `end`, then releases each session it owns, `idle` when the harness
    /// left a conversation to resume and `unavailable` otherwise, flushes the device, then leaves
    /// the registry and releases its locks. The run's records, and every record the run wrote
    /// before on the device of the data directory, are durable once it returns `Ok`.
    ///
    /// # Errors
    ///
    /// The first record that cannot be written, or the flush when it fails, as `io_error`; every
    /// other step is still done, and what the failure left is shown as after a crash.
    pub fn finish(mut self, cx: &Context, end: RunEnd) -> Result<(), OpError> {
        let now = now(cx);
        let mut failure = self
            .write_run(|run| {
                run.outcome = Some(end.outcome);
                run.exit_code = end.exit_code;
                run.usage = end.usage;
                run.skills = end.skills;
                run.ended_at = Some(now);
            })
            .err();
        let sessions: Vec<SessionId> = self.owned.iter().map(|owned| owned.record.id).collect();
        for id in &sessions {
            let released = self.write_session(cx, id, |record| {
                record.state = if record.resumable {
                    SessionState::Idle
                } else {
                    SessionState::Unavailable
                };
                record.owner = None;
                record.updated_at = now;
            });
            if let Err(error) = released {
                failure.get_or_insert(error);
            }
        }
        // Also after a write that failed, so the records written before it are durable.
        if let Err(error) = self.sessions.flush() {
            failure.get_or_insert(error.into());
        }
        // Leaves the registry, then releases the locks.
        drop(self);
        failure.map_or(Ok(()), Err)
    }

    /// Takes `session`, whose record names this run as its owner already.
    fn take(&mut self, session: OwnedSession, taking: Taking) -> Result<(), OpError> {
        let id = session.record.id;
        // Owned before the run's record names it, so the run releases it at its end even when
        // that write fails.
        self.owned.push(session);
        self.control.add_session(id);
        self.control.set_active(Some(id));
        self.write_run(|run| {
            if taking == Taking::Created {
                run.sessions_created.push(id);
            }
            run.sessions_activated.push(id);
            run.active_session = Some(id);
        })
    }

    /// Writes the run's record changed by `change`; on failure the run keeps the record as it was.
    fn write_run(&mut self, change: impl FnOnce(&mut RunRecord)) -> Result<(), OpError> {
        let mut next = self.record.clone();
        change(&mut next);
        self.sessions.write_run(&next)?;
        self.record = next;
        Ok(())
    }

    /// Writes the record of the owned session `id` changed by `change`, ordered, and flushes the
    /// device after the write that makes the session resumable, so a new session stays resumable
    /// through a power loss; when the write fails the run keeps the record as it was, and when the
    /// flush fails it keeps the new record.
    fn write_session(
        &mut self,
        cx: &Context,
        id: &SessionId,
        change: impl FnOnce(&mut SessionRecord),
    ) -> Result<(), OpError> {
        let owned = owned_mut(&mut self.owned, id);
        let mut next = owned.record.clone();
        change(&mut next);
        let becomes_resumable =
            !resumable_after_power_loss(&owned.record) && resumable_after_power_loss(&next);
        self.sessions.update_ordered(&owned.lock, &next)?;
        owned.record = next;
        if becomes_resumable {
            failpoint::error_at(cx, Failpoint::ResumableFlushFails)?;
            self.sessions.flush()?;
        }
        Ok(())
    }
}

/// Whether the session of `record` reads as idle once its owner is gone, given the files its
/// record names: the fields `Sessions::released_state` reads.
fn resumable_after_power_loss(record: &SessionRecord) -> bool {
    record.resumable
        || record
            .conversation
            .as_ref()
            .is_some_and(|conversation| conversation.path.is_some())
}

/// Reads the record of the session `lock` holds, which a resume continues only while it is idle.
/// A record that still names an owner is read as the session reads once that owner is gone, which
/// the lock being free says.
///
/// # Errors
///
/// `session_not_found` when the session was removed, `session_unavailable` or `session_removing`
/// when it cannot be resumed, and `io_error` and `record_invalid` for the record.
pub(crate) fn read_idle(
    cx: &Context,
    sessions: &Sessions,
    lock: &SessionLock,
) -> Result<SessionRecord, OpError> {
    let id = lock.id();
    let Some(record) = sessions.read(id)? else {
        return Err(OpError::new(
            ErrorCode::SessionNotFound,
            format!("session {id} no longer exists"),
        ));
    };
    let state = match record.state {
        SessionState::Creating | SessionState::Active => sessions.released_state(&record),
        state => state,
    };
    if state == SessionState::Idle {
        return Ok(record);
    }
    if state == SessionState::Removing {
        return Err(OpError::new(
            ErrorCode::SessionRemoving,
            format!("session {id} is being removed"),
        )
        .with_details(json!({ "session_id": id, "state": state })));
    }
    Err(unavailable_error(cx, &record, &format!("session {id}")))
}

/// A run closes its children's links and leaves the registry before its locks are released,
/// finished or not, so the control socket never reports a run whose sessions another process can
/// take, and no child outlives the run's link.
impl Drop for Run {
    fn drop(&mut self) {
        if let Some(children) = self.control.children() {
            children.close();
        }
        self.registry.remove(&self.id);
    }
}

/// The owned session `id`.
fn owned<'a>(owned: &'a [OwnedSession], id: &SessionId) -> &'a OwnedSession {
    owned
        .iter()
        .find(|session| session.record.id == *id)
        .expect("callers name a session the run owns")
}

/// The owned session `id`, to change.
fn owned_mut<'a>(owned: &'a mut [OwnedSession], id: &SessionId) -> &'a mut OwnedSession {
    owned
        .iter_mut()
        .find(|session| session.record.id == *id)
        .expect("callers name a session the run owns")
}

/// The entry of a run that takes a session at `now`.
fn joined(run_id: RunId, now: Timestamp) -> SessionRun {
    SessionRun {
        run_id,
        activated_at: now,
    }
}

/// The ancestry that a session created by a run with `ancestry` records: none at a tree's root.
fn session_ancestry(ancestry: &RunAncestry) -> Option<SessionAncestry> {
    ancestry.parent_run.map(|parent_run| SessionAncestry {
        parent_run,
        parent_session: ancestry.parent_session,
        root_run: ancestry.root_run,
    })
}

/// A new session's workspace record and the owners of the home and workspace it shares.
struct NewWorkspace {
    record: WorkspaceRecord,
    shares_with: Option<SessionId>,
    workspace_quest: Option<QuestId>,
}

/// Checks that the stored package `agent` names is still in the store and, for a local name,
/// still the package the name names.
fn still_stored(store: &Store, agent: &AgentRef) -> Result<(), OpError> {
    match &agent.identity {
        Identity::LocalName(name) => {
            by_name(store, name.clone(), Some(agent.package_digest)).map(drop)
        }
        Identity::LocalPath(_) | Identity::Oci(_) | Identity::Git(_) => {
            match store.package(&agent.package_digest)? {
                Some(_) => Ok(()),
                None => Err(OpError::new(
                    ErrorCode::AgentNotFound,
                    format!("{} is no longer in the store", agent.package_digest),
                )),
            }
        }
    }
}

/// The current time, to the second.
pub(crate) fn now(cx: &Context) -> Timestamp {
    Timestamp::from_system_time(cx.clock().now())
}
