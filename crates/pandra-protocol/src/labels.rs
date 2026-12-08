//! What a session or a run that a guild started records of the guild: the guild file, the
//! member, the profile, and for a quest's session the quest, its attempt, and the step.
//!
//! A run's label is a session's label plus the step's turn, so each field is declared once and
//! flattened into both, which keeps their JSON the same object.

use pandra_package::AgentName;
use serde::{Deserialize, Serialize};

use crate::QuestId;

/// The guild that created a session: the guild file, the member, and the quest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildLabel {
    /// The guild file, the member, and the profile.
    #[serde(flatten)]
    pub guild: MemberLabel,
    /// The quest whose step the session works on, or `null` for a session of `guild run`.
    pub quest: Option<QuestLabel>,
}

/// The guild file, the member a session or a run runs, and the profile it applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MemberLabel {
    /// The absolute path of the guild file.
    pub file: String,
    /// The guild file's identity: its path in the repository's main worktree when it lies in a
    /// linked worktree, otherwise the same as file.
    pub identity: String,
    /// The member the session or the run runs.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub member: AgentName,
    /// The guild profile the run applied, or null.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub profile: Option<AgentName>,
}

/// The quest, its attempt, and the step or check a session works on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuestLabel {
    /// The quest's name in the guild file.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub name: AgentName,
    /// The ID of the quest's carrying-out.
    pub id: QuestId,
    /// The attempt of that ID, from 1.
    pub attempt: u32,
    /// The step's name, or for a check the check's name.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub step: AgentName,
    /// For a check, the step it checks; `null` for a step.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub check_of: Option<AgentName>,
}

/// The guild that started a run: a [`GuildLabel`] whose quest also has the turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunGuildLabel {
    /// The guild file, the member, and the profile.
    #[serde(flatten)]
    pub guild: MemberLabel,
    /// The quest whose step the run works on, or `null` for a run of `guild run`.
    pub quest: Option<RunQuestLabel>,
}

/// A [`QuestLabel`] with the run's turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RunQuestLabel {
    /// The quest, its attempt, and the step or check.
    #[serde(flatten)]
    pub quest: QuestLabel,
    /// The turn of the step or check in the attempt: 1, then 2 and up each time the step is sent
    /// back or the check runs again.
    pub turn: u32,
}

impl From<&RunGuildLabel> for GuildLabel {
    /// The label a session the run creates records: the run's, without the turn.
    fn from(run: &RunGuildLabel) -> Self {
        Self {
            guild: run.guild.clone(),
            quest: run.quest.as_ref().map(|quest| quest.quest.clone()),
        }
    }
}
