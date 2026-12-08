//! The documents of `pandra init`, `build`, `add`, `remove`, and `lock`.

use pandra_package::Digest;
use serde::{Deserialize, Serialize};

use super::{HookSummary, PackageResult, ServerSummary};
use crate::Issue;

#[cfg(feature = "schema")]
use super::example_digest;

/// What `pandra init --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = InitDocument::example()))]
pub struct InitDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The project that was created.
    pub project: InitResult,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The project `pandra init` created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InitResult {
    /// The project directory.
    pub dir: String,
    /// The agent name written to `pandra.toml`.
    pub name: String,
    /// Where the name came from.
    pub name_source: NameSource,
    /// The files created in `dir`, in the order written; without `instructions.md` if it existed.
    pub created: Vec<String>,
}

/// Where the agent name of a new project came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NameSource {
    /// The `--name` option.
    Flag,
    /// The name of the project directory.
    Directory,
}

/// What `pandra build --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = BuildDocument::example()))]
pub struct BuildDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The package that was built.
    pub package: PackageResult,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The kinds of components a definition takes from sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    /// A `[skills.<name>]` table.
    Skill,
    /// An `[[instructions]]` entry.
    Instructions,
    /// The `[prompt]` table.
    Prompt,
    /// An `[mcp-servers.*]` entry.
    McpServer,
    /// A `[plugins.<name>]` table.
    Plugin,
    /// The `[base]` table.
    Base,
    /// A `[[hooks]]` entry.
    Hook,
}

/// What a plugin brings and leaves out, for `add` and `lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PluginReport {
    /// The plugin's name.
    pub name: String,
    /// Its version and commit now.
    pub now: PluginVersion,
    /// Its version and commit at the previous pin, when it had one.
    pub previous: Option<PluginVersion>,
    /// The skills the agent takes, by name.
    pub skills: Vec<String>,
    /// The skills `exclude-skills` leaves out.
    pub excluded: Vec<String>,
    /// The skills a table with `skills` does not name.
    pub unlisted: Vec<String>,
    /// Skills the plugin has now and lacked at the previous pin, taken or not.
    pub added: Vec<String>,
    /// Skills whose content differs from the previous pin.
    pub changed: Vec<String>,
    /// Skills the plugin had at the previous pin and lacks now.
    pub removed: Vec<String>,
    /// Parts that exist on one harness only and are not taken.
    pub left_out: Vec<LeftOutPart>,
    /// The plugin's MCP servers, which are not taken, at most 100.
    pub mcp_servers: Vec<PluginServerReport>,
    /// How many more MCP servers the plugin defines.
    pub more_servers: u32,
    /// The plugins it declares as dependencies, which are not followed.
    pub dependencies: Vec<PluginDependency>,
    /// The taken skills that refer to files outside their directory, as `skills` lists them.
    pub refers_outside: Vec<String>,
    /// The hooks the agent takes, each marked when it is new since the previous pin; empty when
    /// the table leaves the hooks out.
    pub hooks: Vec<MarkedHook>,
    /// The plugin's hooks that are not taken, with why; empty when the table leaves the hooks
    /// out.
    pub hooks_not_taken: Vec<NotTakenHook>,
    /// Whether the files of the plugin, whose hooks the agent takes, changed since the previous
    /// pin.
    pub hook_files_changed: bool,
    /// What leaves all the plugin's hooks out, such as `hooks = false (pandra.toml:12)`, or
    /// `null` when the agent takes them or the plugin has none.
    pub hooks_left_out: Option<String>,
}

/// A hook that the agent takes, marked when it is new since the previous pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MarkedHook {
    /// The hook.
    #[serde(flatten)]
    pub hook: HookSummary,
    /// Whether it is new since the previous pin.
    pub new: bool,
}

/// Part of a plugin's hooks that the agent does not take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NotTakenHook {
    /// The event, such as `SubagentStart`, or the key of a hooks file, such as `modules`.
    pub event: String,
    /// Why it is not taken, such as `an event Pandra does not deliver`.
    pub reason: String,
    /// The hooks file whose key `event` is, or `null` for an event or a handler.
    pub file: Option<String>,
}

/// A plugin's version and commit at one pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PluginVersion {
    /// The manifest's `version`, when it has one.
    pub version: Option<String>,
    /// The commit of a Git source.
    pub revision: Option<String>,
    /// The full name of the ref the commit was resolved from, such as `refs/heads/main`.
    #[serde(rename = "ref")]
    pub git_ref: Option<String>,
}

