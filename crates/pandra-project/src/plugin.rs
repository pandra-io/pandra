//! Reading a plugin, an Agent Plugins plugin or a Claude Code plugin, from the tree of its
//! source: its name, its skills, and what it has that an agent does not take.
//!
//! A plugin's files come from repositories and archives nobody reviewed, so nothing in them is
//! run or expanded, the manifests are bounded, and no path a manifest names is followed except
//! the `skills` directories and the `hooks` files, which must stay inside the plugin.

pub(crate) mod hooks;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::str::FromStr;

use pandra_package::{
    Digest, HookEvent, ListedKind, Listing, NameError, Namespace, Node, PackagePath, SkillError,
    SkillName, Tree, Untrusted, namespaced_path, skill_name,
};
use pandra_protocol::{LeftOutKind, LeftOutPart, PluginDependency};
use serde_json::Value;

use crate::Source;
use crate::add_input::url_path;
use crate::outside::{OutsideReferences, outside_references};

/// Which format a plugin is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginFormat {
    /// A root `plugin.json` with the Agent Plugins `$schema`.
    AgentPlugins,
    /// `.claude-plugin/plugin.json`, or a `skills/` directory without a manifest.
    ClaudeCode,
}

impl PluginFormat {
    /// The path of the format's manifest inside the plugin: `plugin.json` or
    /// `.claude-plugin/plugin.json`.
    fn manifest_path(self) -> &'static str {
        match self {
            Self::AgentPlugins => "plugin.json",
            Self::ClaudeCode => ".claude-plugin/plugin.json",
        }
    }

    /// The file the format's MCP servers are in: `mcp.json` or `.mcp.json`.
    fn mcp_path(self) -> &'static str {
        match self {
            Self::AgentPlugins => "mcp.json",
            Self::ClaudeCode => ".mcp.json",
        }
    }
}

/// A plugin as an agent takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plugin {
    /// Its name, the namespace of its skills.
    pub name: Namespace,
    /// The manifest's `version`, which is shown and never compared.
    pub version: Option<String>,
    /// Its skills, sorted by name.
    pub skills: Vec<PluginSkill>,
    /// What it has that an agent does not take.
    pub left_out: LeftOut,
    /// Whether it has hooks: a `hooks/hooks.json`, or a `hooks` key in its manifest.
    pub has_hooks: bool,
    /// The manifest's `hooks` key as written, which [`hooks::read_plugin_hooks`] reads.
    pub hooks_key: Option<Value>,
    /// The digest of the plugin's whole tree, when it has hooks.
    pub whole_digest: Option<Digest>,
    /// The plugin's whole tree, when it has hooks and its reader owned the tree: what the report
    /// reads the hooks from and the store keeps.
    pub whole: Option<Tree>,
}

/// One skill of a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSkill {
    /// The name its `SKILL.md` gives.
    pub name: SkillName,
    /// Its directory inside the plugin, such as `skills/review`.
    pub path: String,
    /// The directory's files, with the directory as the root.
    pub tree: Tree,
    /// The directory's digest, which the lockfile records.
    pub digest: Digest,
    /// Its references to files outside its directory, which are not packaged.
    pub refers_outside: OutsideReferences,
}

/// The parts of a plugin that an agent does not take.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeftOut {
    /// Parts that exist on one harness only, in the order the report lists them.
    pub parts: Vec<LeftOutPart>,
    /// The plugin's MCP servers, sorted by name, at most 100.
    pub mcp_servers: Vec<PluginServer>,
    /// How many more MCP servers it defines, as the report counts them.
    pub more_servers: u32,
    /// The plugins it declares as dependencies, in manifest order.
    pub dependencies: Vec<PluginDependency>,
}

/// An MCP server a plugin defines, which an agent does not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginServer {
    /// Its name in the plugin.
    pub name: String,
    /// What it runs (the command and its arguments) or connects to (the URL), as text.
    pub runs: String,
}

