//! The documents of `pandra ps` and `pandra session`.

use std::collections::BTreeMap;

use pandra_package::{Digest, Provenance};
use serde::{Deserialize, Serialize};

use super::{PlannedPreload, SessionWorkspaceKind};
use crate::{
    AddedSource, Backend, ErrorObject, FinalAnswer, GuildLabel, HarnessKind, InstructionsMode,
    InteractionMode, Issue, IssueCode, MemorySize, NetworkPreset, Outcome, PermissionMode,
    RunGuildLabel, RunId, RunSkills, SessionId, SessionName, SessionStarted, SessionState,
    Timestamp, Usage,
};

#[cfg(feature = "schema")]
use super::{example_digest, parsed};

/// The VM a run on the VM backend started: what its run record and `session inspect` show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunVm {
    /// The image the session's disk was made from, as the run named it.
    pub image: String,
    /// The image's manifest digest.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub image_digest: Digest,
    /// The version of the kernel the build pins; `null` with `[vm] kernel`, a local file.
    pub kernel: Option<String>,
    /// The virtual CPUs.
    pub cpus: u32,
    /// The memory.
    pub memory: MemorySize,
    /// The network's preset.
    pub network: NetworkPreset,
    /// The destinations the configuration and `--allow-host` added, as `HOST:PORT`.
    pub allow_hosts: Vec<String>,
    /// The published ports, `HOST:GUEST`.
    pub publish: Vec<String>,
}

/// What `pandra ps --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionListDocument::example()))]
pub struct SessionListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The sessions, most recently active first.
    pub sessions: Vec<SessionSummary>,
    /// Problems that do not stop the command, such as records that cannot be read.
    pub warnings: Vec<Issue>,
}

/// One session as `pandra ps` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionSummary {
    /// The session's full ID.
    pub session_id: SessionId,
    /// The name given with `--name`, or `null`.
    pub name: Option<SessionName>,
    /// The agent's identity.
    pub agent: String,
    /// The digest of the package the session runs.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The harness.
    pub harness: HarnessKind,
    /// Where the session is in its life.
    pub state: SessionState,
    /// How the session's last run ended, or `null` while it runs or when it never ended.
    pub last_run_outcome: Option<Outcome>,
    /// The absolute path of the workspace.
    pub workspace: String,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When it was last active.
    pub updated_at: Timestamp,
}

/// What `pandra session inspect --json` prints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionInspectDocument::example()))]
pub struct SessionInspectDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The sessions, in the order given.
    pub sessions: Vec<SessionDetail>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// Every recorded fact of a session that a record may hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionDetail {
    /// The session's full ID.
    pub session_id: SessionId,
    /// The name given with `--name`, or `null`.
    pub name: Option<SessionName>,
    /// The agent's identity.
    pub agent: String,
    /// The digest of the package the session runs.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub package_digest: Digest,
    /// The package's build provenance as the package format defines it (`source`, `base`, and
    /// `dependencies`), the same object as the `provenance` of `pandra agent inspect`'s
    /// `agent.manifest`; `null` when the package has none or is no longer in the store.
    #[cfg_attr(feature = "schema", schemars(with = "Option<serde_json::Value>"))]
    pub provenance: Option<Provenance>,
    /// The guild file, the member, and the quest the session was created for, as the run that
    /// created it recorded them, without the turn; `null` for a session no guild started.
    pub guild: Option<GuildLabel>,
    /// The harness.
    pub harness: HarnessKind,
    /// Where the session is in its life.
    pub state: SessionState,
    /// How the session's last run ended, or `null` while it runs or when it never ended.
    pub last_run_outcome: Option<Outcome>,
    /// The absolute path of the workspace.
    pub workspace: String,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When it was last active.
    pub updated_at: Timestamp,
    /// The agent's identity with its kind, which the text alone does not always tell.
    pub identity: IdentityDetail,
    /// The name of the target selected when the session was created, or `null` when none was.
    pub target: Option<String>,
    /// `replace` when the session's instructions replace the harness's, as the session recorded
    /// when it was created, which its resumes keep; `null` otherwise. A resume's dry run shows
    /// this value, with its origin, under the same name.
    pub instructions_mode: Option<InstructionsMode>,
    /// The skills the session preloads, with the size of each one's `SKILL.md` and the digest of
    /// their text, as the session recorded them when it was created, which its resumes keep;
    /// `null` when it preloads none. A resume's dry run shows these skills in `added.preload_skills`.
    pub preload: Option<RecordedPreload>,
    /// The absolute path of the session's harness home.
    pub harness_home: String,
    /// The identity of the agent environment the session launches from, or `null`.
    pub environment: Option<String>,
    /// The harness's own ID for the conversation, or `null` before the harness reported it.
    pub native_conversation_id: Option<String>,
    /// What the workspace is, which decides whether removing the session removes it.
    pub workspace_kind: SessionWorkspaceKind,
    /// The worktree's facts for a `worktree` workspace, otherwise `null`.
    pub worktree: Option<WorktreeDetail>,
    /// The session this one continues or was forked from, or `null`.
    pub lineage: Option<LineageDetail>,
    /// For a session a nested invocation created, the run and session that started it, or `null`.
    pub ancestry: Option<AncestryDetail>,
    /// The sessions that nested invocations started from this one, newest first.
    pub children: Vec<ChildDetail>,
    /// The removal that started and did not finish, or `null`.
    pub removal: Option<RemovalDetail>,
    /// The runs the session took part in, in order.
    pub runs: Vec<RunDetail>,
    /// Where the session's harness runs, and the VM's disk on the VM backend.
    pub backend: SessionBackendDetail,
}

