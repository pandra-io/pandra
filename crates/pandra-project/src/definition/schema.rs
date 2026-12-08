//! The JSON Schema of `pandra.toml`, for editors and agents that validate the file.
//!
//! It is generated from a model of the file as TOML writes it, not from the parsed
//! [`Definition`](super::Definition): flat source tables and no locations. The rules between the
//! keys of a source are written by hand, since no type expresses them. The model's comments are the
//! descriptions editors show, so each is one line.

use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema};
use serde_json::{Value, json};

/// The pairs of the keys that choose a Git reference, of which a source has at most one.
const REF_PAIRS: [[&str; 2]; 3] = [["tag", "branch"], ["tag", "rev"], ["branch", "rev"]];

/// The agent definition of an agent project, its build input.
#[derive(JsonSchema)]
#[schemars(title = "pandra.toml", rename_all = "kebab-case", deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct DefinitionFile {
    /// The agent's name: 1 to 64 characters from `[a-z0-9-]`, starting and ending with a letter or digit, with no `--`.
    #[schemars(
        regex(pattern = r"^[a-z0-9]([a-z0-9-]{0,62}[a-z0-9])?$"),
        extend("not" = {"pattern": "--"})
    )]
    name: String,
    /// The agent's version, a Semantic Versioning 2.0.0 version such as `1.2.0`, without a `v` prefix; `pandra push` requires it.
    version: Option<String>,
    /// A one-line description, shown when the agent is fetched and in `pandra agent inspect`.
    description: Option<String>,
    /// An SPDX license expression.
    license: Option<String>,
    /// The authors, `Name <email>` recommended.
    authors: Option<Vec<String>>,
    /// The homepage, an absolute `https://` or `http://` URL.
    homepage: Option<String>,
    /// The source repository, an absolute `https://` or `http://` URL.
    repository: Option<String>,
    /// The agent this one builds on.
    base: Option<BaseTable>,
    /// Instructions, joined in order with one blank line between them.
    instructions: Option<Vec<ContentTable>>,
    /// The task the agent starts with.
    prompt: Option<ContentTable>,
    /// The skills, by name: each a source that resolves to a directory in the Agent Skills format.
    #[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9]([a-z0-9-]{0,62}[a-z0-9])?$", "not": {"pattern": "--"}}))]
    skills: Option<BTreeMap<String, SourceTable>>,
    /// Plugins, by name: the skills of each, under the plugin's name as namespace; every one unless `skills` names those to take.
    #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z0-9]([A-Za-z0-9._-]{0,62}[A-Za-z0-9])?$"}))]
    plugins: Option<BTreeMap<String, PluginTable>>,
    /// MCP servers, by the name the harness sees.
    #[schemars(extend("propertyNames" = {"pattern": "^[a-z0-9][a-z0-9_-]*$"}))]
    mcp_servers: Option<BTreeMap<String, McpServerFile>>,
    /// Environment variables the agent relies on.
    #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
    env: Option<BTreeMap<String, EnvTable>>,
    /// Hooks: each a file of the project's `hooks/` that the harness runs when an event of the run happens, in the order written.
    hooks: Option<Vec<HookTable>>,
}

/// The source of a skill: a local `path`, a `git` repository, or an HTTPS `url`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields, transform = skill_source_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct SourceTable {
    /// A path relative to the project directory, or the file or directory a Git repository or an archive contributes.
    path: Option<String>,
    /// A Git repository, an `https://` or `ssh://` URL.
    git: Option<String>,
    /// An `https://` URL of a file, or of a `.tar.gz`, `.tgz`, `.tar`, or `.zip` archive.
    url: Option<String>,
    /// The Git tag to check out.
    tag: Option<String>,
    /// The Git branch to check out.
    branch: Option<String>,
    /// The Git commit to check out, in full.
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    rev: Option<String>,
    /// The SHA-256 digest the download must have, in lowercase hexadecimal.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    sha256: Option<String>,
}

