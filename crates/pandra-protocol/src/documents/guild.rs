//! The documents of `pandra guild`.

use pandra_package::{AgentName, Digest};
use serde::{Deserialize, Serialize};

use super::{PulledPackage, SessionSummary};
use crate::{
    Effort, ErrorObject, FinalAnswer, HarnessKind, Issue, QuestId, QuestLabel, QuestOutcome,
    QuestStarted, RunResult, Timestamp, Usage,
};

#[cfg(feature = "schema")]
use super::session::example_session;
#[cfg(feature = "schema")]
use super::{ApprovalDetail, ApprovalState, example_digest, example_summary, parsed};

/// What `pandra guild list --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = GuildListDocument::example()))]
pub struct GuildListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The absolute path of the guild file.
    pub guild: String,
    /// The members, in the guild file's order.
    pub members: Vec<GuildMemberEntry>,
    /// The quests, in the guild file's order.
    pub quests: Vec<GuildQuestEntry>,
    /// The profile that applies, or null.
    pub profile: Option<String>,
    /// The guild's profiles, in the guild file's order.
    pub profiles: Vec<GuildProfileEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// One profile of the guild.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildProfileEntry {
    /// The profile's name in the guild file.
    pub name: String,
    /// The members it chooses for, in the guild file's order.
    pub members: Vec<GuildProfileMember>,
}

/// What a profile chooses for one member, as the guild file writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildProfileMember {
    /// The member's name in the guild file.
    pub name: String,
    /// The profile's harness for the member, or null.
    pub harness: Option<HarnessKind>,
    /// The profile's model for the member, or null.
    pub model: Option<String>,
    /// The profile's effort for the member, or null.
    pub effort: Option<Effort>,
}

/// One member of the guild, with the fields of an `agent ls` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildMemberEntry {
    /// The member's name in the guild file.
    pub name: String,
    /// The identity the member runs under.
    pub agent: String,
    /// The reference that runs exactly the pinned package, the project directory's canonical path
    /// for a `path` member, or `null` for a remote member without a pin.
    pub reference: Option<String>,
    /// The pinned digest, or `null` for a `path` member and for a remote member without a pin.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub package_digest: Option<Digest>,
    /// The `description` of the stored package or of the `path` member's `pandra.toml`, or `null`.
    pub description: Option<String>,
    /// The harness a run of the member would use, as for an agent entry: `null` with the
    /// blocker that stops it.
    pub harness: Option<String>,
    /// The model a run of the member would request on that harness, the profile's included, or
    /// `null` when the harness chooses its own or `harness` is `null`.
    pub model: Option<String>,
    /// Whether nothing would stop the member from starting now, or `null` for a `path` member,
    /// which is built only when it runs.
    pub ready: Option<bool>,
    /// What would stop it.
    pub blockers: Vec<Issue>,
}

/// One quest of the guild; it is ready when its members are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildQuestEntry {
    /// The quest's name in the guild file.
    pub name: String,
    /// The quest's `description`, or `null`.
    pub description: Option<String>,
    /// The steps, in order.
    pub steps: Vec<GuildQuestStep>,
}

/// One step of a quest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildQuestStep {
    /// The step's name.
    pub name: String,
    /// The member that runs it, or `null` for a command.
    pub member: Option<String>,
    /// A command's script, or `null` for a member.
    pub run: Option<String>,
    /// Its checks, in order.
    pub checks: Vec<GuildQuestCheck>,
}

/// One check of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildQuestCheck {
    /// The check's name.
    pub name: String,
    /// The member that runs it, or `null` for a command.
    pub member: Option<String>,
    /// A command's script, or `null` for a member.
    pub run: Option<String>,
    /// The checks of the same step that must approve before this one starts, in the order
    /// written; empty without `needs`.
    pub needs: Vec<String>,
    /// When the check runs again after the step is sent back.
    pub rerun: Rerun,
}

