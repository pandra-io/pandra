//! Run records: the facts of one run as a whole, written by the process that owns it.

use std::collections::BTreeMap;

use pandra_protocol::{
    AddedRun, Backend, HarnessKind, InteractionMode, McpUse, Outcome, PermissionMode,
    RunGuildLabel, RunId, RunSkills, RunVm, RuntimeMcpServer, SessionId, Timestamp, Usage,
};
use serde::{Deserialize, Serialize};

use crate::record::{MAX_RECORD_BYTES, written_len};

/// The record of one run, at `<data>/run/<run ID>.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    /// The run's ID, which must match the file's name.
    pub id: RunId,
    /// How the harness is driven.
    pub interaction: InteractionMode,
    /// When the run started.
    pub started_at: Timestamp,
    /// When it ended; `None` while it runs.
    pub ended_at: Option<Timestamp>,
    /// How it ended; `None` while it runs.
    pub outcome: Option<Outcome>,
    /// The harness's exit code; `None` while it runs, or when the harness was never seen to exit.
    pub exit_code: Option<i32>,
    /// What the run used, as the harness reported it.
    pub usage: Usage,
    /// The process ID of the Pandra process that owns the run.
    pub owner_pid: u32,
    /// The owner's control socket, once it listens.
    pub socket: Option<String>,
    /// The launched harness's process, once it started.
    pub launch: Option<LaunchRecord>,
    /// Where the run sits in a tree of nested invocations.
    pub ancestry: RunAncestry,
    /// The session the run works on now.
    pub active_session: Option<SessionId>,
    /// The sessions the run created, in order.
    pub sessions_created: Vec<SessionId>,
    /// The sessions the run worked on, in the order it first did.
    pub sessions_activated: Vec<SessionId>,
    /// Whether Pandra's own skill was added to the harness home.
    pub pandra_skill: bool,
    /// The configuration the run used, as far as it can be recorded.
    pub effective: EffectiveConfig,
    /// The nested limits of the run's tree: the root's, copied by every child, so that a child
    /// cannot raise them with a configuration of its own.
    #[serde(default)]
    pub nested: NestedLimits,
    /// The MCP servers an ACP client added to the run.
    #[serde(default)]
    pub runtime_mcp_servers: Vec<RuntimeMcpServer>,
    /// The Pandra-level instructions and skills the run got.
    pub added: AddedRun,
    /// The Pandra that ran it, such as `0.1.0`.
    pub pandra_version: String,
    /// The guild file and member, and the quest and turn, of the `guild run` or `quest run`
    /// that started the run; absent for any other run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guild: Option<RunGuildLabel>,
    /// The skills of each session's conversation as of the run's end, for the sessions whose
    /// lists are known and fit the record; empty while the run runs.
    #[serde(default)]
    pub skills: Vec<SessionSkills>,
    /// The VM of a run on the VM backend, written once before its harness starts; absent for a
    /// run on the host. Boxed, so the runs that hold a record stay small.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm: Option<Box<RunVm>>,
}

impl RunRecord {
    /// The backend the run ran on: `vm` exactly when it has a VM.
    pub fn backend(&self) -> Backend {
        if self.vm.is_some() {
            Backend::Vm
        } else {
            Backend::Host
        }
    }
}

/// The skills of one session's conversation as of a run's end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSkills {
    /// The session.
    pub session_id: SessionId,
    /// Its lists.
    pub skills: RunSkills,
}

/// What a name of a list takes in a written run record beyond its own bytes: its quotes, its
/// comma, its line end, and two spaces of indentation a level, at most twelve levels deep.
const NAME_OVERHEAD_BYTES: usize = 32;

/// What an object takes in a written run record beyond its names: the session's ID, the field
/// names, and the brackets around them.
const OBJECT_OVERHEAD_BYTES: usize = 256;

/// What the end of a run adds to its record after the skills are counted: its outcome, exit code,
/// usage, and end time.
const RUN_END_BYTES: usize = 1024;

impl SessionSkills {
    /// An upper bound on the bytes the object takes in a run record as it is written: each name's
    /// bytes and 32 more for its quotes, comma, line end, and indentation, and 256 for the
    /// session's ID and the field names. Skill names need no escape in JSON.
    #[must_use]
    pub fn record_bytes(&self) -> usize {
        let lists = &self.skills;
        [
            &lists.loaded,
            &lists.preloaded,
            &lists.not_loaded,
            &lists.loaded_in_run,
        ]
        .into_iter()
        .flatten()
        .map(|name| name.len() + NAME_OVERHEAD_BYTES)
        .sum::<usize>()
            + OBJECT_OVERHEAD_BYTES
    }
}