/// An MCP server of a plugin, which the agent does not take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PluginServerReport {
    /// Its name in the plugin.
    pub name: String,
    /// The command and arguments it runs, or the URL it connects to, as the plugin writes them.
    pub runs: String,
}

/// One kind of part a plugin has that is not taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LeftOutPart {
    /// The kind of part.
    pub kind: LeftOutKind,
    /// Its files, at most 20.
    pub paths: Vec<String>,
    /// How many more files it has.
    pub more: u32,
}

/// The kinds of parts a Claude Code plugin has that an agent does not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LeftOutKind {
    /// `commands`
    Commands,
    /// `agents`
    Subagents,
    /// `output-styles`
    OutputStyles,
    /// `workflows`
    Workflows,
    /// `themes`
    Themes,
    /// `monitors`
    Monitors,
    /// `bin`
    Bin,
    /// `.lsp.json`
    Lsp,
    /// `settings.json`
    Settings,
}

/// A plugin another plugin depends on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PluginDependency {
    /// The plugin's name.
    pub name: String,
    /// The version or range it asks for.
    pub version: Option<String>,
}

/// A component added, removed, or left unchanged, with its pin when it has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ComponentChange {
    /// The kind of component.
    pub component: ComponentKind,
    /// The skill's or server's name, or `null` for instructions and the prompt.
    pub name: Option<String>,
    /// The position among the `[[instructions]]` entries, from 0, or `null` for other kinds.
    pub index: Option<u32>,
    /// The source as a reference, with the path inside its repository as the human output shows
    /// it: a Git URL with the path after `/` on hosts where a repository is always `owner/name`,
    /// such as github.com, and after `//` on other hosts; an HTTPS URL with the path after `//`;
    /// an OCI reference; or a local path. For an MCP server, its name in the MCP Registry, or for
    /// one from no registry, the package reference (`npm:NAME`, `pypi:NAME`, `oci:IMAGE`) or the
    /// URL `add --mcp` was given, or a bundled server's directory as `pandra.toml` names it.
    pub source: String,
    /// The pinned commit of a Git source, or `null`.
    pub revision: Option<String>,
    /// The version of an MCP server, or `null` for other components.
    pub version: Option<String>,
    /// The pinned digest of the content, or `null` for a local source.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub digest: Option<Digest>,
    /// A hook's event, matcher, and file, or `null` for other kinds.
    pub hook: Option<crate::HookSummary>,
}

/// A component whose ref or pin moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ComponentUpdate {
    /// The kind of component.
    pub component: ComponentKind,
    /// The skill's or server's name, or `null` for instructions and the prompt.
    pub name: Option<String>,
    /// The position among the `[[instructions]]` entries, from 0, or `null` for other kinds.
    pub index: Option<u32>,
    /// The source as a reference, with the path inside its repository as the human output shows
    /// it: a Git URL with the path after `/` on hosts where a repository is always `owner/name`,
    /// such as github.com, and after `//` on other hosts; an HTTPS URL with the path after `//`;
    /// an OCI reference; or a local path. For an MCP server, its name in the MCP Registry, or for
    /// one from no registry, the package reference (`npm:NAME`, `pypi:NAME`, `oci:IMAGE`) or the
    /// URL `add --mcp` was given.
    pub source: String,
    /// The source before, in the same form as `source`.
    pub old_source: String,
    /// The tag, branch, or commit (`rev`) of a Git source before, as `pandra.lock`'s
    /// `[[plugin]]` names it (`refs/tags/<name>`, `refs/heads/<name>`, or the commit), or `null`.
    pub old_ref: Option<String>,
    /// The tag, branch, or commit (`rev`) of a Git source now, in the form of `old_ref`, or
    /// `null`.
    pub new_ref: Option<String>,
    /// The version before: an MCP server's, or the one a plugin's manifest has at the pinned
    /// commit, as `pandra.lock` records it; `null` for other components.
    pub old_version: Option<String>,
    /// The version now: an MCP server's, or the one a plugin's manifest has at the pinned
    /// commit, as `pandra.lock` records it; `null` for other components.
    pub new_version: Option<String>,
    /// The execution method before of an MCP server whose change selected another one, as its
    /// identifier, or, for a table without a matching pin, the method as the table declared it,
    /// which can be a short form such as `remote`; `null` otherwise.
    pub old_method: Option<String>,
    /// The execution method now of an MCP server whose change selected another one, as its
    /// identifier; `null` otherwise.
    pub new_method: Option<String>,
    /// The commit pinned before, or `null`.
    pub old_revision: Option<String>,
    /// The commit pinned now, or `null`.
    pub new_revision: Option<String>,
    /// The content digest pinned before, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub old_digest: Option<Digest>,
    /// The content digest pinned now, or `null`.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub new_digest: Option<Digest>,
    /// A hook's event, matcher, and file, or `null` for other kinds.
    pub hook: Option<crate::HookSummary>,
}