/// When a check runs again after its step is sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Rerun {
    /// When its last verdict asked for changes, or it has not run yet: the default.
    #[default]
    ChangesRequested,
    /// After every send-back, also when it approved.
    Always,
}

/// What `pandra guild lock`, `pull`, `trust`, and `sync` print with `--json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = GuildDocument::example()))]
pub struct GuildDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The absolute path of the guild file.
    pub guild: String,
    /// One entry for every member the command reports, and for `lock` every entry it removed.
    pub members: Vec<GuildMemberOutcome>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What a guild command did for one member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildMemberOutcome {
    /// The member's name in the guild file, or the name of a removed entry.
    pub name: String,
    /// The identity the member runs under; for a removed entry, its source's identity.
    pub agent: String,
    /// The reference that runs exactly the pinned package, the project directory's canonical path
    /// for a `path` member, or `null` for a remote member without a pin and for a removed entry.
    pub reference: Option<String>,
    /// The pinned digest, or `null` for a `path` member and for a remote member without a pin.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub package_digest: Option<Digest>,
    /// What the command did.
    pub outcome: MemberOutcome,
    /// For a package `lock` pinned again or `pull` fetched, the summary `pandra pull --json`
    /// prints; otherwise `null`.
    pub summary: Option<PulledPackage>,
}

/// The outcome kinds of the guild commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemberOutcome {
    /// `lock` resolved the member and wrote its pin.
    Pinned,
    /// `lock` kept the member's pin, or resolved it again to the same package of the same source.
    Unchanged,
    /// `lock` removed an entry whose member is gone.
    Removed,
    /// A `path` member, which has nothing to pin, fetch, or approve.
    Local,
    /// `pull` fetched the pinned package.
    Fetched,
    /// `pull` found the pinned package in the store.
    Present,
    /// `trust` approved the pinned package.
    Approved,
    /// `trust` found the pinned package approved already.
    ApprovedAlready,
    /// `sync` prepared the member.
    Prepared,
    /// `sync` could not prepare everything the member needs; in the `details` of `sync_incomplete`.
    Incomplete,
}

/// What `pandra guild ps --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = GuildPsDocument::example()))]
pub struct GuildPsDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The absolute path of the guild file.
    pub guild: String,
    /// The sessions runs of the guild created, the most recently active first.
    pub sessions: Vec<GuildSessionEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A session of the guild: the fields of a `pandra ps --json` entry, with the member and the
/// quest the session recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GuildSessionEntry {
    /// The session, as `pandra ps` lists it.
    #[serde(flatten)]
    pub session: SessionSummary,
    /// The member whose run created the session.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub member: AgentName,
    /// The quest and step the session carried out; `null` for a session of `guild run`.
    pub quest: Option<QuestLabel>,
}