/// Where a session's harness runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionBackendDetail {
    /// `host`, or `vm`.
    pub kind: Backend,
    /// The VM disk's ID, or `null` on the host.
    pub disk: Option<String>,
    /// The image the disk was made from, as the run named it, or `null` on the host.
    pub image: Option<String>,
    /// The image's manifest digest, or `null` on the host.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub image_digest: Option<Digest>,
    /// The destinations approved for the VM disk, which every session on it shares, as
    /// `HOST:PORT`; empty on the host.
    pub approved_hosts: Vec<String>,
    /// The preset `pandra policy network-preset` recorded for the VM disk, or `null`.
    pub recorded_network: Option<NetworkPreset>,
}

/// An agent identity with its kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IdentityDetail {
    /// How the agent was referenced.
    pub kind: IdentityKind,
    /// The identity's text.
    pub key: String,
}

/// How an agent was referenced, which decides what its identity's text means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum IdentityKind {
    /// By a local name of the store.
    LocalName,
    /// By the canonical path of a project directory or a package file.
    LocalPath,
    /// By an OCI repository.
    Oci,
    /// By a Git repository and subdirectory.
    Git,
}

/// The facts of a session's worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorktreeDetail {
    /// The repository's common Git directory.
    pub repository: String,
    /// The branch created for the worktree.
    pub branch: String,
    /// The commit the branch started at.
    pub start_commit: String,
}

/// The session a session continues or was forked from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LineageDetail {
    /// How the two are related.
    pub kind: LineageRelation,
    /// The other session.
    pub session: SessionId,
}

/// How a session relates to the one in its lineage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LineageRelation {
    /// It continues the other session's conversation.
    Successor,
    /// It branched from the other session's conversation.
    Fork,
}

/// The run and session of a nested invocation that created a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AncestryDetail {
    /// The run whose agent ran Pandra.
    pub parent_run: RunId,
    /// The session that run had active then, or `null`.
    pub parent_session: Option<SessionId>,
    /// The run at the root of the tree.
    pub root_run: RunId,
}

/// A session that a nested invocation started from the inspected one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChildDetail {
    /// The child session's full ID.
    pub session_id: SessionId,
    /// Its name, or `null`.
    pub name: Option<SessionName>,
    /// Its agent's identity.
    pub agent: String,
    /// Where it is in its life.
    pub state: SessionState,
    /// The run of the inspected session that started it.
    pub parent_run: RunId,
    /// When it was created.
    pub created_at: Timestamp,
}

/// A removal that started and did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovalDetail {
    /// When it started.
    pub started_at: Timestamp,
    /// Whether it was forced, which finishing it repeats.
    pub force: bool,
}

/// A run a session took part in, with the facts of its run record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunDetail {
    /// The run's full ID.
    pub run_id: RunId,
    /// The guild file, the member, and the quest with the turn the run was started for; `null`
    /// for a run no guild started.
    pub guild: Option<RunGuildLabel>,
    /// How the harness was driven, under the name the run plan gives it.
    pub mode: InteractionMode,
    /// When the run started.
    pub started_at: Timestamp,
    /// When it ended, or `null` while it runs.
    pub ended_at: Option<Timestamp>,
    /// How it ended, or `null` while it runs.
    pub outcome: Option<Outcome>,
    /// The harness's exit code, or `null` while it runs or when the harness was never seen to exit.
    pub exit_code: Option<i32>,
    /// What the run used, with `null` for what the harness does not report.
    pub usage: Usage,
    /// How many runs are above it in a tree of nested invocations: 0 at the root.
    pub depth: u32,
    /// Whether Pandra's own skill was added to the harness home.
    pub pandra_skill: bool,
    /// The configuration the run used, as far as it is recorded.
    pub effective: EffectiveDetail,
    /// How each MCP server of the agent was configured, by server name.
    pub mcp_servers: BTreeMap<String, McpUse>,
    /// The MCP servers an ACP client added to the run, in order.
    pub runtime_mcp_servers: Vec<RuntimeMcpServer>,
    /// The instructions and skills that Pandra added to the run.
    pub added: AddedRun,
    /// The skills of the inspected session's conversation as of the run's end, or `null` when
    /// they are unknown or the run still runs.
    pub skills: Option<RunSkills>,
    /// The VM the run started, or `null` for a run on the host.
    pub vm: Option<RunVm>,
}

