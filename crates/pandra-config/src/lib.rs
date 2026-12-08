//! The user's configuration file, `config.toml`: which file is used, and its typed model with the
//! line of every value, checked against the rules of the specification.
//!
//! The editor writes the file under a configuration lock the caller takes and passes in. Messages never contain paths: they are carried in fields for the caller to show escaped.

mod allowed;
mod edit;
mod key_path;
mod keys;
mod located;
mod mcp;
mod model;
mod path;
mod read;
mod resolve;
mod rules;
#[cfg(feature = "schema")]
mod schema;
mod sources;

#[cfg(feature = "schema")]
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use schema::configuration_schema;
#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    allowed::{
        AllowedDestination, AllowedInput, AllowedServer, AllowedServers, Change, ChangedField,
        ServerAssignment,
    },
    edit::list::Emptied,
    edit::{
        ConfigEditor, EditError, Placement, SCHEMA_LINE, Saved, identity_key, place_table,
        secret_ref, string_list,
    },
    key_path::{KeyPath, KeyPathError},
    keys::{
        KeyKind, KeyRule, ListKind, Scope, check_list_value, is_known_key, parse_value, rule_for,
        scoped,
    },
    located::{Located, Location},
    mcp::{HeaderTemplate, McpConfiguration, Replacement, ServerChange},
    model::{
        AgentSettings, Configuration, Console, Defaults, Fnox, HarnessDownloads, HarnessSettings,
        Harnesses, Nested, Policy, Target, TokenSettings, VmTable, WrittenValue,
    },
    pandra_protocol::HarnessRules,
    path::{ConfigFlags, ConfigOrigin, ConfigPath, ConfigSource, NO_CONFIG_ENV, SelectError},
    read::{
        ConfigError, ConfigIssue, ConfigKey, ConfigProblem, ConfigRead, ProblemKind, Rule,
        not_toml, parse_text, read, read_text,
    },
    resolve::added::MemberPreload,
    resolve::policy::PolicySettings,
    resolve::profile::MemberProfile,
    resolve::target::DroppedTarget,
    resolve::vm::{VmSettings, resolve_backend, vm_settings},
    resolve::{
        ConfiguredVar, Credential, HarnessPin, NestedLimitsValue, Recorded, ResolveError, Resolved,
        RunInputs, RunSettings, SelectedBy, SetBy, agent_hooks, agent_instructions_mode,
        configured_permission, resolve_run,
    },
    rules::{check_rules, pandra_reserved_env, providers_for, token_env_reserved},
    sources::{LogicalSecret, ValueSpec},
};

/// The URL that names this generation of the file format: the schema's `$id`, and what the
/// `#:schema` line of a file Pandra creates names.
pub const CONFIG_TOML_SCHEMA_URL: &str = "https://pandra.io/schemas/config/v0.schema.json";

/// The committed JSON Schema of `config.toml`.
pub const CONFIG_TOML_SCHEMA: &str = include_str!("../schemas/config-toml/v0.json");
