//! The agent definition, `pandra.toml`: its model, its validation, and its JSON Schema.

mod base;
mod hooks;
mod mcp;
mod parse;
mod plugin;
#[cfg(feature = "schema")]
pub(crate) mod schema;
pub(crate) mod source;
pub(crate) mod suggest;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use pandra_mcp::NativeServer;
use pandra_package::{
    AgentName, EnvVarName, HookEvent, Matcher, Namespace, ServerName, SkillName, SkillRef,
    Untrusted,
};
use pandra_protocol::{IssueCode, Reservation, ReservedEnv};

use crate::location::Location;

pub(crate) use parse::{Field, TableAt, Walker, find, parse_toml};
#[cfg(feature = "schema")]
pub(crate) use schema::base_source_rules;
pub(crate) use source::{
    GitRef, SOURCE_KEYS, Source, base_source, full_commit, is_https_source_url, refuse_archive,
    refuse_browser_page, sha256_hex, source,
};

/// A valid agent definition.
///
/// It comes only from [`Definition::parse`], so every value in it follows the rules of the
/// specification that can be checked without reading the sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Definition {
    name: AgentName,
    version: Option<String>,
    description: Option<String>,
    license: Option<String>,
    authors: Vec<String>,
    homepage: Option<String>,
    repository: Option<String>,
    base: Option<BaseEntry>,
    instructions: Vec<InstructionsEntry>,
    prompt: Option<PromptEntry>,
    skills: Vec<SkillEntry>,
    plugins: Vec<PluginEntry>,
    mcp_servers: Vec<McpServerEntry>,
    env: BTreeMap<EnvVarName, EnvEntry>,
    hooks: Vec<HookEntry>,
}

impl Definition {
    /// Parses and validates the text of `pandra.toml`. `reserved` holds the environment variable
    /// names an agent cannot declare.
    ///
    /// The text comes from projects anyone may write, so every problem is reported, none stops
    /// the others from being found, and messages show the file's keys and values only through
    /// [`Untrusted`].
    ///
    /// # Errors
    ///
    /// Returns every problem in file order: text that is not TOML (that problem alone), unknown
    /// keys and tables with the closest valid key, missing keys, values of the wrong type or
    /// against the rules of the specification, and reserved `[env]` names.
    pub fn parse(text: &str, reserved: &ReservedEnv) -> Result<Self, DefinitionErrors> {
        parse::parse(text, reserved)
    }

    /// Returns the agent's name.
    pub fn name(&self) -> &AgentName {
        &self.name
    }

    /// Returns the agent's version, a Semantic Versioning 2.0.0 version.
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Returns the one-line description.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Returns the SPDX license expression.
    pub fn license(&self) -> Option<&str> {
        self.license.as_deref()
    }

    /// Returns the authors, empty when none are declared.
    pub fn authors(&self) -> &[String] {
        &self.authors
    }

    /// Returns the homepage, an absolute `https://` or `http://` URL.
    pub fn homepage(&self) -> Option<&str> {
        self.homepage.as_deref()
    }

    /// Returns the source repository, an absolute `https://` or `http://` URL.
    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    /// The base, when the definition has one.
    pub fn base(&self) -> Option<&BaseEntry> {
        self.base.as_ref()
    }

    /// Returns the instructions in the order they are joined.
    pub fn instructions(&self) -> &[InstructionsEntry] {
        &self.instructions
    }

    /// Returns the prompt.
    pub fn prompt(&self) -> Option<&PromptEntry> {
        self.prompt.as_ref()
    }

    /// Returns the skill sources in file order, which has no meaning.
    pub fn skills(&self) -> &[SkillEntry] {
        &self.skills
    }

    /// The plugins, in file order.
    pub fn plugins(&self) -> &[PluginEntry] {
        &self.plugins
    }

    /// Returns the MCP servers in file order.
    pub fn mcp_servers(&self) -> &[McpServerEntry] {
        &self.mcp_servers
    }

    /// Returns the declared environment variables.
    pub fn env(&self) -> &BTreeMap<EnvVarName, EnvEntry> {
        &self.env
    }

    /// Returns the `[[hooks]]` entries in file order.
    pub fn hooks(&self) -> &[HookEntry] {
        &self.hooks
    }