/// A plugin: its source, a local `path`, a `git` repository, or an HTTPS `url`, and the skills to take or to leave out.
#[derive(JsonSchema)]
#[schemars(rename_all = "kebab-case", deny_unknown_fields, transform = plugin_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct PluginTable {
    /// A path relative to the project directory, or the directory a Git repository or an archive contributes.
    path: Option<String>,
    /// A Git repository, an `https://` or `ssh://` URL.
    git: Option<String>,
    /// An `https://` URL of a `.tar.gz`, `.tgz`, `.tar`, or `.zip` archive.
    url: Option<String>,
    /// The Git tag to check out.
    tag: Option<String>,
    /// The Git branch to check out.
    branch: Option<String>,
    /// The Git commit to check out, in full.
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    rev: Option<String>,
    /// The SHA-256 digest the download must have, in lowercase hexadecimal.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    sha256: Option<String>,
    /// Names of the plugin's skills to leave out.
    exclude_skills: Option<Vec<String>>,
    /// Names of the plugin's skills to take, and no others; not with `exclude-skills`.
    skills: Option<Vec<String>>,
    /// `false` leaves the plugin's hooks out; by default the agent takes them.
    hooks: Option<bool>,
}

/// The base: a project, a local `path` or a `git` repository, or a package by `oci`, and what to leave out of it.
#[derive(JsonSchema)]
#[schemars(rename_all = "kebab-case", deny_unknown_fields, transform = base_source_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct BaseTable {
    /// A project directory relative to this one, or the project's directory in a Git repository.
    path: Option<String>,
    /// A Git repository, an `https://` or `ssh://` URL.
    git: Option<String>,
    /// An agent's package in a registry, as an OCI reference with a tag, a digest, or both.
    oci: Option<String>,
    /// The Git tag to check out.
    tag: Option<String>,
    /// The Git branch to check out.
    branch: Option<String>,
    /// The Git commit to check out, in full.
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    rev: Option<String>,
    /// Names of the base's skills to leave out, each with or without its namespace (`superpowers:brainstorming`).
    exclude_skills: Option<Vec<String>>,
    /// Names of the base's MCP servers to leave out.
    exclude_mcp_servers: Option<Vec<String>>,
    /// Whether to leave out the base's instructions.
    exclude_instructions: Option<bool>,
}

/// Instructions or the prompt: a source resolving to one Markdown file, or inline `text`.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields, transform = content_source_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct ContentTable {
    /// A path relative to the project directory, or the file a Git repository or an archive contributes.
    path: Option<String>,
    /// A Git repository, an `https://` or `ssh://` URL.
    git: Option<String>,
    /// An `https://` URL of a file, or of a `.tar.gz`, `.tgz`, `.tar`, or `.zip` archive.
    url: Option<String>,
    /// The Git tag to check out.
    tag: Option<String>,
    /// The Git branch to check out.
    branch: Option<String>,
    /// The Git commit to check out, in full.
    #[schemars(regex(pattern = r"^([0-9a-f]{40}|[0-9a-f]{64})$"))]
    rev: Option<String>,
    /// The SHA-256 digest the download must have, in lowercase hexadecimal.
    #[schemars(regex(pattern = r"^[0-9a-f]{64}$"))]
    sha256: Option<String>,
    /// Inline Markdown, instead of a source.
    text: Option<String>,
}

/// A hook: a file of the project's `hooks/` that the harness runs when an event of the run happens.
#[derive(JsonSchema)]
#[schemars(
    deny_unknown_fields,
    extend("if" = {"properties": {"event": {"enum": ["UserPromptSubmit", "Stop"]}}, "required": ["event"]}),
    extend("then" = {"not": {"required": ["matcher"]}})
)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct HookTable {
    /// The event of the run the hook runs on.
    #[schemars(extend("enum" = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"]))]
    event: String,
    /// Which values of the event run the hook, such as tool names, at most 1,024 bytes; only `SessionStart`, `PreToolUse`, and `PostToolUse` take one, and without it every value runs the hook.
    #[schemars(length(max = 1024))]
    matcher: Option<String>,
    /// The file the hook runs: a path relative to the project that starts with `hooks/`, such as `hooks/format.sh`, without `.` or `..` segments.
    #[schemars(regex(
        pattern = r"^hooks/(?:(?:[^/.][^/]*|\.[^/.][^/]*|\.\.[^/]+)/)*(?:[^/.][^/]*|\.[^/.][^/]*|\.\.[^/]+)$"
    ))]
    command: String,
    /// How long the hook may run, in whole seconds from 1 to 2147483; 600 by default.
    #[schemars(range(min = 1, max = 2_147_483))]
    timeout: Option<u32>,
}

