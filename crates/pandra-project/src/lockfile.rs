//! `pandra.lock`: the pins that resolution recorded, read strictly because a lockfile may come
//! from a remote project. Keys this Pandra does not know are ignored, since a later Pandra adds
//! keys whose absence changes nothing.

use std::fmt;
use std::str::FromStr;

use pandra_git::CommitId;
use pandra_mcp::normalize_registry_url;
use pandra_package::{Digest, MethodId, Namespace, ServerName, SkillName};

use crate::definition::{
    DefinitionErrors, DefinitionProblem, Field, GitRef, PluginEntry, SOURCE_KEYS, Source, TableAt,
    Walker, base_source, find, full_commit, parse_toml, source,
};
use crate::location::{Location, Locator};
use crate::plugin::Plugin;

/// The version of `pandra.lock` this Pandra writes. It rises when a lockfile of the previous version can no longer be used as it is.
pub const LOCKFILE_VERSION: u32 = 1;

/// The oldest version of `pandra.lock` this Pandra reads, to rewrite it in [`LOCKFILE_VERSION`].
/// A build with failure points reads 0, a version older than every real one, so that tests reach
/// the rewrite of an older lockfile.
const OLDEST_LOCKFILE_VERSION: u32 = if cfg!(feature = "failpoints") { 0 } else { 1 };

/// The top-level keys and tables of a lockfile.
const ROOT_KEYS: &[&str] = &[
    "version",
    "base",
    "plugin",
    "skill",
    "instructions",
    "prompt",
    "mcp-server",
];

/// The keys every pinned entry has besides its source keys.
const PIN_KEYS: [&str; 2] = ["revision", "digest"];

/// A parsed `pandra.lock`.
///
/// Every entry has an external source that follows the definition's rules, a full revision
/// exactly when the source is Git, and a digest, as [`Lockfile::parse`] checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    /// The version it was written in.
    pub version: u32,
    /// The `[[skill]]` entries in file order.
    pub skills: Vec<LockedSkill>,
    /// The `[[instructions]]` entries in file order.
    pub instructions: Vec<LockedInstructions>,
    /// The `[prompt]` entry.
    pub prompt: Option<LockedPrompt>,
    /// The `[[mcp-server]]` entries in file order.
    pub mcp_servers: Vec<LockedMcpServer>,
    /// The `[[plugin]]` entries in file order.
    pub plugins: Vec<LockedPlugin>,
    /// The `[base]` entry.
    pub base: Option<LockedBase>,
}

impl Default for Lockfile {
    /// An empty lockfile in the version this Pandra writes.
    fn default() -> Self {
        Self {
            version: LOCKFILE_VERSION,
            skills: Vec::new(),
            instructions: Vec::new(),
            prompt: None,
            mcp_servers: Vec::new(),
            plugins: Vec::new(),
            base: None,
        }
    }
}

/// The `[base]` entry: the base's source, its commit for a Git project, and its package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedBase {
    /// The source as the definition writes it.
    pub source: Source,
    /// The commit of a Git project.
    pub revision: Option<String>,
    /// The digest of the base's package.
    pub digest: Digest,
    /// Where the entry starts.
    pub location: Location,
}

/// A `[[plugin]]` entry: a plugin's source, its commit, and every skill it has there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPlugin {
    /// The plugin's name, the key of its table in the definition.
    pub name: Namespace,
    /// The plugin's `version`, which is only shown.
    pub version: Option<String>,
    /// The source as the definition writes it.
    pub source: Source,
    /// The commit of a Git source.
    pub revision: Option<String>,
    /// The full name of the ref the commit was resolved from, such as `refs/heads/main`.
    pub git_ref: Option<String>,
    /// Every skill the plugin has at that revision, excluded ones included, sorted by name.
    pub skills: Vec<LockedPluginSkill>,
    /// The digest of the plugin's whole directory, when it has hooks, whether or not the table
    /// takes them.
    pub digest: Option<Digest>,
    /// Where the entry starts.
    pub location: Location,
}

/// One skill of a locked plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPluginSkill {
    /// The skill's name.
    pub name: SkillName,
    /// The digest of its directory.
    pub digest: Digest,
}

impl LockedPlugin {
    /// The entry for `plugin`, read from `entry`'s source at `revision`, which was resolved
    /// from the ref named `git_ref` in full.
    pub fn of(
        entry: &PluginEntry,
        plugin: &Plugin,
        revision: Option<&CommitId>,
        git_ref: Option<&str>,
    ) -> Self {
        Self {
            name: entry.name.clone(),
            version: plugin.version.clone(),
            source: entry.source.clone(),
            revision: revision.map(ToString::to_string),
            git_ref: git_ref.map(str::to_owned),
            skills: plugin
                .skills
                .iter()
                .map(|skill| LockedPluginSkill {
                    name: skill.name.clone(),
                    digest: skill.digest,
                })
                .collect(),
            digest: plugin.whole_digest,
            location: Location::START,
        }
    }
}