    /// Reports whether the base, any instructions, the prompt, any skill, or any plugin
    /// comes from a Git, HTTPS, or OCI source, which the lockfile pins.
    pub fn has_external_sources(&self) -> bool {
        let contents = self
            .instructions
            .iter()
            .map(|entry| &entry.content)
            .chain(self.prompt.iter().map(|entry| &entry.content));
        let mut sources = contents
            .filter_map(|content| match content {
                Content::Source(source) => Some(source),
                Content::Text(_) => None,
            })
            .chain(self.skills.iter().map(|entry| &entry.source))
            .chain(self.plugins.iter().map(|entry| &entry.source))
            .chain(self.base.iter().map(|entry| &entry.source));
        sources.any(Source::is_external)
    }
}

/// What instructions or the prompt consist of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A source resolving to one Markdown file.
    Source(Source),
    /// Inline text, `text = "..."`.
    Text(String),
}

/// One `[[instructions]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionsEntry {
    /// The file or text.
    pub content: Content,
    /// Where the entry starts.
    pub location: Location,
}

/// The `[prompt]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEntry {
    /// The file or text.
    pub content: Content,
    /// Where the table starts.
    pub location: Location,
}

/// One `[skills.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    /// The table's key, which is the skill's name.
    pub name: SkillName,
    /// Where the skill's directory comes from.
    pub source: Source,
    /// Where the table starts.
    pub location: Location,
}

/// One `[plugins.<name>]` table: a plugin's source and which of its skills to take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginEntry {
    /// The table's key: the plugin's name, and the namespace of its skills.
    pub name: Namespace,
    /// Where the plugin comes from.
    pub source: Source,
    /// `exclude-skills`, when the table has the key.
    pub exclude_skills: Option<Exclusions<SkillName>>,
    /// `skills`, when the table has the key; never with `exclude_skills`.
    pub skills: Option<Exclusions<SkillName>>,
    /// `hooks` as written, and where its key is, when the table has the key.
    pub hooks: Option<(bool, Location)>,
    /// Where the table starts.
    pub location: Location,
}

impl PluginEntry {
    /// Whether the agent takes the plugin's hooks: unless the table has `hooks = false`.
    pub fn takes_hooks(&self) -> bool {
        self.hooks.as_ref().is_none_or(|(take, _)| *take)
    }

    /// Which of the plugin's skills the table takes.
    pub fn choice(&self) -> SkillChoice {
        match (&self.skills, &self.exclude_skills) {
            (Some(listed), _) => SkillChoice::Only(listed.names.clone()),
            (None, excluded) => {
                SkillChoice::Except(excluded.as_ref().map_or_else(Vec::new, |e| e.names.clone()))
            }
        }
    }

    /// The key that names skills, `skills` or `exclude-skills`, with its names, when the table
    /// has one.
    pub fn listed(&self) -> Option<(&'static str, &Exclusions<SkillName>)> {
        match (&self.skills, &self.exclude_skills) {
            (Some(listed), _) => Some(("skills", listed)),
            (None, Some(excluded)) => Some(("exclude-skills", excluded)),
            (None, None) => None,
        }
    }

    /// Which of the plugin's skills the table takes, as a set: a definition may list many, and
    /// each skill of the plugin is looked up in it.
    pub fn skill_filter(&self) -> SkillFilter<'_> {
        SkillFilter {
            listed: self
                .listed()
                .map_or_default(|(_, listed)| listed.names.iter().collect()),
            only: self.skills.is_some(),
        }
    }
}

/// Which of a plugin's skills a `[plugins.<name>]` table takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillChoice {
    /// `exclude-skills`: every skill but these, which may be none.
    Except(Vec<SkillName>),
    /// `skills`: these and no others.
    Only(Vec<SkillName>),
}

impl SkillChoice {
    /// Which of the plugin's skills the choice takes, as a set: a list may be long, and each
    /// skill of the plugin is looked up in it.
    pub fn filter(&self) -> SkillFilter<'_> {
        let (names, only) = match self {
            Self::Except(names) => (names, false),
            Self::Only(names) => (names, true),
        };
        SkillFilter {
            listed: names.iter().collect(),
            only,
        }
    }
}

/// Which of a plugin's skills its table takes, for looking up many.
#[derive(Debug, Clone)]
pub struct SkillFilter<'a> {
    /// The names the table's `skills` or `exclude-skills` lists.
    listed: BTreeSet<&'a SkillName>,
    /// Whether the names are the ones taken, from `skills`.
    only: bool,
}

impl SkillFilter<'_> {
    /// Whether the skill `name` is taken.
    pub fn takes(&self, name: &SkillName) -> bool {
        self.listed.contains(name) == self.only
    }
}

/// The names an `exclude-` key or a plugin's `skills` lists, with where the key is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusions<T> {
    /// The names in file order, each once.
    pub names: Vec<T>,
    /// Where the key is written.
    pub location: Location,
}