/// An environment variable the agent relies on.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct EnvTable {
    /// `true` if the run must fail when the variable has no value; an empty value counts as a value.
    required: Option<bool>,
    /// `true` if the value is sensitive: it is redacted in output and never comes from the package.
    secret: Option<bool>,
    /// Shown in errors and in `pandra agent inspect`.
    description: Option<String>,
}

/// An MCP server: an MCP Registry entry (`registry`), a package (`package`), a remote (`url`), or code the agent carries (`runtime`).
#[derive(JsonSchema)]
#[schemars(rename_all = "kebab-case", deny_unknown_fields, transform = mcp_server_rules)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct McpServerFile {
    /// `true` when the agent cannot do its job without this server; default `false`.
    required: Option<bool>,
    /// The server's name in the MCP Registry.
    registry: Option<String>,
    /// An exact version: of the MCP Registry entry, or of the package.
    version: Option<String>,
    /// The registry's base URL; defaults to `https://registry.modelcontextprotocol.io`.
    registry_url: Option<String>,
    /// The default execution method of an MCP Registry entry: a method id, or `npm`, `pypi`, `oci`, or `remote`.
    method: Option<String>,
    /// The package type.
    package: Option<McpPackageKind>,
    /// The package name; for `oci`, the image repository.
    name: Option<String>,
    /// Arguments for the server.
    args: Option<Vec<String>>,
    /// Environment variables for the server.
    #[schemars(extend("propertyNames" = {"pattern": "^[A-Za-z_][A-Za-z0-9_]*$"}))]
    env: Option<BTreeMap<String, String>>,
    /// The endpoint of a remote server.
    url: Option<String>,
    /// The transport of a remote server.
    transport: Option<McpTransport>,
    /// HTTP headers of a remote server.
    headers: Option<BTreeMap<String, String>>,
    /// The runtime of a bundled server, which the project carries.
    runtime: Option<McpRuntime>,
    /// A bundled server's directory: a path inside the project, relative to it, with no `.git` segment.
    path: Option<String>,
    /// The entry point of a bundled server, a path relative to its `path`.
    entry: Option<String>,
    /// Inputs: for an MCP Registry entry, adjustments of the entry's inputs; otherwise their declarations.
    inputs: Option<BTreeMap<String, McpInputTable>>,
}

/// The package type of an MCP server.
#[derive(JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
enum McpPackageKind {
    /// An npm package, run with `npx`.
    Npm,
    /// A `PyPI` project, run with `uvx`.
    Pypi,
    /// An OCI image, run with `docker`.
    Oci,
}

/// The runtime of a bundled MCP server.
#[derive(JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
enum McpRuntime {
    /// Node.js, which runs the entry point as a script.
    Node,
    /// uv, which runs the entry point in the project's locked environment.
    Uv,
    /// The entry point is the executable itself.
    Binary,
}

/// The transport of a remote MCP server.
#[derive(JsonSchema)]
#[schemars(rename_all = "kebab-case")]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
enum McpTransport {
    /// Streamable HTTP (the default).
    StreamableHttp,
    /// Server-sent events.
    Sse,
}

/// An input of an MCP server.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
struct McpInputTable {
    /// What the input is for.
    description: Option<String>,
    /// `true` if the input needs a value.
    required: Option<bool>,
    /// `true` if the value is a secret.
    secret: Option<bool>,
    /// The value used when none is given.
    default: Option<String>,
    /// The only values allowed.
    choices: Option<Vec<String>>,
    /// The form a value must have.
    format: Option<McpInputFormat>,
}

/// The form of an input's value.
#[derive(JsonSchema)]
#[schemars(rename_all = "lowercase")]
#[expect(
    dead_code,
    reason = "the model only describes the file to schemars and is never built"
)]
enum McpInputFormat {
    /// Any text (the default).
    String,
    /// A JSON number.
    Number,
    /// `true` or `false`.
    Boolean,
    /// A path on the user's file system.
    Filepath,
}

