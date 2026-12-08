//! Building a package from a project: the local content, the manifest, and the checks on the
//! result.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use pandra_fs::Budget;
use pandra_git::Repositories;
use pandra_mcp::{NativeForm, compile_bundled, compile_native, compile_registry};
use pandra_package::{
    Component, Dependency, EnvDeclaration, EnvVarName, FileMode, HOOKS_DIR, Hook, HookRun, Limits,
    Manifest, Matcher, Materialized, McpServer, Namespace, OciArtifact, Package, PackageError,
    PackagePath, Provenance, SchemaVersion, ServerName, SkillName, Tree, TreeError, skill_name,
};
use pandra_protocol::plugin_header;

use crate::compose::{
    BaseReport, Draft, INSTRUCTIONS_FILE, PROMPT_FILE, apply_base, base_package, base_provenance,
    base_report,
};
use crate::content::{EntryRef, PartSlot, check_skill_key, collect_local};
use crate::definition::{Content, Definition, PluginEntry, Source};
use crate::error::{BuildError, BuildWarning, SourceProblem};
use crate::external::ExternalContent;
use crate::lock_plan::{Pin, pinned_components};
use crate::lockfile::Lockfile;
use crate::names::{InheritedBase, check_names, skill_origins};
use crate::plugin::hooks::{PluginHook, PluginHooks, read_plugin_hooks};
use crate::plugin::{Plugin, PluginError};
use crate::project::Project;
use crate::provenance::source_provenance;
use crate::staleness::{ComponentRef, staleness};
use crate::text::{join_parts, normalize_part};
use crate::{DEFINITION_FILE, LOCKFILE};

/// What a build reads besides the project.
#[derive(Debug)]
pub struct BuildInputs<'a> {
    /// Where the build finds Git repositories, shared with the command's other builds.
    pub repositories: &'a Repositories,
    /// The content of external sources.
    pub external: &'a ExternalContent,
    /// The limits of the content read and of the package built, the consumers' limits.
    pub limits: Limits,
    /// Where the package's source provenance comes from.
    pub source: SourceInput<'a>,
}

/// Where a build takes the package's source provenance from.
#[derive(Debug, Clone, Copy)]
pub enum SourceInput<'a> {
    /// The Git repository the project is in, when there is one.
    Discover,
    /// The caller's value, for a project written out of a commit it fetched itself: `None`
    /// omits the provenance.
    Given(Option<&'a pandra_package::SourceProvenance>),
}

/// A package built from a project.
#[derive(Debug)]
pub struct Built {
    /// The package.
    pub package: Package,
    /// The package as an OCI artifact, whose digest identifies it.
    pub artifact: OciArtifact,
    /// The problems that did not stop the build.
    pub warnings: Vec<BuildWarning>,
    /// What the base contributes, when the definition has one.
    pub base: Option<BaseReport>,
    /// The local files the package was built from: the packaged files, `pandra.toml`,
    /// `pandra.lock` when the project has one, and the files of a local base.
    pub packaged: Vec<PathBuf>,
    /// The entries read from the project's own directory; external content is not counted.
    pub local_entries: usize,
    /// The bytes of those entries.
    pub local_bytes: u64,
}

