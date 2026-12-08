//! The walk over a parsed `pandra.toml` that validates every table and builds the [`Definition`].
//!
//! Each table has one function that reports every problem it finds and goes on, so that one run
//! shows them all.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::ops::Range;
use std::str::FromStr;

use pandra_package::{
    AgentName, EnvVarName, SkillName, Untrusted, check_license, check_version, is_url_with_host,
};
use pandra_protocol::ReservedEnv;
use toml_edit::{Document, Item, Key, Table, TableLike, Value};

use super::source::{content_source, skill_source};
use super::suggest::closest;
use super::{
    BaseEntry, Definition, DefinitionErrors, DefinitionProblem, EnvEntry, Exclusions, HookEntry,
    InstructionsEntry, McpServerEntry, PluginEntry, ProblemKind, PromptEntry, SkillEntry,
};
use crate::location::{Location, Locator};

/// The top-level keys and tables, in the order the specification lists them.
const ROOT_KEYS: &[&str] = &[
    "name",
    "version",
    "description",
    "license",
    "authors",
    "homepage",
    "repository",
    "base",
    "instructions",
    "prompt",
    "skills",
    "plugins",
    "mcp-servers",
    "env",
    "hooks",
];

/// The keys of an `[env.<NAME>]` table.
const ENV_KEYS: &[&str] = &["required", "secret", "description"];

/// The URL schemes `homepage` and `repository` take.
const WEB_URL_PREFIXES: [&str; 2] = ["https://", "http://"];

/// The most bytes that the dotted keys built while one file is read and the problems kept about
/// it may take together, so that reading a file takes time and memory that grow with the file:
/// every key carries the key of its table, so a long key above many entries would otherwise cost
/// their product.
pub(crate) const MAX_KEY_BYTES: usize = 16 * 1024 * 1024;

/// What a problem costs beyond its text: about the size of a [`DefinitionProblem`], so that many
/// problems with short keys are bounded too.
const PROBLEM_BYTES: usize = 128;

/// Parses and validates `text` as [`Definition::parse`] documents.
pub(super) fn parse(text: &str, reserved: &ReservedEnv) -> Result<Definition, DefinitionErrors> {
    let document = parse_toml(text)?;
    let mut walker = Walker::new(Locator::new(text), ROOT_KEYS);
    match walker.root(document.as_table(), reserved) {
        Some(definition) if walker.problem_count() == 0 => Ok(definition),
        _ => Err(walker.into_errors()),
    }
}

/// Parses `text` as TOML, or returns the one problem that it is not TOML.
pub(crate) fn parse_toml(text: &str) -> Result<Document<&str>, DefinitionErrors> {
    Document::parse(text).map_err(|error| {
        let mut walker = Walker::new(Locator::new(text), &[]);
        let reason = format!("invalid TOML: {}", Untrusted(error.message()));
        walker.invalid(start(error.span()), "", reason);
        walker.into_errors()
    })
}

/// The byte offset where `span` starts. A parsed document has a span on every key and value, so
/// the start of the file is only a fallback.
pub(crate) fn start(span: Option<Range<usize>>) -> usize {
    span.map_or(0, |span| span.start)
}

/// Returns the dotted key of `key` inside the table named `parent`.
fn join(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_owned()
    } else {
        format!("{parent}.{key}")
    }
}

/// A key of a table and its value, with the dotted key that names it in problems.
pub(crate) struct Field<'doc> {
    /// The dotted key.
    pub(crate) path: String,
    /// The key as written, with its span.
    pub(crate) key: &'doc Key,
    /// The value.
    pub(crate) item: &'doc Item,
}

impl Field<'_> {
    /// Where the key is written.
    pub(crate) fn key_offset(&self) -> usize {
        start(self.key.span())
    }

    /// Where the value is written: the value itself, or the header of a table.
    pub(crate) fn value_offset(&self) -> usize {
        self.item
            .span()
            .map_or_else(|| self.key_offset(), |span| span.start)
    }
}

/// The field of `fields` named `name`.
pub(crate) fn find<'a, 'doc>(fields: &'a [Field<'doc>], name: &str) -> Option<&'a Field<'doc>> {
    fields.iter().find(|field| field.key.get() == name)
}