/// The instructions and skills that Pandra added to a run, and the sources that chose them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AddedRun {
    /// The sources of the added instructions.
    pub instruction_sources: Vec<AddedSource>,
    /// The sources of the added skills.
    pub skill_sources: Vec<AddedSource>,
    /// The added instructions this launch passed, one entry per source that gave text, in the
    /// order the run joined them.
    pub instructions: Vec<RecordedInstructions>,
    /// On a resume whose harness keeps its first launch's instructions until it compacts the
    /// conversation, the sources and digests of that first launch's added instructions, without
    /// their paths, which the session's record keeps; otherwise empty.
    pub first_launch_instructions: Vec<RecordedInstructions>,
    /// The names of the Pandra-level skills the run got, in order.
    pub skills: Vec<String>,
}

/// The instructions one source added: the files it read and the digest of their text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecordedInstructions {
    /// The source.
    pub source: AddedSource,
    /// The files that gave text, in the order they were joined; none for the skill guide, which
    /// is built in, and for a first launch's instructions in a run's record.
    pub paths: Vec<String>,
    /// The hex SHA-256 of the source's text, its files' texts joined.
    pub sha256: String,
}

/// The skills a session preloads, whose text Pandra keeps with the session and passes at every
/// launch of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecordedPreload {
    /// Each preloaded skill, with its namespace, and the size of its `SKILL.md`, in the order of
    /// their names.
    pub skills: Vec<PlannedPreload>,
    /// The length of the whole text.
    pub bytes: u64,
    /// The hex SHA-256 of the whole text.
    pub sha256: String,
}

/// An MCP server an ACP client added to a run: what identifies it, never an argument, a header,
/// or a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RuntimeMcpServer {
    /// The server's name.
    pub name: String,
    /// How the harness reached it.
    pub transport: RuntimeTransport,
    /// The name of its program, for a stdio server, or its URL's origin.
    pub program_or_origin: String,
}

/// How the harness reached a [`RuntimeMcpServer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RuntimeTransport {
    /// A program the harness started.
    Stdio,
    /// Streamable HTTP.
    Http,
}

/// How one MCP server of a run was configured: names only, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpUse {
    /// The MCP configuration assigned to the server, or `null` when it ran as packaged.
    pub configuration: Option<String>,
    /// The execution method that ran, such as `remote:https://mcp.slack.com/mcp`.
    pub method: String,
    /// Whether the configuration replaced the packaged server.
    pub replaced: bool,
}

/// The configuration a run used, limited to fields that cannot hold a secret, an argument's value,
/// or prompt text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EffectiveDetail {
    /// The harness, or `null`.
    pub harness: Option<HarnessKind>,
    /// The harness executable's path, or `null`.
    pub harness_path: Option<String>,
    /// The harness's version, or `null`.
    pub harness_version: Option<String>,
    /// The permission mode in effect, or `null`.
    pub permission_mode: Option<PermissionMode>,
    /// The model, or `null`.
    pub model: Option<String>,
    /// The reasoning effort, or `null`.
    pub effort: Option<String>,
    /// The model provider, or `null`.
    pub provider: Option<String>,
    /// How many arguments were passed to the harness after `--`; their values are never recorded.
    pub harness_args: u32,
    /// The SHA-256 of the output schema, never the schema itself, or `null`.
    pub output_schema_sha256: Option<String>,
    /// The agent environment's identity, or `null`.
    pub environment: Option<String>,
    /// The generation of the agent environment the run launched from, or `null`.
    pub generation: Option<String>,
}

/// What `pandra session remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionRemoveDocument::example()))]
pub struct SessionRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The sessions that were removed, in the order given.
    pub removed: Vec<RemovedSession>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A session `pandra session remove` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovedSession {
    /// The session's full ID.
    pub session_id: SessionId,
    /// Its name, or `null`.
    pub name: Option<SessionName>,
    /// Whether its workspace was removed with it.
    pub workspace_removed: bool,
}