/// Adds the rules between the keys of an MCP server: exactly one of `registry`, `package`, `url`,
/// and `runtime`, each with only its own keys; a package needs `name` and `version`, and a bundled
/// server `path` and `entry`; a registry entry's inputs take only `description` and `default`,
/// other inputs have names `[a-z][a-z0-9_]*`, and a bundled server's take no `choices`.
fn mcp_server_rules(schema: &mut Schema) {
    let forbid = |keys: &[&str]| {
        let keys: Vec<Value> = keys.iter().map(|key| json!({"required": [key]})).collect();
        json!({"anyOf": keys})
    };
    let native_inputs = json!({"inputs": {"propertyNames": {"pattern": "^[a-z][a-z0-9_]*$"}}});
    let variants = vec![
        json!({
            "required": ["registry"],
            "not": forbid(&["package", "name", "args", "env", "url", "transport", "headers", "runtime", "path", "entry"]),
            "properties": {"inputs": {"additionalProperties": {
                "type": "object",
                "properties": {"description": {"type": "string"}, "default": {"type": "string"}},
                "additionalProperties": false
            }}}
        }),
        json!({
            "required": ["package", "name", "version"],
            "not": forbid(&["registry", "registry-url", "method", "url", "transport", "headers", "runtime", "path", "entry"]),
            "properties": native_inputs,
        }),
        json!({
            "required": ["url"],
            "not": forbid(&["registry", "version", "registry-url", "method", "package", "name", "args", "env", "runtime", "path", "entry"]),
            "properties": native_inputs,
        }),
        json!({
            "required": ["runtime", "path", "entry"],
            "not": forbid(&["registry", "version", "registry-url", "method", "package", "name", "url", "transport", "headers"]),
            "properties": {"inputs": {
                "propertyNames": {"pattern": "^[a-z][a-z0-9_]*$"},
                "additionalProperties": {"not": {"required": ["choices"]}}
            }},
        }),
    ];
    schema.insert("oneOf".into(), variants.into());
}

/// Adds the rules between the keys of a skill source.
fn skill_source_rules(schema: &mut Schema) {
    add_source_rules(schema, None, None);
}

/// Adds the rules between the keys of a plugin's table: a skill source's, and `skills` or
/// `exclude-skills`, not both.
fn plugin_rules(schema: &mut Schema) {
    skill_source_rules(schema);
    if let Some(Value::Array(forbidden)) =
        schema.get_mut("not").and_then(|not| not.get_mut("anyOf"))
    {
        forbidden.push(json!({"required": ["skills", "exclude-skills"]}));
    }
}

/// Adds the rules between the keys of instructions or the prompt, which may be `text`.
fn content_source_rules(schema: &mut Schema) {
    add_source_rules(schema, Some("text"), None);
}

/// Adds the rules between the keys of the base, which may be `oci` and has no `url`.
pub(crate) fn base_source_rules(schema: &mut Schema) {
    add_source_rules(schema, None, Some("oci"));
}

/// Adds the rules between the keys of a source table: exactly one of `git`, `url`, `path` alone,
/// the `inline` key, or the `package` key, which replaces `url`; `tag`, `branch`, and `rev` only
/// with `git`, and at most one of them; `sha256` only with `url`.
fn add_source_rules(schema: &mut Schema, inline: Option<&str>, package: Option<&str>) {
    let variant = |required: &str, forbidden: &[&str]| {
        let forbidden: Vec<Value> = forbidden
            .iter()
            .copied()
            .chain(inline.filter(|inline| *inline != required))
            .chain(package.filter(|package| *package != required))
            .map(|key| json!({"required": [key]}))
            .collect();
        json!({"required": [required], "not": {"anyOf": forbidden}})
    };
    let mut variants = vec![
        variant("git", &["url", "sha256"]),
        variant("path", &["git", "url", "tag", "branch", "rev", "sha256"]),
    ];
    match package {
        Some(package) => variants.push(variant(package, &["path", "git", "tag", "branch", "rev"])),
        None => variants.insert(1, variant("url", &["git", "tag", "branch", "rev"])),
    }
    if let Some(inline) = inline {
        variants.push(variant(
            inline,
            &["path", "git", "url", "tag", "branch", "rev", "sha256"],
        ));
    }
    schema.insert("oneOf".into(), variants.into());
    schema.insert(
        "not".into(),
        json!({"anyOf": REF_PAIRS.map(|pair| json!({"required": pair}))}),
    );
}

/// Returns the JSON Schema of `pandra.toml`, draft 2020-12, identified by its `v0` URL.
///
/// # Panics
///
/// Never in practice: a generated schema is always JSON.
pub fn definition_schema() -> Value {
    pandra_protocol::toml_schema::<DefinitionFile>(crate::PANDRA_TOML_SCHEMA_URL)
}