/// Builds the package of `project`.
///
/// # Errors
///
/// [`BuildError::McpServer`] for a server that does not compile, [`BuildError::McpEntryMissing`]
/// for a registry server whose entry is not given; [`BuildError::LockfileStale`] when
/// `pandra.lock` is missing although required, or does not match; the errors of
/// [`collect_local`] and [`source_provenance`]; [`BuildError::Source`] for external content
/// that is missing from `inputs.external`, not of its component's kind, or not a valid skill or
/// text; [`BuildError::SkillKeyMismatch`] when a skill table's key is not its skill's name;
/// [`BuildError::Package`] when the content breaks the package format; and
/// [`BuildError::TooLarge`] when the package exceeds `inputs.limits`.
///
/// # Panics
///
/// Never in practice: the file names it writes are constants that are valid package paths, and
/// a fresh lockfile has an entry for every external component.
pub fn build(project: &Project, inputs: &BuildInputs<'_>) -> Result<Built, BuildError> {
    let definition = project.definition();
    let stale = staleness(definition, project.lockfile());
    if stale.is_stale() {
        return Err(BuildError::LockfileStale(stale));
    }

    // One budget for everything the package holds: the external content, then the local.
    let mut budget = Budget::new(inputs.limits.max_entries, inputs.limits.max_bytes);
    inputs.external.charge_all(&mut budget)?;
    let before = (budget.remaining_entries(), budget.remaining_bytes());
    let mut content = collect_local(project, inputs.repositories, &mut budget)?;
    let local_entries = before.0 - budget.remaining_entries();
    let local_bytes = before.1 - budget.remaining_bytes();
    let mut warnings = std::mem::take(&mut content.warnings);
    content
        .packaged
        .extend(inputs.external.base_files().iter().cloned());

    let source = match inputs.source {
        SourceInput::Discover => {
            let (source, warning) =
                source_provenance(project.dir(), inputs.repositories, &content.packaged)?;
            warnings.extend(warning);
            source
        }
        SourceInput::Given(source) => source.cloned(),
    };

    let base = match definition.base() {
        Some(entry) => {
            let package = base_package(entry, inputs.external)?;
            Some((entry, package, base_report(definition, entry, package)?))
        }
        None => None,
    };

    let locked = project
        .lockfile()
        .map_or(&[][..], |lockfile| lockfile.plugins.as_slice());
    // The names are checked before anything is put in the package, so a duplicate is refused
    // before a tree insert could collide.
    let inherited = base.as_ref().map(|(entry, _, report)| InheritedBase {
        report,
        location: entry.location,
    });
    check_names(
        definition,
        &skill_origins(definition, locked, &content.plugins, inherited),
        inherited,
    )?;

    let pins = pinned_components(definition, project.lockfile());
    let mut draft = Draft {
        tree: content.tree,
        skills: content.skills,
        env: env_declarations(definition),
        hooks: content.hooks,
        ..Draft::default()
    };
    let dependencies = external_skills(
        definition,
        inputs.external,
        &mut draft.tree,
        &mut draft.skills,
    )?;
    let plugin_dependencies = plugin_skills(
        definition,
        project.lockfile(),
        &content.plugins,
        inputs.external,
        &mut draft,
    )?;
    let (parts, part_dependencies) = external_parts(definition, inputs.external)?;
    draft.dependencies = dependencies
        .into_iter()
        .chain(part_dependencies)
        .map(|(component, source, name)| dependency(&pins, &component, source, name))
        .chain(plugin_dependencies)
        .collect();
    draft.mcp_servers = mcp_servers(project, inputs.external, content.bundles, &mut draft.tree)?;
    let mut external_parts = parts.into_iter();
    draft.instructions = filled(content.instructions, &mut external_parts);
    draft.prompt = filled(content.prompt, &mut external_parts)
        .into_iter()
        .next();
    if let Some((entry, package, report)) = &base {
        apply_base(report, entry, package, &mut draft)?;
        draft.base = base_provenance(&entry.source, project.lockfile(), inputs.external);
    }

    let (manifest, tree) = assembled(definition, source, draft)?;
    let package = Package::assemble(&manifest, tree)?;
    let artifact =
        package.to_oci_checked(|archive| check_size(&package, archive, inputs.limits))?;
    let mut packaged = content.packaged;
    packaged.push(project.dir().join(DEFINITION_FILE));
    packaged.extend(project.lockfile().map(|_| project.dir().join(LOCKFILE)));
    Ok(Built {
        package,
        artifact,
        warnings,
        base: base.map(|(_, _, report)| report),
        packaged,
        local_entries,
        local_bytes,
    })
}