/// The `[base]` table: the agent a definition builds on, and what to leave out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseEntry {
    /// The base: a project (`path` or `git`) or a package (`oci`).
    pub source: Source,
    /// `exclude-skills`, when the table has the key.
    pub exclude_skills: Option<Exclusions<SkillRef>>,
    /// `exclude-mcp-servers`, when the table has the key.
    pub exclude_mcp_servers: Option<Exclusions<ServerName>>,
    /// Where `exclude-instructions = true` is written.
    pub exclude_instructions: Option<Location>,
    /// Where the table starts.
    pub location: Location,
}

/// One `[mcp-servers.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerEntry {
    /// The server, with the name the harness sees.
    pub server: NativeServer,
    /// Where the table starts.
    pub location: Location,
}

/// One `[[hooks]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEntry {
    /// The event the hook runs on.
    pub event: HookEvent,
    /// Which values of the event run it; `None` for every value.
    pub matcher: Option<Matcher>,
    /// The file it runs, as written: a path that starts with `hooks/`, without `.` or `..`
    /// segments.
    pub command: String,
    /// How long it may run, in seconds, when the entry sets it.
    pub timeout: Option<u32>,
    /// Where the entry starts.
    pub location: Location,
}

/// One `[env.<NAME>]` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvEntry {
    /// Whether a run fails when the variable has no value.
    pub required: bool,
    /// Whether the value is sensitive, so it is redacted and never comes from the package.
    pub secret: bool,
    /// What the variable is for.
    pub description: Option<String>,
    /// Where the variable's name is written.
    pub location: Location,
}

/// Every problem that makes a text an invalid agent definition, at least one, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionErrors(Vec<DefinitionProblem>);

impl DefinitionErrors {
    /// Returns the problems in file order.
    pub fn problems(&self) -> &[DefinitionProblem] {
        &self.0
    }
}

/// Shows the first problem and how many follow it.
impl fmt::Display for DefinitionErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut problems = self.0.iter();
        if let Some(first) = problems.next() {
            write!(f, "{first}")?;
        }
        match problems.len() {
            0 => Ok(()),
            1 => f.write_str(" (and 1 more problem)"),
            more => write!(f, " (and {more} more problems)"),
        }
    }
}

impl std::error::Error for DefinitionErrors {}

/// One problem in an agent definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionProblem {
    /// Where the key or value is, or the start of the file for a missing top-level key.
    pub location: Location,
    /// The dotted key, such as `skills.review.git` or `instructions[0].path` (entries count from
    /// 0), or empty when the text is not TOML. It is untrusted text.
    pub key: String,
    /// What is wrong.
    pub kind: ProblemKind,
    /// The valid key closest to an unknown one.
    pub suggestion: Option<String>,
}

/// Writes `line:column: message`, showing the key through [`Untrusted`].
impl fmt::Display for DefinitionProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = Untrusted(&self.key);
        write!(f, "{}: ", self.location)?;
        match &self.kind {
            ProblemKind::Unknown => write!(f, "unknown key `{key}`")?,
            ProblemKind::Missing => write!(f, "missing key `{key}`")?,
            ProblemKind::Invalid(reason) if self.key.is_empty() => f.write_str(reason)?,
            ProblemKind::Invalid(reason) => write!(f, "`{key}`: {reason}")?,
            ProblemKind::Reserved(why) => write!(f, "`{key}`: is a reserved name: {why}")?,
            ProblemKind::Refused(reason) => write!(f, "`{key}`: {reason}")?,
        }
        match &self.suggestion {
            Some(suggestion) => write!(f, "; did you mean `{suggestion}`?"),
            None => Ok(()),
        }
    }
}

/// What is wrong with a key or value of an agent definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemKind {
    /// The key is not one the table takes.
    Unknown,
    /// A required key is absent.
    Missing,
    /// The value has the wrong type or breaks a rule; the reason shows file text only through
    /// [`Untrusted`].
    Invalid(String),
    /// An `[env]` name that Pandra or a harness adapter removes or sets, so the agent can never
    /// receive a value.
    Reserved(Reservation),
    /// A key the table takes in other places but not here, with why.
    Refused(&'static str),
}

impl ProblemKind {
    /// Returns the issue code that reports a problem of this kind.
    pub fn code(&self) -> IssueCode {
        match self {
            Self::Unknown | Self::Refused(_) => IssueCode::KeyUnknown,
            Self::Missing => IssueCode::KeyMissing,
            Self::Invalid(_) => IssueCode::ValueInvalid,
            Self::Reserved(_) => IssueCode::EnvReserved,
        }
    }
}