/// Why a source cannot be taken as a plugin.
// `SkillError` is neither `Clone` nor `PartialEq`, so this error is not either; tests match on it.
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// None of the three forms.
    #[error(
        "it is not a plugin: a plugin has `plugin.json` with the Agent Plugins `$schema`, `.claude-plugin/plugin.json`, or a `skills` directory"
    )]
    NotAPlugin,
    /// A manifest that cannot be read.
    #[error("{} {reason}", Untrusted(.path))]
    Manifest {
        /// The manifest's path inside the plugin.
        path: String,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// No manifest name, and the source's path gives none.
    #[error("it has no `name`, and its source gives none")]
    NoName,
    /// A name that cannot be a namespace.
    #[error("its name `{}` cannot be a namespace", Untrusted(.name))]
    NameNotNamespace {
        /// The name the manifest or the source gives.
        name: String,
        /// Why it is no namespace.
        source: NameError,
    },
    /// A `skills` path of the manifest that is not a directory inside the plugin.
    #[error(
        "the manifest's `skills` names `{}`, which is not a directory inside the plugin written as `./<path>`",
        Untrusted(.path)
    )]
    SkillsPath {
        /// The path as the manifest writes it.
        path: String,
    },
    /// A skill directory that is not a valid skill.
    #[error("{} is not a valid skill", Untrusted(.path))]
    Skill {
        /// The skill's directory inside the plugin.
        path: String,
        /// Why its `SKILL.md` gives no name.
        source: SkillError,
    },
    /// Two skill directories with one name.
    #[error("{} and {} are both named `{name}`", Untrusted(.first), Untrusted(.second))]
    SkillTwice {
        /// The name both `SKILL.md` files give.
        name: SkillName,
        /// The directory found first, in path order.
        first: String,
        /// The directory found second.
        second: String,
    },
    /// A skill directory inside another skill directory, whose files would be the other skill's
    /// too.
    #[error("{} is inside the skill directory {}", Untrusted(.inner), Untrusted(.outer))]
    NestedSkill {
        /// The directory around it.
        outer: String,
        /// The directory inside.
        inner: String,
    },
    /// A skill's file whose path under a plugin folder is too long for a package.
    #[error("{} is too long a path for a skill of a plugin", Untrusted(.path))]
    SkillPath {
        /// The file's path inside the plugin.
        path: String,
    },
    /// A taken hook that a package cannot hold.
    #[error("its hook on {event} {} {problem}", matcher_text(.matcher))]
    Hook {
        /// The event it runs on.
        event: HookEvent,
        /// Its matcher as written.
        matcher: String,
        /// What is wrong with it.
        problem: hooks::PluginHookProblem,
    },
}

/// A matcher in an error: `with the matcher <matcher>`, or `without a matcher`.
fn matcher_text(matcher: &str) -> String {
    if matcher.is_empty() {
        "without a matcher".to_owned()
    } else {
        format!("with the matcher {}", Untrusted(matcher))
    }
}

/// Every kind of part a Claude Code plugin has that an agent does not take, with the top-level
/// entry that holds it, in the order the report lists them.
const PART_ENTRIES: [(LeftOutKind, &str); 9] = [
    (LeftOutKind::Commands, "commands"),
    (LeftOutKind::Subagents, "agents"),
    (LeftOutKind::OutputStyles, "output-styles"),
    (LeftOutKind::Workflows, "workflows"),
    (LeftOutKind::Themes, "themes"),
    (LeftOutKind::Monitors, "monitors"),
    (LeftOutKind::Bin, "bin"),
    (LeftOutKind::Lsp, ".lsp.json"),
    (LeftOutKind::Settings, "settings.json"),
];