/// What `pandra quest wait --json` prints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestWaitDocument::example()))]
pub struct QuestWaitDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The quest's full ID.
    pub quest_id: QuestId,
    /// The quest's name.
    pub name: String,
    /// The guild profile the quest ran with, as recorded, or null.
    pub profile: Option<String>,
    /// `true` when the timeout ended the wait before the quest ended.
    pub running: bool,
    /// How the quest ended, as its `result` event gives it, `input_required` while it waits for
    /// the user, or `null` while it runs.
    pub outcome: Option<QuestOutcome>,
    /// The quest's exit code, as its `result` event gives it, or `null` while it runs and for a
    /// quest whose owner died.
    pub exit_code: Option<i32>,
    /// What the quest used, as its `result` event gives it, or `null`.
    pub usage: Option<Usage>,
    /// The quest's output, as its `answer` event with `step: null` gives it, or `null`.
    pub answer: Option<FinalAnswer>,
    /// The error that ended the quest, as its `error` event gives it: the quest's own, or that of
    /// the run that failed it, not of the checks interrupted after it; `null` when it has none.
    pub error: Option<ErrorObject>,
    /// Every turn of every step and check of the quest, of every attempt, in the order the turns
    /// started, as the quest's output holds them; `null` unless `--history` asks for it.
    pub history: Option<Vec<QuestTurn>>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A turn of a step or check of a quest, as its output holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuestTurn {
    /// The attempt of the latest `quest` event before the turn, so an answer to a quest that
    /// waits for the user goes on in the attempt it answers.
    pub attempt: u32,
    /// The name of the step or check, as the turn's `step` event gives it.
    pub step: String,
    /// The step a check checks, or `null` for a step, as the turn's `step` event gives it.
    pub check_of: Option<String>,
    /// The turn's number, as its `step` event gives it: from 1 in each attempt, up by one each
    /// time the step is sent back, answers the user, or the check runs again. It is not what a
    /// harness's `--max-turns` counts, which is each model call within one turn.
    pub turn: u32,
    /// When the quest wrote the turn's `step` event.
    pub started_at: Timestamp,
    /// When the quest wrote the turn's `step_result` event, or `null` when the quest's output
    /// holds no end of the turn.
    pub ended_at: Option<Timestamp>,
    /// The turn's output, as its `answer` event gives it, or `null` for a turn that gave none,
    /// such as one that was interrupted, failed, or still runs.
    pub answer: Option<FinalAnswer>,
    /// The fields of the turn's `step_result` event other than `step`, or `null` when the
    /// quest's output holds no end of the turn, because the turn still runs or the process that
    /// carried it out died.
    pub result: Option<RunResult>,
}

/// What `pandra quest inspect --json` prints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestInspectDocument::example()))]
pub struct QuestInspectDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The quest, as `pandra quest list` lists it.
    #[serde(flatten)]
    pub quest: QuestListEntry,
    /// The full path of the quest's workspace.
    pub workspace: String,
    /// What the quest used, as `quest wait --json` gives it, or `null`.
    pub usage: Option<Usage>,
    /// The quest's output, as `quest wait --json` gives it, or `null`.
    pub answer: Option<FinalAnswer>,
    /// The error that ended the quest, as `quest wait --json` gives it, or `null`.
    pub error: Option<ErrorObject>,
    /// Every turn of every step and check of the quest, as `quest wait --json --history` gives
    /// them; `null` unless `--history` asks for them.
    pub history: Option<Vec<QuestTurn>>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra quest list --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestListDocument::example()))]
pub struct QuestListDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The quests, newest first.
    pub quests: Vec<QuestListEntry>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A quest `pandra quest list` lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QuestListEntry {
    /// The quest's full ID.
    pub quest_id: QuestId,
    /// The quest's name.
    pub name: String,
    /// The absolute path of the guild file the quest was carried out from, as recorded.
    pub guild: String,
    /// The guild profile the quest ran with, as recorded, or null.
    pub profile: Option<String>,
    /// The step of the last turn that started, the step a check checks for a check's turn, or
    /// `null` before the first step starts.
    pub step: Option<String>,
    /// Whether the process that carries the quest out still runs it.
    pub running: bool,
    /// How the quest ended, as its `result` event gives it, `interrupted` without one,
    /// `input_required` while it waits for the user, or `null` while it runs.
    pub outcome: Option<QuestOutcome>,
    /// The quest's exit code, as its `result` event gives it, or `null` while it runs and for a
    /// quest whose owner died.
    pub exit_code: Option<i32>,
    /// When the quest got its ID.
    pub started_at: Timestamp,
}

/// What `pandra quest stop --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestStopDocument::example()))]
pub struct QuestStopDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// One entry per quest, in the order given.
    pub stopped: Vec<StoppedQuest>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// A quest `pandra quest stop` was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StoppedQuest {
    /// The quest's full ID.
    pub quest_id: QuestId,
    /// The quest's name.
    pub name: String,
    /// Whether the quest was running, and so was stopped; `false` for one that had ended.
    pub running: bool,
}

