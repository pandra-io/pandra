//! The MCP Bundle manifest of a bundled server, `mcp/<name>/manifest.json` (specification section
//! 4.5): its reader, which checks every rule of the section, and its writer, and the translation
//! between MCPB's variables and Pandra's templates.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use super::input::{InputDecl, InputFormat};
use super::support::RegistryType;
use super::template::{Template, TemplateError, Token};
use crate::digest::Digest;
use crate::display::Untrusted;
use crate::jcs::{MAX_JSON_BYTES, to_canonical_vec};
use crate::names::{EnvVarName, ServerName};
use crate::path::{PackagePath, PathProblem};
use crate::tree::{FileMode, Node, Tree};

/// The one `manifest_version` a package holds.
const MANIFEST_VERSION: &str = "0.4";
/// The manifest's file name at the top of the server's directory.
pub const MANIFEST: &str = "manifest.json";
/// MCPB's variable for the server's directory.
const DIRNAME: &str = "${__dirname}";
/// MCPB's beginning of a variable that refers to an input.
const USER_CONFIG: &str = "${user_config.";
/// The token that stands for the session's workspace, in both forms.
const WORKSPACE: &str = "${WORKSPACE}";
/// Pandra's variable for the server's directory.
const SERVER_ROOT: &str = "${SERVER_ROOT}";
/// The descriptive values Pandra writes, which depend only on the server.
const VERSION: &str = "0.0.0";
const DESCRIPTION: &str = "MCP server bundled in an agent package";
const AUTHOR: &str = "unknown";

/// The runtime that runs a bundled server's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    /// Node.js, which runs the entry point as a script.
    Node,
    /// uv, which runs the entry point in the project's locked environment.
    Uv,
    /// The entry point is the executable itself.
    Binary,
}

