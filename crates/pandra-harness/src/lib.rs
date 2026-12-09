//! The harness interface that every adapter implements: capabilities and versions, preparation of
//! package content, the launch description, and the codec contract for native protocols, with the
//! shared pieces around them (line framing and harness-neutral skill preparation).
//!
//! Nothing here does I/O: harness output, package content, and host files arrive as values, and
//! files are named by role for the backend to place.

mod adapter;
mod answer_tool;
mod codec;
mod effort;
mod framing;
mod guest_login;
mod hooks;
mod host_env;
mod instruction_files;
pub mod jsonrpc;
mod launch;
mod literal;
pub mod managed;
mod mcp;
mod models;
mod prepare;
mod record;
mod request;
mod schema;
mod sign_in;
mod skill_dirs;
mod stored_key;
#[cfg(feature = "test-util")]
pub mod testing;
mod tools;
mod version;
mod workspace;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    adapter::{
        Adapter, Capabilities, FileRole, HomeEntry, HostFile, Instructions, LiteralPrompts,
        PandraOption, PandraSetting, Preparation, PrepareInput, RestoredCost, RoleRef, RootRule,
        StructuredAnswers,
    },
    answer_tool::{ANSWER_SERVER_PREFIX, ANSWER_TOOL, answer_instruction, answer_server_name},
    codec::{
        BackgroundTasks, BackgroundWork, Codec, CodecError, CodecEvent, CodecIo, EffortReport,
        FailureKind, HarnessFailure, HarnessReport, LoginReport, MAX_REASON, ModeReport,
        ProtocolError, RetryCause, TurnEnd, Voice, cut,
    },
    effort::{EffortLevels, EffortQuery, nearest_level},
    framing::{LineFramer, LineTooLong, SkippingFramer},
    guest_login::{
        CredentialBinding, GuestHomeFile, GuestLogin, GuestLoginInput, GuestLoginUnsupported,
        HostToken, HostTokenError, TokenSource,
    },
    hooks::{DeliveredHook, delivered_hooks, prepare_hooks},
    host_env::{host_value, host_var_name, non_empty_host_value},
    instruction_files::{FileSet, ForeignSkillDirs, HomeFiles, InstructionFile, InstructionFiles},
    launch::{
        ConversationStart, HomeUpdate, JsonKey, Launch, LaunchArg, LaunchDescription, LaunchError,
        LaunchFile, LaunchInput, LaunchPlace, LinkTarget, Relay, StdioMode,
    },
    literal::{leading_command, listed_command},
    mcp::{
        EnvValue, HeaderValue, MCP_PASSTHROUGH, McpLaunchServer, McpLaunchTransport,
        McpServerStatus, McpStatus, dollar_brace_ref, env_map, header_map, remote_kind_name,
    },
    models::{HarnessModel, MAX_MODELS, ModelList, ModelQuery},
    pandra_mcp::RemoteKind,
    pandra_protocol::{ArgValue, CredentialMethod, LoginMethod, OwnedArg, SubmissionId},
    prepare::{
        INSTRUCTIONS_MD, PrepareError, PreparedSkill, PreparedSkills, SkillRemoval,
        environment_identity, generation_link, home_skill_path, insert_instructions, plugin_links,
        prepare_skill, prepare_skills,
    },
    record::{EntryBody, IMAGE_TEXT, RecordEntry, Unreadable, record_type, stamped},
    request::{
        AllowScope, ElicitationAnswer, HarnessRequest, InputAnswer, InputKind, InputQuestion,
        RequestAnswer, RequestId, headless_answer,
    },
    schema::{SchemaKeywords, walk_schema},
    sign_in::{SignIn, SignInMethod, SignInProvider},
    skill_dirs::{SkillDirOrigin, SkillDirs},
    stored_key::{
        StoredFile, StoredKey, StoredKeyInput, StoredKeyLookup, UnusableKey, UnusableKeyFix,
    },
    tools::{BraceLists, SkillRead, command_skill_read, skill_read, titled_tool, tool_title},
    version::{HarnessVersion, VersionError, VersionPolicy, VersionProblem},
    workspace::{
        ItemKind, ItemSource, McpFile, PersonalFolder, WorkspaceCustomizations, WorkspaceItems,
    },
};