/// The compiled MCP servers of the definition, by name: package and remote forms as written,
/// MCP Registry references from their pinned entry in `external`, whose canonical bytes also go to
/// `mcp/<name>/server.json` (section 4.2), and bundled servers from their directories in
/// `bundles`, which go to `mcp/<name>/` with their `manifest.json` (section 4.5).
fn mcp_servers(
    project: &Project,
    external: &ExternalContent,
    mut bundles: BTreeMap<ServerName, Tree>,
    tree: &mut Tree,
) -> Result<BTreeMap<ServerName, McpServer>, BuildError> {
    let mut servers = BTreeMap::new();
    for entry in project.definition().mcp_servers() {
        let server = &entry.server;
        let compile_error = |error| BuildError::McpServer {
            name: server.name.clone(),
            error,
        };
        let compiled = match &server.form {
            NativeForm::Registry { registry_url, .. } => {
                let missing = || BuildError::McpEntryMissing {
                    name: server.name.clone(),
                };
                let locked = project
                    .lockfile()
                    .and_then(|lockfile| {
                        lockfile
                            .mcp_servers
                            .iter()
                            .find(|locked| locked.name == server.name)
                    })
                    .ok_or_else(missing)?;
                let component = ComponentRef::McpServer {
                    name: server.name.clone(),
                };
                let Some(Materialized::File(bytes)) = external.get(&component) else {
                    return Err(missing());
                };
                let entry_server: serde_json::Value =
                    serde_json::from_slice(bytes).map_err(|_| missing())?;
                // The locked method, unless the definition names one of its own.
                let mut pinned = server.clone();
                if let NativeForm::Registry { method, .. } = &mut pinned.form
                    && method.is_none()
                {
                    *method = Some(locked.method.as_str().to_owned());
                }
                let compiled = compile_registry(
                    &pinned,
                    &entry_server,
                    registry_url,
                    &locked.version,
                    &locked.digest,
                )
                .map_err(compile_error)?;
                let path = PackagePath::try_new(&format!("mcp/{}/server.json", server.name))
                    .expect("a server name is a package path segment");
                tree.insert_file(path, bytes.clone(), FileMode::Regular)
                    .map_err(PackageError::from)?;
                compiled
            }
            NativeForm::Bundled { .. } => {
                let files = bundles
                    .remove(&server.name)
                    .expect("collect_local reads the directory of every bundled server");
                let (compiled, files) = compile_bundled(server, files).map_err(compile_error)?;
                for (path, node) in files.iter() {
                    let path = PackagePath::try_new(&format!("mcp/{}/{path}", server.name))
                        .map_err(|error| PackageError::from(TreeError::from(error)))?;
                    tree.insert_node(path, node).map_err(PackageError::from)?;
                }
                compiled
            }
            NativeForm::Package { .. } | NativeForm::Remote { .. } => {
                compile_native(server).map_err(compile_error)?
            }
        };
        servers.insert(server.name.clone(), compiled);
    }
    Ok(servers)
}

/// The texts of `slots`, with each external slot taking the next of `external`.
fn filled(
    slots: impl IntoIterator<Item = PartSlot>,
    external: &mut impl Iterator<Item = String>,
) -> Vec<String> {
    slots
        .into_iter()
        .map(|slot| match slot {
            PartSlot::Ready(text) => text,
            PartSlot::External => external
                .next()
                .expect("every external slot has its part, read in definition order"),
        })
        .collect()
}

/// An external component with its declared source and, for a skill, its name.
type ExternalComponent<'d> = (ComponentRef, &'d Source, Option<SkillName>);

/// Puts the external skills under `skills/<name>/` in `tree`, adding their names to `skills`,
/// which holds the local skills' names in definition order.
fn external_skills<'d>(
    definition: &'d Definition,
    external: &ExternalContent,
    tree: &mut Tree,
    skills: &mut Vec<SkillName>,
) -> Result<Vec<ExternalComponent<'d>>, BuildError> {
    let mut found = Vec::new();
    for skill in definition.skills() {
        if !skill.source.is_external() {
            continue;
        }
        let component = ComponentRef::Skill {
            name: skill.name.clone(),
        };
        let entry = EntryRef::skill(&skill.name, skill.location);
        let written = skill.source.shown();
        let not_skill = || {
            entry.error(SourceProblem::NotSkillDirectory {
                path: PathBuf::from(&written),
            })
        };
        let Some(Materialized::Dir(content)) = external.get(&component) else {
            return Err(not_skill());
        };
        let skill_md = content.file("SKILL.md").ok_or_else(not_skill)?;
        let name = skill_name(skill_md.contents())
            .map_err(|error| entry.error(SourceProblem::Skill(error)))?;
        check_skill_key(&skill.name, &name, skill.location)?;
        insert_dir(&entry, &format!("skills/{name}"), content, tree)?;
        skills.push(name.clone());
        found.push((component, &skill.source, Some(name)));
    }
    Ok(found)
}

