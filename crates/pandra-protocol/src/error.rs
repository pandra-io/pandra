//! The error document and the shapes it is built from.

use serde::{Deserialize, Serialize};

/// A problem found while running a command, or a warning that does not stop it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Issue {
    /// A stable identifier of the problem.
    pub code: IssueCode,
    /// What is wrong, for people.
    pub message: String,
    /// An object with data that belongs to the code, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Details"))]
    pub details: Option<serde_json::Value>,
}

/// The published shape of `details`: an object, or `null`.
#[cfg(feature = "schema")]
type Details = Option<serde_json::Map<String, serde_json::Value>>;

/// Stable identifiers of issues. Variants arrive with the commands that report them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    /// A file has a key its format does not define.
    KeyUnknown,
    /// A required key is missing.
    KeyMissing,
    /// A value has the wrong type or is not allowed.
    ValueInvalid,
    /// Two skills have the same name.
    SkillDuplicate,
    /// A skill table's key differs from the name in its `SKILL.md`; `details.rename_to` is the
    /// table to write.
    SkillNameMismatch,
    /// A plugin table's key differs from the plugin's own name; `details.rename_to` is the table
    /// to write.
    PluginNameMismatch,
    /// An `exclude-` key, or a plugin's `skills`, names something its plugin or base does not
    /// have.
    ExcludedNotFound,
    /// Two tables give one namespace, or two that differ only in ASCII case.
    NamespaceDuplicate,
    /// An external source of the definition has no entry in `pandra.lock`.
    LockfileEntryMissing,
    /// An entry of `pandra.lock` has no source in the definition.
    LockfileEntryUnused,
    /// An external source differs from its entry in `pandra.lock`.
    LockfileEntryChanged,
    /// `pandra.lock` is at an older version than this Pandra writes; `details.found` and
    /// `details.current` are the two versions.
    LockfileVersionOlder,
    /// A license or notice file that the package format does not allow was left out.
    LicenseFileSkipped,
    /// The package records no source repository; `details.reason` says why.
    ProvenanceOmitted,
    /// A stored package is not approved to run.
    PackageNotApproved,
    /// The configuration cannot be read, so a name decision was made without it.
    ConfigurationUnreadable,
    /// No session matches the selector.
    SessionNotFound,
    /// The selector matches several sessions.
    SessionAmbiguous,
    /// Another run is working in the session.
    SessionBusy,
    /// The quest is running; `details.quest_id` names it.
    QuestBusy,
    /// Another session has the name; `details.session_id` names it.
    SessionNameTaken,
    /// Removing the session would delete a workspace with work in it (a warning).
    WorkspaceProtected,
    /// A session, run, or quest record, or a store record (of the local names, a remote agent, or
    /// an approval), cannot be used (a warning).
    RecordInvalid,
    /// A stored package cannot be read, so a run of it fails (a blocker of `agent list`).
    StoreCorrupt,
    /// The harness's record of the session's conversation is missing or cannot be read, so the
    /// log shows the runs alone (a warning); `details.path` names the record.
    ConversationRecordMissing,
    /// Lines of the harness's record were longer than 16 MiB or not in a format the adapter reads,
    /// and the log left them out (a warning); `details.count` says how many.
    LogEntriesSkipped,
    /// `--tail N` showed fewer than N entries, because together they held more than 64 MiB (a
    /// warning); `details.requested` and `details.shown` give the two numbers.
    LogTailShortened,
    /// The log read the first 256 MiB of the harness's record, the most it reads, and the record
    /// goes on, so the entries after them are left out (a warning); `details.bytes` gives the
    /// bound in bytes.
    LogRecordCut,
    /// A package stays in the store because releasing it failed (a warning).
    PackageKept,
    /// The agent's name is also another installed agent's name or a local name;
    /// `details.references` names them.
    NameShared,
    /// A quest's record and output stay because removing them failed, or because its worktree
    /// holds work (a warning).
    QuestKept,
    /// A quest's workspace stays for the sessions that still work in it (a warning);
    /// `details.path` names it and `details.session_ids` the sessions.
    WorkspaceKept,
    /// A file could not be read; the message names it and the system's error (a warning).
    IoError,
    /// The listing reached the most quest output it reads; `details.quests` holds the IDs of the
    /// quests it left out (a warning).
    QuestListIncomplete,
    /// The workspace directory does not exist.
    WorkspaceNotFound,
    /// The workspace path is not a directory.
    WorkspaceNotDirectory,
    /// The workspace is inside Pandra's data directory.
    WorkspaceInsideDataDir,
    /// `--worktree` cannot make a worktree: no Git repository contains the current directory, it
    /// has no commit yet, or the `git` command is missing.
    WorktreeUnavailable,
    /// The branch a worktree session would start on exists already; `details.branch` names it.
    WorktreeBranchExists,
    /// The parent run named for a nested session does not exist.
    ParentRunNotFound,
    /// A run cannot write Pandra's data directory or use a Unix socket there, with an error a
    /// sandbox gives: in a nested run a read-only file system, a permission denied, or an operation
    /// not permitted; in a top-level run only a read-only file system or an operation not
    /// permitted. Run the command again with the sandbox's escalation or outside the sandbox; a
    /// nested run whose calling agent runs in `read-only` is the user's to run outside the agent.
    HarnessSandboxed,
    /// The nesting of sessions is deeper than allowed.
    NestingDepthExceeded,
    /// The run needs something this version of Pandra does not support.
    NotSupportedYet,
    /// The selected harness has no installation: none is pinned, on `PATH`, or managed.
    HarnessNotFound,
    /// Several harnesses are installed and nothing selects one, so a run that cannot ask would
    /// fail with the error `harness_ambiguous`; `details.candidates` lists them. Listings report
    /// it as a blocker, and a quest's preflight reports it for each member that has no harness,
    /// with the member's agent in `details.agent`.
    HarnessAmbiguous,
    /// A quest has a command, and `bash` is not on `PATH`.
    ShellNotFound,
    /// A pinned version is not installed and cannot be downloaded now; `details.reason` says why.
    HarnessVersionNotInstalled,
    /// A pinned `path` is not an executable file; `details.file` and `details.line` say where it
    /// is set.
    HarnessPathMissing,
    /// The harness's version is older than the oldest its adapter supports, or known not to work.
    HarnessVersionUnsupported,
    /// The harness's version cannot be read.
    HarnessVersionUnknown,
    /// An environment variable the agent requires is not set.
    EnvMissing,
    /// An environment variable the agent declares is one Pandra removes or sets.
    EnvReserved,
    /// Skipping permissions as root, which the harness refuses.
    BypassRequiresNonRoot,
    /// The run has no prompt to send, or a quest that waits for the user was resumed without an
    /// answer.
    PromptMissing,
    /// The package's prompt is not UTF-8.
    PromptInvalid,
    /// The prompt read from standard input is not UTF-8 or is larger than allowed, or a quest's
    /// message would be larger than allowed after expansion.
    PromptInputInvalid,
    /// The harness would read the first prompt as one of its commands; `details.command` names it.
    PromptIsCommand,
    /// Harness arguments repeat flags the adapter passes itself; `details.overlaps` lists them.
    HarnessArgsOverlap,
    /// The output schema is not one self-contained JSON Schema draft-07 object of at most 1 MiB
    /// whose root describes an object, or, for a check's own schema, does not keep `approved` and
    /// each finding's `priority` and `message`.
    OutputSchemaInvalid,
    /// The output schema uses keywords the harness cannot enforce; `details.keywords` lists them.
    OutputSchemaUnsupported,
    /// The model provider is not one the harness offers; `details.providers` lists them.
    ProviderUnsupported,
    /// Permission requests of the harness were denied in a headless run (a warning).
    PermissionDenied,
    /// The agent's background work was still running at the wait's limit and was stopped; the
    /// answer is what the turns gave so far (a warning).
    BackgroundWorkStopped,
    /// A ref names both a branch and a tag, and the branch was taken (a warning);
    /// `details.tag` names the tag.
    RefAmbiguous,
    /// The secret proxy could not serve one connection of the harness (a warning);
    /// `details.origin` and `details.reason` say which and why.
    SecretProxyConnectionFailed,
    /// A substitution origin redirected the harness to another origin, which received only the
    /// placeholder (a warning); `details.origin` and `details.location` name both.
    SecretProxyRedirected,
    /// The configuration file breaks a rule of the specification; `details.file` and
    /// `details.line` say where.
    ConfigurationInvalid,
    /// The target the run selects is not in the configuration.
    TargetNotFound,
    /// The target recorded for a session now names another harness than the session's.
    TargetHarnessMismatch,
    /// `instructions-mode` is `replace` for an agent that has no instructions.
    InstructionsMissing,
    /// The harness would not take the agent's own or the Pandra-level instructions as written in
    /// the run, such as a form it replaces with a file's contents; `details.file` names them.
    InstructionsUndeliverable,
    /// A Pandra-level skill was left out of a run; `details.skill` and `details.path` name it.
    PandraSkillInvalid,
    /// An instruction file of the `home` or `repo` source was left out of a run;
    /// `details.source` and `details.path` name it.
    InstructionsFileSkipped,
    /// The workspace has an MCP configuration file the harness reads on its own (a warning);
    /// `details.file` names it, `details.servers` its servers, `null` when it could not be read,
    /// and `details.identity` the line that shows both.
    WorkspaceMcpServers,
    /// The scan of what the harness loads from the workspace stopped at a bound or could not read
    /// everything (a warning); `details.reason` says why.
    WorkspaceScanIncomplete,
    /// A rule, a hook, or a plugin of the workspace takes a name Pandra gives a file of its own in
    /// the run; `details.file` and `details.name` name it.
    WorkspaceNameTaken,
    /// The workspace has plugins named like the agent's own, which the harness loads in their place
    /// (a warning); `details.items` names each by its `file` and its `name`, and
    /// `details.identity` holds a line for each.
    WorkspaceNamesShared,
    /// A skill the agent's `preload-skills` names is not one the run installs, and was skipped;
    /// `details.skill` names it as written.
    PreloadSkillNotFound,
    /// A client certificate is configured while the secret proxy serves a credential.
    ClientCertWithProxy,
    /// A `harness-features` name the harness does not have.
    HarnessFeaturesUnsupported,
    /// A secret's source has no value at its reference (an error's issue, or a warning when a
    /// secret is registered where its value is not).
    SecretMissing,
    /// A secret's value exists, or should, but cannot be used.
    SecretUnreadable,
    /// A secret's store cannot be used.
    SecretStoreUnavailable,
    /// A required input of an MCP server has no value.
    InputMissing,
    /// An input's value fails its `choices` or `format`, or a header built from it has a control
    /// character.
    InputInvalid,
    /// The selected execution method of an MCP server cannot run; `details.reasons` lists why.
    McpMethodUnsupported,
    /// An argument, environment variable's value, or header value of an MCP server contains `${`, which the
    /// harness would expand.
    McpValueUnsupported,
    /// An MCP server cannot reach the harness as configured, such as an SSE server on a harness
    /// without SSE or an argument the harness would rewrite; `details.servers` names the server
    /// and `details.place` the value.
    McpValueUndeliverable,
    /// An MCP server an ACP client added was left out, because the agent, or the client before,
    /// has a server of that name (a warning); `details.server` names it.
    McpClientServerSkipped,
    /// The MCP servers an ACP client added were left out, because a session in a VM starts no
    /// program or connection of the client's computer (a warning); `details.servers` names each.
    RuntimeMcpNotSupportedInVm,
    /// The harness cannot run in the requested permission mode: whatever its version, when
    /// `details` has `harness`, `permission_mode`, and `modes`; because of an entry in the
    /// session's harness home, in a dry run of a resume, when `details` has only
    /// `permission_mode`.
    PermissionModeUnavailable,
    /// The run's harness cannot deliver an event that a hook of the agent uses; the message names
    /// the hook (its event, its matcher, and its command) and the harness.
    HookEventUnsupported,
    /// The runner an MCP server's method needs is not installed or not configured.
    RunnerMissing,
    /// An MCP server did not connect; `details` has `server`, `status`, `identity`, and
    /// `required`.
    McpServerFailed,
    /// An agent's MCP server has a name that starts with `pandra-answer` or `pandra_answer`, which
    /// are reserved for Pandra's answer tool.
    McpServerNameReserved,
    /// The pinned MCP Registry version is deprecated (a warning).
    McpRegistryVersionDeprecated,
    /// A search left out MCP Registry entries whose name or version breaks the registry's rules
    /// (a warning); `details.count` says how many.
    McpRegistryEntriesSkipped,
    /// A server the MCP Registry matched for a value of `pandra add --mcp` that is not a full name;
    /// `details` holds its `name`, `version`, and `methods`.
    McpRegistryMatch,
    /// An MCP server is assigned a configuration but has no allowed-server record.
    McpServerNotAllowed,
    /// An MCP server differs from its allowed-server record; `details` has `server`, `changed`,
    /// `allowed`, and `current`.
    McpServerChanged,
    /// A configuration's `method` names no method of the server, or a short form names several.
    McpMethodUnknown,
    /// `pandra add --mcp` dropped fields of an MCP Bundle's manifest that nothing in a run reads
    /// (a warning); `details.fields` lists them.
    McpbFieldDropped,
    /// `pandra add --mcp` converted a `uv` MCP Bundle without `uv.lock`, which `pandra build`
    /// needs (a warning); `details.path` is the server's directory, and `details.remediation`
    /// gives the command that creates the lockfile.
    McpbUvLockMissing,
    /// A logical secret is assigned to an input the server does not declare secret.
    InputNotSecret,
    /// A stored package changed since its source was approved; `details.changes` lists what
    /// needs approval.
    PackageChanged,
    /// An MCP server's registry name does not match what the registry serves (a warning).
    RegistryNameDiffers,
    /// The model lacks the requested effort level, so the run goes on at the level the harness
    /// applied (a warning); `details` has `effort`, `applied`, and `levels`.
    EffortAdjusted,
    /// The harness cannot run in the requested `instructions-mode`, so the run goes on in the mode
    /// it can (a warning); `details` has `requested` and `applied`.
    InstructionsModeAdjusted,
    /// A cache another process is using, which `pandra system prune` leaves alone.
    CacheInUse,
    /// Something a command needs must be downloaded, and network access is off; `details.what`
    /// names it.
    OfflineUnavailable,
    /// The store lacks a guild member's pinned package; `details.step` is `pandra guild pull`.
    AgentNotFound,
    /// The guild has a remote member and no `pandra-guild.lock`, or a `path` member's project has
    /// external sources and no `pandra.lock`; `details.step` gives the command that writes it.
    LockfileMissing,
    /// `pandra-guild.lock`, or a `path` member's `pandra.lock`, does not match its file;
    /// `details.step` gives the command that updates it.
    LockfileStale,
    /// A `path` member's `pandra.lock` cannot be read; or a lockfile that `system prune` could not
    /// read or parse within its budget, whose pins it keeps.
    LockfileInvalid,
    /// A `path` member's directory has no `pandra.toml`.
    ProjectNotFound,
    /// A `path` member's `pandra.toml` is not a valid agent definition.
    ProjectInvalid,
    /// Messages that the run's harness had taken were not read, because the turn failed or was
    /// interrupted, or the harness left them queued (a warning); `details.count` says how many.
    /// Resuming the session with them is the remedy.
    MessagesNotRead,
    /// A part a VM run needs is missing and cannot be downloaded now; `details.part` is
    /// `kernel`, `guest`, `image`, or `harness`.
    VmAssetMissing,
    /// The run selects the VM backend, which this machine cannot run; `details.reason` is
    /// `not_mac_os`, `not_apple_silicon`, `os_too_old`, or `virtualization_unavailable`.
    BackendUnsupported,
    /// The running binary is not signed with the virtualization entitlement a VM needs;
    /// `details.binary` names it.
    VmEntitlementMissing,
    /// A directory a VM run would share with the guest is or contains one of Pandra's own
    /// directories, or, for a Git directory, lies inside one;
    /// `details` holds the `path` shared, the `share` (`workspace` or `git`), Pandra's directory
    /// it is, contains, or lies inside (`contains`), and its `kind` (`data`, `configuration`, or
    /// `cache`).
    VmWorkspaceTooBroad,
    /// An MCP server of the agent is distributed as an OCI image, which a VM cannot run;
    /// `details.server` names it.
    VmServerUnsupported,
    /// A warning: a VM run's network refused a destination; `details` is a
    /// `RefusedDestination`, with the `host`, the `port` (`null` for a name refused at lookup),
    /// and the `allow_command` that allows it for the session, or `null` when allowing it would
    /// not help.
    DestinationRefused,
    /// The configuration selects the VM backend for a quest's member, and a quest does not run
    /// members in a VM; `details.agent` is the member's identity and `details.member` its name.
    VmQuestUnsupported,
    /// A warning: a VM run's guest sent a placeholder of the run's to a host it is not bound
    /// to, which got it unchanged; `details.host` names the host, never the placeholder.
    PlaceholderMisplaced,
    /// The host's login that a VM run uses has expired, or cannot be read or parsed;
    /// `details.harness` names the harness.
    VmLoginExpired,
    /// The host's login cannot be used in a VM, since it cannot work with a placeholder or lies
    /// outside the harness's login store; `details.harness` names the harness.
    VmLoginUnsupported,
    /// A login the harness keeps, such as Claude Code's Console key, that Pandra cannot hand to
    /// the run (a warning); `details` has `harness` and `remediation`.
    HarnessLoginUnused,
    /// A sign-in made inside a TUI run holds only for its session (a warning); `details` has
    /// `harness` and `remediation`.
    HarnessLoginInSession,
}