/// One `[[skill]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedSkill {
    /// The skill's name as read from its `SKILL.md`.
    pub name: SkillName,
    /// The declared source.
    pub source: Source,
    /// The resolved commit of a Git source, 40 or 64 lowercase hexadecimal characters.
    pub revision: Option<String>,
    /// The digest of the materialized content.
    pub digest: Digest,
    /// Where the entry starts.
    pub location: Location,
}

/// One `[[instructions]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedInstructions {
    /// The position of the entry in the definition's `[[instructions]]` list, from 0.
    pub index: u32,
    /// The declared source.
    pub source: Source,
    /// The resolved commit of a Git source.
    pub revision: Option<String>,
    /// The digest of the materialized content.
    pub digest: Digest,
    /// Where the entry starts.
    pub location: Location,
}

/// The `[prompt]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPrompt {
    /// The declared source.
    pub source: Source,
    /// The resolved commit of a Git source.
    pub revision: Option<String>,
    /// The digest of the materialized content.
    pub digest: Digest,
    /// Where the entry starts.
    pub location: Location,
}

/// One `[[mcp-server]]` entry: the MCP Registry entry an MCP Registry reference resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedMcpServer {
    /// The name the harness sees.
    pub name: ServerName,
    /// The server's name in the registry.
    pub registry: String,
    /// The resolved version.
    pub version: String,
    /// The registry's base URL, normalized.
    pub registry_url: String,
    /// The SHA-256 of the entry's `server` object in JCS.
    pub digest: Digest,
    /// The full id of the selected method.
    pub method: MethodId,
    /// Where the entry starts.
    pub location: Location,
}

/// Every problem that makes a text an invalid lockfile, at least one, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockfileError(DefinitionErrors);

impl LockfileError {
    /// Returns the problems in file order. Keys are untrusted text.
    pub fn problems(&self) -> &[DefinitionProblem] {
        self.0.problems()
    }
}

impl fmt::Display for LockfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid pandra.lock: {}", self.0)
    }
}

impl std::error::Error for LockfileError {}

impl Lockfile {
    /// The version of a lockfile older than the one this Pandra writes.
    pub fn older_version(&self) -> Option<u32> {
        (self.version < LOCKFILE_VERSION).then_some(self.version)
    }

    /// Parses and validates the text of `pandra.lock`.
    ///
    /// # Errors
    ///
    /// Returns every problem in file order: text that is not TOML (that problem alone), a
    /// `version` outside the versions this Pandra reads (from the oldest it rewrites to
    /// [`LOCKFILE_VERSION`]), and entries that are not completely pinned. Keys and tables it does
    /// not know are ignored.
    pub fn parse(text: &str) -> Result<Self, LockfileError> {
        let mut lockfile = Self::default();
        let version = walk_lockfile(
            text,
            ROOT_KEYS,
            OLDEST_LOCKFILE_VERSION,
            LOCKFILE_VERSION,
            |walker, field| match field.key.get() {
                "base" => {
                    if let Some(at) = walker.table(field) {
                        lockfile.base = locked_base(walker, &at, &[]);
                    }
                }
                "plugin" => {
                    for at in walker.tables(field) {
                        lockfile.plugins.extend(locked_plugin(walker, &at));
                    }
                }
                "skill" => {
                    for at in walker.tables(field) {
                        lockfile.skills.extend(locked_skill(walker, &at));
                    }
                }
                "instructions" => {
                    for at in walker.tables(field) {
                        lockfile
                            .instructions
                            .extend(locked_instructions(walker, &at));
                    }
                }
                "prompt" => {
                    if let Some(at) = walker.table(field) {
                        lockfile.prompt = locked_prompt(walker, &at);
                    }
                }
                "mcp-server" => {
                    for at in walker.tables(field) {
                        lockfile.mcp_servers.extend(locked_mcp_server(walker, &at));
                    }
                }
                // `walk_lockfile` passes on only the other keys listed in `ROOT_KEYS`.
                _ => {}
            },
        )
        .map_err(LockfileError)?;
        Ok(Self {
            version,
            ..lockfile
        })
    }
}