/// Puts the files of a directory, its root the root of `content`, under `prefix`, such as
/// `skills/<name>`, in `tree`; `entry` names the table in errors.
fn insert_dir(
    entry: &EntryRef,
    prefix: &str,
    content: &Tree,
    tree: &mut Tree,
) -> Result<(), BuildError> {
    for (path, node) in content.iter() {
        let joined = format!("{prefix}/{path}");
        let path = PackagePath::try_new(&joined).map_err(|error| {
            entry.error(SourceProblem::InvalidPath {
                path: PathBuf::from(&joined),
                problem: error.problem,
            })
        })?;
        tree.insert_node(path, node).map_err(PackageError::from)?;
    }
    Ok(())
}

/// Fails when `entry`'s `skills` or `exclude-skills` names a skill that is not among
/// `available`.
///
/// # Errors
///
/// [`BuildError::ExcludedMissing`] naming the first such skill.
pub fn check_exclusions(entry: &PluginEntry, available: &[&SkillName]) -> Result<(), BuildError> {
    let Some((key, listed)) = entry.listed() else {
        return Ok(());
    };
    let has: BTreeSet<&SkillName> = available.iter().copied().collect();
    match listed.names.iter().find(|name| !has.contains(name)) {
        None => Ok(()),
        Some(name) => Err(BuildError::ExcludedMissing {
            table: plugin_header(entry.name.as_str()),
            key,
            name: name.to_string(),
            location: listed.location,
            available: available.iter().map(ToString::to_string).collect(),
        }),
    }
}

/// What an agent takes from one plugin: its skills, each a name and its files, and, when it takes
/// the plugin's hooks, the plugin's whole tree with those hooks.
struct Taken<'a> {
    skills: Vec<(&'a SkillName, &'a Tree)>,
    hooks: Option<(&'a Tree, Cow<'a, PluginHooks>)>,
}

/// What `entry` takes from its plugin: an external one's from `external`, which already applied
/// the exclusions and read and checked the hooks, a local one's from `local`.
fn taken<'a>(
    entry: &PluginEntry,
    local: &'a [Plugin],
    external: &'a ExternalContent,
) -> Result<Taken<'a>, BuildError> {
    let invalid = |source| BuildError::Plugin {
        table: entry.name.clone(),
        location: entry.location,
        source,
    };
    if entry.source.is_external() {
        let (_, held, whole) = external
            .plugin(&entry.name)
            .ok_or_else(|| invalid(PluginError::NotAPlugin))?;
        return Ok(Taken {
            skills: held.iter().map(|(name, tree)| (name, tree)).collect(),
            hooks: whole
                .as_ref()
                .map(|(tree, hooks)| (tree, Cow::Borrowed(hooks))),
        });
    }
    let plugin = local
        .iter()
        .find(|plugin| plugin.name == entry.name)
        .expect("the local content holds every local plugin");
    let names: Vec<&SkillName> = plugin.skills.iter().map(|skill| &skill.name).collect();
    check_exclusions(entry, &names)?;
    let filter = entry.skill_filter();
    let skills = plugin
        .skills
        .iter()
        .filter(|skill| filter.takes(&skill.name))
        .map(|skill| (&skill.name, &skill.tree))
        .collect();
    let hooks = match plugin.whole.as_ref().filter(|_| entry.takes_hooks()) {
        Some(tree) => {
            let hooks = read_plugin_hooks(tree, plugin).map_err(invalid)?;
            hooks.check().map_err(invalid)?;
            Some((tree, Cow::Owned(hooks)))
        }
        None => None,
    };
    Ok(Taken { skills, hooks })
}

