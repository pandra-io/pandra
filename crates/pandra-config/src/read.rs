//! Reading the configuration file into the typed model, with the line of every value and every
//! rule the file breaks.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pandra_package::SkillRef;
use pandra_protocol::{
    AddedSource, HarnessFeature, HarnessKind, Identity, InstructionsMode, PermissionMode,
    Reference, SecretName, is_part_name,
};
use thiserror::Error;
use toml_edit::{Document, Item, TableLike, Value};

use crate::allowed::parse_allowed;
use crate::model::{Configuration, WrittenValue, quoted, resolve_path, segment};
use crate::sources::parse_secret;
use crate::{ConfigOrigin, ConfigSource, Located, Location};

mod policy;
mod tables;

/// The largest configuration file that is read, in bytes.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The configuration could not be read at all.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// A file that `--config-file` or `PANDRA_CONFIG_FILE` names does not exist. Only the default
    /// location may be absent.
    #[error("the configuration file chosen by {origin} does not exist")]
    NamedFileMissing {
        /// The path that was named.
        path: PathBuf,
        /// What named it.
        origin: ConfigOrigin,
    },
    /// A named configuration file's directory does not exist; only the default location's is
    /// created.
    #[error("the directory of the configuration file does not exist")]
    DirectoryMissing {
        /// The file's path.
        path: PathBuf,
    },
    /// The configuration file's path is not a regular file.
    #[error("the configuration file is not a regular file")]
    NotAFile {
        /// The path.
        path: PathBuf,
    },
    /// A write would leave a file that breaks a rule, or the file to edit cannot be read as TOML.
    #[error("the configuration is not valid")]
    Invalid(ConfigProblem),
    /// The file or its directory could not be written.
    #[error("cannot write the configuration file")]
    Write {
        /// The path written.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// The file could not be read for a reason other than being absent.
    #[error("cannot read the configuration file")]
    Io {
        /// The path of the file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Why a configuration file cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// The path of the file.
    pub path: PathBuf,
    /// What is wrong with it.
    pub kind: ProblemKind,
}

/// What is wrong with a configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProblemKind {
    /// The path is not a regular file.
    NotRegularFile,
    /// The file is larger than 4 MiB.
    TooLarge,
    /// The file is not UTF-8.
    NotUtf8,
    /// The file starts with a UTF-8 byte order mark.
    ByteOrderMark,
    /// The file is not TOML; `line` is where parsing failed.
    NotToml {
        /// The line, from 1.
        line: u32,
    },
    /// The file is TOML but breaks rules of the specification, each listed.
    Invalid(Vec<ConfigIssue>),
}

/// One rule the file breaks, with the key and its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    /// The dotted key, with segments that are not bare keys in quotes.
    pub key: String,
    /// The line, from 1.
    pub line: u32,
    /// The rule.
    pub rule: Rule,
}