/// Stable identifiers of errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The command line is not valid.
    UsageError,
    /// The directory has no `pandra.toml`.
    ProjectNotFound,
    /// `pandra init` found a `pandra.toml` already.
    ProjectExists,
    /// `pandra.toml` is not a valid agent definition.
    ProjectInvalid,
    /// No valid agent name can be derived, so one has to be given.
    NameRequired,
    /// `pandra.lock` or `pandra-guild.lock` cannot be read.
    LockfileInvalid,
    /// `pandra.lock` does not match the definition, or `pandra-guild.lock` the guild file.
    LockfileStale,
    /// A source of the definition cannot be read or is not allowed.
    SourceInvalid,
    /// A source cannot be taken as a plugin.
    PluginInvalid,
    /// A chain of bases comes back to a project it started from.
    BaseCycle,
    /// A chain of bases is deeper than 4.
    BaseChainTooDeep,
    /// The project's Git repository has its work tree elsewhere, as `core.worktree` can set it.
    RepositoryUnsupported,
    /// The package would break the package format.
    PackageInvalid,
    /// The package has more entries or bytes than allowed.
    PackageTooLarge,
    /// The command needs something this version of Pandra does not support yet.
    NotSupportedYet,
    /// Reading or writing a file failed.
    IoError,
    /// The command was interrupted, or the user answered no to a question it needs or cancelled
    /// one; nothing was changed.
    Interrupted,
    /// The configuration file named explicitly does not exist.
    ConfigurationNotFound,
    /// The store has no agent for the reference.
    AgentNotFound,
    /// An OCI reference has neither a tag nor a digest.
    ReferenceWithoutTag,
    /// The local name is in use, such as by the configuration.
    NameInUse,
    /// A reference pins a local name to a digest, and the name refers to another package now.
    NameMoved,
    /// A digest is recorded under several identities.
    AmbiguousDigest,
    /// A bare name is the name of several installed agents; `details.references` names
    /// each installed reference.
    AgentAmbiguous,
    /// Sessions still use the package.
    PackageInUse,
    /// A stored package has no identity that refers to it.
    PackageWithoutIdentity,
    /// The reference does not name an agent in the store, such as a project directory.
    NotAStoredAgent,
    /// The package file is not a valid package.
    PackageFileInvalid,
    /// A path is not allowed or cannot be used.
    PathInvalid,
    /// A package in the store cannot be read: its files are not a valid package or no longer have
    /// its digest.
    StoreCorrupt,
    /// No session matches the selector.
    SessionNotFound,
    /// The selector matches several sessions.
    SessionAmbiguous,
    /// No quest has the ID or prefix.
    QuestIdNotFound,
    /// The ID prefix matches several quests.
    QuestAmbiguous,
    /// Another run is working in the session.
    SessionBusy,
    /// The quest is running.
    QuestBusy,
    /// The quest completed: its resume has no `--prompt` to carry it out again with, or it completed
    /// while the resume prepared.
    QuestCompleted,
    /// The quest's definition changed since it started.
    QuestChanged,
    /// The session cannot be used.
    SessionUnavailable,
    /// The session is being removed.
    SessionRemoving,
    /// Another session has the name.
    SessionNameTaken,
    /// The command needs a session and none was given.
    SessionRequired,
    /// Removing the session would delete a workspace with work in it; `--force` overrides it.
    WorkspaceProtected,
    /// Removing the session stopped part way after it changed something; running the command
    /// again finishes it.
    RemovalIncomplete,
    /// The command asks for a confirmation and nobody can be asked; `--yes` answers it.
    ConfirmationRequired,
    /// The run's control protocol version is not supported by this client.
    ProtocolUnsupported,
    /// No run matches the identifier.
    RunNotFound,
    /// A number given with `--item` is past the last entry the log read of the session;
    /// `details.requested` is the first such number and `details.last` the last entry read, or
    /// `null` when the log read none. The log reads at most the first 256 MiB of the harness's
    /// record, so past them an entry with a larger number can exist.
    LogEntryNotFound,
    /// The run did not stop in time.
    StopTimeout,
    /// `session send` found no run working on the session, or a run that is stopping or whose
    /// last turn has ended; an idle session's remediation resumes it with the message.
    SessionNotRunning,
    /// `session send` reached a TUI run or an ACP endpoint, which takes no message.
    SessionNotHeadless,
    /// The run did not begin handing the message to its harness within 60 seconds, and dropped
    /// it unsent; sending it again is safe.
    SendTimeout,
    /// The message may have reached the harness, and no answer came: the harness did not answer
    /// within 60 seconds, the run ended first, or the connection to the run ended. Before the
    /// message is sent again, `pandra logs` shows whether the agent read it.
    SendUnconfirmed,
    /// A record cannot be used: a session, run, or quest record, or a store record (of the local
    /// names, a remote agent, or an approval). A store record's error names the record's file in
    /// `details.record`. The error's steps, when it has any, remove what cannot be used.
    RecordInvalid,
    /// The session's workspace no longer exists.
    WorkspaceMissing,
    /// The session's package is no longer in the store.
    PackageMissing,
    /// The checks before a run found problems; `issues` lists them.
    PreflightFailed,
    /// The harness could not be started.
    LaunchFailed,
    /// `--detach` could not move the run or the quest to the background; `details` names the
    /// session and the run when the run had started, or the quest (`quest_id`) once a quest has its
    /// ID.
    DetachFailed,
    /// The harness reported a failed turn.
    HarnessFailed,
    /// The harness exited before it ended the turn.
    HarnessExited,
    /// The harness wrote something its protocol does not allow.
    HarnessProtocolError,
    /// The harness has no login to use.
    HarnessNotLoggedIn,
    /// The harness's credential was rejected.
    HarnessAuthenticationFailed,
    /// The session's conversation was started with another model provider than the run's,
    /// which the harness does not switch; a new session continues instead.
    HarnessProviderMismatch,
    /// The harness rejected the model the run asked for.
    HarnessModelNotFound,
    /// The harness did not trust a hook Pandra gave it, so the run would lose the hook; the
    /// message names the hook or the harness's reason.
    HookTrustFailed,
    /// The harness did not put the requested permission mode in effect.
    PermissionModeUnavailable,
    /// The final answer does not match the output schema; `details.answer` holds the raw answer
    /// and `details.errors` what failed.
    OutputSchemaMismatch,
    /// The definition has external sources and there is no `pandra.lock`, or the guild has a
    /// remote member and there is no `pandra-guild.lock`.
    LockfileMissing,
    /// Content does not have the digest the lockfile or the definition pins.
    DigestMismatch,
    /// The pinned commit is no longer where the source's ref points, or the server no longer has
    /// it.
    RevisionNotFound,
    /// The remote has no branch or tag of the name.
    RefNotFound,
    /// A Git reference's `@ref` names both a tag and a branch; `details.candidates` lists the
    /// full ref names that pick one.
    RefAmbiguous,
    /// The source's server cannot be reached, or it refused the request.
    SourceUnreachable,
    /// A Git source needs the `git` command, and none is on `PATH`.
    GitNotFound,
    /// The command needs the network, and network access is off.
    OfflineUnavailable,
    /// A download or a fetched selection is larger than allowed.
    SourceTooLarge,
    /// A downloaded archive cannot be read, or has an entry that is not allowed.
    ArchiveInvalid,
    /// The selected part of a Git source contains a submodule.
    SubmoduleUnsupported,
    /// The selected part of a Git source contains a Git LFS pointer.
    LfsUnsupported,
    /// The source holds several skills and none was chosen; `details.skills` lists them.
    SkillAmbiguous,
    /// The source has no skill of the name or path given.
    SkillNotFound,
    /// No component of the definition matches the selector.
    ComponentNotFound,
    /// The selector matches several components of the definition.
    ComponentAmbiguous,
    /// The definition has a prompt already.
    PromptExists,
    /// The trusted certificates cannot be loaded.
    TrustStoreInvalid,
    /// A proxy variable is not a valid proxy URL.
    ProxyInvalid,
    /// A secret's source has no value at its reference.
    SecretMissing,
    /// A secret's value exists, or should, but cannot be used.
    SecretUnreadable,
    /// A secret's store cannot be used: not installed, not signed in, locked, or unreachable.
    SecretStoreUnavailable,
    /// The secret proxy could not start.
    SecretProxyFailed,
    /// The configuration file breaks a rule of the specification; `issues` lists every problem.
    ConfigurationInvalid,
    /// The target the run selects is not in the configuration.
    TargetNotFound,
    /// The target recorded for a session now names another harness than the session's.
    TargetHarnessMismatch,
    /// A nested invocation tried something only a top-level invocation may do.
    NestedRefused,
    /// A nested invocation asked for a mode that only a top-level invocation can carry out, such
    /// as `--detach` under a TUI run or an ACP endpoint, or a quest's `--detach`.
    NestedModeUnsupported,
    /// The run that started a nested invocation is not a running run of its owner, or its owner
    /// cannot be reached.
    ParentRunNotFound,
    /// A run has 4 detached children already, the most it can have at once.
    DetachedChildrenExceeded,
    /// A run cannot write Pandra's data directory or use a Unix socket there, with an error a
    /// sandbox gives: in a nested run a read-only file system, a permission denied, or an operation
    /// not permitted; in a top-level run only a read-only file system or an operation not
    /// permitted. Run the command again with the sandbox's escalation or outside the sandbox; a
    /// nested run whose calling agent runs in `read-only` is the user's to run outside the agent.
    HarnessSandboxed,
    /// The configuration file changed while a copy of it was being edited, or, for a save a
    /// frontend previewed, since its preview, in the file or in what an MCP server would receive.
    ConfigurationChanged,
    /// A value was offered to a secret store Pandra does not write.
    SecretStoreReadOnly,
    /// No secret value was given, or it cannot be read without echoing it.
    SecretValueMissing,
    /// A required MCP server did not connect.
    McpServerFailed,
    /// An agent's MCP server has a name that starts with `pandra-answer` or `pandra_answer`, which
    /// are reserved for Pandra's answer tool.
    McpServerNameReserved,
    /// The MCP Registry answered with an unexpected status or a body that does not read.
    McpRegistryError,
    /// The MCP Registry does not serve the server version.
    McpRegistryEntryNotFound,
    /// An MCP server offers several supported methods and none was chosen.
    McpMethodRequired,
    /// No execution method of the MCP server can run.
    McpNoSupportedMethod,
    /// The selected execution method is not among the new version's supported methods.
    McpMethodGone,
    /// The `[mcp-servers]` table name holds another server.
    McpNameTaken,
    /// A value of `pandra add --mcp` without `/` is a search term, and no server could be chosen
    /// from its matches (no terminal, `--json`, `--no-interactive`, or a nested invocation).
    McpServerNotNamed,
    /// `pandra schema` embeds no schema with the given name.
    SchemaNotFound,
    /// An MCP configuration that an agent uses, removed without --force.
    McpConfigurationInUse,
    /// `--server` names no MCP server of the agent.
    McpServerUnknown,
    /// An input the server does not declare is named, or a required one is missing.
    InputUnknown,
    /// The registry refused the credentials, or asked for some that Pandra does not have.
    RegistryUnauthorized,
    /// The registry accepted the credentials but denies access to the repository.
    RegistryDenied,
    /// The registry does not serve the reference, or hides a private one from the login used.
    RegistryNotFound,
    /// The registry cannot be reached, or kept failing until the retries ran out.
    RegistryUnreachable,
    /// The registry refused an upload or a manifest; `details` carries its message.
    RegistryRejected,
    /// The registry serves something other than one agent package.
    NotAnAgentPackage,
    /// Docker's configuration names a credential helper that is not installed.
    CredentialHelperMissing,
    /// A credential helper failed.
    CredentialHelperFailed,
    /// Several references hold the package; `details.references` lists them.
    SeveralReferences,
    /// The record of the agent's installed reference and pins would be larger than Pandra reads
    /// back.
    RecordTooLarge,
    /// No approval covers the reference.
    ApprovalNotFound,
    /// The harness version is known to be incompatible with Pandra and cannot be installed.
    HarnessVersionUnsupported,
    /// The harness has no build for this platform, or its build cannot run here.
    HarnessPlatformUnsupported,
    /// A harness release does not match its manifest.
    HarnessVerificationFailed,
    /// Downloading a harness release failed; `details.status` holds the HTTP status or `null`.
    HarnessDownloadFailed,
    /// The managed version to remove is not installed.
    HarnessInstallationNotFound,
    /// Several harnesses are installed and none is selected; `details.candidates` lists them.
    HarnessAmbiguous,
    /// The harness would read the prompt as one of its commands; `details.command` names it. The
    /// prompt was not sent.
    PromptIsCommand,
    /// The workspace holds more skills of other tools than a launch can disable.
    WorkspaceSkillsTooMany,
    /// An MCP server's value cannot reach it as configured on this harness; `details.servers`
    /// names the servers.
    McpValueUndeliverable,
    /// `pandra sync` prepared what it could, and the items `issues` lists are missing, each with
    /// the command that installs it; from `pandra guild sync`, `details.members` gives each
    /// member's outcome, as `guild-outcome` does.
    SyncIncomplete,
    /// No `pandra-guild.toml` was found; the message names the directories searched.
    GuildNotFound,
    /// `pandra-guild.toml` or a quest file it names is invalid, or a `path` member, a quest's
    /// `path`, or a step's or a check's `output-schema` leads out of its directory.
    GuildInvalid,
    /// A name given to a `pandra guild` command is not a member; the message lists the members.
    MemberNotFound,
    /// A member that a profile or a step or check of a quest names cannot be removed; the message
    /// names each.
    MemberInUse,
    /// The name given to `pandra quest run` is not a quest; the message lists the quests.
    QuestNotFound,
    /// The profile a pandra guild or pandra quest command was given is not a profile of the
    /// guild; the message says where the name came from and lists the profiles.
    ProfileNotFound,
    /// A check still did not approve after its step was sent back `max-retries` times; the
    /// message names the checks that did not approve and those that never started behind them.
    /// `details.checks` holds the whole last output of every check whose last verdict asked for
    /// changes, and `details.not_started` the names of the checks that never started.
    QuestChecksFailed,
    /// A field that a quest's template or a step's `next` names is missing from a step's output, or is a
    /// field of something that is not an object.
    QuestFieldMissing,
    /// A step's `next` failed the quest with `to = "fail"`; `details` holds the step's name and
    /// output.
    QuestFailedByStep,
    /// A command step's script failed, or was stopped for writing too much on stdout; the message
    /// is the report, and `details` holds the step's name, the status, the script, and the output
    /// the report shows.
    QuestCommandFailed,
    /// A command other than `skill` and `version` ran inside a microVM guest, where a run cannot
    /// start other agents.
    NotAvailableInVm,
    /// A part a VM run needs (the kernel, the guest binary, the image, or the harness's Linux
    /// build) is missing and cannot be downloaded now, or cannot be used; an issue names each
    /// part, `vm_asset_missing` for one that is missing and `record_invalid` or `io_error` for one
    /// whose record or file cannot be read.
    VmAssetMissing,
    /// An image cannot be a VM's root disk: it is not built from Pandra's base image, has no
    /// `linux/arm64` image, or is past a limit or not an image Pandra can unpack.
    VmImageUnsupported,
    /// The volume of the data directory cannot clone files, which a VM disk needs;
    /// `details.path` names the data directory.
    VmDiskCloneUnsupported,
    /// The VM disk of the session is in use by another run; `details` holds the `session_id`,
    /// the `run` that holds it when known, and the session it is `shared_with`.
    VmDiskBusy,
    /// The VM did not start, or its guest did not answer in time; `details.console` holds the
    /// console's last lines.
    VmStartFailed,
    /// A host port a VM run publishes cannot be bound, in use above all; `details` holds the
    /// `host_port` and the `guest_port`.
    VmPortInUse,
    /// The host's login that a VM run uses has expired, or cannot be read or parsed; the user
    /// signs in again with pandra harness login, or uses a target with an API key.
    VmLoginExpired,
}

