//! Composing a package: the parts a build gathers before it assembles them, and what a
//! definition takes from its base.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use pandra_package::{
    AgentName, BaseProvenance, Component, Dependency, EnvDeclaration, EnvVarName, Hook, HookRun,
    Manifest, McpServer, Namespace, Node, Package, PackageError, PackagePath, ServerName,
    SkillName, Tree, TreeError, hook_dir, hook_dir_digests, is_license_file_name, oci_uri,
    qualified_skill_name,
};
use pandra_protocol::plugin_header;

use crate::content::EntryRef;
use crate::definition::{BaseEntry, Definition, Source};
use crate::error::{BuildError, SourceProblem};
use crate::external::ExternalContent;
use crate::location::Location;
use crate::lockfile::Lockfile;
use crate::text::normalize_part;

/// The package file the instructions are written to.
pub(crate) const INSTRUCTIONS_FILE: &str = "instructions.md";

/// The package file the prompt is written to.
pub(crate) const PROMPT_FILE: &str = "prompt.md";

/// The directory of license texts, which a base's entries keep their names in.
const LICENSES_PREFIX: &str = "LICENSES/";

/// The parts of a package while a build puts them together.
#[derive(Debug, Default)]
pub(crate) struct Draft {
    /// The files: skills under `skills/<name>/`, registry entries under `mcp/<name>/`, licenses.
    pub(crate) tree: Tree,
    /// The skills' names, unsorted.
    pub(crate) skills: Vec<SkillName>,
    /// The namespaces of the skills that have one.
    pub(crate) namespaces: BTreeMap<Namespace, Vec<SkillName>>,
    /// The parts of the instructions, in order.
    pub(crate) instructions: Vec<String>,
    /// The prompt's text, when the agent has one.
    pub(crate) prompt: Option<String>,
    /// The MCP servers.
    pub(crate) mcp_servers: BTreeMap<ServerName, McpServer>,
    /// The environment variable declarations.
    pub(crate) env: BTreeMap<EnvVarName, EnvDeclaration>,
    /// The hooks, in the order of the definition.
    pub(crate) hooks: Vec<Hook>,
    /// The provenance dependencies, unsorted.
    pub(crate) dependencies: Vec<Dependency>,
    /// The base's provenance, when the agent has a recorded base.
    pub(crate) base: Option<BaseProvenance>,
}

/// What becomes of one part of the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// The agent inherits it as the base has it.
    Inherited,
    /// A table of the definition takes its place.
    Replaced {
        /// The table, such as `[skills.review]`.
        table: String,
        /// Where the table starts.
        location: Location,
    },
    /// An `exclude-` key of `[base]` leaves it out.
    LeftOut {
        /// The key, such as `exclude-skills`.
        key: &'static str,
        /// Where the key is written.
        location: Location,
    },
}

impl Fate {
    /// Whether the agent has the part as the base does.
    pub(crate) fn is_inherited(&self) -> bool {
        matches!(self, Self::Inherited)
    }
}

/// What the base contributes to the agent, part by part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseReport {
    /// The base's name.
    pub name: AgentName,
    /// The instructions' fate, when the base has instructions.
    pub instructions: Option<Fate>,
    /// How many `[[instructions]]` entries of the definition follow the base's.
    pub own_instructions: usize,
    /// The prompt's fate, when the base has one.
    pub prompt: Option<Fate>,
    /// Each skill of the base, in the base's order.
    pub skills: Vec<BaseSkill>,
    /// Each MCP server of the base, by name.
    pub mcp_servers: Vec<(ServerName, Fate)>,
    /// Each environment declaration of the base, by name.
    pub env: Vec<(EnvVarName, Fate)>,
    /// Each hook of the base, in the base's order.
    pub hooks: Vec<(Hook, Fate)>,
}

impl BaseReport {
    /// The hooks of the base that the agent inherits, in the base's order.
    pub fn inherited_hooks(&self) -> impl Iterator<Item = &Hook> {
        self.hooks
            .iter()
            .filter(|(_, fate)| fate.is_inherited())
            .map(|(hook, _)| hook)
    }
}

/// One skill of the base and what becomes of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseSkill {
    /// The skill's name.
    pub name: SkillName,
    /// Its namespace in the base, when it has one.
    pub namespace: Option<Namespace>,
    /// What becomes of it.
    pub fate: Fate,
}