/// Walks the top level of a lockfile's `text`, whose keys are `root_keys`: reads `version` as an
/// integer from `oldest` to `current`, and passes every other key to `read`, in file order.
/// Returns the version.
///
/// # Errors
///
/// Returns the problem that `text` is not TOML, or every problem that the walk and `read` found,
/// a missing `version` included.
pub(crate) fn walk_lockfile(
    text: &str,
    root_keys: &'static [&'static str],
    oldest: u32,
    current: u32,
    mut read: impl FnMut(&mut Walker<'_>, &Field<'_>),
) -> Result<u32, DefinitionErrors> {
    let document = parse_toml(text)?;
    let mut walker = Walker::ignoring_unknown(Locator::new(text), root_keys);
    let root = document.as_table();
    let mut version = None;
    for field in walker.fields("", root, root_keys) {
        if field.key.get() == "version" {
            version = read_version(&mut walker, &field, oldest, current);
        } else {
            read(&mut walker, &field);
        }
    }
    if !root.contains_key("version") {
        walker.missing(0, "version");
    }
    match version {
        Some(version) if walker.problem_count() == 0 => Ok(version),
        _ => Err(walker.into_errors()),
    }
}

/// Reads `version` as an integer from `oldest` to `current`; a greater one was written by a newer
/// Pandra.
fn read_version(
    walker: &mut Walker<'_>,
    field: &Field<'_>,
    oldest: u32,
    current: u32,
) -> Option<u32> {
    let value = field.item.as_integer();
    match value.and_then(|value| u32::try_from(value).ok()) {
        Some(version) if (oldest..=current).contains(&version) => return Some(version),
        _ => {}
    }
    if value.is_some_and(|value| value > i64::from(current)) {
        walker.invalid_value(
            field,
            "was written by a newer Pandra; update Pandra to read this lockfile",
        );
    } else {
        walker.invalid_value(field, format!("must be the integer {current}"));
    }
    None
}

/// What every pinned entry has: its source, resolved revision, and digest.
struct Pin {
    source: Source,
    revision: Option<String>,
    digest: Digest,
}

/// Returns the fields of an entry table: the source keys, the pin keys, and `extra`.
fn entry_fields<'doc>(
    walker: &mut Walker<'_>,
    at: &TableAt<'doc>,
    extra: &[&str],
) -> Vec<Field<'doc>> {
    let keys: Vec<&str> = SOURCE_KEYS
        .iter()
        .chain(&PIN_KEYS)
        .chain(extra)
        .copied()
        .collect();
    walker.fields(&at.path, at.table, &keys)
}

/// `text` parsed as `T`, or the parse error's text.
fn parsed<T: FromStr>(text: &str) -> Result<T, String>
where
    T::Err: fmt::Display,
{
    T::from_str(text).map_err(|error| error.to_string())
}

/// Reads the string key `key` of an entry through `check`, or reports it as missing.
pub(crate) fn required<'doc, T>(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    fields: &[Field<'doc>],
    key: &str,
    check: impl FnOnce(&'doc str) -> Result<T, String>,
) -> Option<T> {
    if let Some(field) = find(fields, key) {
        walker.checked(field, check)
    } else {
        walker.missing(at.offset, &format!("{}.{key}", at.path));
        None
    }
}