/// What `pandra quest remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = QuestRemoveDocument::example()))]
pub struct QuestRemoveDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// One entry per removed quest, in the order given.
    pub removed: Vec<RemovedQuest>,
    /// Problems that do not stop the command, such as a workspace that stays for a session.
    pub warnings: Vec<Issue>,
}

/// A quest `pandra quest remove` removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemovedQuest {
    /// The quest's full ID.
    pub quest_id: QuestId,
    /// The quest's name; `null` for a quest whose record was damaged or of an older form, whose
    /// name Pandra does not read.
    pub name: Option<String>,
    /// Whether the workspace the quest created went with it; `false` for a directory of the
    /// user's, and for a workspace a session still works in.
    pub workspace_removed: bool,
}

/// What `pandra quest run --detach --json` prints once the quest has detached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = DetachedQuestDocument::example()))]
pub struct DetachedQuestDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The detached quest, with the fields of the `quest` event.
    pub quest: QuestStarted,
}

/// The guild file of the specification's example.
#[cfg(feature = "schema")]
const EXAMPLE_GUILD: &str = "/home/me/app/pandra-guild.toml";

/// The ID of the quest of the specification's example.
#[cfg(feature = "schema")]
fn example_quest_id() -> QuestId {
    parsed("7d3e01a2b3c4d5e6f708192a3b4c5d6e")
}