/// A rule of the specification that a configuration file breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// The key is not one the specification defines there.
    UnknownKey,
    /// A required key is missing.
    MissingKey,
    /// The value has the wrong type.
    Shape {
        /// What the key takes.
        expected: &'static str,
    },
    /// The value has the right type but is not allowed.
    InvalidValue {
        /// What the key takes.
        expected: &'static str,
    },
    /// An entry of a list does not parse as the kind of value the key takes.
    Unparsed {
        /// What the key takes each entry as, such as `destination`.
        what: &'static str,
        /// Why the entry does not parse; it never repeats the entry.
        reason: String,
    },
    /// The value names a part the file does not define.
    UndefinedReference {
        /// `target`, `secret`, `mcp configuration`, or `input`.
        kind: &'static str,
        /// The name.
        name: String,
    },
    /// A part that a command would remove is still named here.
    InUse {
        /// `target` or `secret`.
        kind: &'static str,
        /// The part's name.
        name: String,
    },
    /// A credential written as text instead of naming a secret.
    LiteralCredential,
    /// A logical secret has no source or several.
    OneSource,
    /// A `keychain` source names an item under another service than Pandra's own.
    ForeignKeychainItem {
        /// The item's service.
        service: String,
        /// The item's account.
        account: String,
    },
    /// A target's credential is a gateway's token without the variable of the gateway's URL.
    GatewayBaseUrlMissing {
        /// The variable of the gateway's URL.
        variable: &'static str,
    },
    /// A target's `env` holds more than one of its harness's credential variables.
    OneCredential,
    /// The variable name is one Pandra or the harness sets or removes.
    ReservedEnvName {
        /// Why, and what to use instead.
        why: String,
    },
    /// The harness settings key is one Pandra sets.
    SettingsReserved {
        /// Why Pandra sets it.
        reason: String,
        /// What to use instead, when there is something.
        alternative: Option<String>,
    },
    /// A `harness-features` name the harness does not have.
    FeatureUnknown {
        /// The harness.
        harness: HarnessKind,
        /// The name as written.
        feature: String,
        /// The names the harness has, in its order.
        supported: Vec<HarnessFeature>,
    },
    /// Target arguments repeat arguments the adapter passes itself.
    ArgsOverlap {
        /// The repeated flags, as written.
        overlaps: Vec<String>,
    },
    /// A target of a harness that needs a model with a provider names a provider, or has a
    /// credential, without a model, and the harness's default model is not of that provider.
    ModelRequired {
        /// The harness.
        harness: HarnessKind,
        /// The provider: the target's, or its credential's.
        provider: String,
        /// Whether the provider is the credential's.
        credential: bool,
        /// The harness's settings keys of its default provider and model, if it has them.
        keys: Option<(&'static str, &'static str)>,
    },
    /// A replacement's remote URL or header uses `${WORKSPACE}` (mcp.md, Placeholders).
    WorkspaceInRemote {
        /// The MCP configuration's name.
        server: String,
    },
    /// An `[agents]` or `[allowed-servers]` key that is not an agent's identity as Pandra shows
    /// it: another spelling, a reference with a version, or text that names no agent.
    IdentityKey {
        /// The whole key to write instead, such as `agents."github.com/acme/agents/reviewer"`;
        /// `None` when the key names no agent.
        key_to_write: Option<String>,
    },
}

/// A key in the file and the line it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigKey {
    /// The dotted key, with segments that are not bare keys in quotes.
    pub key: String,
    /// The line, from 1.
    pub line: u32,
}

/// The outcome of reading the configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "read once per command and matched by value everywhere; a box buys nothing"
)]
pub enum ConfigRead {
    /// No file: the default location holds none, or no configuration was chosen.
    Missing,
    /// The file was read.
    Read(Configuration),
    /// The file cannot be used, so it may use any name and any key.
    Unreadable(ConfigProblem),
}

impl ConfigRead {
    /// Reports whether the configuration has settings for `name`. An unreadable file might, so it
    /// counts for every name.
    pub fn uses_name(&self, name: &str) -> bool {
        match self {
            Self::Missing => false,
            Self::Read(config) => config.uses_name(name),
            Self::Unreadable(_) => true,
        }
    }

    /// The configuration, when the file was read.
    pub fn configuration(&self) -> Option<&Configuration> {
        match self {
            Self::Read(config) => Some(config),
            Self::Missing | Self::Unreadable(_) => None,
        }
    }
}

/// The text a configuration file starts with when it has a UTF-8 byte order mark.
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

/// Reads the configuration `source` chooses; `home` expands `~/` in paths. Nothing is written or
/// locked.
///
/// # Errors
///
/// [`ConfigError::NamedFileMissing`] when `--config-file` or `PANDRA_CONFIG_FILE` names a file
/// that does not exist, and [`ConfigError::Io`] when reading fails for another reason. A file that
/// exists but cannot be used is [`ConfigRead::Unreadable`], not an error.
pub fn read(source: &ConfigSource, home: &Path) -> Result<ConfigRead, ConfigError> {
    let Some(path) = source.path() else {
        return Ok(ConfigRead::Missing);
    };
    let file = path.path();
    let io_error = |source| ConfigError::Io {
        path: file.to_owned(),
        source,
    };
    // The metadata follows links, as dotfile managers link the file into place.
    let metadata = match fs::metadata(file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return match path.origin() {
                ConfigOrigin::Default => Ok(ConfigRead::Missing),
                origin => Err(ConfigError::NamedFileMissing {
                    path: file.to_owned(),
                    origin,
                }),
            };
        }
        Err(error) => return Err(io_error(error)),
    };
    let unreadable = |kind| {
        Ok(ConfigRead::Unreadable(ConfigProblem {
            path: file.to_owned(),
            kind,
        }))
    };
    if !metadata.is_file() {
        return unreadable(ProblemKind::NotRegularFile);
    }
    let text = match read_text(file).map_err(io_error)? {
        Ok(text) => text,
        Err(kind) => return unreadable(kind),
    };
    match parse_text(file, &text, home) {
        Ok(config) => Ok(ConfigRead::Read(config)),
        Err(problem) => Ok(ConfigRead::Unreadable(problem)),
    }
}