/// Decides what becomes of each part of `base`, the package of `definition`'s base, under
/// `entry`, its `[base]` table, and the definition's own tables. Reads no file content.
///
/// # Errors
///
/// [`BuildError::ExcludedMissing`] when `[base]` excludes something the base does not have.
pub fn base_report(
    definition: &Definition,
    entry: &BaseEntry,
    base: &Package,
) -> Result<BaseReport, BuildError> {
    let manifest = base.manifest();
    let has_prompt = base.tree().file(PROMPT_FILE).is_some();
    // No key leaves the base's prompt out; the definition's own replaces it.
    let prompt = match (has_prompt, definition.prompt()) {
        (false, _) => None,
        (true, Some(own)) => Some(Fate::Replaced {
            table: "[prompt]".to_owned(),
            location: own.location,
        }),
        (true, None) => Some(Fate::Inherited),
    };
    Ok(BaseReport {
        name: manifest.name.clone(),
        instructions: instructions_fate(entry, base)?,
        own_instructions: definition.instructions().len(),
        prompt,
        skills: skill_fates(definition, entry, manifest)?,
        mcp_servers: server_fates(definition, entry, manifest)?,
        env: manifest
            .env
            .keys()
            .map(|name| {
                let fate = match definition.env().get(name) {
                    Some(own) => Fate::Replaced {
                        table: format!("[env.{name}]"),
                        location: own.location,
                    },
                    None => Fate::Inherited,
                };
                (name.clone(), fate)
            })
            .collect(),
        hooks: hook_fates(definition, manifest),
    })
}

/// The fate of each hook of the base: a plugin's hook goes with the plugin when the definition has
/// `[plugins.<name>]`, and every other hook is inherited.
fn hook_fates(definition: &Definition, manifest: &Manifest) -> Vec<(Hook, Fate)> {
    manifest
        .hooks
        .iter()
        .map(|hook| {
            let own = match &hook.run {
                HookRun::Plugin { plugin, .. } => definition
                    .plugins()
                    .iter()
                    .find(|entry| entry.name == *plugin),
                HookRun::File(_) => None,
            };
            let fate = match own {
                Some(entry) => Fate::Replaced {
                    table: plugin_header(entry.name.as_str()),
                    location: entry.location,
                },
                None => Fate::Inherited,
            };
            (hook.clone(), fate)
        })
        .collect()
}

/// The `exclude-` key of `[base]` that names something the base does not have.
fn missing(
    key: &'static str,
    name: String,
    location: Location,
    available: Vec<String>,
) -> BuildError {
    BuildError::ExcludedMissing {
        table: "[base]".to_owned(),
        key,
        name,
        location,
        available,
    }
}

/// The fate of the base's instructions, when it has them.
fn instructions_fate(entry: &BaseEntry, base: &Package) -> Result<Option<Fate>, BuildError> {
    match (base.has_instructions(), entry.exclude_instructions) {
        (false, Some(location)) => Err(missing(
            "exclude-instructions",
            "instructions".to_owned(),
            location,
            Vec::new(),
        )),
        (false, None) => Ok(None),
        (true, Some(location)) => Ok(Some(Fate::LeftOut {
            key: "exclude-instructions",
            location,
        })),
        (true, None) => Ok(Some(Fate::Inherited)),
    }
}

/// The fate of each skill of the base: left out by `exclude-skills`, replaced by the
/// definition's skill of its name or plugin of its namespace, or inherited.
fn skill_fates(
    definition: &Definition,
    entry: &BaseEntry,
    manifest: &Manifest,
) -> Result<Vec<BaseSkill>, BuildError> {
    if let Some(excluded) = &entry.exclude_skills
        && let Some(name) = excluded.names.iter().find(|excluded| {
            !manifest
                .skills
                .iter()
                .any(|skill| excluded.matches(skill, manifest.namespace_of(skill)))
        })
    {
        // Each skill as everywhere Pandra names one, under its namespace; the excluded name
        // stays as written.
        let available = manifest
            .skills
            .iter()
            .map(|skill| qualified_skill_name(manifest.namespace_of(skill), skill))
            .collect();
        return Err(missing(
            "exclude-skills",
            name.to_string(),
            excluded.location,
            available,
        ));
    }
    let fate = |name: &SkillName, namespace: Option<&Namespace>| {
        if let Some(excluded) = &entry.exclude_skills
            && excluded
                .names
                .iter()
                .any(|excluded| excluded.matches(name, namespace))
        {
            return Fate::LeftOut {
                key: "exclude-skills",
                location: excluded.location,
            };
        }
        if let Some(own) = definition.skills().iter().find(|own| own.name == *name) {
            return Fate::Replaced {
                table: format!("[skills.{name}]"),
                location: own.location,
            };
        }
        let plugin = namespace.and_then(|namespace| {
            definition
                .plugins()
                .iter()
                .find(|plugin| plugin.name == *namespace)
        });
        match plugin {
            Some(plugin) => Fate::Replaced {
                table: plugin_header(plugin.name.as_str()),
                location: plugin.location,
            },
            None => Fate::Inherited,
        }
    };
    Ok(manifest
        .skills
        .iter()
        .map(|name| {
            let namespace = manifest.namespace_of(name).cloned();
            BaseSkill {
                name: name.clone(),
                fate: fate(name, namespace.as_ref()),
                namespace,
            }
        })
        .collect())
}