/// Validates the source, `revision`, and `digest` of an entry whose other keys have been checked
/// by the caller. Returns `None` when this entry has a problem.
fn pin(walker: &mut Walker<'_>, at: &TableAt<'_>, fields: &[Field<'_>]) -> Option<Pin> {
    let before = walker.problem_count();
    let pinned = source_pin(walker, at, fields);
    let digest = required(walker, at, fields, "digest", parsed::<Digest>);
    if walker.problem_count() != before {
        return None;
    }
    let (source, revision) = pinned?;
    Some(Pin {
        source,
        revision,
        digest: digest?,
    })
}

/// Validates the source and `revision` of an entry whose other keys have been checked by the
/// caller: an external source, a full `revision` exactly for Git, and a `rev` source bound to its
/// `revision`. Returns `None` when this part of the entry has a problem.
///
/// A commit the source itself declares binds the entry: `revision` must be its `rev`, so that an
/// edited lockfile cannot replace content `pandra.toml` pins.
fn source_pin(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    fields: &[Field<'_>],
) -> Option<(Source, Option<String>)> {
    let before = walker.problem_count();
    let source = source(walker, at, fields, "needs `git` or `url`");
    if let Some(source) = &source
        && !source.is_external()
    {
        walker.invalid(
            at.offset,
            &at.path,
            "a lockfile entry needs `git` or `url`; local sources are not locked",
        );
    }
    let revision = locked_revision(walker, at, fields, source.as_ref());
    if walker.problem_count() != before {
        return None;
    }
    Some((source?, revision))
}

/// Reads `revision`: required for a Git source, refused for any other, and equal to the source's
/// `rev` when it has one.
fn locked_revision(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    fields: &[Field<'_>],
    source: Option<&Source>,
) -> Option<String> {
    let revision = find(fields, "revision").and_then(|field| walker.checked(field, full_commit));
    match (source, find(fields, "revision")) {
        (Some(Source::Git { .. }), None) => {
            walker.missing(at.offset, &format!("{}.revision", at.path));
        }
        (Some(Source::Https { .. } | Source::Oci { .. }), Some(field)) => {
            walker.invalid_key(field, "is allowed only with `git`");
        }
        _ => {}
    }
    if let (
        Some(Source::Git {
            git_ref: Some(GitRef::Rev(rev)),
            ..
        }),
        Some(revision),
    ) = (&source, &revision)
        && rev != revision
        && let Some(field) = find(fields, "revision")
    {
        walker.invalid_value(field, "differs from the entry's `rev`");
    }
    revision
}

/// Validates the `[base]` entry, or a guild's member entry, whose `extra` keys the caller reads:
/// a Git project with its commit, or a package, and its digest.
pub(crate) fn locked_base(
    walker: &mut Walker<'_>,
    at: &TableAt<'_>,
    extra: &[&str],
) -> Option<LockedBase> {
    let keys: Vec<&str> = SOURCE_KEYS
        .iter()
        .copied()
        .chain(["oci"])
        .chain(PIN_KEYS)
        .chain(extra.iter().copied())
        .collect();
    let fields = walker.fields(&at.path, at.table, &keys);
    let before = walker.problem_count();
    let source = base_source(walker, at, &fields, "needs `git` or `oci`");
    if let Some(source) = &source
        && !matches!(source, Source::Git { .. } | Source::Oci { .. })
    {
        walker.invalid(
            at.offset,
            &at.path,
            "a lockfile entry needs `git` or `oci`; local sources are not locked",
        );
    }
    let revision = locked_revision(walker, at, &fields, source.as_ref());
    // A digest the reference names binds the entry, so that an edited lockfile cannot put
    // another package in the place `pandra.toml` pins.
    let named = match &source {
        Some(Source::Oci { reference, .. }) => reference.digest,
        _ => None,
    };
    let digest = required(walker, at, &fields, "digest", |text| {
        match parsed::<Digest>(text)? {
            digest if named.is_some_and(|named| named != digest) => {
                Err("differs from the digest `oci` names".to_owned())
            }
            digest => Ok(digest),
        }
    });
    if walker.problem_count() != before {
        return None;
    }
    Some(LockedBase {
        source: source?,
        revision,
        digest: digest?,
        location: walker.locate(at.offset),
    })
}

/// Validates a `[[plugin]]` entry.
fn locked_plugin(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<LockedPlugin> {
    let keys: Vec<&str> = SOURCE_KEYS
        .iter()
        .copied()
        .chain(["name", "version", "digest", "ref", "revision", "skills"])
        .collect();
    let fields = walker.fields(&at.path, at.table, &keys);
    let before = walker.problem_count();
    let name = required(walker, at, &fields, "name", parsed::<Namespace>);
    let version = find(&fields, "version")
        .and_then(|field| walker.string(field))
        .map(str::to_owned);
    let pinned = source_pin(walker, at, &fields);
    let git_ref = find(&fields, "ref").and_then(|field| walker.checked(field, full_ref));
    let digest = find(&fields, "digest").and_then(|field| walker.checked(field, parsed::<Digest>));
    let skills = if let Some(field) = find(&fields, "skills") {
        locked_plugin_skills(walker, field)
    } else {
        walker.missing(at.offset, &format!("{}.skills", at.path));
        Vec::new()
    };
    if walker.problem_count() != before {
        return None;
    }
    let (source, revision) = pinned?;
    Some(LockedPlugin {
        name: name?,
        version,
        source,
        revision,
        git_ref,
        skills,
        digest,
        location: walker.locate(at.offset),
    })
}

/// Checks a plugin's `ref`: the full name of a tag or a branch.
fn full_ref(text: &str) -> Result<String, String> {
    let name = text
        .strip_prefix("refs/tags/")
        .or_else(|| text.strip_prefix("refs/heads/"));
    if name.is_some_and(|name| !name.is_empty()) {
        Ok(text.to_owned())
    } else {
        Err("must be the full name of a tag or a branch, such as `refs/heads/main`".to_owned())
    }
}

/// Validates a plugin's `skills`: inline tables with `name` and `digest`, in name order.
fn locked_plugin_skills(walker: &mut Walker<'_>, field: &Field<'_>) -> Vec<LockedPluginSkill> {
    let mut skills: Vec<LockedPluginSkill> = Vec::new();
    for at in walker.tables(field) {
        let fields = walker.fields(&at.path, at.table, &["name", "digest"]);
        let name = required(walker, &at, &fields, "name", parsed::<SkillName>);
        let digest = required(walker, &at, &fields, "digest", parsed::<Digest>);
        let (Some(name), Some(digest)) = (name, digest) else {
            continue;
        };
        if skills.last().is_some_and(|last| last.name >= name) {
            walker.invalid(
                at.offset,
                &at.path,
                "must follow the entries before it in name order",
            );
            continue;
        }
        skills.push(LockedPluginSkill { name, digest });
    }
    skills
}

/// Checks the pin of an entry for a single file: the SHA-256 a download declares is the file's
/// digest, so an edited lockfile cannot replace content `pandra.toml` pins.
fn file_pin(walker: &mut Walker<'_>, fields: &[Field<'_>], pin: Pin) -> Option<Pin> {
    if let Source::Https {
        path: None,
        sha256: Some(sha256),
        ..
    } = &pin.source
        && pin.digest.hex() != *sha256
    {
        if let Some(field) = find(fields, "digest") {
            walker.invalid_value(field, "differs from the entry's `sha256`");
        }
        return None;
    }
    Some(pin)
}

/// Validates a `[[skill]]` entry.
fn locked_skill(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<LockedSkill> {
    let fields = entry_fields(walker, at, &["name"]);
    let name = required(walker, at, &fields, "name", parsed::<SkillName>);
    let pin = pin(walker, at, &fields)?;
    Some(LockedSkill {
        name: name?,
        source: pin.source,
        revision: pin.revision,
        digest: pin.digest,
        location: walker.locate(at.offset),
    })
}

/// Validates an `[[instructions]]` entry.
fn locked_instructions(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<LockedInstructions> {
    let fields = entry_fields(walker, at, &["index"]);
    let index = if let Some(field) = find(&fields, "index") {
        let index = field.item.as_integer().and_then(|n| u32::try_from(n).ok());
        if index.is_none() {
            walker.invalid_value(field, "must be a non-negative integer");
        }
        index
    } else {
        walker.missing(at.offset, &format!("{}.index", at.path));
        None
    };
    let pin = pin(walker, at, &fields)?;
    let pin = file_pin(walker, &fields, pin)?;
    Some(LockedInstructions {
        index: index?,
        source: pin.source,
        revision: pin.revision,
        digest: pin.digest,
        location: walker.locate(at.offset),
    })
}

/// Validates the `[prompt]` entry.
fn locked_prompt(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<LockedPrompt> {
    let fields = entry_fields(walker, at, &[]);
    let pin = pin(walker, at, &fields)?;
    let pin = file_pin(walker, &fields, pin)?;
    Some(LockedPrompt {
        source: pin.source,
        revision: pin.revision,
        digest: pin.digest,
        location: walker.locate(at.offset),
    })
}

/// The keys of an `[[mcp-server]]` entry, each required.
const MCP_SERVER_KEYS: &[&str] = &[
    "name",
    "registry",
    "version",
    "registry-url",
    "digest",
    "method",
];

/// Validates an `[[mcp-server]]` entry, every key required.
fn locked_mcp_server(walker: &mut Walker<'_>, at: &TableAt<'_>) -> Option<LockedMcpServer> {
    let fields = walker.fields(&at.path, at.table, MCP_SERVER_KEYS);
    let name = required(walker, at, &fields, "name", parsed::<ServerName>);
    let text = |text: &str| Ok::<_, String>(text.to_owned());
    let registry = required(walker, at, &fields, "registry", text);
    let version = required(walker, at, &fields, "version", text);
    let registry_url = required(walker, at, &fields, "registry-url", |url| {
        normalize_registry_url(url)
            .ok()
            .filter(|normalized| normalized == url)
            .ok_or_else(|| "must be a normalized https URL".to_owned())
    });
    let digest = required(walker, at, &fields, "digest", parsed::<Digest>);
    let method = required(walker, at, &fields, "method", text).map(MethodId::from);
    Some(LockedMcpServer {
        name: name?,
        registry: registry?,
        version: version?,
        registry_url: registry_url?,
        digest: digest?,
        method: method?,
        location: walker.locate(at.offset),
    })
}