/// What `pandra session wait --json` prints: how the session's run ended, or that it still runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionWaitDocument::example()))]
pub struct SessionWaitDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The session's full ID.
    pub session_id: SessionId,
    /// The run that was waited for.
    pub run_id: RunId,
    /// `true` when the timeout ended the wait before the run ended.
    pub running: bool,
    /// How the run ended, from its record, or `null` while it runs.
    pub outcome: Option<Outcome>,
    /// The run's exit code, from its record, or `null` while it runs and for a run whose owner
    /// died.
    pub exit_code: Option<i32>,
    /// What the run used, from its record, or `null` while it runs.
    pub usage: Option<Usage>,
    /// The skills of the session's conversation as of the run's end, from its record, or `null`
    /// while it runs and when they are unknown.
    pub skills: Option<RunSkills>,
    /// The final answer the run kept, as its `answer` event gives it, or `null`.
    pub answer: Option<FinalAnswer>,
    /// The error the run kept, as its `error` event gives it, or `null`.
    pub error: Option<ErrorObject>,
    /// The warnings the run kept, and problems of the command that do not stop it.
    pub warnings: Vec<Issue>,
}

/// What `pandra run`, `pandra resume`, and `pandra guild run` print with `--detach --json` once
/// the run has detached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = DetachedRunDocument::example()))]
pub struct DetachedRunDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The session the detached run works on, with the fields of the `session` event.
    pub session: SessionStarted,
}

/// What `pandra session stop --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionStopDocument::example()))]
pub struct SessionStopDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// One entry per session, in the order given.
    pub stopped: Vec<StoppedSession>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra session send --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionSendDocument::example()))]
pub struct SessionSendDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The session's full ID.
    pub session_id: SessionId,
    /// Its name, or `null`.
    pub name: Option<SessionName>,
    /// The run that took the message.
    pub run_id: RunId,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A session `pandra session stop` was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StoppedSession {
    /// The session's full ID.
    pub session_id: SessionId,
    /// Its name, or `null`.
    pub name: Option<SessionName>,
    /// The run that was stopped, or whose harness a dead owner left and that was stopped; `null`
    /// when neither.
    pub run_id: Option<RunId>,
}

/// What `pandra session prune --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SessionPruneDocument::example()))]
pub struct SessionPruneDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The sessions that were removed, newest first.
    pub removed: Vec<RemovedSession>,
    /// The sessions prune left alone, and why.
    pub skipped: Vec<SkippedSession>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A session `pandra session prune` left alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkippedSession {
    /// The session's full ID.
    pub session_id: SessionId,
    /// Why: `session_busy` for a session a running process owns, `workspace_protected` for a
    /// worktree that may hold work.
    pub reason: IssueCode,
}

/// The run the examples use.
#[cfg(feature = "schema")]
fn example_run_id() -> RunId {
    parsed("4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b")
}

/// The session the examples use, as in the CLI specification's `ps -a --json`.
#[cfg(feature = "schema")]
pub(super) fn example_session() -> SessionSummary {
    SessionSummary {
        session_id: parsed("9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6"),
        name: None,
        agent: "ghcr.io/acme/reviewer".to_owned(),
        package_digest: example_digest(),
        harness: HarnessKind::ClaudeCode,
        state: SessionState::Idle,
        last_run_outcome: Some(Outcome::Completed),
        workspace: "/home/me/project".to_owned(),
        created_at: parsed("2026-11-07T06:12:03Z"),
        updated_at: parsed("2026-11-07T06:14:41Z"),
    }
}

#[cfg(feature = "schema")]
impl SessionListDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            sessions: vec![example_session()],
            warnings: Vec::new(),
        }
    }
}

impl SessionBackendDetail {
    /// The backend of a session on the host.
    #[must_use]
    pub fn host() -> Self {
        Self {
            kind: Backend::Host,
            disk: None,
            image: None,
            image_digest: None,
            approved_hosts: Vec::new(),
            recorded_network: None,
        }
    }
}