/// Reads the file at `path` as configuration text, or says why its content cannot be one: larger
/// than 4 MiB, starting with a byte order mark, or not UTF-8.
///
/// # Errors
///
/// The error of opening or reading the file.
pub fn read_text(path: &Path) -> io::Result<Result<String, ProblemKind>> {
    // The capped read tells a file that grew after the metadata call.
    let Some(bytes) = File::open(path).and_then(|file| pandra_fs::read_capped(file, MAX_BYTES))?
    else {
        return Ok(Err(ProblemKind::TooLarge));
    };
    if bytes.starts_with(BYTE_ORDER_MARK) {
        return Ok(Err(ProblemKind::ByteOrderMark));
    }
    Ok(String::from_utf8(bytes).map_err(|_| ProblemKind::NotUtf8))
}

/// The problem of `text` that TOML cannot parse, at the line where parsing failed.
pub fn not_toml(text: &str, error: &toml_edit::TomlError) -> ProblemKind {
    ProblemKind::NotToml {
        line: Lines::new(text).line(error.span().map_or(0, |span| span.start)),
    }
}

/// Reads `text` as the configuration file at `path`, checking every rule that needs no harness
/// adapter; `home` expands `~/` in paths.
///
/// # Errors
///
/// [`ProblemKind::TooLarge`] for text longer than a file that is read may be, so that an edit
/// never saves what the next read refuses, [`ProblemKind::NotToml`] when the text is not TOML,
/// and [`ProblemKind::Invalid`] with every rule it breaks.
pub fn parse_text(path: &Path, text: &str, home: &Path) -> Result<Configuration, ConfigProblem> {
    let problem = |kind| ConfigProblem {
        path: path.to_owned(),
        kind,
    };
    if u64::try_from(text.len()).map_or(true, |len| len > MAX_BYTES) {
        return Err(problem(ProblemKind::TooLarge));
    }
    let lines = Lines::new(text);
    let document = Document::parse(text).map_err(|error| problem(not_toml(text, &error)))?;
    let file: Arc<Path> = Arc::from(path);
    let mut walk = Walk {
        lines: &lines,
        text,
        file: Arc::clone(&file),
        issues: Vec::new(),
        declared: BTreeSet::new(),
    };
    let mut config = Configuration::empty(file);
    let dir = config.dir().to_owned();
    let root = document.as_table();
    for (key, item, line) in walk.entries(root) {
        if !SECTIONS.contains(&key) {
            walk.issue(segment(key), line, Rule::UnknownKey);
            continue;
        }
        let Some(table) = walk.table(&segment(key), line, item) else {
            continue;
        };
        walk.section(key, table, &mut config, &dir, home);
    }
    walk.references(&config);
    let mut values = Vec::new();
    collect_values(&walk, root, "", &mut values);
    values.sort_by_key(|value| value.line);
    config.values = values;
    let mut issues = walk.issues;
    if issues.is_empty() {
        return Ok(config);
    }
    issues.sort_by_key(|issue| issue.line);
    Err(problem(ProblemKind::Invalid(issues)))
}

/// The sections of the file in the order a new one takes among them, as the specification's
/// example has them; Pandra writes `[allowed-servers]` alone, below the parts a person sets.
pub(crate) const SECTIONS: [&str; 13] = [
    "defaults",
    "targets",
    "harnesses",
    "runners",
    "console",
    "nested",
    "fnox",
    "secrets",
    "mcp",
    "vm",
    "policy",
    "agents",
    "allowed-servers",
];

/// Which names a table of named tables takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Names {
    /// Part names: targets and MCP configurations.
    Parts,
    /// Agent identities, always quoted in keys.
    Identities,
}