#[cfg(feature = "schema")]
impl QuestWaitDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            quest_id: example_quest_id(),
            name: "change".to_owned(),
            profile: Some("cross-review".to_owned()),
            running: false,
            outcome: Some(QuestOutcome::Completed),
            exit_code: Some(0),
            usage: Some(Usage {
                input_tokens: Some(5400),
                output_tokens: Some(1210),
                cached_input_tokens: None,
                cost_usd: None,
            }),
            answer: Some(FinalAnswer {
                text: Some("Added --json to app list.".to_owned()),
                data: None,
            }),
            error: None,
            history: None,
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl QuestInspectDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            quest: QuestListEntry {
                quest_id: example_quest_id(),
                name: "change".to_owned(),
                guild: EXAMPLE_GUILD.to_owned(),
                profile: None,
                step: Some("implement".to_owned()),
                running: false,
                outcome: Some(QuestOutcome::Failed),
                exit_code: Some(1),
                started_at: parsed("2026-11-28T06:12:03Z"),
            },
            workspace: "/home/me/app".to_owned(),
            usage: Some(Usage {
                input_tokens: Some(5400),
                output_tokens: Some(1210),
                cached_input_tokens: None,
                cost_usd: None,
            }),
            answer: None,
            error: None,
            history: None,
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl QuestRemoveDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: vec![RemovedQuest {
                quest_id: example_quest_id(),
                name: Some("nightly".to_owned()),
                workspace_removed: true,
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl QuestListDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            quests: vec![QuestListEntry {
                quest_id: example_quest_id(),
                name: "change".to_owned(),
                guild: EXAMPLE_GUILD.to_owned(),
                profile: None,
                step: Some("implement".to_owned()),
                running: true,
                outcome: None,
                exit_code: None,
                started_at: parsed("2026-11-17T06:12:03Z"),
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl QuestStopDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            stopped: vec![StoppedQuest {
                quest_id: example_quest_id(),
                name: "change".to_owned(),
                running: true,
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl DetachedQuestDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            quest: QuestStarted {
                name: "change".to_owned(),
                id: example_quest_id(),
                attempt: 1,
                workspace: "/home/me/.local/share/pandra/workspaces/7d3e01a2b3c4".to_owned(),
            },
        }
    }
}

#[cfg(feature = "schema")]
impl GuildPsDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            guild: EXAMPLE_GUILD.to_owned(),
            sessions: vec![GuildSessionEntry {
                session: example_session(),
                member: parsed("checker"),
                quest: Some(QuestLabel {
                    name: parsed("change"),
                    id: example_quest_id(),
                    attempt: 1,
                    step: parsed("style"),
                    check_of: Some(parsed("implement")),
                }),
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl GuildListDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            guild: EXAMPLE_GUILD.to_owned(),
            members: vec![
                GuildMemberEntry {
                    name: "reviewer".to_owned(),
                    agent: "ghcr.io/acme/reviewer".to_owned(),
                    reference: Some(format!("ghcr.io/acme/reviewer:1.2.0@{}", example_digest())),
                    package_digest: Some(example_digest()),
                    description: Some("Reviews pull requests".to_owned()),
                    harness: Some("codex".to_owned()),
                    model: Some("gpt-5.5".to_owned()),
                    ready: Some(false),
                    blockers: vec![Issue {
                        code: crate::IssueCode::PackageNotApproved,
                        message: "ghcr.io/acme/reviewer needs approval".to_owned(),
                        details: None,
                    }],
                },
                GuildMemberEntry {
                    name: "release-notes".to_owned(),
                    agent: "/home/me/app/agents/release-notes".to_owned(),
                    reference: Some("/home/me/app/agents/release-notes".to_owned()),
                    package_digest: None,
                    description: Some("Drafts release notes".to_owned()),
                    harness: Some("claude-code".to_owned()),
                    model: None,
                    ready: None,
                    blockers: Vec::new(),
                },
            ],
            quests: vec![GuildQuestEntry {
                name: "change".to_owned(),
                description: Some("Implement a change and review it".to_owned()),
                steps: vec![GuildQuestStep {
                    name: "implement".to_owned(),
                    member: Some("release-notes".to_owned()),
                    run: None,
                    checks: vec![
                        GuildQuestCheck {
                            name: "tests".to_owned(),
                            member: None,
                            run: Some("cargo test\n".to_owned()),
                            needs: Vec::new(),
                            rerun: Rerun::Always,
                        },
                        GuildQuestCheck {
                            name: "review".to_owned(),
                            member: Some("reviewer".to_owned()),
                            run: None,
                            needs: vec!["tests".to_owned()],
                            rerun: Rerun::ChangesRequested,
                        },
                    ],
                }],
            }],
            profile: Some("cross-review".to_owned()),
            profiles: vec![GuildProfileEntry {
                name: "cross-review".to_owned(),
                members: vec![GuildProfileMember {
                    name: "reviewer".to_owned(),
                    harness: Some(HarnessKind::Codex),
                    model: None,
                    effort: Some(Effort::High),
                }],
            }],
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl GuildDocument {
    fn example() -> Self {
        let reviewer = PulledPackage {
            reference: format!("ghcr.io/acme/reviewer:1.2.0@{}", example_digest()),
            agent: "reviewer".to_owned(),
            package_digest: example_digest(),
            revision: None,
            unchanged: false,
            summary: example_summary(),
            approval: ApprovalDetail {
                state: ApprovalState::NeedsApproval,
                approved_digest: None,
                approved_at: None,
                changes: Vec::new(),
            },
        };
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            guild: EXAMPLE_GUILD.to_owned(),
            members: vec![
                GuildMemberOutcome {
                    name: "reviewer".to_owned(),
                    agent: "ghcr.io/acme/reviewer".to_owned(),
                    reference: Some(reviewer.reference.clone()),
                    package_digest: Some(example_digest()),
                    outcome: MemberOutcome::Pinned,
                    summary: Some(reviewer),
                },
                GuildMemberOutcome {
                    name: "release-notes".to_owned(),
                    agent: "/home/me/app/agents/release-notes".to_owned(),
                    reference: Some("/home/me/app/agents/release-notes".to_owned()),
                    package_digest: None,
                    outcome: MemberOutcome::Local,
                    summary: None,
                },
            ],
            warnings: Vec::new(),
        }
    }
}