#[cfg(feature = "schema")]
impl SessionInspectDocument {
    fn example() -> Self {
        let summary = example_session();
        let run = RunDetail {
            run_id: example_run_id(),
            guild: None,
            mode: InteractionMode::Headless,
            started_at: summary.created_at,
            ended_at: Some(summary.updated_at),
            outcome: Some(Outcome::Completed),
            exit_code: Some(0),
            usage: Usage {
                input_tokens: Some(18_432),
                output_tokens: Some(912),
                cached_input_tokens: Some(15_360),
                cost_usd: Some(0.0421),
            },
            depth: 0,
            pandra_skill: true,
            effective: EffectiveDetail {
                harness: Some(HarnessKind::ClaudeCode),
                harness_path: Some("/usr/local/bin/claude".to_owned()),
                harness_version: Some("2.1.285".to_owned()),
                permission_mode: Some(PermissionMode::Auto),
                model: None,
                effort: None,
                provider: None,
                harness_args: 0,
                output_schema_sha256: None,
                environment: None,
                generation: None,
            },
            mcp_servers: BTreeMap::from([(
                "slack".to_owned(),
                McpUse {
                    configuration: Some("slack-work".to_owned()),
                    method: "remote:https://mcp.slack.com/mcp".to_owned(),
                    replaced: false,
                },
            )]),
            runtime_mcp_servers: Vec::new(),
            added: AddedRun {
                instruction_sources: vec![AddedSource::Pandra],
                skill_sources: vec![AddedSource::Pandra],
                instructions: vec![RecordedInstructions {
                    source: AddedSource::Pandra,
                    paths: vec!["/home/me/.config/pandra/AGENTS.md".to_owned()],
                    sha256: "3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a"
                        .to_owned(),
                }],
                first_launch_instructions: Vec::new(),
                skills: vec!["notes".to_owned()],
            },
            skills: Some(RunSkills::example()),
            vm: None,
        };
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            sessions: vec![SessionDetail {
                identity: IdentityDetail {
                    kind: IdentityKind::Oci,
                    key: summary.agent.clone(),
                },
                target: None,
                instructions_mode: None,
                preload: None,
                harness_home: "/home/me/.local/share/pandra/environments/homes/9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6"
                    .to_owned(),
                environment: None,
                native_conversation_id: Some("9f2c4e1a-7b3d-5c6e-8f90-a1b2c3d4e5f6".to_owned()),
                workspace_kind: SessionWorkspaceKind::External,
                worktree: None,
                lineage: None,
                ancestry: None,
                children: Vec::new(),
                removal: None,
                runs: vec![run],
                backend: SessionBackendDetail::host(),
                session_id: summary.session_id,
                name: summary.name,
                agent: summary.agent,
                package_digest: summary.package_digest,
                guild: None,
                provenance: Some(Provenance {
                    source: Some(pandra_package::SourceProvenance {
                        uri: "git+https://github.com/acme/agents".to_owned(),
                        revision: "8d2e5f0c1b4a7d9e3f6a2c5b8e1d4f7a0c3b6e9d".to_owned(),
                        path: Some("reviewer".to_owned()),
                    }),
                    base: None,
                    dependencies: Vec::new(),
                }),
                harness: summary.harness,
                state: summary.state,
                last_run_outcome: summary.last_run_outcome,
                workspace: summary.workspace,
                created_at: summary.created_at,
                updated_at: summary.updated_at,
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl SessionRemoveDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: vec![RemovedSession {
                session_id: example_session().session_id,
                name: None,
                workspace_removed: false,
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl SessionWaitDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            session_id: example_session().session_id,
            run_id: example_run_id(),
            running: false,
            outcome: Some(Outcome::Completed),
            exit_code: Some(0),
            usage: Some(Usage {
                input_tokens: Some(1200),
                output_tokens: Some(340),
                cached_input_tokens: None,
                cost_usd: None,
            }),
            answer: Some(FinalAnswer {
                text: Some("The diff looks good.".to_owned()),
                data: None,
            }),
            skills: Some(RunSkills::example()),
            error: None,
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl DetachedRunDocument {
    fn example() -> Self {
        let session = example_session();
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            session: SessionStarted {
                network: None,
                session_id: session.session_id,
                run_id: Some(example_run_id()),
                name: session.name,
                agent: session.agent,
                package_digest: session.package_digest,
                harness: session.harness,
                workspace: session.workspace,
                backend: Backend::Host,
            },
        }
    }
}

#[cfg(feature = "schema")]
impl SessionStopDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            stopped: vec![StoppedSession {
                session_id: example_session().session_id,
                name: None,
                run_id: Some(example_run_id()),
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl SessionSendDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            session_id: example_session().session_id,
            name: None,
            run_id: example_run_id(),
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl SessionPruneDocument {
    fn example() -> Self {
        let removed = SessionRemoveDocument::example().removed;
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed,
            skipped: vec![SkippedSession {
                session_id: parsed("0a1b2c3d4e5f60718293a4b5c6d7e8f9"),
                reason: IssueCode::SessionBusy,
            }],
            warnings: Vec::new(),
        }
    }
}