/// A table that is an entry of an array of tables, or the value of a key.
pub(crate) struct TableAt<'doc> {
    /// The dotted key, such as `instructions[0]` or `skills.review`.
    pub(crate) path: String,
    /// The table, standard or inline.
    pub(crate) table: &'doc dyn TableLike,
    /// Where the table starts: its header, or its opening brace.
    pub(crate) offset: usize,
}

/// The state of one validation: where problems are and which have been found.
pub(crate) struct Walker<'text> {
    locator: Locator<'text>,
    problems: Vec<DefinitionProblem>,
    /// The keys of the file's top level, which are reported specially when they appear in a table.
    root_keys: &'static [&'static str],
    /// The bytes that keys and problems may still take, or `None` once [`MAX_KEY_BYTES`] is spent
    /// and reported.
    budget: Option<usize>,
    /// The problems found after the budget was spent, counted but not kept.
    dropped: usize,
    /// What [`Walker::fields`] does with a key outside the known ones.
    unknown: UnknownKeys,
}

/// What a walk does with a key it does not know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UnknownKeys {
    /// Reports it as a problem, as `pandra.toml` is read.
    Report,
    /// Drops it without a problem, as a lockfile is read, so that a lockfile with a key a later
    /// Pandra added stays readable.
    Ignore,
}

impl<'text> Walker<'text> {
    /// Starts a validation of a file whose top-level keys are `root_keys`.
    pub(crate) fn new(locator: Locator<'text>, root_keys: &'static [&'static str]) -> Self {
        Self {
            locator,
            problems: Vec::new(),
            root_keys,
            budget: Some(MAX_KEY_BYTES),
            dropped: 0,
            unknown: UnknownKeys::Report,
        }
    }

    /// Starts a validation, of a file whose top-level keys are `root_keys`, that drops every key
    /// it does not know without a problem. Each key is still charged to the budget, and an
    /// ignored table is not walked.
    pub(crate) fn ignoring_unknown(
        locator: Locator<'text>,
        root_keys: &'static [&'static str],
    ) -> Self {
        Self {
            unknown: UnknownKeys::Ignore,
            ..Self::new(locator, root_keys)
        }
    }

    /// Takes `bytes` from the budget, or reports at `offset` and `key` that it is spent and
    /// returns `false`.
    fn charge(&mut self, bytes: usize, offset: usize, key: &str) -> bool {
        if let Some(left) = self.budget.and_then(|left| left.checked_sub(bytes)) {
            self.budget = Some(left);
            return true;
        }
        if self.budget.take().is_some() {
            self.problems.push(DefinitionProblem {
                location: self.locator.locate(offset),
                key: key.to_owned(),
                kind: ProblemKind::Invalid(format!(
                    "takes the file's keys and problems past {MAX_KEY_BYTES} bytes in all, so the file is read no further"
                )),
                suggestion: None,
            });
        } else {
            self.dropped += 1;
        }
        false
    }

    /// Keeps a problem of `kind` at `offset` and `key`, once the budget pays for it.
    fn keep(&mut self, offset: usize, key: &str, kind: ProblemKind, suggestion: Option<&str>) {
        let text = match &kind {
            ProblemKind::Invalid(reason) => reason.len(),
            _ => 0,
        };
        let cost = PROBLEM_BYTES + key.len() + text + suggestion.map_or(0, str::len);
        if self.charge(cost, offset, key) {
            self.problems.push(DefinitionProblem {
                location: self.locator.locate(offset),
                key: key.to_owned(),
                kind,
                suggestion: suggestion.map(str::to_owned),
            });
        }
    }