/// What a target, secret, or MCP configuration name takes.
pub(crate) const NAME_GRAMMAR: Rule = Rule::InvalidValue {
    expected: "a name of 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit",
};

/// What `instruction-sources` takes.
pub(crate) const INSTRUCTION_SOURCES: (&[AddedSource], Rule) = (
    &AddedSource::INSTRUCTION,
    Rule::InvalidValue {
        expected: "a list of distinct sources: \"pandra\", \"home\", \"repo\", \"skill-guide\"",
    },
);

/// What `skill-sources` takes.
pub(crate) const SKILL_SOURCES: (&[AddedSource], Rule) = (
    &AddedSource::SKILL,
    Rule::InvalidValue {
        expected: "a list of distinct sources: \"pandra\", \"home\"",
    },
);

/// What `preload-skills` takes.
pub(crate) const SKILL_NAMES: Rule = Rule::InvalidValue {
    expected: "a list of distinct skills, each a skill's name or namespace:name",
};

/// What a key under `env` takes.
pub(crate) const VARIABLE_NAME: Rule = Rule::InvalidValue {
    expected: "a variable name of letters, digits, and _, not starting with a digit",
};

/// The state of one walk over the file: the lines, and the issues found so far.
pub(crate) struct Walk<'a> {
    lines: &'a Lines,
    text: &'a str,
    file: Arc<Path>,
    issues: Vec<ConfigIssue>,
    /// Every target and secret name the file declares, also those whose table is invalid, so a
    /// reference to one is not also reported as undefined.
    declared: BTreeSet<(&'static str, String)>,
}