/// What a command changed in `pandra.lock`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockfileChanges {
    /// Entries pinned for the first time.
    pub added: Vec<ComponentChange>,
    /// Entries pinned again to other content.
    pub repinned: Vec<ComponentUpdate>,
    /// Entries removed.
    pub removed: Vec<ComponentChange>,
    /// Whether `pandra.lock` was written.
    pub written: bool,
    /// Whether the project needs `pandra.lock`: `false` when nothing in `pandra.toml` is pinned
    /// (only local sources) and no `pandra.lock` exists, so none was written.
    pub needed: bool,
    /// The versions of a `pandra.lock` that an older Pandra wrote and this command rewrote, or
    /// `null`.
    pub version_rewritten: Option<LockfileVersions>,
}

/// The versions of a `pandra.lock` rewritten in the version this Pandra writes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LockfileVersions {
    /// The version `pandra.lock` was in.
    pub found: u32,
    /// The version it was rewritten in.
    pub current: u32,
}

/// An entry of a list, marked when it is new since the previous pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MarkedEntry {
    /// The entry as the skill writes it.
    pub value: String,
    /// Whether the previous pin of the skill lacked it; `true` for a skill not pinned before.
    pub new: bool,
}

/// What a pinned skill pre-approves, what preparing it for the harness removes, and which files
/// outside its directory it refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillTools {
    /// The skill's name.
    pub name: String,
    /// The entries of its `allowed-tools`.
    pub allowed_tools: Vec<MarkedEntry>,
    /// The hook events of its `hooks`, which preparation removes.
    pub removed_hooks: Vec<MarkedEntry>,
    /// Its references to files outside its directory, which are not in the agent, at most 20.
    pub refers_outside: Vec<OutsideReference>,
    /// How many more such references it has.
    pub more_outside: u32,
}

/// A place in a skill that refers to a file outside the skill's directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct OutsideReference {
    /// The skill's file, by its path in the skill's directory, such as `SKILL.md`.
    pub file: String,
    /// The line of the file, counted from 1.
    pub line: u32,
    /// The target as the file writes it, such as `../../docs/README.md#usage`.
    pub target: String,
}

/// What `pandra add --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = AddDocument::example()))]
pub struct AddDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The components added to `pandra.toml`.
    pub added: Vec<ComponentChange>,
    /// The components whose entries changed.
    pub updated: Vec<ComponentUpdate>,
    /// The components that were there already as given.
    pub unchanged: Vec<ComponentChange>,
    /// What changed in `pandra.lock`.
    pub lockfile: LockfileChanges,
    /// The pre-approved tools and removed hooks of the skills pinned.
    pub skills: Vec<SkillTools>,
    /// What each plugin that was added, or pinned to other content, brings and leaves out.
    pub plugins: Vec<PluginReport>,
    /// What had a previous pin whose content could be neither read from the data directory nor
    /// fetched again and checked against its digest, so every entry of its tools is marked new:
    /// a skill by its name, a plugin as `plugin <name>`, the base as `base`.
    pub previous_unavailable: Vec<String>,
    /// What the base contributes, when `add` pinned it or added it.
    pub base: Option<BaseReportDocument>,
    /// For `--mcp`, what the lists of components cannot say about the server.
    pub mcp: Option<McpAdded>,
    /// When the selected path holds a plugin and skills were added from it: the `pandra add
    /// --plugin` command that adds the whole plugin, as it is typed, which works once the skills
    /// this command selected are removed.
    pub plugin_command: Option<String>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// The MCP server `pandra add --mcp` added or updated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpAdded {
    /// The `[mcp-servers]` table name.
    pub name: String,
    /// The full id of the default method of a registry server, or `null` for other forms.
    pub method: Option<String>,
    /// The method the table selected before, when the add changed it.
    pub previous_method: Option<String>,
    /// What selected the method of a registry server, or `null` for other forms.
    pub method_source: Option<McpMethodSource>,
    /// The command line a package method runs, or `null` for a remote.
    pub runs: Option<String>,
    /// The methods of the entry that cannot be selected, with why.
    pub unsupported: Vec<McpUnsupported>,
    /// For an MCP Bundle file, the files the server's directory gained, changed, and lost; `null`
    /// for every other source.
    pub files: Option<FilesChanged>,
    /// For an MCP Bundle file, each input whose `user_config` key was not an input name, with
    /// the name it became, in the order of the keys; `null` for every other source.
    pub renamed_inputs: Option<Vec<InputRenamed>>,
}