/// Who failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Pandra itself.
    Pandra,
    /// The agent harness.
    Harness,
}

/// One step that fixes a failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemediationStep {
    /// The command to run; `null` for a step that is not one command, such as installing a
    /// program, which `description` says how to do.
    pub command: Option<String>,
    /// Whether an AI agent must leave this step to the user.
    pub needs_user: bool,
    /// What the step does.
    pub description: String,
}

/// The failure of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ErrorObject {
    /// A stable identifier of the failure.
    pub code: ErrorCode,
    /// Who failed.
    pub origin: Origin,
    /// What went wrong, for people.
    pub message: String,
    /// Every problem found together.
    pub issues: Vec<Issue>,
    /// An object with data that belongs to the code, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Details"))]
    pub details: Option<serde_json::Value>,
    /// The steps that fix the failure, in order.
    pub remediation: Vec<RemediationStep>,
}

/// What a failing command prints instead of its normal document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = ErrorDocument::example()))]
pub struct ErrorDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The failure.
    pub error: ErrorObject,
}

impl ErrorDocument {
    /// A usage error document with the given message and no issues, details, or remediation.
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            error: ErrorObject {
                code: ErrorCode::UsageError,
                origin: Origin::Pandra,
                message: message.into(),
                issues: Vec::new(),
                details: None,
                remediation: Vec::new(),
            },
        }
    }

    #[cfg(feature = "schema")]
    fn example() -> Self {
        Self::usage("unrecognized subcommand 'bild'")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_details_serialize_as_null_in_the_documented_order() {
        let mut document = ErrorDocument::usage("m");
        document.error.issues.push(Issue {
            code: IssueCode::KeyUnknown,
            message: "k".to_owned(),
            details: None,
        });
        assert_eq!(
            serde_json::to_string(&document).expect("a document serializes"),
            r#"{"schema_version":"1.0","error":{"code":"usage_error","origin":"pandra","message":"m","issues":[{"code":"key_unknown","message":"k","details":null}],"details":null,"remediation":[]}}"#
        );
    }
}