/// How runs may nest below a root run, as its configuration set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NestedLimits {
    /// The deepest a run may nest: the number of runs above it.
    pub max_depth: u32,
}

/// One level of nesting: the configuration's default.
impl Default for NestedLimits {
    fn default() -> Self {
        Self { max_depth: 1 }
    }
}

impl RunRecord {
    /// The skills of `session`'s conversation as of the run's end, or `None` when the record keeps
    /// none for it: the run still runs, the lists are unknown, or they did not fit the record.
    #[must_use]
    pub fn skills_of(&self, session: &SessionId) -> Option<&RunSkills> {
        self.skills
            .iter()
            .find(|kept| kept.session_id == *session)
            .map(|kept| &kept.skills)
    }

    /// What the record leaves for its `skills`, counted by [`SessionSkills::record_bytes`], of the
    /// 4 MiB a reader reads: that less the record as written without them and less 1,024 bytes for
    /// what the end of the run adds.
    #[must_use]
    pub fn skills_room(&self) -> usize {
        let without = Self {
            skills: Vec::new(),
            ..self.clone()
        };
        usize::try_from(MAX_RECORD_BYTES)
            .unwrap_or(usize::MAX)
            .saturating_sub(written_len(&without) + RUN_END_BYTES)
    }

    /// The first rule of a consistent run record that this one breaks, or `None`.
    pub(super) fn broken_rule(&self) -> Option<&'static str> {
        (self.ancestry.parent_run.is_none() != (self.ancestry.depth == 0))
            .then_some("a run has a parent run exactly when its depth is above 0")
    }
}

/// The process of a launched harness. A run that takes the session later stops the harness when
/// it still runs: the ID together with the start time names the process, so a reused ID is
/// never signalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRecord {
    /// The harness's process ID, which is also the ID of its process group.
    pub pid: u32,
    /// The process's start time as the operating system reports it, only ever compared with what
    /// it reports later for the same ID; empty when it could not be read.
    pub started_at: String,
}

/// Where a run sits in a tree of nested invocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAncestry {
    /// The run whose agent started this one, or `None` at the root.
    pub parent_run: Option<RunId>,
    /// The session the parent run had active when this one started.
    pub parent_session: Option<SessionId>,
    /// The run at the root of the tree, which is this run itself at the root.
    pub root_run: RunId,
    /// How many runs are above this one: 0 at the root.
    pub depth: u32,
}

impl RunAncestry {
    /// The ancestry of the run `id` at the root of its tree: no parent, and `id` as its own root.
    #[must_use]
    pub fn root(id: RunId) -> Self {
        Self {
            parent_run: None,
            parent_session: None,
            root_run: id,
            depth: 0,
        }
    }
}

/// The configuration a run used, limited to fields that cannot hold a secret, an argument's value,
/// or prompt text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfig {
    /// The harness.
    pub harness: Option<HarnessKind>,
    /// The harness executable's path.
    pub harness_path: Option<String>,
    /// The harness's version.
    pub harness_version: Option<String>,
    /// The permission mode in effect.
    pub permission_mode: Option<PermissionMode>,
    /// The model.
    pub model: Option<String>,
    /// The reasoning effort.
    pub effort: Option<String>,
    /// The model provider.
    pub provider: Option<String>,
    /// How many arguments were passed to the harness after `--`; their values are never recorded.
    pub harness_args: u32,
    /// The SHA-256 of the output schema, never the schema itself.
    pub output_schema_sha256: Option<String>,
    /// The agent environment's identity.
    pub environment: Option<String>,
    /// The generation of the agent environment the run launched from.
    pub generation: Option<String>,
    /// How each MCP server of the agent was configured, by server name; empty in records written
    /// before MCP configurations existed.
    #[serde(default)]
    pub mcp_configurations: BTreeMap<String, McpUse>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_configurations_default_to_empty() {
        let older = serde_json::json!({
            "harness": null, "harness_path": null, "harness_version": null,
            "permission_mode": null, "model": null, "effort": null, "provider": null,
            "harness_args": 0, "output_schema_sha256": null, "environment": null,
            "generation": null,
        });
        let effective: EffectiveConfig = serde_json::from_value(older).expect("an older record");
        assert_eq!(effective.mcp_configurations, BTreeMap::new());
    }
}