/// The fate of each MCP server of the base: left out by `exclude-mcp-servers`, replaced by the
/// definition's server of its name, or inherited.
fn server_fates(
    definition: &Definition,
    entry: &BaseEntry,
    manifest: &Manifest,
) -> Result<Vec<(ServerName, Fate)>, BuildError> {
    if let Some(excluded) = &entry.exclude_mcp_servers
        && let Some(name) = excluded
            .names
            .iter()
            .find(|name| !manifest.mcp_servers.contains_key(*name))
    {
        let available = manifest
            .mcp_servers
            .keys()
            .map(ToString::to_string)
            .collect();
        return Err(missing(
            "exclude-mcp-servers",
            name.to_string(),
            excluded.location,
            available,
        ));
    }
    Ok(manifest
        .mcp_servers
        .keys()
        .map(|name| {
            let own = definition
                .mcp_servers()
                .iter()
                .find(|own| own.server.name == *name);
            let excluded = entry
                .exclude_mcp_servers
                .as_ref()
                .filter(|excluded| excluded.names.contains(name));
            let fate = match (excluded, own) {
                (Some(excluded), _) => Fate::LeftOut {
                    key: "exclude-mcp-servers",
                    location: excluded.location,
                },
                (None, Some(own)) => Fate::Replaced {
                    table: format!("[mcp-servers.{name}]"),
                    location: own.location,
                },
                (None, None) => Fate::Inherited,
            };
            (name.clone(), fate)
        })
        .collect())
}

/// Puts the parts of `base` that the agent inherits, as `report` says, into `draft`.
///
/// # Errors
///
/// [`BuildError::Source`] naming `[base]` when the base's instructions or prompt are no
/// text, [`BuildError::BaseFileCollision`] when a license or notice file of the base meets
/// another file of the project under its name, [`BuildError::HookDirectoryTwice`] when a directory
/// of the base's inherited hooks meets another of its name, and [`BuildError::Package`] when a
/// path collides.
pub(crate) fn apply_base(
    report: &BaseReport,
    entry: &BaseEntry,
    base: &Package,
    draft: &mut Draft,
) -> Result<(), BuildError> {
    let tree = base.tree();
    let text = |file: &str| -> Result<Option<String>, BuildError> {
        let Some(file) = tree.file(file) else {
            return Ok(None);
        };
        normalize_part(file.contents()).map(Some).map_err(|error| {
            EntryRef::Definition {
                label: "[base]".to_owned(),
                location: entry.location,
            }
            .error(SourceProblem::from(error))
        })
    };
    if report.instructions.as_ref().is_some_and(Fate::is_inherited)
        && let Some(part) = text(INSTRUCTIONS_FILE)?
    {
        draft.instructions.insert(0, part);
    }
    if report.prompt.as_ref().is_some_and(Fate::is_inherited) {
        draft.prompt = text(PROMPT_FILE)?;
    }

    let manifest = base.manifest();
    let mut inherited_skills = Vec::new();
    for skill in report
        .skills
        .iter()
        .filter(|skill| skill.fate.is_inherited())
    {
        copy_dir(tree, &format!("skills/{}/", skill.name), &mut draft.tree)?;
        draft.skills.push(skill.name.clone());
        if let Some(namespace) = &skill.namespace {
            draft
                .namespaces
                .entry(namespace.clone())
                .or_default()
                .push(skill.name.clone());
        }
        inherited_skills.push(&skill.name);
    }
    for (name, _) in report
        .mcp_servers
        .iter()
        .filter(|(_, fate)| fate.is_inherited())
    {
        let server = manifest
            .mcp_servers
            .get(name)
            .expect("the report lists the base's servers");
        draft.mcp_servers.insert(name.clone(), server.clone());
        copy_dir(tree, &format!("mcp/{name}/"), &mut draft.tree)?;
    }
    for (name, _) in report.env.iter().filter(|(_, fate)| fate.is_inherited()) {
        let declaration = manifest
            .env
            .get(name)
            .expect("the report lists the base's declarations");
        draft.env.insert(name.clone(), declaration.clone());
    }

    inherit_hooks(report, tree, draft)?;
    copy_licenses(base, &report.name, &mut draft.tree)?;

    let inherited_plugins: Vec<&Namespace> = report
        .inherited_hooks()
        .filter_map(|hook| match &hook.run {
            HookRun::Plugin { plugin, .. } => Some(plugin),
            HookRun::File(_) => None,
        })
        .collect();
    let dependencies = manifest.provenance.iter().flat_map(|p| &p.dependencies);
    draft.dependencies.extend(
        dependencies
            .filter(|dependency| match dependency.component {
                Component::Skill => dependency
                    .name
                    .as_ref()
                    .is_some_and(|name| inherited_skills.contains(&name)),
                Component::Hooks => dependency
                    .plugin
                    .as_ref()
                    .is_some_and(|plugin| inherited_plugins.contains(&plugin)),
                Component::Instructions | Component::Prompt => false,
            })
            .cloned(),
    );
    Ok(())
}

