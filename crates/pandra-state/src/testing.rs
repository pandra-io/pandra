//! Records for tests, with every field a test does not name set to a fixed value, so that a new
//! field changes these functions instead of every test that builds a record. A test sets what it
//! checks with struct-update syntax, as in
//! `SessionRecord { state: SessionState::Active, ..session_record(data, id) }`.
//!
//! Production code builds its records in full, so the compiler makes it set each new field;
//! these functions exist only in this crate's tests and under the `test-util` feature.

use std::path::Path;
use std::time::{Duration, SystemTime};

use pandra_package::Digest;
use pandra_protocol::{
    AddedRun, HarnessKind, Identity, InteractionMode, QuestId, RunId, SessionId, SessionState,
    Timestamp, Usage,
};

use crate::{
    AgentRef, EffectiveConfig, NestedLimits, PackageApproval, QuestDefinition, QuestRecord,
    RunAncestry, RunRecord, SessionRecord, WorkspaceKind, WorkspaceOwner, WorkspaceRecord,
    generated_workspace_dir,
};

/// When the records of [`session_record`] and [`run_record`] start: 2026-11-09T06:12:03Z, in
/// seconds after the epoch.
const STARTED_SECS: u64 = 1_794_204_723;

fn started() -> Timestamp {
    Timestamp::from_system_time(SystemTime::UNIX_EPOCH + Duration::from_secs(STARTED_SECS))
}

/// The record of an idle session `id` of the agent `ghcr.io/acme/reviewer` on Claude Code, which
/// works in its own generated workspace under `data_dir` and has no conversation, name, target,
/// or anything else that only some sessions have.
///
/// # Panics
///
/// When the workspace's path is not UTF-8.
pub fn session_record(data_dir: &Path, id: SessionId) -> SessionRecord {
    let started = started();
    let workspace = generated_workspace_dir(data_dir, &WorkspaceOwner::Session(id));
    SessionRecord {
        id,
        name: None,
        created_at: started,
        updated_at: started,
        state: SessionState::Idle,
        removal: None,
        owner: None,
        agent: AgentRef {
            identity: Identity::Oci("ghcr.io/acme/reviewer".to_owned()),
            package_digest: Digest::sha256(b"package"),
            approval: PackageApproval::default(),
        },
        target: None,
        harness: HarnessKind::ClaudeCode,
        instructions_mode: None,
        added_instructions: Vec::new(),
        preload: None,
        environment: None,
        generation: None,
        conversation: None,
        resumable: false,
        workspace: WorkspaceRecord {
            path: workspace.to_str().expect("a UTF-8 path").to_owned(),
            kind: WorkspaceKind::Generated,
        },
        lineage: None,
        ancestry: None,
        runs: Vec::new(),
        shares_with: None,
        workspace_quest: None,
        vm: None,
        guild: None,
    }
}

/// The record of a headless run `id` at the root of its tree, under the default nested limits,
/// owned by the process 1 and still running, with no socket, launch, session, or guild.
pub fn run_record(id: RunId) -> RunRecord {
    RunRecord {
        id,
        interaction: InteractionMode::Headless,
        started_at: started(),
        ended_at: None,
        outcome: None,
        exit_code: None,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: None,
        },
        owner_pid: 1,
        socket: None,
        launch: None,
        ancestry: RunAncestry::root(id),
        active_session: None,
        sessions_created: Vec::new(),
        sessions_activated: Vec::new(),
        pandra_skill: false,
        effective: EffectiveConfig::default(),
        nested: NestedLimits::default(),
        runtime_mcp_servers: Vec::new(),
        added: AddedRun::default(),
        pandra_version: "0.1.0".to_owned(),
        guild: None,
        skills: Vec::new(),
        vm: None,
    }
}

/// The record of the quest `change` carried out as `id` from `/nonexistent/pandra-guild.toml`
/// by this process, in the external directory `/nonexistent/app`, with no profile, an empty
/// definition, and no `--rm`.
///
/// # Panics
///
/// When `change` is not a valid quest name.
pub fn quest_record(id: QuestId) -> QuestRecord {
    QuestRecord {
        id,
        name: "change".parse().expect("a quest name"),
        guild: "/nonexistent/pandra-guild.toml".to_owned(),
        guild_identity: "/nonexistent/pandra-guild.toml".to_owned(),
        profile: None,
        started_at: Timestamp::from_system_time(SystemTime::UNIX_EPOCH),
        owner_pid: std::process::id(),
        socket: "/nonexistent/quest.sock".to_owned(),
        control: RunId::from_random_bytes([1; 16]),
        workspace: WorkspaceRecord {
            path: "/nonexistent/app".to_owned(),
            kind: WorkspaceKind::External,
        },
        definition: QuestDefinition {
            table: Digest::sha256(b""),
            schemas: std::collections::BTreeMap::new(),
        },
        remove: false,
    }
}