/// What selected the method `pandra add --mcp` reports for a registry server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpMethodSource {
    /// The entry has one supported method, so Pandra selected it.
    Only,
    /// The `--method` option.
    Flag,
    /// The user's pick on a terminal.
    Terminal,
    /// The method `pandra.toml` or `pandra.lock` already selected, kept by a re-add.
    Project,
}

/// An input of an MCP Bundle that `pandra add --mcp` renamed to its form in snake case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InputRenamed {
    /// The key in the bundle's `user_config`.
    pub from: String,
    /// The input's name in `pandra.toml`.
    pub to: String,
}

/// The files of a bundled server's directory that `pandra add --mcp` changed, each list sorted,
/// each path relative to the directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FilesChanged {
    /// The files that were not there before.
    pub added: Vec<String>,
    /// The files whose content or executable bit changed.
    pub changed: Vec<String>,
    /// The files that are gone.
    pub removed: Vec<String>,
}

/// A method of a registry entry that cannot be selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct McpUnsupported {
    /// The method's id.
    pub method: String,
    /// Why it cannot run.
    pub reasons: Vec<String>,
}

/// What `pandra remove --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = RemoveComponentsDocument::example()))]
pub struct RemoveComponentsDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// The components removed from `pandra.toml`.
    pub removed: Vec<ComponentChange>,
    /// What changed in `pandra.lock`.
    pub lockfile: LockfileChanges,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What `pandra lock --json` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(example = LockDocument::example()))]
pub struct LockDocument {
    /// The `MAJOR.MINOR` version of the JSON output.
    pub schema_version: String,
    /// What changed in `pandra.lock`.
    pub lockfile: LockfileChanges,
    /// The pre-approved tools and removed hooks of the skills pinned.
    pub skills: Vec<SkillTools>,
    /// What each plugin that was added, or pinned to other content, brings and leaves out.
    pub plugins: Vec<PluginReport>,
    /// What had a previous pin whose content could be neither read from the data directory nor
    /// fetched again and checked against its digest, so every entry of its tools is marked new:
    /// a skill by its name, a plugin as `plugin <name>`, the base as `base`.
    pub previous_unavailable: Vec<String>,
    /// What the base contributes, when `lock` pinned it to a new or another package.
    pub base: Option<BaseReportDocument>,
    /// Problems that do not stop the command.
    pub warnings: Vec<Issue>,
}

/// What a base contributes to a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BaseReportDocument {
    /// The base as `pandra.toml` writes it.
    pub source: String,
    /// The base's name.
    pub name: String,
    /// The digest of its package.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub digest: Digest,
    /// The commit a Git base was built from.
    pub revision: Option<String>,
    /// The digest at the previous pin, when `add` or `lock` pinned it again.
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub previous_digest: Option<Digest>,
    /// Each part of the base and what becomes of it.
    pub parts: Vec<BasePart>,
    /// How many `[[instructions]]` entries of the project follow the base's instructions.
    pub own_instructions: u32,
    /// The kept MCP servers with what each runs or connects to; filled by `add` and `lock`.
    pub servers: Vec<InheritedServer>,
    /// The kept hooks, each marked when it is new since the previous pin; filled by `add` and
    /// `lock`.
    pub hooks: Vec<MarkedHook>,
    /// The directories of the kept hooks whose files changed since the previous pin, such as
    /// `hooks/agents/core`; filled by `add` and `lock`.
    pub hook_files_changed: Vec<String>,
}

/// One part of a base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BasePart {
    /// What kind of part it is.
    pub kind: BasePartKind,
    /// Its name; absent for the instructions, the prompt, and a hook.
    pub name: Option<String>,
    /// A skill's namespace.
    pub namespace: Option<String>,
    /// A hook's event, matcher, and what it runs; absent for the other kinds.
    pub hook: Option<HookSummary>,
    /// What becomes of it.
    pub fate: PartFate,
    /// The table that replaces it, or the key that leaves it out.
    pub cause: Option<String>,
    /// The line of `pandra.toml` of that table or key.
    pub line: Option<u32>,
}

/// The kinds of parts a base has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BasePartKind {
    /// The base's instructions.
    Instructions,
    /// The base's prompt.
    Prompt,
    /// A skill.
    Skill,
    /// An MCP server.
    McpServer,
    /// An environment variable declaration.
    Env,
    /// A hook, the base's own or one of its plugins'.
    Hook,
}