impl Walk<'_> {
    /// Reads the top-level table `key` into `config`.
    fn section(
        &mut self,
        key: &str,
        table: &dyn TableLike,
        config: &mut Configuration,
        dir: &Path,
        home: &Path,
    ) {
        match key {
            "defaults" => config.defaults = self.defaults(table),
            "targets" => {
                for (name, table, line) in self.named_tables("targets", table, Names::Parts) {
                    self.declared.insert(("target", name.to_owned()));
                    if let Some(target) = self.target(name, table, line) {
                        config
                            .targets
                            .insert(name.to_owned(), self.located(target, line));
                    }
                }
            }
            "harnesses" => self.harnesses(table, config),
            "runners" => {
                for (name, item, line) in self.entries(table) {
                    let key = format!("runners.{}", segment(name));
                    if let Some(path) = self.string(&key, line, item) {
                        config
                            .runners
                            .insert(name.to_owned(), self.located(PathBuf::from(path), line));
                    }
                }
            }
            "console" => self.console(table, config),
            "nested" => self.nested(table, config),
            "fnox" => {
                for (name, item, line) in self.entries(table) {
                    let key = format!("fnox.{}", segment(name));
                    if name != "path" {
                        self.issue(key, line, Rule::UnknownKey);
                    } else if let Some(path) = self.string(&key, line, item) {
                        let path = resolve_path(dir, Path::new(&path), home);
                        config.fnox.path = Some(self.located(path, line));
                    }
                }
            }
            "secrets" => {
                for (name, item, line) in self.entries(table) {
                    let key = format!("secrets.{}", segment(name));
                    let Ok(secret_name) = SecretName::try_new(name) else {
                        self.issue(key, line, NAME_GRAMMAR);
                        continue;
                    };
                    self.declared.insert(("secret", name.to_owned()));
                    let Some(table) = self.table(&key, line, item) else {
                        continue;
                    };
                    if let Some(secret) = parse_secret(self, &secret_name, table, line, dir, home) {
                        config
                            .secrets
                            .insert(secret_name, self.located(secret, line));
                    }
                }
            }
            "mcp" => {
                for (name, table, line) in self.named_tables("mcp", table, Names::Parts) {
                    self.declared.insert(("mcp configuration", name.to_owned()));
                    if let Some(mcp) = self.mcp(name, table, line, dir, home) {
                        config.mcp.insert(name.to_owned(), self.located(mcp, line));
                    }
                }
            }
            "vm" => config.vm = self.vm("vm", table, Some((dir, home))),
            "policy" => config.policy = self.policy("policy", table),
            "agents" => {
                for (identity, table, line) in self.named_tables("agents", table, Names::Identities)
                {
                    let agent = self.agent(identity, table);
                    config
                        .agents
                        .insert(identity.to_owned(), self.located(agent, line));
                }
            }
            _ => {
                for (identity, servers, _) in
                    self.named_tables("allowed-servers", table, Names::Identities)
                {
                    let mut records = BTreeMap::new();
                    // A record that is not a table, like any record that does not parse, is
                    // absent: the server is then not yet allowed.
                    for (server, item, line) in self.entries(servers) {
                        if let Some(record) = item.as_table_like().and_then(parse_allowed) {
                            records.insert(server.to_owned(), self.located(record, line));
                        }
                    }
                    config.allowed_servers.insert(identity.to_owned(), records);
                }
            }
        }
    }

    /// Records that `key`, at `line`, breaks `rule`.
    pub(crate) fn issue(&mut self, key: impl Into<String>, line: u32, rule: Rule) {
        self.issues.push(ConfigIssue {
            key: key.into(),
            line,
            rule,
        });
    }

    /// Records that `key`, at `line`, takes `expected` rather than its value.
    pub(crate) fn invalid(&mut self, key: impl Into<String>, line: u32, expected: &'static str) {
        self.issue(key, line, Rule::InvalidValue { expected });
    }

    /// Records that `key`, at `line`, takes `expected` rather than a value of its type.
    pub(crate) fn shape(&mut self, key: impl Into<String>, line: u32, expected: &'static str) {
        self.issue(key, line, Rule::Shape { expected });
    }

    /// The value of `choices` whose name `item` is, or a shape issue when `item` is not a string
    /// and an issue saying `key` takes `expected` when it names none of them.
    pub(crate) fn choice<T: Copy>(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        choices: &[(&str, T)],
        expected: &'static str,
    ) -> Option<T> {
        let text = self.string(key, line, item)?;
        let found = choices
            .iter()
            .find(|(name, _)| *name == text)
            .map(|(_, value)| *value);
        if found.is_none() {
            self.invalid(key, line, expected);
        }
        found
    }

    fn at(&self, line: u32) -> Location {
        Location {
            file: Arc::clone(&self.file),
            line,
        }
    }

    pub(crate) fn located<T>(&self, value: T, line: u32) -> Located<T> {
        Located::new(value, self.at(line))
    }

    /// The entries of `table` with the line of each key.
    pub(crate) fn entries<'d>(&self, table: &'d dyn TableLike) -> Vec<(&'d str, &'d Item, u32)> {
        table
            .iter()
            .map(|(key, item)| (key, item, self.lines.of_key(table, key, item)))
            .collect()
    }

    /// `value`, or a shape issue saying `key` takes `expected` when it is `None`.
    fn shaped<T>(
        &mut self,
        key: &str,
        line: u32,
        value: Option<T>,
        expected: &'static str,
    ) -> Option<T> {
        if value.is_none() {
            self.shape(key, line, expected);
        }
        value
    }

    /// `item` as a string, or a shape issue.
    pub(crate) fn string(&mut self, key: &str, line: u32, item: &Item) -> Option<String> {
        self.shaped(key, line, item.as_str().map(str::to_owned), "a string")
    }

    /// `item` as a string that parses as `T`, or an issue saying it takes `expected`.
    fn parsed<T: std::str::FromStr>(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        expected: &'static str,
    ) -> Option<Located<T>> {
        let text = self.string(key, line, item)?;
        if let Ok(value) = text.parse() {
            Some(self.located(value, line))
        } else {
            self.invalid(key, line, expected);
            None
        }
    }

    fn boolean(&mut self, key: &str, line: u32, item: &Item) -> Option<bool> {
        self.shaped(key, line, item.as_bool(), "a boolean")
    }

    pub(crate) fn strings(&mut self, key: &str, line: u32, item: &Item) -> Option<Vec<String>> {
        let strings = item.as_array().and_then(|array| {
            array
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        });
        self.shaped(key, line, strings, "an array of strings")
    }

    /// A list of sources of what Pandra adds to runs: each one of the `allowed` sources, at most
    /// once, or `rule` at `key`.
    pub(crate) fn sources(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
        (allowed, rule): (&[AddedSource], Rule),
    ) -> Option<Located<Vec<AddedSource>>> {
        let mut sources = Vec::new();
        for name in self.strings(key, line, item)? {
            let source = allowed.iter().find(|source| source.as_str() == name);
            match source {
                Some(source) if !sources.contains(source) => sources.push(*source),
                _ => {
                    self.issue(key, line, rule);
                    return None;
                }
            }
        }
        Some(self.located(sources, line))
    }

    /// A list of skills, each a skill's name or `namespace:name`, each skill at most once by its
    /// name, so a bare and a qualified name of one skill are named twice, as `exclude-skills`
    /// counts them; else [`SKILL_NAMES`] at `key`.
    pub(crate) fn skill_names(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
    ) -> Option<Located<Vec<SkillRef>>> {
        let mut skills: Vec<SkillRef> = Vec::new();
        let mut seen = BTreeSet::new();
        for text in self.strings(key, line, item)? {
            match text.parse::<SkillRef>() {
                Ok(skill) if seen.insert(skill.name.clone()) => skills.push(skill),
                _ => {
                    self.issue(key, line, SKILL_NAMES);
                    return None;
                }
            }
        }
        Some(self.located(skills, line))
    }

    /// `item` as a table, or a shape issue.
    pub(crate) fn table<'d>(
        &mut self,
        key: &str,
        line: u32,
        item: &'d Item,
    ) -> Option<&'d dyn TableLike> {
        self.shaped(key, line, item.as_table_like(), "a table")
    }

    /// The string fields `names` of `table` at `key`; the first `required` of them are required,
    /// and any other key is unknown.
    pub(crate) fn fields<const N: usize>(
        &mut self,
        key: &str,
        line: u32,
        table: &dyn TableLike,
        names: [&str; N],
        required: usize,
    ) -> [Option<String>; N] {
        let mut found: [Option<String>; N] = std::array::from_fn(|_| None);
        for (name, item, item_line) in self.entries(table) {
            let field_key = format!("{key}.{}", segment(name));
            match names.iter().position(|known| *known == name) {
                Some(index) => found[index] = self.string(&field_key, item_line, item),
                None => self.issue(field_key, item_line, Rule::UnknownKey),
            }
        }
        for name in names.iter().take(required) {
            if table.get(name).is_none() {
                self.issue(format!("{key}.{name}"), line, Rule::MissingKey);
            }
        }
        found
    }

    /// The entries of `table`, each a table, with names as `names` says.
    fn named_tables<'d>(
        &mut self,
        prefix: &str,
        table: &'d dyn TableLike,
        names: Names,
    ) -> Vec<(&'d str, &'d dyn TableLike, u32)> {
        let mut tables = Vec::new();
        for (name, item, line) in self.entries(table) {
            let key = match names {
                Names::Identities => format!("{prefix}.{}", quoted(name)),
                Names::Parts => format!("{prefix}.{}", segment(name)),
            };
            if names == Names::Parts && !is_part_name(name) {
                self.issue(key, line, NAME_GRAMMAR);
                continue;
            }
            if names == Names::Identities
                && let Some(rule) = identity_key_problem(prefix, name)
            {
                self.issue(key, line, rule);
                continue;
            }
            if let Some(inner) = self.table(&key, line, item) {
                tables.push((name, inner, line));
            }
        }
        tables
    }

    fn permission(&mut self, key: &str, line: u32, item: &Item) -> Option<Located<PermissionMode>> {
        let choices = PermissionMode::ALL.map(|mode| (mode.as_str(), mode));
        let mode = self.choice(key, line, item, &choices, "auto, bypass, or read-only")?;
        Some(self.located(mode, line))
    }

    fn instructions_mode(
        &mut self,
        key: &str,
        line: u32,
        item: &Item,
    ) -> Option<Located<InstructionsMode>> {
        let choices = [
            ("append", InstructionsMode::Append),
            ("replace", InstructionsMode::Replace),
        ];
        let mode = self.choice(key, line, item, &choices, "append or replace")?;
        Some(self.located(mode, line))
    }
}