/// The start of the `$schema` that makes a root `plugin.json` an Agent Plugins manifest.
const AGENT_PLUGINS_SCHEMA_PREFIX: &str = "https://agent-plugins.org/schemas/";
/// A manifest or MCP file larger than this is not read: 1 MiB, far above any real one.
const MAX_MANIFEST_BYTES: usize = 1 << 20;
/// At most this many MCP servers of a plugin are reported; the rest are counted.
const MAX_MCP_SERVERS: usize = 100;
/// At most this many files of one part are listed; the rest are counted.
const MAX_LISTED_PATHS: usize = 20;
/// The file of a skill's directory that makes it a skill.
pub(crate) const SKILL_MD: &str = "SKILL.md";
/// The directory that holds the skills of a package and of both plugin formats.
pub(crate) const SKILLS_DIR: &str = "skills";
/// The extensions an archive's file name loses when it names a plugin.
const ARCHIVE_EXTENSIONS: [&str; 4] = [".tar.gz", ".tgz", ".tar", ".zip"];

/// A JSON object read from a plugin's file.
type Object = serde_json::Map<String, Value>;

/// Reads the plugin at the root of `tree`; `fallback_name` names a Claude Code plugin whose
/// manifest has no `name`.
///
/// # Errors
///
/// [`PluginError`] when the tree is no plugin, its manifest or a skill cannot be read, or its
/// name cannot be a namespace.
pub fn read_plugin(tree: &Tree, fallback_name: Option<&str>) -> Result<Plugin, PluginError> {
    let (format, manifest) = detect(tree)?;
    let name = name(format, manifest.as_ref(), fallback_name)?;
    let version = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("version"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let dirs = skill_dirs(tree, format, manifest.as_ref())?;
    let skills = skills(tree, &dirs, &name)?;
    let (mcp_servers, more_servers) = mcp_servers(tree, format, manifest.as_ref());
    let (parts, dependencies, hooks_key) = match format {
        PluginFormat::ClaudeCode => (
            parts(tree),
            dependencies(manifest.as_ref()),
            manifest
                .as_ref()
                .and_then(|manifest| manifest.get("hooks").cloned()),
        ),
        PluginFormat::AgentPlugins => (Vec::new(), Vec::new(), None),
    };
    // The hooks files are read only for a table that takes the hooks, so one Pandra cannot read
    // never stops a plugin whose hooks are left out.
    let has_hooks = hooks_key.is_some() || tree.file(hooks::HOOKS_FILE).is_some();
    Ok(Plugin {
        name,
        version,
        skills,
        left_out: LeftOut {
            parts,
            mcp_servers,
            more_servers,
            dependencies,
        },
        has_hooks,
        hooks_key,
        whole_digest: has_hooks.then(|| tree.digest()),
        whole: None,
    })
}

/// The name an external source gives a plugin without one: the last segment of its `path`, else
/// of the repository URL without `.git`, else the archive's file name without its extension.
/// `None` for a local source, whose caller uses the directory's name.
pub fn fallback_name(source: &Source) -> Option<String> {
    let last = |path: &str| {
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|segment| !segment.is_empty())
            .map(str::to_owned)
    };
    match source {
        Source::Local { .. } | Source::Oci { .. } => None,
        Source::Git {
            path: Some(path), ..
        }
        | Source::Https {
            path: Some(path), ..
        } => last(path),
        Source::Git {
            url, path: None, ..
        } => {
            let path = url.path();
            last(path.strip_suffix(".git").unwrap_or(path))
        }
        Source::Https {
            url, path: None, ..
        } => {
            let name = last(url_path(url))?;
            let stem = ARCHIVE_EXTENSIONS
                .iter()
                .find_map(|extension| name.strip_suffix(extension))
                .unwrap_or(&name);
            Some(stem.to_owned())
        }
    }
}

/// Whether `listing`, the entries of a source's selected path, has a marker of a plugin at its
/// root: a file `plugin.json` or `.claude-plugin/plugin.json`, or a directory `skills`.
pub fn holds_plugin(listing: &Listing) -> bool {
    listing.entries.iter().any(|entry| match entry.kind {
        ListedKind::File => [PluginFormat::AgentPlugins, PluginFormat::ClaudeCode]
            .iter()
            .any(|format| entry.path == format.manifest_path()),
        ListedKind::Dir => entry.path == SKILLS_DIR,
        ListedKind::Link | ListedKind::Gitlink => false,
    })
}