    /// Returns every key of `table` named `path`, in file order, or none once the budget is
    /// spent.
    pub(crate) fn entries<'doc>(
        &mut self,
        path: &str,
        table: &'doc dyn TableLike,
    ) -> Vec<Field<'doc>> {
        let mut fields = Vec::new();
        for (name, item) in table.iter() {
            let Some(key) = table.key(name) else {
                continue;
            };
            if !self.charge(path.len() + 1 + name.len(), start(key.span()), path) {
                return Vec::new();
            }
            fields.push(Field {
                path: join(path, name),
                key,
                item,
            });
        }
        fields
    }

    /// Returns the key of entry `index` of the array named `path`, or `None` once the budget is
    /// spent.
    fn index(&mut self, path: &str, index: usize, offset: usize) -> Option<String> {
        // An index takes at most 20 digits and its brackets.
        self.charge(path.len() + 22, offset, path)
            .then(|| format!("{path}[{index}]"))
    }

    /// Returns the location of the byte at `offset`.
    pub(crate) fn locate(&self, offset: usize) -> Location {
        self.locator.locate(offset)
    }

    /// Returns the problems found, in file order.
    pub(crate) fn into_errors(mut self) -> DefinitionErrors {
        // Problems are found table by table; a stable sort puts them in file order and keeps
        // those at one position in the order they were found.
        self.problems.sort_by_key(|problem| problem.location);
        DefinitionErrors(self.problems)
    }

    /// Returns how many problems have been found so far, so that a caller can tell whether the
    /// values it checked were valid.
    pub(crate) fn problem_count(&self) -> usize {
        self.problems.len() + self.dropped
    }

    /// Forgets every problem found so far, and returns whether it could: once the budget is
    /// spent, the file was read no further and later problems were only counted.
    pub(crate) fn clear_problems(&mut self) -> bool {
        if self.budget.is_none() || self.dropped > 0 {
            return false;
        }
        self.problems.clear();
        true
    }

    /// Records a problem of `kind` with the key `key` at `offset`.
    pub(crate) fn push(&mut self, offset: usize, key: &str, kind: ProblemKind) {
        self.keep(offset, key, kind, None);
    }

    /// Records that the value at `offset`, named `key`, is invalid for `reason`.
    pub(crate) fn invalid(&mut self, offset: usize, key: &str, reason: impl Into<String>) {
        self.push(offset, key, ProblemKind::Invalid(reason.into()));
    }

    /// Records that the value of `field` is invalid for `reason`.
    pub(crate) fn invalid_value(&mut self, field: &Field<'_>, reason: impl Into<String>) {
        self.invalid(field.value_offset(), &field.path, reason);
    }

    /// Records that the key of `field` is invalid for `reason`.
    pub(crate) fn invalid_key(&mut self, field: &Field<'_>, reason: impl Into<String>) {
        self.invalid(field.key_offset(), &field.path, reason);
    }

    /// The key of `field` parsed as `T`, or `None` with the parse error's text reported at the
    /// key.
    pub(crate) fn key_name<T: FromStr>(&mut self, field: &Field<'_>) -> Option<T>
    where
        T::Err: Display,
    {
        T::from_str(field.key.get())
            .inspect_err(|error| self.invalid_key(field, error.to_string()))
            .ok()
    }

    /// Records that entry `index` of the array named `path`, at `offset`, is invalid for `reason`.
    pub(crate) fn invalid_entry(
        &mut self,
        offset: usize,
        path: &str,
        index: usize,
        reason: impl Into<String>,
    ) {
        if let Some(key) = self.index(path, index, offset) {
            self.invalid(offset, &key, reason);
        }
    }

    /// Records that the required `key` is absent from the table at `offset`.
    pub(crate) fn missing(&mut self, offset: usize, key: &str) {
        self.push(offset, key, ProblemKind::Missing);
    }

    /// Returns the keys of `table` named `path` that are in `known`, in file order, and reports
    /// every other key as unknown, with the closest known key, unless the walk ignores unknown
    /// keys.
    ///
    /// A top-level key inside a table is reported as invalid there, with a reminder that top-level
    /// keys come first: TOML puts a key written after a table header into that table, which is
    /// the usual way to get there, though the author may also have meant it for the table.
    pub(crate) fn fields<'doc>(
        &mut self,
        path: &str,
        table: &'doc dyn TableLike,
        known: &[&str],
    ) -> Vec<Field<'doc>> {
        let mut fields = self.entries(path, table);
        fields.retain(|field| {
            let name = field.key.get();
            if known.contains(&name) {
                return true;
            }
            if self.unknown == UnknownKeys::Ignore {
                return false;
            }
            // The key may be meant for this table or for the top level, so the message covers both.
            let kind = if !path.is_empty() && self.root_keys.contains(&name) {
                ProblemKind::Invalid(
                    "is not a key of this table; top-level keys must come before the first table"
                        .to_owned(),
                )
            } else {
                ProblemKind::Unknown
            };
            self.keep(field.key_offset(), &field.path, kind, closest(name, known));
            false
        });
        fields
    }

    /// Returns the value of `field` as a string, or reports that it is not one.
    pub(crate) fn string<'doc>(&mut self, field: &Field<'doc>) -> Option<&'doc str> {
        let value = field.item.as_str();
        if value.is_none() {
            self.invalid_value(field, "must be a string");
        }
        value
    }

    /// Returns the value of `field` as a string that `check` accepts, or reports why not.
    pub(crate) fn checked<'doc, T>(
        &mut self,
        field: &Field<'doc>,
        check: impl FnOnce(&'doc str) -> Result<T, String>,
    ) -> Option<T> {
        let value = self.string(field)?;
        check(value)
            .map_err(|reason| self.invalid_value(field, reason))
            .ok()
    }

    /// Returns the value of `field` as a boolean, or reports that it is not one.
    pub(crate) fn boolean(&mut self, field: &Field<'_>) -> Option<bool> {
        let value = field.item.as_bool();
        if value.is_none() {
            self.invalid_value(field, "must be a boolean");
        }
        value
    }

    /// Returns the value of `field` as an integer, or reports that it is not one.
    pub(crate) fn integer(&mut self, field: &Field<'_>) -> Option<i64> {
        let value = field.item.as_integer();
        if value.is_none() {
            self.invalid_value(field, "must be an integer");
        }
        value
    }

    /// Returns the value of `field` as a table, standard or inline, or reports that it is not one.
    pub(crate) fn table<'doc>(&mut self, field: &Field<'doc>) -> Option<TableAt<'doc>> {
        let Some(table) = field.item.as_table_like() else {
            self.invalid_value(field, "must be a table");
            return None;
        };
        Some(TableAt {
            path: field.path.clone(),
            table,
            offset: field.value_offset(),
        })
    }

    /// Returns the entries of `field` as an array of tables, `[[...]]` or an array of inline
    /// tables, reporting a value or an entry of another type.
    pub(crate) fn tables<'doc>(&mut self, field: &Field<'doc>) -> Vec<TableAt<'doc>> {
        let entries: Vec<(Option<&'doc dyn TableLike>, usize)> = match field.item {
            Item::ArrayOfTables(array) => array
                .iter()
                .map(|table| -> (Option<&'doc dyn TableLike>, _) {
                    (Some(table), start(table.span()))
                })
                .collect(),
            Item::Value(Value::Array(array)) => array
                .iter()
                .map(|value| -> (Option<&'doc dyn TableLike>, _) {
                    match value.as_inline_table() {
                        Some(table) => (Some(table), start(table.span())),
                        None => (None, start(value.span())),
                    }
                })
                .collect(),
            _ => {
                self.invalid_value(field, "must be an array of tables");
                return Vec::new();
            }
        };
        let mut tables = Vec::new();
        for (i, (table, offset)) in entries.into_iter().enumerate() {
            match table {
                Some(table) => match self.index(&field.path, i, offset) {
                    Some(path) => tables.push(TableAt {
                        path,
                        table,
                        offset,
                    }),
                    None => break,
                },
                None => self.invalid_entry(offset, &field.path, i, "must be a table"),
            }
        }
        tables
    }

    /// Returns the value of `field` as an array of strings, reporting a value or an element of
    /// another type.
    pub(crate) fn strings(&mut self, field: &Field<'_>) -> Vec<String> {
        let Some(array) = field.item.as_array() else {
            self.invalid_value(field, "must be an array of strings");
            return Vec::new();
        };
        let mut strings = Vec::new();
        for (i, value) in array.iter().enumerate() {
            match value.as_str() {
                Some(string) => strings.push(string.to_owned()),
                None => self.invalid_entry(start(value.span()), &field.path, i, "must be a string"),
            }
        }
        strings
    }

    /// Reads an array of names, each written once, such as an `exclude-` key or a check's `needs`,
    /// where two names are the same when `key_of` gives the same value for both.
    pub(crate) fn exclusions<T, K>(
        &mut self,
        field: &Field<'_>,
        key_of: impl Fn(&T) -> K,
    ) -> Option<Exclusions<T>>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
        K: Ord,
    {
        let Some(array) = field.item.as_array() else {
            self.invalid_value(field, "must be an array of names");
            return None;
        };
        let before = self.problem_count();
        let mut names: Vec<T> = Vec::new();
        // A set besides the list, so that a long list is checked in time that grows with it.
        let mut seen: BTreeSet<K> = BTreeSet::new();
        for (index, value) in array.iter().enumerate() {
            let offset = start(value.span());
            let path = &field.path;
            match value.as_str().map(T::from_str) {
                None => self.invalid_entry(offset, path, index, "must be a string"),
                Some(Err(error)) => self.invalid_entry(offset, path, index, error.to_string()),
                Some(Ok(name)) => {
                    if seen.insert(key_of(&name)) {
                        names.push(name);
                    } else {
                        self.invalid_entry(offset, path, index, "is listed twice");
                    }
                }
            }
        }
        (self.problem_count() == before).then(|| Exclusions {
            names,
            location: self.locate(field.key_offset()),
        })
    }

    /// Validates the top-level table and builds the definition, or returns `None` when the name
    /// is missing or invalid.
    fn root(&mut self, root: &Table, reserved: &ReservedEnv) -> Option<Definition> {
        let mut name = None;
        let mut definition = Parts::default();
        for field in self.fields("", root, ROOT_KEYS) {
            match field.key.get() {
                "name" => {
                    name = self.checked(&field, |s| {
                        AgentName::from_str(s).map_err(|error| error.to_string())
                    });
                }
                "version" => {
                    definition.version = self.checked(&field, |s| {
                        check_version(s)
                            .map(|()| s.to_owned())
                            .map_err(|problem| problem.to_string())
                    });
                }
                "description" => definition.description = self.checked(&field, one_line),
                "license" => {
                    definition.license = self.checked(&field, |s| {
                        check_license(s)
                            .map(|()| s.to_owned())
                            .map_err(|problem| problem.to_string())
                    });
                }
                "authors" => definition.authors = self.strings(&field),
                "homepage" => definition.homepage = self.checked(&field, web_url),
                "repository" => definition.repository = self.checked(&field, web_url),
                "base" => definition.base = super::base::base(self, &field),
                "instructions" => {
                    for at in self.tables(&field) {
                        if let Some(content) = content_source(self, &at) {
                            let location = self.locator.locate(at.offset);
                            definition
                                .instructions
                                .push(InstructionsEntry { content, location });
                        }
                    }
                }
                "prompt" => {
                    if let Some(at) = self.table(&field)
                        && let Some(content) = content_source(self, &at)
                    {
                        let location = self.locator.locate(at.offset);
                        definition.prompt = Some(PromptEntry { content, location });
                    }
                }
                "skills" => definition.skills = self.skills(&field),
                "plugins" => definition.plugins = super::plugin::plugins(self, &field),
                "mcp-servers" => definition.mcp_servers = super::mcp::mcp_servers(self, &field),
                "env" => definition.env = self.env(&field, reserved),
                "hooks" => definition.hooks = super::hooks::hooks(self, &field),
                // `fields` returns only the keys listed in `ROOT_KEYS`.
                _ => {}
            }
        }
        if !root.contains_key("name") {
            self.missing(0, "name");
        }
        Some(Definition {
            name: name?,
            version: definition.version,
            description: definition.description,
            license: definition.license,
            authors: definition.authors,
            homepage: definition.homepage,
            repository: definition.repository,
            base: definition.base,
            instructions: definition.instructions,
            prompt: definition.prompt,
            skills: definition.skills,
            plugins: definition.plugins,
            mcp_servers: definition.mcp_servers,
            env: definition.env,
            hooks: definition.hooks,
        })
    }

    /// Validates `[skills]`: every key is a skill name and every value a source table.
    fn skills(&mut self, field: &Field<'_>) -> Vec<SkillEntry> {
        let Some(skills) = self.table(field) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for skill in self.entries(&skills.path, skills.table) {
            let name = self.key_name::<SkillName>(&skill);
            let Some(at) = self.table(&skill) else {
                continue;
            };
            let source = skill_source(self, &at);
            if let (Some(name), Some(source)) = (name, source) {
                let location = self.locator.locate(at.offset);
                found.push(SkillEntry {
                    name,
                    source,
                    location,
                });
            }
        }
        found
    }

    /// Validates `[env]`: every key is a variable name that is not reserved, and every value a
    /// declaration.
    fn env(&mut self, field: &Field<'_>, reserved: &ReservedEnv) -> BTreeMap<EnvVarName, EnvEntry> {
        let Some(variables) = self.table(field) else {
            return BTreeMap::new();
        };
        let mut env = BTreeMap::new();
        for variable in self.entries(&variables.path, variables.table) {
            let mut name = self.key_name::<EnvVarName>(&variable);
            if let Some(why) = name
                .as_ref()
                .and_then(|name| reserved.reservation(name.as_str()))
            {
                self.push(
                    variable.key_offset(),
                    &variable.path,
                    ProblemKind::Reserved(why),
                );
                name = None;
            }
            let Some(at) = self.table(&variable) else {
                continue;
            };
            let mut entry = EnvEntry {
                required: false,
                secret: false,
                description: None,
                location: self.locate(variable.key_offset()),
            };
            for key in self.fields(&at.path, at.table, ENV_KEYS) {
                match key.key.get() {
                    "required" => entry.required = self.boolean(&key).unwrap_or_default(),
                    "secret" => entry.secret = self.boolean(&key).unwrap_or_default(),
                    "description" => {
                        entry.description = self.string(&key).map(str::to_owned);
                    }
                    // `fields` returns only the keys listed in `ENV_KEYS`.
                    _ => {}
                }
            }
            if let Some(name) = name {
                env.insert(name, entry);
            }
        }
        env
    }
}

