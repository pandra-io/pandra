//! The documents of `pandra system`.

use serde::{Deserialize, Serialize};

use super::SessionPruneDocument;
use crate::{Issue, RemediationStep};

/// What `pandra system prune --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = SystemPruneDocument::example()))]
pub struct SystemPruneDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// How many things of each kind were removed.
    pub removed: PrunedCounts,
    /// The bytes the removed things took.
    pub reclaimed_bytes: u64,
    /// What removing the sessions did, with `--sessions`; `null` without it.
    pub sessions: Option<SessionPruneDocument>,
    /// The sessions `--sessions` would also remove, when prune ran without it; `null` with
    /// `--sessions`, when prune was declined, when it would remove no session, and while a session
    /// record cannot be used, when the count is unknown.
    pub sessions_kept: Option<SessionsKept>,
    /// What prune left alone because another process used it, and why.
    pub skipped: Vec<Issue>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The sessions that `pandra system prune` kept and `--sessions` would remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionsKept {
    /// How many sessions `pandra session prune` would remove.
    pub sessions: u32,
    /// The step that removes them: `pandra system prune --sessions`.
    pub remediation: Vec<RemediationStep>,
}

/// How many things of each kind `pandra system prune` removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrunedCounts {
    /// Stored packages that no local name, reference, or session held.
    pub packages: u32,
    /// Pins whose lockfile is gone or no longer names their package.
    pub pins: u32,
    /// Agent environments that no session uses.
    pub environments: u32,
    /// Asset generations of an agent environment that no session uses.
    pub generations: u32,
    /// Materialized sources that no stored package refers to.
    pub sources: u32,
    /// Versions of Pandra's own tools that it no longer pins.
    pub tool_versions: u32,
    /// Leftovers of interrupted writes and of runs whose owner is gone.
    pub leftovers: u32,
    /// Cached downloads.
    pub cached_downloads: u32,
    /// Cached Git repositories.
    pub git_caches: u32,
    /// Environments uv built for bundled MCP servers that no session's package carries.
    pub mcp_environments: u32,
    /// VM disks, images, kernels, and guest binaries that nothing uses.
    pub vm_parts: u32,
}

#[cfg(feature = "schema")]
impl SystemPruneDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: PrunedCounts {
                packages: 1,
                pins: 1,
                environments: 2,
                generations: 1,
                sources: 3,
                tool_versions: 0,
                leftovers: 4,
                cached_downloads: 5,
                git_caches: 1,
                mcp_environments: 1,
                vm_parts: 2,
            },
            reclaimed_bytes: 412_000_000,
            sessions: None,
            sessions_kept: Some(SessionsKept {
                sessions: 2,
                remediation: vec![RemediationStep {
                    command: Some("pandra system prune --sessions".to_owned()),
                    needs_user: true,
                    description: "remove them too".to_owned(),
                }],
            }),
            skipped: Vec::new(),
            warnings: Vec::new(),
        }
    }
}