/// Whether the local directory `dir` holds a plugin's manifest: a regular file `plugin.json` or
/// `.claude-plugin/plugin.json`, read with `symlink_metadata` so that no link is followed.
pub fn holds_plugin_at(dir: &Path) -> bool {
    let is = |path: &Path, kind: fn(&fs::FileType) -> bool| {
        fs::symlink_metadata(path).is_ok_and(|meta| kind(&meta.file_type()))
    };
    // `.claude-plugin` is checked too, since only the last component is read without following.
    is(
        &dir.join(PluginFormat::AgentPlugins.manifest_path()),
        fs::FileType::is_file,
    ) || (is(&dir.join(".claude-plugin"), fs::FileType::is_dir)
        && is(
            &dir.join(PluginFormat::ClaudeCode.manifest_path()),
            fs::FileType::is_file,
        ))
}

/// The JSON object the file at `path` holds, or `None` when there is no such file.
fn object(tree: &Tree, path: &str) -> Result<Option<Object>, PluginError> {
    let Some(file) = tree.file(path) else {
        return Ok(None);
    };
    let invalid = |reason| PluginError::Manifest {
        path: path.to_owned(),
        reason,
    };
    if file.contents().len() > MAX_MANIFEST_BYTES {
        return Err(invalid("is larger than 1 MiB"));
    }
    match serde_json::from_slice::<Value>(file.contents()) {
        Ok(Value::Object(object)) => Ok(Some(object)),
        Ok(_) => Err(invalid("is not a JSON object")),
        Err(_) => Err(invalid("is not valid JSON")),
    }
}

/// The plugin's format and its manifest, the first form the tree has.
fn detect(tree: &Tree) -> Result<(PluginFormat, Option<Object>), PluginError> {
    // A root `plugin.json` counts only with the Agent Plugins `$schema`; any other is ignored,
    // as Codex ignores it.
    if let Ok(Some(manifest)) = object(tree, PluginFormat::AgentPlugins.manifest_path())
        && manifest
            .get("$schema")
            .and_then(Value::as_str)
            .is_some_and(|schema| schema.starts_with(AGENT_PLUGINS_SCHEMA_PREFIX))
    {
        return Ok((PluginFormat::AgentPlugins, Some(manifest)));
    }
    if let Some(manifest) = object(tree, PluginFormat::ClaudeCode.manifest_path())? {
        return Ok((PluginFormat::ClaudeCode, Some(manifest)));
    }
    if matches!(tree.get(SKILLS_DIR), Some(Node::Directory)) {
        return Ok((PluginFormat::ClaudeCode, None));
    }
    Err(PluginError::NotAPlugin)
}

/// The plugin's name: the manifest's, required in an Agent Plugins manifest, else the fallback.
fn name(
    format: PluginFormat,
    manifest: Option<&Object>,
    fallback_name: Option<&str>,
) -> Result<Namespace, PluginError> {
    let written = manifest
        .and_then(|manifest| manifest.get("name"))
        .and_then(Value::as_str);
    let name = match (format, written) {
        (_, Some(name)) => name,
        (PluginFormat::AgentPlugins, None) => {
            return Err(PluginError::Manifest {
                path: format.manifest_path().to_owned(),
                reason: "has no `name`",
            });
        }
        (PluginFormat::ClaudeCode, None) => fallback_name.ok_or(PluginError::NoName)?,
    };
    Namespace::from_str(name).map_err(|source| PluginError::NameNotNamespace {
        name: name.to_owned(),
        source,
    })
}