/// The values of a definition other than its name and instructions mode, gathered while the
/// top-level table is walked.
#[derive(Default)]
struct Parts {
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

/// Accepts text without control characters, so a description stays on one line.
fn one_line(text: &str) -> Result<String, String> {
    if text.chars().any(char::is_control) {
        Err("must be one line without control characters".to_owned())
    } else {
        Ok(text.to_owned())
    }
}

/// Accepts an absolute `https://` or `http://` URL as the package format accepts URLs: with a host,
/// without user information or a fragment, and with URI characters only.
fn web_url(url: &str) -> Result<String, String> {
    if is_url_with_host(url, &WEB_URL_PREFIXES) {
        Ok(url.to_owned())
    } else {
        Err(
            "must be an absolute `https://` or `http://` URL with a host and without user information or a fragment"
                .to_owned(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each problem is charged its key and its reason, plus an overhead: 1 MiB keys or 1 MiB
    /// reasons fill the 16 MiB budget at 15 problems, and the 16th reports the budget spent.
    #[test]
    fn a_problem_costs_its_key_and_its_reason() {
        let mib = "x".repeat(1024 * 1024);
        for (row, key, reason) in [("key", mib.as_str(), ""), ("reason", "", mib.as_str())] {
            let mut walker = Walker::new(Locator::new(""), &[]);
            for _ in 0..17 {
                walker.invalid(0, key, reason);
            }
            let errors = walker.into_errors();
            let problems = errors.problems();
            assert_eq!(problems.len(), 16, "1 MiB {row}");
            assert!(
                matches!(&problems[15].kind, ProblemKind::Invalid(spent) if spent.contains("past 16777216 bytes")),
                "1 MiB {row}: {:?}",
                problems.get(15).map(|problem| &problem.kind)
            );
        }
    }
}
