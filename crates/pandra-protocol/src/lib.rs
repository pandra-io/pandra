//! The vocabulary Pandra's commands share: the JSON documents printed with `--json` and their
//! published JSON Schemas, events and the event stream of runs, command lines, Git URLs, agent
//! references and identities, local names and secret names, timestamps, sessions, the control
//! socket messages, how a credential travels to its origin, and the environment variable names
//! reserved from agents.

mod args;
mod command_line;
mod control;
mod credential;
mod documents;
mod embedded;
mod env;
mod error;
mod event;
mod git_url;
mod harness;
mod identity;
mod json_line;
mod labels;
mod logs;
mod names;
mod network;
mod quest;
mod reference;
mod run;
#[cfg(feature = "schema")]
mod schema;
mod session;
mod size;
mod stream;
#[cfg(any(test, feature = "test-util"))]
pub mod testing;
mod time;
mod version;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    args::{ArgValue, OwnedArg, overlaps, without_owned},
    command_line::CommandLine,
    control::{
        CONTROL_PROTOCOL, ControlErrorCode, ControlFailure, ControlMethod, ControlParseError,
        ControlRequest, ControlResponse, MAX_CONTROL_MESSAGE_BYTES, MESSAGE_MAX, ProtocolRange,
        RequestEnvelope, RequestKey, ResponseEnvelope, RunState, RunStatus, TuiSource, TuiTurn,
    },
    credential::{
        CredentialMethod, FAR_EXPIRES_IN_SECONDS, FAR_EXPIRY_UNIX_SECONDS, HeaderForm,
        LocalEndpoint, LoginMethod, LoginMethodError, fill_template,
    },
    embedded::{EMBEDDED_SCHEMAS, EmbeddedSchema},
    env::{HOST_PREFIX, MCP_ENV_PREFIX, REMOVED_NAMES, REMOVED_PREFIXES, Reservation, ReservedEnv},
    error::{ErrorCode, ErrorDocument, ErrorObject, Issue, IssueCode, Origin, RemediationStep},
    event::{Event, LockKind, Phase},
    git_url::{GitScheme, GitUrl, GitUrlError, GitUrlInput},
    harness::{
        AddedSource, DefaultModel, DefaultOrigin, Effort, EffortError, HarnessFeature, HarnessKind,
        HarnessKindError, HarnessRules, InstructionsMode, PermissionMode, SettingsReservation,
    },
    identity::{Identity, command_reference},
    json_line::json_line,
    labels::{GuildLabel, MemberLabel, QuestLabel, RunGuildLabel, RunQuestLabel},
    logs::{LogActivity, LogEvent, LogRun},
    names::{LocalName, MAX_PART_NAME, SecretName, SecretNameError, is_part_name, plugin_header},
    network::{
        NetworkPreset, ParseNetworkPresetError, ParsePublishError, PublishSpec, SessionNetwork,
    },
    quest::{
        Finding, ProfileInUse, QuestEvent, QuestLogLine, QuestLogVersion, QuestMember, QuestNotice,
        QuestOutcome, QuestResult, QuestStarted, RecordedQuestEvent, StepResult, Tagged, Verdict,
        verdict_schema,
    },
    reference::{GitReference, OciReference, Reference, ReferenceError, normalized_registry},
    run::{
        ConversationUpdate, FinalAnswer, PlanEntry, PlanPriority, PlanStatus, RunResult, RunSkills,
        SessionStarted, ToolKind, ToolStatus,
    },
    session::{
        Backend, InteractionMode, Outcome, ParseBackendError, QuestId, RunId, SessionId,
        SessionIdError, SessionName, SessionNameError, SessionSelector, SessionSelectorError,
        SessionState, SubmissionId, Usage,
    },
    size::{MemorySize, ParseMemorySizeError},
    stream::{ActivityEvent, ActivityKind, EventDetail, StreamEvent},
    time::{Timestamp, TimestampError, parse_rfc3339},
    version::VersionDocument,
};
// `documents` names each document it exports, so a new one is listed there alone.
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "re-exports the documents' own list, so a new document is listed there alone"
)]
pub use documents::*;
#[cfg(feature = "schema")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use embedded::schemas;
#[cfg(feature = "schema")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use schema::toml_schema;

/// The `MAJOR.MINOR` version carried by every document.
pub const SCHEMA_VERSION: &str = "1.0";