impl Runtime {
    /// Returns the runtime as written in `runtime` and `server.type`.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Uv => "uv",
            Self::Binary => "binary",
        }
    }

    /// Returns the runtime that `name` names, or `None` for a name no runtime has.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Node, Self::Uv, Self::Binary]
            .into_iter()
            .find(|runtime| runtime.as_str() == name)
    }

    /// Returns `command` and the arguments before the author's, with `root` for the server's
    /// directory, as section 4.5's table gives them.
    #[must_use]
    pub fn command_line(self, root: &str, entry: &str) -> (String, Vec<String>) {
        let entry = format!("{root}/{entry}");
        match self {
            Self::Node => ("node".to_owned(), vec![entry]),
            Self::Uv => (
                "uv".to_owned(),
                vec![
                    "run".to_owned(),
                    "--project".to_owned(),
                    root.to_owned(),
                    "--locked".to_owned(),
                    entry,
                ],
            ),
            Self::Binary => (entry, Vec::new()),
        }
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `bundle` of a server in `agent.json`: the digest of its directory `mcp/<name>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleRef {
    /// The digest of the deterministic archive of the server's directory.
    pub digest: Digest,
}

/// What a bundled server's `manifest.json` says about running it. The descriptive fields, which
/// take no part in running the server, are not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleManifest {
    /// The runtime.
    runtime: Runtime,
    /// The entry point, below the server's directory.
    entry: PackagePath,
    /// The author's arguments, as Pandra templates.
    arguments: Vec<String>,
    /// The environment variables, in name order, with values as Pandra templates.
    env: Vec<(String, String)>,
    /// The inputs by name.
    inputs: BTreeMap<String, InputDecl>,
}

impl BundleManifest {
    /// Returns the runtime.
    #[must_use]
    pub fn runtime(&self) -> Runtime {
        self.runtime
    }

    /// Returns the entry point, a path below the server's directory.
    #[must_use]
    pub fn entry(&self) -> &PackagePath {
        &self.entry
    }

    /// Returns the author's arguments, which follow the runtime's command line, as Pandra
    /// templates: `${SERVER_ROOT}` for `${__dirname}`, `{name}` for `${user_config.name}`, and a
    /// literal brace doubled.
    #[must_use]
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }

    /// Returns the environment variables in name order, their values as [`Self::arguments`] are.
    #[must_use]
    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// Returns the inputs by name. Each keeps its description, which prompts show.
    #[must_use]
    pub fn inputs(&self) -> &BTreeMap<String, InputDecl> {
        &self.inputs
    }

    /// Returns the bytes the manifest keeps in memory, at least: the text of its strings, the
    /// slots that hold them, and the nodes of its map of inputs, so a manifest of many short
    /// values is charged for each.
    #[must_use]
    pub fn kept_bytes(&self) -> u64 {
        // A node of std's B-tree holds up to 11 keys and values and 12 child pointers beside its
        // parent pointer and lengths, and every node but the root holds at least 5 entries, so a
        // map of n entries has at most n / 5 nodes, rounded up.
        const NODE_ENTRIES: usize = 11;
        const MIN_NODE_ENTRIES: usize = 5;
        let node = NODE_ENTRIES * (size_of::<String>() + size_of::<InputDecl>())
            + (NODE_ENTRIES + 3) * size_of::<usize>();
        let text = |text: &String| text.capacity();
        let optional = |text: &Option<String>| text.as_ref().map_or(0, String::capacity);
        let entry = self.entry.as_str().len();
        let arguments = self.arguments.capacity() * size_of::<String>()
            + self.arguments.iter().map(text).sum::<usize>();
        let env = self.env.capacity() * size_of::<(String, String)>()
            + self
                .env
                .iter()
                .map(|(name, value)| text(name) + text(value))
                .sum::<usize>();
        let nodes = self.inputs.len().div_ceil(MIN_NODE_ENTRIES) * node;
        let inputs = self
            .inputs
            .iter()
            .map(|(name, decl)| {
                text(name)
                    + optional(&decl.description)
                    + optional(&decl.default)
                    + optional(&decl.fixed)
                    + decl.choices.capacity() * size_of::<String>()
                    + decl.choices.iter().map(text).sum::<usize>()
            })
            .sum::<usize>();
        u64::try_from(entry + arguments + env + nodes + inputs).unwrap_or(u64::MAX)
    }

    /// Checks the rules of section 4.5 over the server's directory `files`, which holds
    /// `manifest.json` at its root: the entry point is a regular file, executable for `binary`,
    /// and a `uv` server has `pyproject.toml` and then `uv.lock` as regular files.
    ///
    /// # Errors
    ///
    /// [`BundleError::Entry`] for an entry point that is missing, not a regular file, or not
    /// executable; [`BundleError::UvProject`] for a missing `pyproject.toml` or `uv.lock`, the
    /// latter only when every other rule holds; and [`BundleError::UvFile`] for either of them
    /// as an entry of another kind.
    pub fn check_files(&self, files: &Tree) -> Result<(), BundleError> {
        let entry_error = |problem| BundleError::Entry {
            path: self.entry.to_string(),
            problem,
        };
        match files.get(self.entry.as_str()) {
            None => return Err(entry_error(EntryProblem::Missing)),
            Some(Node::Directory) => return Err(entry_error(EntryProblem::NotRegularFile)),
            Some(Node::File(file)) => {
                if self.runtime == Runtime::Binary && file.mode() != FileMode::Executable {
                    return Err(entry_error(EntryProblem::NotExecutable));
                }
            }
        }
        if self.runtime == Runtime::Uv {
            for path in ["pyproject.toml", "uv.lock"] {
                match files.get(path) {
                    None => return Err(BundleError::UvProject { missing: path }),
                    Some(Node::Directory) => {
                        return Err(BundleError::UvFile {
                            path: path.to_owned(),
                        });
                    }
                    Some(Node::File(_)) => {}
                }
            }
        }
        Ok(())
    }
}

/// A bundled server's code as a run takes it: its manifest and the digest of its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleExecution {
    /// What the manifest says about running the server.
    manifest: BundleManifest,
    /// The digest of the server's directory, `bundle.digest`.
    digest: Digest,
}

impl BundleExecution {
    /// Returns the execution of the code whose directory has `digest` and whose manifest is
    /// `manifest`.
    pub(crate) fn new(manifest: BundleManifest, digest: Digest) -> Self {
        Self { manifest, digest }
    }

    /// Returns the manifest.
    #[must_use]
    pub fn manifest(&self) -> &BundleManifest {
        &self.manifest
    }

    /// Returns the digest of the server's directory.
    #[must_use]
    pub fn digest(&self) -> &Digest {
        &self.digest
    }
}

/// Why an entry point breaks the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryProblem {
    /// It is not a package path.
    Path(PathProblem),
    /// It is `manifest.json`, which the package puts there.
    Manifest,
    /// The directory has no entry there.
    Missing,
    /// The entry is a directory.
    NotRegularFile,
    /// A `binary` server's entry point is not executable.
    NotExecutable,
    /// It holds `${`, which an MCPB client reads as a variable in the command line.
    Variable,
}

impl fmt::Display for EntryProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(problem) => write!(f, "is not a package path: {problem}"),
            Self::Manifest => f.write_str("is the bundle's manifest"),
            Self::Missing => f.write_str("is not in the server's directory"),
            Self::NotRegularFile => f.write_str("is not a regular file"),
            Self::NotExecutable => f.write_str("is not executable"),
            Self::Variable => f.write_str("holds `${`, which an MCPB client reads as a variable"),
        }
    }
}

/// A rule of section 4.5 that a bundled server's `manifest.json` or directory breaks.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BundleError {
    /// `manifest.json` is larger than a JSON document may be.
    #[error("manifest.json is {len} bytes, more than the {max} allowed")]
    TooLarge {
        /// Its size.
        len: usize,
        /// [`MAX_JSON_BYTES`].
        max: usize,
    },
    /// `manifest.json` is not JSON of the manifest's shape.
    #[error("manifest.json is not an MCPB manifest: {}", Untrusted(.reason))]
    NotJson {
        /// The parser's reason.
        reason: String,
    },
    /// `manifest.json` differs from its canonical JSON.
    #[error("manifest.json is not in canonical JSON")]
    NotCanonical,
    /// `manifest_version` is not `0.4`.
    #[error(
        "manifest.json has manifest_version {}, not \"0.4\"",
        .value.as_ref().map_or_else(|| "missing".to_owned(), |value| format!("\"{}\"", Untrusted(value)))
    )]
    Version {
        /// The version written, if any.
        value: Option<String>,
    },
    /// A field the section does not list.
    #[error("manifest.json has the field `{}`, which a bundled server cannot hold", Untrusted(.field))]
    UnknownField {
        /// The field's name.
        field: String,
    },
    /// `server.type` is not a runtime.
    #[error("server.type \"{}\" is not node, uv, or binary", Untrusted(.value))]
    Runtime {
        /// The type written.
        value: String,
    },
    /// `command` and the first arguments are not the runtime's command line.
    #[error("server.mcp_config does not start with the runtime's command line")]
    CommandLine,
    /// The entry point breaks a rule.
    #[error("entry point \"{}\" {problem}", Untrusted(.path))]
    Entry {
        /// The entry point as written.
        path: String,
        /// The rule.
        problem: EntryProblem,
    },
    /// A `uv` server lacks `pyproject.toml` or `uv.lock`.
    #[error("a uv server needs {missing} at the top of its directory")]
    UvProject {
        /// The missing file.
        missing: &'static str,
    },
    /// A `uv` server's `pyproject.toml` or `uv.lock` is not a regular file.
    #[error("{path} of a uv server is not a regular file")]
    UvFile {
        /// The entry.
        path: String,
    },
    /// A `${...}` other than `${__dirname}`, `${WORKSPACE}`, and `${user_config.<key>}`.
    #[error("\"{}\" uses a variable a bundled server cannot have", Untrusted(.value))]
    Variable {
        /// The value that holds it.
        value: String,
    },
    /// A `${user_config.<key>}` whose key is not an input.
    #[error("${{user_config.{}}} refers to no input", Untrusted(.key))]
    UnknownInput {
        /// The key.
        key: String,
    },
    /// An input that no argument or environment variable uses.
    #[error("input `{}` is not used", Untrusted(.key))]
    UnusedInput {
        /// The input's key.
        key: String,
    },
    /// An input key that does not match `[a-z][a-z0-9_]*`.
    #[error("input name `{}` must match [a-z][a-z0-9_]*", Untrusted(.key))]
    InputName {
        /// The key.
        key: String,
    },
    /// An input `type` other than `string`, `number`, `boolean`, and `file`.
    #[error("input type \"{}\" is not string, number, boolean, or file", Untrusted(.value))]
    InputType {
        /// The type written.
        value: String,
    },
    /// A sensitive input with a `default`.
    #[error("sensitive input `{}` has a default", Untrusted(.key))]
    SecretDefault {
        /// The input's key.
        key: String,
    },
    /// A sensitive input used in an argument.
    #[error("sensitive input `{}` is used in an argument", Untrusted(.key))]
    SecretInArgument {
        /// The input's key.
        key: String,
    },
    /// A literal `$` right before `${user_config.<key>}`, which a Pandra template cannot write.
    #[error(
        "\"{}\" has a `$` right before an input, which a bundled server cannot have",
        Untrusted(.value)
    )]
    DollarBeforeInput {
        /// The value that holds it.
        value: String,
    },
    /// An environment variable name that is malformed or configures the runtime.
    #[error("environment variable `{}` cannot be set for this runtime", Untrusted(.name))]
    EnvName {
        /// The name.
        name: String,
    },
}

/// Reports whether `env` of a server of `runtime` may not set `name`: the names section 4.1
/// refuses for an `npm` package for `node`, for a `pypi` package for `uv`, and for every type
/// for `binary`.
pub(crate) fn refused_env_name(runtime: Runtime, name: &str) -> bool {
    match runtime {
        Runtime::Node => RegistryType::Npm.configures_runner(name),
        Runtime::Uv => RegistryType::Pypi.configures_runner(name),
        Runtime::Binary => RegistryType::Other(String::new()).configures_runner(name),
    }
}

/// The manifest as JSON. Every object refuses fields it does not list, and every optional field
/// is written only when it holds something, so that re-serializing a valid manifest gives its
/// bytes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Model {
    manifest_version: String,
    name: String,
    version: String,
    description: String,
    author: Author,
    server: Server,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    user_config: BTreeMap<String, UserConfig>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Author {
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    #[serde(rename = "type")]
    kind: String,
    entry_point: String,
    mcp_config: McpConfig,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpConfig {
    command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserConfig {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    required: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    sensitive: bool,
}

/// Lets an optional flag be written only when it is `true`.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !value
}

/// Only `manifest_version`, read first so that a manifest of another version is refused for its
/// version rather than for a field that version has.
#[derive(Deserialize)]
struct VersionProbe {
    manifest_version: Option<String>,
}

/// Reads a bundled server's `manifest.json` and checks the rules of section 4.5 that concern the
/// manifest alone, in this order: its size, JSON, the version, the fields, the canonical form,
/// the runtime and its command line, the entry point's form, the variables, the inputs, and the
/// environment variable names.
///
/// # Errors
///
/// The [`BundleError`] of the first rule broken.
pub fn parse(manifest: &[u8]) -> Result<BundleManifest, BundleError> {
    if manifest.len() > MAX_JSON_BYTES {
        return Err(BundleError::TooLarge {
            len: manifest.len(),
            max: MAX_JSON_BYTES,
        });
    }
    let probe: VersionProbe = serde_json::from_slice(manifest).map_err(|error| not_json(&error))?;
    if probe.manifest_version.as_deref() != Some(MANIFEST_VERSION) {
        return Err(BundleError::Version {
            value: probe.manifest_version,
        });
    }
    let model: Model = serde_json::from_slice(manifest).map_err(|error| {
        unknown_field(&error).map_or_else(
            || not_json(&error),
            |field| BundleError::UnknownField { field },
        )
    })?;
    let canonical = to_canonical_vec(&model).map_err(|_| BundleError::NotCanonical)?;
    if canonical != manifest {
        return Err(BundleError::NotCanonical);
    }
    let Model {
        server,
        user_config,
        ..
    } = model;
    let runtime = Runtime::from_name(&server.kind).ok_or_else(|| BundleError::Runtime {
        value: server.kind.clone(),
    })?;
    let McpConfig { command, args, env } = server.mcp_config;
    let (want_command, want_args) = runtime.command_line(DIRNAME, &server.entry_point);
    if command != want_command || !args.starts_with(&want_args) {
        return Err(BundleError::CommandLine);
    }
    let entry_error = |problem| BundleError::Entry {
        path: server.entry_point.clone(),
        problem,
    };
    let entry = PackagePath::try_new(&server.entry_point)
        .map_err(|error| entry_error(EntryProblem::Path(error.problem)))?;
    if entry.as_str().eq_ignore_ascii_case(MANIFEST) {
        return Err(entry_error(EntryProblem::Manifest));
    }
    // The entry point is part of an argument, or the command, where MCPB clients expand `${`.
    if entry.as_str().contains("${") {
        return Err(entry_error(EntryProblem::Variable));
    }
    let mut used = Uses::default();
    let arguments = args[want_args.len()..]
        .iter()
        .map(|value| used.translate(value, Site::Argument))
        .collect::<Result<Vec<_>, _>>()?;
    let env = env
        .into_iter()
        .map(|(name, value)| Ok((name, used.translate(&value, Site::Env)?)))
        .collect::<Result<Vec<_>, BundleError>>()?;
    let inputs = inputs(user_config, &used)?;
    if let Some((name, _)) = env
        .iter()
        .find(|(name, _)| name.parse::<EnvVarName>().is_err() || refused_env_name(runtime, name))
    {
        return Err(BundleError::EnvName { name: name.clone() });
    }
    Ok(BundleManifest {
        runtime,
        entry,
        arguments,
        env,
        inputs,
    })
}

/// The error for bytes that do not parse as the manifest.
fn not_json(error: &serde_json::Error) -> BundleError {
    BundleError::NotJson {
        reason: error.to_string(),
    }
}

/// Returns the field that `error` names when it is serde's unknown-field error, whose message is
/// ``unknown field `<field>`, expected ...`` or ``unknown field `<field>`, there are no fields``.
fn unknown_field(error: &serde_json::Error) -> Option<String> {
    if !error.is_data() {
        return None;
    }
    let message = error.to_string();
    let rest = message.strip_prefix("unknown field `")?;
    let end = rest
        .rfind("`, expected")
        .or_else(|| rest.rfind("`, there are no fields"))?;
    Some(rest[..end].to_owned())
}

/// Where a value sits, which decides whether a sensitive input may appear in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Site {
    /// An argument.
    Argument,
    /// An environment variable's value.
    Env,
}

/// The inputs that the arguments and environment variables refer to, and where.
#[derive(Debug, Default)]
struct Uses {
    /// Every key referred to.
    keys: BTreeSet<String>,
    /// The keys referred to in an argument.
    in_arguments: BTreeSet<String>,
}

impl Uses {
    /// Returns MCPB's `value` as a Pandra template, noting the inputs it refers to: `${__dirname}`
    /// becomes `${SERVER_ROOT}`, `${user_config.<key>}` becomes `{<key>}`, `${WORKSPACE}` stays,
    /// and each literal brace is doubled.
    fn translate(&mut self, value: &str, site: Site) -> Result<String, BundleError> {
        let variable = || BundleError::Variable {
            value: value.to_owned(),
        };
        let mut out = String::with_capacity(value.len());
        let mut rest = value;
        while let Some(index) = rest.find(['{', '}', '$']) {
            out.push_str(&rest[..index]);
            let tail = &rest[index..];
            let length = if tail.starts_with("${") {
                let end = tail.find('}').ok_or_else(variable)?;
                let token = &tail[..=end];
                if token == DIRNAME {
                    out.push_str(SERVER_ROOT);
                } else if token == WORKSPACE {
                    out.push_str(WORKSPACE);
                } else if let Some(key) = token
                    .strip_prefix(USER_CONFIG)
                    .and_then(|key| key.strip_suffix('}'))
                {
                    // A Pandra template reads `$` then `{key}` as the variable `${key}`.
                    if out.ends_with('$') {
                        return Err(BundleError::DollarBeforeInput {
                            value: value.to_owned(),
                        });
                    }
                    out.push('{');
                    out.push_str(key);
                    out.push('}');
                    self.keys.insert(key.to_owned());
                    if site == Site::Argument {
                        self.in_arguments.insert(key.to_owned());
                    }
                } else {
                    return Err(variable());
                }
                end + 1
            } else {
                // A `$` alone, or a literal brace, which a template writes doubled.
                let c = &tail[..1];
                out.push_str(c);
                if c != "$" {
                    out.push_str(c);
                }
                1
            };
            rest = &tail[length..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// Returns the inputs of `user_config`, after checking the rules on inputs: each key's form, each
/// type, a sensitive input's default and use, and that every key is used and every use is a key.
fn inputs(
    user_config: BTreeMap<String, UserConfig>,
    used: &Uses,
) -> Result<BTreeMap<String, InputDecl>, BundleError> {
    if let Some(key) = user_config.keys().find(|key| !is_input_name(key)) {
        return Err(BundleError::InputName { key: key.clone() });
    }
    if let Some(key) = used.keys.iter().find(|key| !user_config.contains_key(*key)) {
        return Err(BundleError::UnknownInput { key: key.clone() });
    }
    let mut decls = BTreeMap::new();
    for (key, input) in user_config {
        let format = match input.kind.as_str() {
            "string" => InputFormat::String,
            "number" => InputFormat::Number,
            "boolean" => InputFormat::Boolean,
            "file" => InputFormat::Filepath,
            _ => return Err(BundleError::InputType { value: input.kind }),
        };
        if !used.keys.contains(&key) {
            return Err(BundleError::UnusedInput { key });
        }
        if input.sensitive && input.default.is_some() {
            return Err(BundleError::SecretDefault { key });
        }
        if input.sensitive && used.in_arguments.contains(&key) {
            return Err(BundleError::SecretInArgument { key });
        }
        decls.insert(
            key,
            InputDecl {
                description: Some(input.description),
                is_required: input.required,
                is_secret: input.sensitive,
                default: input.default,
                choices: Vec::new(),
                format,
                fixed: None,
            },
        );
    }
    Ok(decls)
}

/// Reports whether `key` matches `[a-z][a-z0-9_]*`.
fn is_input_name(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// What a bundled server's `manifest.json` is written from.
#[derive(Debug, Clone, Copy)]
pub struct BundleSpec<'a> {
    /// The server's name, written as the manifest's `name`.
    pub name: &'a ServerName,
    /// The runtime.
    pub runtime: Runtime,
    /// The entry point, below the server's directory.
    pub entry: &'a PackagePath,
    /// The author's arguments, as Pandra templates that [`Template::parse_bundled`] reads.
    pub arguments: &'a [String],
    /// The environment variables, their values as the arguments are.
    pub env: &'a [(String, String)],
    /// The inputs by name. An input's `choices` and fixed value have no field in MCPB, and a
    /// bundled server's definition has neither.
    pub inputs: &'a BTreeMap<String, InputDecl>,
}

/// Writes the `manifest.json` of the server `spec` describes, as JCS bytes with the descriptive
/// values of section 4.5: `${SERVER_ROOT}` becomes `${__dirname}`, `{name}` becomes
/// `${user_config.name}`, `{{` and `}}` become `{` and `}`, and the format `filepath` becomes the
/// type `file`. It checks no rule of the section; [`parse`] does.
///
/// # Errors
///
/// [`BundleError::Variable`] for an argument or value that is not a template
/// [`Template::parse_bundled`] accepts.
///
/// # Panics
///
/// Never in practice: the manifest holds only strings, maps of strings, and flags.
pub fn write(spec: &BundleSpec<'_>) -> Result<Vec<u8>, BundleError> {
    let (command, mut args) = spec.runtime.command_line(DIRNAME, spec.entry.as_str());
    for argument in spec.arguments {
        args.push(to_mcpb(argument)?);
    }
    let env = spec
        .env
        .iter()
        .map(|(name, value)| Ok((name.clone(), to_mcpb(value)?)))
        .collect::<Result<BTreeMap<_, _>, BundleError>>()?;
    let user_config = spec
        .inputs
        .iter()
        .map(|(key, decl)| {
            let config = UserConfig {
                kind: match decl.format {
                    InputFormat::String => "string",
                    InputFormat::Number => "number",
                    InputFormat::Boolean => "boolean",
                    InputFormat::Filepath => "file",
                }
                .to_owned(),
                title: key.clone(),
                description: decl.description.clone().unwrap_or_else(|| key.clone()),
                default: decl.default.clone(),
                required: decl.is_required,
                sensitive: decl.is_secret,
            };
            (key.clone(), config)
        })
        .collect();
    let model = Model {
        manifest_version: MANIFEST_VERSION.to_owned(),
        name: spec.name.to_string(),
        version: VERSION.to_owned(),
        description: DESCRIPTION.to_owned(),
        author: Author {
            name: AUTHOR.to_owned(),
        },
        server: Server {
            kind: spec.runtime.as_str().to_owned(),
            entry_point: spec.entry.to_string(),
            mcp_config: McpConfig { command, args, env },
        },
        user_config,
    };
    Ok(to_canonical_vec(&model).expect("the manifest's model serializes"))
}

/// Returns a Pandra template as MCPB writes it.
fn to_mcpb(text: &str) -> Result<String, BundleError> {
    let template =
        Template::parse_bundled(text).map_err(|_: TemplateError| BundleError::Variable {
            value: text.to_owned(),
        })?;
    let mut out = String::with_capacity(text.len());
    for token in template.tokens() {
        match token {
            Token::Text(literal) => out.push_str(literal),
            Token::Workspace => out.push_str(WORKSPACE),
            Token::ServerRoot => out.push_str(DIRNAME),
            Token::Placeholder(name) => {
                out.push_str(USER_CONFIG);
                out.push_str(name);
                out.push('}');
            }
        }
    }
    Ok(out)
}
