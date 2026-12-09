//! Pandra's operations and what every one of them runs with: the operation context, typed
//! errors, events, and prompts; the `init` and `build` operations; routing agent references; and
//! loading package files into the store; and listing, inspecting, removing, and saving the agents
//! in it; and running an agent headless on its harness.

mod agent;
mod agents;
mod approval;
mod auth;
mod build_scope;
mod config;
mod context;
mod detacher;
mod diff;
mod edit;
mod error;
mod events;
mod fields;
mod guild;
mod harness;
mod limits;
mod lock;
mod mcp_registry;
mod mcp_search;
mod net;
mod plugin;
mod policy;
mod problems;
mod project;
mod prompt;
mod prune;
mod pull;
mod push;
mod remedy;
mod resolve;
mod run;
mod schema;
mod server_block;
pub mod session;
mod skill;
mod sources;
mod store;
mod sync;
#[cfg(feature = "failpoints")]
pub mod testing;
mod unreadable;
mod vm;

#[cfg(feature = "failpoints")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use context::failpoint::UnknownFailpoint;
/// For a process that exits at once on a signal: stops its Git fetches first.
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use pandra_git::stop_fetches;
#[cfg(feature = "failpoints")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use run::vm::test_guest::TestGuest;
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    agent::readiness::{MemberLayers, Readiness, built_readiness, is_configuration_gap, readiness},
    agent::remove::{AgentRemoveRequest, agent_rm, force_overrides},
    agent::settings::{
        SettingsLeft, agent_settings, check_settings_removal, leaves_identity,
        remove_with_settings, settings_left,
    },
    agent::{
        InspectForm, InspectRequest, ListScope, SaveRequest, agent_inspect, agent_inspect_built,
        agent_ls, agent_save,
    },
    approval::question::{ApprovalQuestion, ApprovalView, approval_question, approve_shown},
    approval::text::{
        HOST_POLICY_NOTE, LATER_REVISION_NOTE, SkillNamespaces, SummaryPart, SummaryShown,
        approval_text, approved_text, change_entry, change_line, removed_line, rows_and_summary,
        summary_fields, summary_parts, summary_text, tools_line,
    },
    approval::{
        ConfiguredPolicy, TrustRequest, UntrustRequest, agent_trust, agent_untrust,
        configured_backend, configured_policy, untrust_step,
    },
    auth::{LoginRequest, LogoutRequest, PasswordInput, auth_login, auth_logout, auth_status},
    config::absolute_path,
    config::apply::{ApplyMode, ApplyOutcome, ApplyRequest, Preview, Reviewed, config_apply},
    config::change::{ChangeOutcome, ConfigChange, PartKind},
    config::change_rows::{ChangeGroup, FieldChange},
    config::console::console_mouse,
    config::edit::{EditRequest, config_edit},
    config::file::{config_path, config_validate},
    config::list::{ListRequest, config_add, config_remove},
    config::mcp::allowance::AllowanceView,
    config::mcp::list::config_mcp_ls,
    config::mcp::{
        McpOutcome, McpSetRequest, McpUseRequest, ReplacementRequest, ServerChangeRequest,
        config_mcp_rm, config_mcp_set, config_mcp_use,
    },
    config::names::{proposed_mcp_names, proposed_part_name, proposed_secret_name},
    config::nested::{Invocation, invocation},
    config::new_target::{
        NewTargetAnswers, NewTargetFor, NewTargetSaved, ask_new_target, check_new_target,
        finish_new_target, model_question,
    },
    config::secret::{
        Replace, SecretInput, SecretSetRequest, StoreChoice, config_secret_ls, config_secret_rm,
        config_secret_set, keychain_writable,
    },
    config::secret_check::config_secret_check,
    config::secret_keychain::RemovedItem,
    config::secret_question::{SECRET_SOURCES, SecretSource},
    config::set::{KeyOutcome, SetRequest, SetValue, UnsetRequest, config_set, config_unset},
    config::setup::{ask_setup, config_setup},
    config::setup_changes::{SetupAnswers, check_setup, finish_setup},
    config::setup_scope::{SetupScope, setup_scope},
    config::show::config_show,
    config::show_agent::{agent_targets, config_show_agent, config_show_built, selected_target},
    config::target::{
        TargetRemoveRequest, TargetSetRequest, TargetUseRequest, config_target_ls,
        config_target_rm, config_target_set, config_target_use, target_secret,
    },
    config::target_credential::{credential_methods, method_label},
    config::template::{ShownPackage, fitting_mcp_configurations},
    config::unuse::{McpUnuseRequest, TargetUnuseRequest, config_mcp_unuse, config_target_unuse},
    context::failpoint::Failpoint,
    context::{
        Confirmations, Context, ContextOptions, ContextParts, Interaction, RUN_VAR, is_nested_env,
    },
    detacher::{DetachError, Detacher, Started},
    diff::{Coloring, diff_lines},
    edit::hook::{AddHookRequest, add_hook},
    edit::mcp_add::{McpAdd, McpInput, derive_name, parse_mcp_input},
    edit::remove::{RemoveComponentsRequest, remove},
    edit::{AddRequest, AddSource, add},
    error::{OpError, Remediation},
    events::EventSink,
    fields::{
        HeadLine, TextHead, approved_date, fields_text, indented_fields_text, package_title,
        reference_rows, short_commit, text_head,
    },
    guild::list::guild_list,
    guild::lock::{GuildLockRequest, guild_lock},
    guild::members::{
        GuildAddRequest, GuildEdited, GuildRemoveRequest, MemberEdit, guild_add, guild_remove,
    },
    guild::profile::GuildOptions,
    guild::ps::guild_ps,
    guild::pull::{GuildPullRequest, guild_pull},
    guild::quest::ask::QuestWaiting,
    guild::quest::record::{QuestLineMark, open_quest_lines, read_quest_lines},
    guild::quest::resume::{QuestResumeRequest, quest_resume, quest_resume_in},
    guild::quest::{QuestEnded, QuestRequest, QuestWork, quest_run, quest_run_in},
    guild::quest_inspect::{QuestInspectRequest, quest_inspect},
    guild::quest_list::{ListOutput, QuestListRequest, quest_list},
    guild::quests::{
        FailedRun, QuestLogForm, QuestLogItem, QuestLogLines, QuestLogsRequest, QuestStopRequest,
        QuestWait, QuestWaitRequest, quest_logs, quest_stop, quest_stop_in, quest_wait,
    },
    guild::remove::{QuestRemoveRequest, quest_rm, quest_rm_in},
    guild::run::{MemberRun, MemberRunRequest, member_run},
    guild::sync::{GuildSyncRequest, guild_sync},
    guild::trust::{GuildTrustRequest, guild_trust},
    harness::install::{HarnessTarget, InstallRequest, harness_install},
    harness::login::{HarnessLoginOutcome, HarnessLoginRequest, harness_login},
    harness::ls::{HARNESS_COLUMNS, harness_cells, harness_ls, source_name},
    harness::models::{ModelListing, harness_models},
    harness::pin::{UseRequest, harness_unuse, harness_use},
    harness::registry::adapter_names,
    harness::rm::harness_rm,
    harness::select::{default_target_name, proposed_target_name},
    limits::{OperationLimits, PROMPT_STDIN_MAX},
    lock::{LockRequest, LockRequestMode, lock},
    mcp_registry::host_of,
    mcp_search::{McpSearchRequest, search_cells, search_mcp},
    pandra_config::{HeaderTemplate, KeyPath, Scope},
    pandra_harness::managed::{Platform, ReleaseVersion, release_version},
    pandra_mcp::{PackageKind, RemoteKind},
    pandra_project::{ComponentSelector, GitRef, LockMode},
    pandra_state::{
        Force, ListedSession, list_local_names, list_references, list_short_names, listed_sessions,
    },
    plugin::hooks::not_taken_text,
    policy::{
        PolicyAllowHost, PolicyNetworkRequest, PolicyRemoveHost, SavePolicy, policy_allow_host,
        policy_allow_host_in, policy_ls, policy_ls_in, policy_network, policy_network_in,
        policy_remove_host, policy_remove_host_in,
    },
    project::{
        BuildOutput, BuildRequest, BuiltProject, InitRequest, LockfileMode, build, build_project,
        init,
    },
    prompt::{
        Answer, Choice, ConfirmDefault, Framing, ItemFraming, ItemKind, NameHolder, PartFraming,
        PromptError, Prompter, Question, SecretAnswer, SecretNames, Selection, TextCheck,
    },
    prune::{PruneRequest, system_prune, system_prune_in},
    pull::{PullRequest, pinned_reference, pull},
    push::{PushRequest, PushSource, push},
    remedy::pandra_words,
    resolve::{ResolvedAgent, StoredAgent, resolve_agent, selected_package_digest},
    run::control::error::ControlError,
    run::control::tui::{TuiCall, TuiHandler, TuiRequest},
    run::control::{ControlClient, TUI_SOCKET_VAR, socket_path},
    run::conversation::{
        Conversation, ConversationStart, ConversationSummary, Endpoint, EndpointRequest,
        OpenSession, list_conversations, resolve_endpoint, resolve_endpoint_in,
    },
    run::driver::requests::{RelayedRequest, Requests},
    run::dry_run::{dry_run, dry_run_resume},
    run::headless::{RunOutcome, failed_run, run, run_in},
    run::input_prompt::literal::{
        LiteralQuestion, Unset, input_hint, literal_question, literal_value,
    },
    run::mcp::launch::{ClientServer, ClientTransport},
    run::ownership::new_session::{NewPreload, NewSession, PlannedWorkspace, SessionPackage},
    run::ownership::{Run, RunEnd, RunOwner, allocate_run_id, allocate_session_id},
    run::registry::{RunControl, RunRegistry},
    run::request::RunOptions,
    run::schema::{AnswerValidator, OUTPUT_SCHEMA_MAX, OutputSchema, parse_output_schema},
    run::tui::{TuiOutcome, resume_tui, resume_tui_in, run_tui, run_tui_in},
    run::vm::network::refuse_conflicting_publish,
    run::{
        EnvFlag, OutputSchemaSource, PromptChoice, RemoveOnExit, RunRequest, VmOptions,
        WorkspaceChoice,
    },
    schema::{schema_json, schema_list, schema_write},
    server_block::{
        Columns, Destination, Row, RowLabel, SectionHeading, ServerBlock, ServerRows,
        mcp_server_text, section_text, server_lines,
    },
    session::time::{relative_time, short_time},
    skill::{SKILL_DIRECTORY, SKILL_FILES, SKILL_MD, install_skill, write_skill},
    store::{LoadRequest, agent_load, package_users},
    sync::{SyncRequest, sync},
};