/// The plugin's skill directories: the children of `skills/` that hold `SKILL.md`, and for a
/// Claude Code plugin the directories its manifest's `skills` names, each once.
fn skill_dirs(
    tree: &Tree,
    format: PluginFormat,
    manifest: Option<&Object>,
) -> Result<BTreeSet<String>, PluginError> {
    // Every directory that holds `SKILL.md`, by its parent, found in one pass over the tree, so
    // that a manifest naming many directories costs one lookup for each.
    let mut by_parent: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, node) in tree.iter() {
        if let (Node::File(_), Some(dir)) = (node, path.as_str().strip_suffix("/SKILL.md")) {
            let parent = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
            by_parent.entry(parent).or_default().push(dir);
        }
    }
    let mut dirs = BTreeSet::new();
    let children_with_skill = |dir: &str, dirs: &mut BTreeSet<String>| {
        let children = by_parent.get(dir).into_iter().flatten();
        dirs.extend(children.map(|child| (*child).to_owned()));
    };
    children_with_skill(SKILLS_DIR, &mut dirs);
    // A directory the manifest names again is read once, however often it is written.
    let mut visited = BTreeSet::new();
    let named = match (format, manifest.and_then(|manifest| manifest.get("skills"))) {
        (PluginFormat::AgentPlugins, _) | (_, None) => Vec::new(),
        (_, Some(Value::String(path))) => vec![path.as_str()],
        (_, Some(Value::Array(paths))) if paths.iter().all(Value::is_string) => {
            paths.iter().filter_map(Value::as_str).collect()
        }
        _ => {
            return Err(PluginError::Manifest {
                path: format.manifest_path().to_owned(),
                reason: "has a `skills` that is not a path or an array of paths",
            });
        }
    };
    for written in named {
        let escaped = || PluginError::SkillsPath {
            path: written.to_owned(),
        };
        let inner = written
            .strip_prefix("./")
            .ok_or_else(escaped)?
            .trim_end_matches('/');
        // `./` alone, the plugin's root, is refused here too: it is not a skills directory.
        if inner.is_empty()
            || inner
                .split('/')
                .any(|segment| matches!(segment, "" | "." | ".."))
            || !matches!(tree.get(inner), Some(Node::Directory))
        {
            return Err(escaped());
        }
        if !visited.insert(inner) {
            continue;
        }
        if tree.file(&format!("{inner}/{SKILL_MD}")).is_some() {
            dirs.insert(inner.to_owned());
        } else {
            children_with_skill(inner, &mut dirs);
        }
    }
    // Each skill is copied whole, so a skill inside another would be held once for each skill
    // around it: a plugin could multiply its size by nesting.
    for dir in &dirs {
        let mut up = dir.as_str();
        while let Some((parent, _)) = up.rsplit_once('/') {
            if dirs.contains(parent) {
                return Err(PluginError::NestedSkill {
                    outer: parent.to_owned(),
                    inner: dir.clone(),
                });
            }
            up = parent;
        }
    }
    Ok(dirs)
}