/// Puts the plugins' skills, less the excluded ones, under `skills/<name>/` in the draft, with
/// their names and namespaces, and the whole directory of each plugin whose hooks the agent takes
/// under `hooks/plugins/<name>/`, with those hooks after the agent's own; returns the external
/// plugins' dependencies.
fn plugin_skills(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    local: &[Plugin],
    external: &ExternalContent,
    draft: &mut Draft,
) -> Result<Vec<Dependency>, BuildError> {
    let mut dependencies = Vec::new();
    for entry in definition.plugins() {
        let Taken { skills, hooks } = taken(entry, local, external)?;
        let label = EntryRef::Definition {
            label: plugin_header(entry.name.as_str()),
            location: entry.location,
        };
        let revision = entry.source.is_external().then(|| {
            lockfile
                .and_then(|lockfile| {
                    lockfile
                        .plugins
                        .iter()
                        .find(|locked| locked.name == entry.name)
                })
                .expect("a fresh lockfile pins every external plugin")
                .revision
                .clone()
        });
        let dependency = |component, name, plugin, digest| {
            let (uri, path) = dependency_uri(&entry.source);
            Dependency {
                component,
                name,
                index: None,
                plugin,
                uri,
                revision: revision.clone().flatten(),
                path,
                digest,
            }
        };
        let mut names = Vec::new();
        for (name, content) in skills {
            insert_dir(&label, &format!("skills/{name}"), content, &mut draft.tree)?;
            draft.skills.push(name.clone());
            names.push(name.clone());
            if revision.is_some() {
                let digest = content.digest();
                dependencies.push(dependency(
                    Component::Skill,
                    Some(name.clone()),
                    None,
                    digest,
                ));
            }
        }
        if !names.is_empty() {
            draft.namespaces.insert(entry.name.clone(), names);
        }
        // A plugin whose hooks are all not taken brings no directory.
        if let Some((whole, hooks)) = hooks.filter(|(_, hooks)| !hooks.taken.is_empty()) {
            let prefix = format!("{HOOKS_DIR}/plugins/{}", entry.name);
            insert_dir(&label, &prefix, whole, &mut draft.tree)?;
            draft.hooks.extend(
                hooks
                    .taken
                    .iter()
                    .map(|hook| plugin_hook(&entry.name, hook)),
            );
            if revision.is_some() {
                let plugin = Some(entry.name.clone());
                dependencies.push(dependency(Component::Hooks, None, plugin, whole.digest()));
            }
        }
    }
    Ok(dependencies)
}

/// The package's hook for `hook` of the plugin `plugin`: run with `/bin/sh -c` in the plugin's
/// directory, without the matcher of an event that takes none, as Claude Code ignores it.
fn plugin_hook(plugin: &Namespace, hook: &PluginHook) -> Hook {
    // `PluginHooks::check` accepted every matcher.
    let matcher = Matcher::parse(&hook.matcher).ok().flatten();
    Hook {
        event: hook.event,
        matcher: matcher.filter(|_| hook.event.takes_matcher()),
        run: HookRun::Plugin {
            plugin: plugin.clone(),
            command: hook.command.clone(),
        },
        timeout: hook.timeout,
    }
}

/// The normalized texts of the external instructions and prompt, in definition order,
/// with their components.
fn external_parts<'d>(
    definition: &'d Definition,
    external: &ExternalContent,
) -> Result<(Vec<String>, Vec<ExternalComponent<'d>>), BuildError> {
    let mut wanted = Vec::new();
    for (index, part) in definition.instructions().iter().enumerate() {
        if let Content::Source(source) = &part.content
            && source.is_external()
        {
            let component = ComponentRef::Instructions {
                index: u32::try_from(index).unwrap_or(u32::MAX),
            };
            let entry = EntryRef::numbered("[[instructions]]", index, part.location);
            wanted.push((component, source, entry));
        }
    }
    if let Some(prompt) = definition.prompt()
        && let Content::Source(source) = &prompt.content
        && source.is_external()
    {
        let entry = EntryRef::Definition {
            label: "[prompt]".to_owned(),
            location: prompt.location,
        };
        wanted.push((ComponentRef::Prompt, source, entry));
    }
    let mut parts = Vec::new();
    let mut found = Vec::new();
    for (component, source, entry) in wanted {
        let path = || PathBuf::from(source.shown());
        let bytes = match external.get(&component) {
            Some(Materialized::File(bytes)) => bytes,
            Some(Materialized::Dir(_)) => {
                return Err(entry.error(SourceProblem::Directory { path: path() }));
            }
            None => return Err(entry.error(SourceProblem::Missing { path: path() })),
        };
        let part = normalize_part(bytes).map_err(|error| entry.error(error.into()))?;
        parts.push(part);
        found.push((component, source, None));
    }
    Ok((parts, found))
}