/// Adds every value below `table` to `out`, an inline table as one value, with dotted keys
/// below `prefix`.
fn collect_values(
    walk: &Walk<'_>,
    table: &dyn TableLike,
    prefix: &str,
    out: &mut Vec<WrittenValue>,
) {
    for (key, item, line) in walk.entries(table) {
        let dotted = dotted(prefix, key);
        match item {
            Item::Value(value) => out.push(WrittenValue {
                key: dotted,
                value: value_json(value),
                text: value
                    .span()
                    .and_then(|span| walk.text.get(span))
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                line,
            }),
            Item::Table(inner) => collect_values(walk, inner, &dotted, out),
            Item::ArrayOfTables(tables) => {
                for inner in tables {
                    collect_values(walk, inner, &dotted, out);
                }
            }
            Item::None => {}
        }
    }
}

/// An item as JSON: tables become objects.
pub(crate) fn item_json(item: &Item) -> Option<serde_json::Value> {
    match item {
        Item::Value(value) => Some(value_json(value)),
        Item::Table(table) => Some(table_json(table)),
        Item::ArrayOfTables(tables) => Some(serde_json::Value::Array(
            tables.iter().map(|table| table_json(table)).collect(),
        )),
        Item::None => None,
    }
}

fn table_json(table: &dyn TableLike) -> serde_json::Value {
    serde_json::Value::Object(
        table
            .iter()
            .filter_map(|(key, item)| item_json(item).map(|value| (key.to_owned(), value)))
            .collect(),
    )
}