/// What becomes of a part of a base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PartFate {
    /// The agent inherits it as the base has it.
    Inherited,
    /// A table of the project takes its place.
    Replaced,
    /// An `exclude-` key of `[base]` leaves it out.
    LeftOut,
}

/// An MCP server the base brings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InheritedServer {
    /// The server as the approval summary describes it, its registry entry in the state the
    /// fetch of this pin recorded.
    #[serde(flatten)]
    pub server: ServerSummary,
    /// Whether the previous pin lacked it or showed other rows for it.
    pub new: bool,
}

#[cfg(feature = "schema")]
impl InitDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            project: InitResult {
                dir: "/home/me/reviewer".to_owned(),
                name: "reviewer".to_owned(),
                name_source: NameSource::Directory,
                created: vec!["pandra.toml".to_owned(), "instructions.md".to_owned()],
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl BuildDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            package: PackageResult {
                package_digest: example_digest(),
                name: "reviewer".to_owned(),
                version: Some("1.2.0".to_owned()),
                file: Some("/home/me/reviewer/reviewer.agent.tar".to_owned()),
                local_name: None,
                previous_digest: None,
                previous_deleted: false,
                unchanged: false,
                previous_name: None,
                settings: Vec::new(),
                secrets: Vec::new(),
            },
            warnings: Vec::new(),
        }
    }
}

/// A skill pinned from a Git source, for the examples.
#[cfg(feature = "schema")]
fn example_component() -> ComponentChange {
    ComponentChange {
        component: ComponentKind::Skill,
        name: Some("test-driven-development".to_owned()),
        index: None,
        source: "https://github.com/acme/skills".to_owned(),
        revision: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
        version: None,
        digest: Some(example_digest()),
        hook: None,
    }
}

#[cfg(feature = "schema")]
fn example_skill_tools() -> SkillTools {
    SkillTools {
        name: "test-driven-development".to_owned(),
        allowed_tools: vec![MarkedEntry {
            value: "Bash(git diff:*)".to_owned(),
            new: true,
        }],
        removed_hooks: Vec::new(),
        refers_outside: vec![OutsideReference {
            file: "SKILL.md".to_owned(),
            line: 12,
            target: "../../docs/testing.md".to_owned(),
        }],
        more_outside: 0,
    }
}

#[cfg(feature = "schema")]
impl AddDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            added: vec![example_component()],
            updated: Vec::new(),
            unchanged: Vec::new(),
            lockfile: LockfileChanges {
                added: vec![example_component()],
                repinned: Vec::new(),
                removed: Vec::new(),
                written: true,
                needed: true,
                version_rewritten: None,
            },
            skills: vec![example_skill_tools()],
            plugins: Vec::new(),
            previous_unavailable: Vec::new(),
            base: None,
            mcp: None,
            plugin_command: None,
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl RemoveComponentsDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            removed: vec![example_component()],
            lockfile: LockfileChanges {
                added: Vec::new(),
                repinned: Vec::new(),
                removed: vec![example_component()],
                written: true,
                needed: true,
                version_rewritten: None,
            },
            warnings: Vec::new(),
        }
    }
}

#[cfg(feature = "schema")]
impl LockDocument {
    fn example() -> Self {
        Self {
            schema_version: crate::SCHEMA_VERSION.to_owned(),
            lockfile: LockfileChanges {
                added: Vec::new(),
                repinned: vec![ComponentUpdate {
                    component: ComponentKind::Skill,
                    name: Some("test-driven-development".to_owned()),
                    index: None,
                    source: "https://github.com/acme/skills//skills/test-driven-development"
                        .to_owned(),
                    old_source: "https://github.com/acme/skills//skills/test-driven-development"
                        .to_owned(),
                    old_ref: Some("refs/heads/main".to_owned()),
                    new_ref: Some("refs/heads/main".to_owned()),
                    old_version: None,
                    new_version: None,
                    old_method: None,
                    new_method: None,
                    old_revision: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
                    new_revision: Some("89abcdef0123456789abcdef0123456789abcdef".to_owned()),
                    old_digest: Some(Digest::from_bytes([0; 32])),
                    new_digest: Some(Digest::from_bytes([1; 32])),
                    hook: None,
                }],
                removed: Vec::new(),
                written: true,
                needed: true,
                version_rewritten: None,
            },
            skills: vec![example_skill_tools()],
            plugins: Vec::new(),
            previous_unavailable: Vec::new(),
            base: None,
            warnings: Vec::new(),
        }
    }
}