/// Reads each skill directory, sorted by the skills' names, refusing two of one name and a file
/// that a harness's plugin folder for `plugin` could not hold.
fn skills(
    tree: &Tree,
    dirs: &BTreeSet<String>,
    plugin: &Namespace,
) -> Result<Vec<PluginSkill>, PluginError> {
    let mut seen: BTreeMap<SkillName, String> = BTreeMap::new();
    let mut skills = Vec::new();
    for dir in dirs {
        let sub = tree.subtree(dir);
        let skill_md = sub
            .file(SKILL_MD)
            .expect("the directory was chosen for its SKILL.md")
            .contents();
        let name = skill_name(skill_md).map_err(|source| PluginError::Skill {
            path: dir.clone(),
            source,
        })?;
        if let Some(first) = seen.get(&name) {
            return Err(PluginError::SkillTwice {
                name,
                first: first.clone(),
                second: dir.clone(),
            });
        }
        for (file, _) in sub.iter() {
            // The path the package gives the file, and the one a plugin folder gives it.
            let fits = PackagePath::try_new(&format!("{SKILLS_DIR}/{name}/{file}"))
                .is_ok_and(|path| namespaced_path(plugin, &path).is_ok());
            if !fits {
                return Err(PluginError::SkillPath {
                    path: format!("{dir}/{file}"),
                });
            }
        }
        let refers_outside = outside_references(&sub);
        seen.insert(name.clone(), dir.clone());
        skills.push(PluginSkill {
            name,
            path: dir.clone(),
            digest: sub.digest(),
            tree: sub,
            refers_outside,
        });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(skills)
}

/// The parts of a Claude Code plugin that an agent does not take, each with its files.
fn parts(tree: &Tree) -> Vec<LeftOutPart> {
    let mut parts = Vec::new();
    for (kind, entry) in PART_ENTRIES {
        let below = format!("{entry}/");
        let paths: Vec<&str> = tree
            .iter()
            .filter(|(_, node)| matches!(node, Node::File(_)))
            .map(|(path, _)| path.as_str())
            .filter(|path| *path == entry || path.starts_with(&below))
            .collect();
        if paths.is_empty() {
            continue;
        }
        let more = paths.len().saturating_sub(MAX_LISTED_PATHS);
        parts.push(LeftOutPart {
            kind,
            paths: paths
                .iter()
                .take(MAX_LISTED_PATHS)
                .map(|path| (*path).to_owned())
                .collect(),
            more: u32::try_from(more).unwrap_or(u32::MAX),
        });
    }
    parts
}

/// The plugin's MCP servers by name, the file's before the manifest's, at most
/// [`MAX_MCP_SERVERS`] of them, and how many more there are.
fn mcp_servers(
    tree: &Tree,
    format: PluginFormat,
    manifest: Option<&Object>,
) -> (Vec<PluginServer>, u32) {
    // Servers are only reported, so a file that cannot be read has none.
    let file = object(tree, format.mcp_path()).ok().flatten();
    let file_servers = file.as_ref().map(|file| match file.get("mcpServers") {
        Some(Value::Object(servers)) => servers,
        _ => file,
    });
    let manifest_servers = manifest
        .and_then(|manifest| manifest.get("mcpServers"))
        .and_then(Value::as_object);
    let mut servers: BTreeMap<&str, &Object> = BTreeMap::new();
    for (name, server) in file_servers.into_iter().chain(manifest_servers).flatten() {
        if let Value::Object(server) = server {
            servers.entry(name.as_str()).or_insert(server);
        }
    }
    let more = servers.len().saturating_sub(MAX_MCP_SERVERS);
    let listed = servers
        .iter()
        .take(MAX_MCP_SERVERS)
        .map(|(name, server)| PluginServer {
            name: (*name).to_owned(),
            runs: runs(server),
        })
        .collect();
    (listed, u32::try_from(more).unwrap_or(u32::MAX))
}

/// The URL a server connects to, or the command and the string arguments it runs.
fn runs(server: &Object) -> String {
    if let Some(url) = server.get("url").and_then(Value::as_str) {
        return url.to_owned();
    }
    let Some(command) = server.get("command").and_then(Value::as_str) else {
        return String::new();
    };
    let args = server
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    std::iter::once(command)
        .chain(args)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The plugins a Claude Code manifest declares as dependencies, which are not followed.
fn dependencies(manifest: Option<&Object>) -> Vec<PluginDependency> {
    let Some(Value::Array(entries)) = manifest.and_then(|manifest| manifest.get("dependencies"))
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| match entry {
            Value::String(name) => Some(PluginDependency {
                name: name.clone(),
                version: None,
            }),
            Value::Object(entry) => {
                let name = entry.get("name").and_then(Value::as_str)?;
                let version = entry.get("version").and_then(Value::as_str);
                Some(PluginDependency {
                    name: name.to_owned(),
                    version: version.map(str::to_owned),
                })
            }
            _ => None,
        })
        .collect()
}