/// The provenance dependency of an external component, from its pin: the declared URL (`git+`
/// before a Git URL), the commit, the declared path, and the digest.
fn dependency(
    pins: &[(ComponentRef, &Source, Option<Pin>)],
    component: &ComponentRef,
    source: &Source,
    name: Option<SkillName>,
) -> Dependency {
    let (kind, index) = match component {
        // `plugin_skills` writes a plugin's dependencies itself; each is a skill.
        ComponentRef::Skill { .. }
        | ComponentRef::McpServer { .. }
        | ComponentRef::Plugin { .. } => (Component::Skill, None),
        ComponentRef::Base => unreachable!("the base is pinned by its own entry"),
        ComponentRef::Hook { .. } => unreachable!("a hook has no source"),
        ComponentRef::Instructions { index } => (Component::Instructions, Some(*index)),
        ComponentRef::Prompt => (Component::Prompt, None),
    };
    let pin = pins
        .iter()
        .find(|(known, _, _)| known == component)
        .and_then(|(_, _, pin)| pin.as_ref())
        .expect("a fresh lockfile pins every external component");
    let (uri, path) = dependency_uri(source);
    Dependency {
        component: kind,
        name,
        index,
        plugin: None,
        uri,
        revision: pin.revision.as_ref().map(ToString::to_string),
        path,
        digest: pin.digest,
    }
}

/// The `uri` and `path` of a dependency on `source`: the declared URL (`git+` before a Git URL)
/// and the declared path.
fn dependency_uri(source: &Source) -> (String, Option<String>) {
    match source {
        Source::Git { url, path, .. } => (format!("git+{}", url.as_written()), path.clone()),
        Source::Https { url, path, .. } => (url.clone(), path.clone()),
        Source::Local { path } => (path.clone(), None),
        Source::Oci { .. } => {
            unreachable!("an oci source belongs to the base, which records its own provenance")
        }
    }
}

/// The environment variable declarations of `definition`.
fn env_declarations(definition: &Definition) -> BTreeMap<EnvVarName, EnvDeclaration> {
    definition
        .env()
        .iter()
        .map(|(name, entry)| {
            let declaration = EnvDeclaration {
                description: entry.description.clone(),
                is_required: entry.required,
                is_secret: entry.secret,
            };
            (name.clone(), declaration)
        })
        .collect()
}

/// The manifest and the files of the package `draft` holds: its names and dependencies sorted,
/// and the instructions and the prompt written to their files.
fn assembled(
    definition: &Definition,
    source: Option<pandra_package::SourceProvenance>,
    mut draft: Draft,
) -> Result<(Manifest, Tree), BuildError> {
    draft.skills.sort();
    for names in draft.namespaces.values_mut() {
        // The package format lists a namespace's skills in order.
        names.sort();
    }
    draft.dependencies.sort_by(|a, b| {
        (a.component, &a.name, &a.plugin, a.index).cmp(&(b.component, &b.name, &b.plugin, b.index))
    });
    for (file, parts) in [
        (INSTRUCTIONS_FILE, draft.instructions.as_slice()),
        (PROMPT_FILE, draft.prompt.as_slice()),
    ] {
        if !parts.is_empty() {
            let path = PackagePath::try_new(file).expect("a component file is a package path");
            let bytes = join_parts(parts).into_bytes();
            draft
                .tree
                .insert_file(path, bytes, FileMode::Regular)
                .map_err(PackageError::from)?;
        }
    }
    let provenance = (source.is_some() || draft.base.is_some() || !draft.dependencies.is_empty())
        .then_some(Provenance {
            source,
            base: draft.base,
            dependencies: draft.dependencies,
        });
    let manifest = Manifest {
        schema: SchemaVersion::V0_1_0,
        name: definition.name().clone(),
        version: definition.version().map(str::to_owned),
        description: definition.description().map(str::to_owned),
        homepage: definition.homepage().map(str::to_owned),
        repository: definition.repository().map(str::to_owned),
        license: definition.license().map(str::to_owned),
        authors: definition.authors().to_vec(),
        skills: draft.skills,
        namespaces: draft.namespaces,
        mcp_servers: draft.mcp_servers,
        env: draft.env,
        hooks: draft.hooks,
        provenance,
        extensions: BTreeMap::new(),
    };
    Ok((manifest, draft.tree))
}

/// Checks the package, whose archive is `archive`, against the limits its consumers read with.
fn check_size(package: &Package, archive: &[u8], limits: Limits) -> Result<(), BuildError> {
    let bytes = u64::try_from(archive.len()).unwrap_or(u64::MAX);
    let entries = package.tree().iter().count();
    if bytes > limits.max_bytes || entries > limits.max_entries {
        return Err(BuildError::TooLarge {
            bytes,
            entries,
            limits,
        });
    }
    Ok(())
}
