//! Agent projects: the agent definition `pandra.toml`, read from directories whose contents may
//! come from anyone.

mod add_input;
mod archive;
mod base_lock;
mod build;
mod compose;
mod content;
mod definition;
mod discovery;
mod edit;
mod error;
mod external;
mod guild;
mod ignore_rules;
mod init;
mod licenses;
mod location;
mod lock_plan;
mod lockfile;
mod lockfile_write;
mod names;
mod outside;
mod plugin;
mod plugin_lock;
mod project;
mod provenance;
mod staleness;
mod text;

#[cfg(feature = "schema")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use definition::schema::definition_schema;
#[cfg(feature = "schema")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use guild::schema::{guild_schema, quest_schema};
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    add_input::{
        AddInput, AddInputError, RefHint, RefKind, ResolvedRef, git_input, parse_add_input,
        resolve_ref_hint, url_input, url_path,
    },
    archive::{
        ArchiveError, ArchiveKind, ArchiveLimits, ZipDeclared, archive_kind, list_archive,
        read_download, read_members, zip_declared,
    },
    base_lock::{BasePlan, plan_base},
    build::{BuildInputs, Built, SourceInput, build, check_exclusions},
    compose::{BaseReport, BaseSkill, Fate, base_report},
    content::{
        LocalContent, PartSlot, check_local_skills, check_skill_key, collect_local, list_local,
        read_local_plugin, read_local_plugins, read_local_skill, resolve_local_dir,
    },
    definition::source::{GitRef, Source},
    definition::suggest::closest,
    definition::{
        BaseEntry, Content, Definition, DefinitionErrors, DefinitionProblem, EnvEntry, Exclusions,
        HookEntry, InstructionsEntry, McpServerEntry, PluginEntry, ProblemKind, PromptEntry,
        SkillChoice, SkillEntry, SkillFilter,
    },
    discovery::{
        FoundSkill, SelectError, SkillCandidate, collapse_candidates, find_candidates,
        select_skills,
    },
    edit::guild::GuildEdit,
    edit::hooks::HookWrite,
    edit::{DefinitionEdit, EditError},
    error::{
        BuildError, BuildWarning, FileProblem, HookFileProblem, Limit, OmitReason, SkipReason,
        SourceProblem, UncommittedFile,
    },
    external::{ExternalContent, charge_content, charge_materialized, charge_tree},
    guild::find::{Guild, GuildEntry, GuildError, SchemaEscape},
    guild::lock::{
        GuildChangeKind, GuildLock, GuildLockChange, GuildLockPlan, GuildStaleness, GuildUpgrade,
        LockedMember, PlannedMember, guild_staleness, plan_guild_lock,
    },
    guild::profile::{Profile, ProfileMember, ProfileValue},
    guild::quest::cases::{AskCase, Case, Next, Scalar, asks_user, decide},
    guild::quest::{Check, Doer, Quest, QuestBudget, Step},
    guild::quest_entry::QuestEntry,
    guild::template::{Bounded, ExpandError, Expr, FieldMissing, StepRef, Template, field_of},
    guild::{GuildFile, Member},
    init::{INSTRUCTIONS_PLACEHOLDER, derive_name, init_template},
    location::Location,
    lock_plan::{
        ComponentSelector, LockMode, LockPlan, Pin, RegistryPin, ResolveSource, ToResolve,
        apply_lock, component_labels, pinned_components, plan_lock, select_components,
    },
    lockfile::{
        LOCKFILE_VERSION, LockedBase, LockedInstructions, LockedMcpServer, LockedPlugin,
        LockedPluginSkill, LockedPrompt, LockedSkill, Lockfile, LockfileError,
    },
    names::{
        ExclusionFix, InheritedBase, NamespaceUse, OtherTable, SkillOrigin, check_names,
        check_namespaces, namespace_uses, skill_origins, table_excluding,
    },
    outside::{OutsideReferences, outside_references},
    plugin::{
        LeftOut, Plugin, PluginError, PluginServer, PluginSkill, fallback_name, holds_plugin,
        holds_plugin_at,
        hooks::{
            NotTaken, NotTakenReason, PluginHook, PluginHookProblem, PluginHooks, read_plugin_hooks,
        },
        read_plugin,
    },
    plugin_lock::{PluginPlan, PluginToResolve, apply_plugins, plan_plugins},
    project::{Confinement, Project, ProjectError},
    provenance::{provenance_uri, source_provenance},
    staleness::{ComponentRef, LockChange, Staleness, registry_change, same_component, staleness},
    text::{TextError, join_parts, normalize_part},
};

/// The name of the agent definition file at the root of a project.
pub const DEFINITION_FILE: &str = "pandra.toml";

/// The JSON Schema of `pandra.toml`, exactly the committed `schemas/pandra-toml/v0.json`.
pub const PANDRA_TOML_SCHEMA: &str = include_str!("../schemas/pandra-toml/v0.json");

/// The URL that names this generation of the `pandra.toml` format: the schema's `$id` and the
/// `#:schema` comment `pandra init` writes.
pub const PANDRA_TOML_SCHEMA_URL: &str =
    "https://pandra.io/schemas/agent-definition/v0.schema.json";

/// The JSON Schema of `pandra-guild.toml`, exactly the committed `schemas/pandra-guild-toml/v0.json`.
pub const PANDRA_GUILD_TOML_SCHEMA: &str = include_str!("../schemas/pandra-guild-toml/v0.json");

/// The URL that names this generation of the `pandra-guild.toml` format: the schema's `$id` and
/// the `#:schema` comment of the specification's example.
pub const PANDRA_GUILD_TOML_SCHEMA_URL: &str = "https://pandra.io/schemas/guild/v0.schema.json";

/// The name of the guild file, which names the agents a repository works with.
pub const GUILD_FILE: &str = "pandra-guild.toml";

/// The name of a quest file, in the directory its `[quests.<name>]` table names.
pub const QUEST_FILE: &str = "quest.toml";

/// The JSON Schema of a quest file, as committed.
pub const QUEST_TOML_SCHEMA: &str = include_str!("../schemas/quest-toml/v0.json");

/// The URL that names this generation of the quest file format: the schema's `$id` and the
/// `#:schema` comment of the specification's example.
pub const QUEST_TOML_SCHEMA_URL: &str = "https://pandra.io/schemas/quest/v0.schema.json";

/// The name of the guild's lockfile beside the guild file.
pub const GUILD_LOCKFILE: &str = "pandra-guild.lock";

/// The name of the lockfile beside the definition.
pub const LOCKFILE: &str = "pandra.lock";

/// The largest `pandra.toml` or `pandra.lock` read, in bytes; a project may come from a remote
/// repository, so its files are bounded before they are parsed.
pub const MAX_PROJECT_FILE_BYTES: u64 = 4 * 1024 * 1024;