/// Puts the hooks the agent inherits from the base, `tree`, before the agent's own, in the base's
/// order, with each directory they run files of; a directory the agent already has must be the
/// same.
fn inherit_hooks(report: &BaseReport, tree: &Tree, draft: &mut Draft) -> Result<(), BuildError> {
    let inherited: Vec<Hook> = report.inherited_hooks().cloned().collect();
    if inherited.is_empty() {
        return Ok(());
    }
    let dirs: BTreeSet<String> = inherited.iter().map(hook_dir).collect();
    let theirs = hook_dir_digests(tree);
    let own = hook_dir_digests(&draft.tree);
    for dir in dirs {
        match own.get(&dir) {
            Some(digest) if theirs.get(&dir) == Some(digest) => {}
            Some(_) => return Err(BuildError::HookDirectoryTwice { path: dir }),
            None => copy_dir(tree, &format!("{dir}/"), &mut draft.tree)?,
        }
    }
    draft.hooks.splice(0..0, inherited);
    Ok(())
}

/// Copies every entry of `from` below `prefix` to the same path in `to`.
fn copy_dir(from: &Tree, prefix: &str, to: &mut Tree) -> Result<(), BuildError> {
    for (path, node) in from
        .iter()
        .filter(|(path, _)| path.as_str().starts_with(prefix))
    {
        insert(to, path.clone(), node)?;
    }
    Ok(())
}

/// Copies the license and notice files of `base`: a top-level file outside the package's
/// components as `<name>.<base name>`, and an entry of `LICENSES/` under its own path. A file of
/// `to` at the target must have the same bytes.
fn copy_licenses(base: &Package, name: &AgentName, to: &mut Tree) -> Result<(), BuildError> {
    for (path, node) in base.tree().iter() {
        let path = path.as_str();
        let target = match node {
            // A package's checks leave license and notice files as the only top-level files
            // besides its components.
            Node::File(_) if !path.contains('/') && is_license_file_name(path) => {
                format!("{path}.{name}")
            }
            _ if path.starts_with(LICENSES_PREFIX) => path.to_owned(),
            _ => continue,
        };
        match (to.get(&target), node) {
            (Some(Node::File(own)), Node::File(file)) if own.contents() == file.contents() => {}
            (Some(_), _) => return Err(BuildError::BaseFileCollision { path: target }),
            (None, _) => {
                let target = PackagePath::try_new(&target)
                    .map_err(|error| PackageError::from(TreeError::from(error)))?;
                insert(to, target, node)?;
            }
        }
    }
    Ok(())
}

/// Inserts `node` at `path` in `tree`.
fn insert(tree: &mut Tree, path: PackagePath, node: &Node) -> Result<(), BuildError> {
    tree.insert_node(path, node)
        .map_err(PackageError::from)
        .map_err(BuildError::from)
}

/// The package of the base `entry` names, from `external`.
pub(crate) fn base_package<'e>(
    entry: &BaseEntry,
    external: &'e ExternalContent,
) -> Result<&'e Package, BuildError> {
    external.base_package().ok_or_else(|| {
        EntryRef::Definition {
            label: "[base]".to_owned(),
            location: entry.location,
        }
        .error(SourceProblem::Missing {
            path: PathBuf::from(entry.source.shown()),
        })
    })
}

/// The provenance of a `git` or `oci` base: its source, the commit `lockfile` pins for a Git
/// project, and the digest of its package; `None` for a `path` base, which is part of the project.
pub(crate) fn base_provenance(
    source: &Source,
    lockfile: Option<&Lockfile>,
    external: &ExternalContent,
) -> Option<BaseProvenance> {
    let (uri, path) = match source {
        Source::Git { url, path, .. } => (format!("git+{}", url.as_written()), path.clone()),
        Source::Oci { reference, .. } => {
            (oci_uri(&reference.registry, &reference.repository), None)
        }
        Source::Local { .. } | Source::Https { .. } => return None,
    };
    Some(BaseProvenance {
        uri,
        digest: external
            .base_digest()
            .expect("the base's package is set with its digest"),
        revision: lockfile
            .and_then(|lockfile| lockfile.base.as_ref())
            .and_then(|locked| locked.revision.clone()),
        path,
    })
}