/// A TOML value as JSON; a date or time is its text, and a float JSON cannot hold is its text.
fn value_json(value: &Value) -> serde_json::Value {
    match value {
        Value::String(text) => serde_json::Value::String(text.value().clone()),
        Value::Integer(number) => serde_json::Value::from(*number.value()),
        Value::Float(number) => serde_json::Number::from_f64(*number.value()).map_or_else(
            || serde_json::Value::String(number.value().to_string()),
            serde_json::Value::Number,
        ),
        Value::Boolean(flag) => serde_json::Value::Bool(*flag.value()),
        Value::Datetime(datetime) => serde_json::Value::String(datetime.value().to_string()),
        Value::Array(array) => serde_json::Value::Array(array.iter().map(value_json).collect()),
        Value::InlineTable(table) => table_json(table),
    }
}

/// Returns `key` below `prefix` as a dotted key; an empty prefix is the root.
fn dotted(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        segment(key)
    } else {
        format!("{prefix}.{}", segment(key))
    }
}

/// The problem of the key `key` of a table under `prefix` (`agents` or `allowed-servers`), or
/// `None` when it is an identity as Pandra shows it, an absolute path, or a local name. The file
/// keeps one form of each identity, as the command line writes it.
fn identity_key_problem(prefix: &str, key: &str) -> Option<Rule> {
    let shown = match Reference::parse(key) {
        // An identity has no ref, tag, or digest, so a key with one never shows the same.
        Ok(Reference::Git(git)) => Identity::of_git(&git).to_string(),
        Ok(Reference::Oci(oci)) => Identity::of_oci(&oci).to_string(),
        Ok(Reference::PinnedLocalName { name, .. }) => name.as_str().to_owned(),
        Ok(Reference::LocalName(_)) => return None,
        Ok(Reference::LocalPath(path)) if path.starts_with('/') => return None,
        Ok(Reference::LocalPath(_) | Reference::Digest(_)) | Err(_) => {
            return Some(Rule::IdentityKey { key_to_write: None });
        }
    };
    (shown != key).then(|| Rule::IdentityKey {
        key_to_write: Some(format!("{prefix}.{}", quoted(&shown))),
    })
}

/// The offsets at which the lines of a text start.
pub(crate) struct Lines(Vec<usize>);

impl Lines {
    pub(crate) fn new(text: &str) -> Self {
        let newlines = text.match_indices('\n').map(|(at, _)| at + 1);
        Self(std::iter::once(0).chain(newlines).collect())
    }

    /// Returns the line, from 1, of the byte at `offset`.
    pub(crate) fn line(&self, offset: usize) -> u32 {
        u32::try_from(self.0.partition_point(|&start| start <= offset)).unwrap_or(u32::MAX)
    }

    /// Returns the line of `key` in `table`, falling back to its value's and then to line 1.
    fn of_key(&self, table: &dyn TableLike, key: &str, item: &Item) -> u32 {
        let span = table
            .get_key_value(key)
            .and_then(|(key, _)| key.span())
            .or_else(|| item.span());
        self.line(span.map_or(0, |span| span.start))
    }
}
