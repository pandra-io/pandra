//! Planning `pandra.lock`: which components keep their pins, which are resolved, and which
//! entries go, and the lockfile that applies the pins. Both are pure functions; `pandra-ops`
//! fetches what the plan resolves.

use std::fmt::Write as _;
use std::path::{Component, Path};

use pandra_git::CommitId;
use pandra_mcp::NativeForm;
use pandra_package::{Digest, MethodId};
use pandra_protocol::ComponentKind;

use crate::add_input::{AddInput, RefHint, parse_remote_input};
use crate::definition::{Content, Definition, HookEntry, Source};
use crate::discovery::SelectError;
use crate::location::Location;
use crate::lockfile::{LockedInstructions, LockedMcpServer, LockedPrompt, LockedSkill, Lockfile};
use crate::staleness::{
    ComponentRef, changed, method_matches, normalized_https, ref_entry, registry_change,
    same_component,
};

/// What `pandra remove`, `pandra lock --upgrade NAME`, and the like name a component by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComponentSelector {
    /// A skill by its name, the key of its table, or by its source.
    Skill(String),
    /// Instructions by their source or path.
    Instructions(String),
    /// The prompt.
    Prompt,
    /// An MCP server by its table name.
    McpServer(String),
    /// A plugin, by its name.
    Plugin(String),
    /// The base.
    Base,
    /// The hooks that run a file, by its path from the project's directory.
    Hook(String),
}

/// How `pandra lock` treats the existing pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockMode {
    /// Keep every pin that still matches; resolve only new and changed sources.
    Sync,
    /// Resolve every Git source and every HTTPS source without `sha256` again, or with a
    /// selector only the components it names, besides what [`LockMode::Sync`] resolves.
    Upgrade(Option<ComponentSelector>),
}

/// What locking does to each external component of the definition and each entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockPlan {
    /// The components whose pins stay.
    pub keep: Vec<ComponentRef>,
    /// The components to resolve.
    pub resolve: Vec<ToResolve>,
    /// The entries no component matches any more, which the lockfile drops.
    pub dropped: Vec<ComponentRef>,
    /// The kept components whose entry spells the source differently, which the lockfile
    /// rewrites as the definition spells it.
    pub respelled: Vec<ComponentRef>,
}

/// A component to resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToResolve {
    /// The component.
    pub component: ComponentRef,
    /// Where it comes from.
    pub source: ResolveSource,
    /// The pin its entry had, when it had one.
    pub previous: Option<Pin>,
    /// Where the component's table starts in `pandra.toml`, for errors about what resolving
    /// finds.
    pub location: Location,
}

/// Where a component to resolve comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveSource {
    /// A Git or HTTPS source, as the definition writes it.
    External(Source),
    /// An MCP Registry entry.
    Registry {
        /// The server's name in the registry.
        name: String,
        /// The registry's base URL, normalized.
        registry_url: String,
        /// The version to pin, or `None` for the newest.
        version: Option<String>,
        /// The definition's method selector.
        method: Option<String>,
    },
}

/// What resolving a source pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The commit of a Git source.
    pub revision: Option<CommitId>,
    /// The digest of the materialized content.
    pub digest: Digest,
    /// The version and method a registry entry was pinned with.
    pub registry: Option<RegistryPin>,
}

/// What a registry entry's pin holds besides its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryPin {
    /// The resolved version.
    pub version: String,
    /// The full id of the selected method.
    pub method: MethodId,
}

/// Plans locking `definition` against `lockfile` (none is the same as an empty one).
///
/// Skills match their entries by name, instructions by position and source, with an entry of
/// another position kept and renumbered when only the position changed, and the prompt
/// by source; all after normalization, as staleness compares them.
///
/// # Errors
///
/// Only [`LockMode::Upgrade`] with a selector fails: the [`SelectError`] of
/// [`select_components`], with nothing planned.
pub fn plan_lock(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    mode: &LockMode,
) -> Result<LockPlan, SelectError> {
    let selected = match mode {
        LockMode::Upgrade(Some(selector)) => Some(select_components(definition, selector)?),
        LockMode::Sync | LockMode::Upgrade(None) => None,
    };
    let (matched, unused) = match_entries(definition, lockfile);
    let mut plan = LockPlan {
        keep: Vec::new(),
        resolve: Vec::new(),
        dropped: unused,
        respelled: Vec::new(),
    };
    for found in matched {
        let upgrade = match (mode, &selected) {
            (LockMode::Upgrade(None), _) => re_resolved_by_upgrade(found.source),
            (_, Some(selected)) => selected.contains(&found.component),
            (LockMode::Sync | LockMode::Upgrade(Some(_)), None) => false,
        };
        match &found.entry {
            Some(entry) if !found.changed && !upgrade => {
                if entry.source != found.source {
                    plan.respelled.push(found.component.clone());
                }
                plan.keep.push(found.component);
            }
            entry => plan.resolve.push(ToResolve {
                component: found.component,
                source: ResolveSource::External(found.source.clone()),
                previous: entry.as_ref().map(Entry::pin),
                location: found.location,
            }),
        }
    }
    plan_registry_servers(definition, lockfile, mode, selected.as_deref(), &mut plan);
    Ok(plan)
}

/// Plans the registry MCP servers: an entry is kept when its registry, its version (when the
/// definition gives one), its registry URL, and its method match and no upgrade selects it;
/// otherwise the server is resolved, with the locked method carried in `previous` only while the
/// registry, the URL, and the selector are unchanged. Entries of no registry server are dropped.
fn plan_registry_servers(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    mode: &LockMode,
    selected: Option<&[ComponentRef]>,
    plan: &mut LockPlan,
) {
    let locked_servers = lockfile.map_or(&[][..], |l| l.mcp_servers.as_slice());
    let mut declared = Vec::new();
    for entry in definition.mcp_servers() {
        let NativeForm::Registry {
            name,
            version,
            registry_url,
            method,
            ..
        } = &entry.server.form
        else {
            continue;
        };
        declared.push(&entry.server.name);
        let component = ComponentRef::McpServer {
            name: entry.server.name.clone(),
        };
        let upgrade = match (mode, selected) {
            (LockMode::Upgrade(None), _) => true,
            (_, Some(selected)) => selected.contains(&component),
            (LockMode::Sync | LockMode::Upgrade(Some(_)), None) => false,
        };
        let locked = locked_servers
            .iter()
            .find(|locked| locked.name == entry.server.name);
        let same_source = locked
            .filter(|locked| locked.registry == *name && locked.registry_url == *registry_url);
        let same_method =
            same_source.filter(|locked| method_matches(method.as_deref(), &locked.method));
        let fresh =
            locked.is_some_and(|locked| registry_change(&entry.server.form, locked).is_none());
        if fresh && !upgrade {
            plan.keep.push(component);
            continue;
        }
        let previous = locked.map(|locked| Pin {
            revision: None,
            digest: locked.digest,
            registry: same_method.map(|locked| RegistryPin {
                version: locked.version.clone(),
                method: locked.method.clone(),
            }),
        });
        // Bringing the lockfile up to date never moves a version the definition leaves open;
        // only an upgrade looks for the newest.
        let kept_version = if upgrade {
            None
        } else {
            same_source.map(|locked| locked.version.clone())
        };
        plan.resolve.push(ToResolve {
            component,
            source: ResolveSource::Registry {
                name: name.clone(),
                registry_url: registry_url.clone(),
                version: version.clone().or(kept_version),
                method: method.clone(),
            },
            previous,
            location: entry.location,
        });
    }
    plan.dropped.extend(
        locked_servers
            .iter()
            .filter(|locked| !declared.contains(&&locked.name))
            .map(|locked| ComponentRef::McpServer {
                name: locked.name.clone(),
            }),
    );
}

/// Writes the lockfile that `plan` and the resolved `pins` give: an entry for each external
/// component of `definition`, in its spelling, with its resolved pin or the pin it keeps;
/// instruction entries carry their position in the definition.
pub fn apply_lock(
    definition: &Definition,
    lockfile: Option<&Lockfile>,
    plan: &LockPlan,
    pins: &[(ComponentRef, Pin)],
) -> Lockfile {
    let (matched, _) = match_entries(definition, lockfile);
    let mut written = Lockfile::default();
    for entry in definition.mcp_servers() {
        let NativeForm::Registry {
            name, registry_url, ..
        } = &entry.server.form
        else {
            continue;
        };
        let component = ComponentRef::McpServer {
            name: entry.server.name.clone(),
        };
        let resolved = pins
            .iter()
            .find(|(known, _)| *known == component)
            .and_then(|(_, pin)| Some((pin.digest, pin.registry.clone()?)));
        if let Some((digest, registry)) = resolved {
            written.mcp_servers.push(LockedMcpServer {
                name: entry.server.name.clone(),
                registry: name.clone(),
                version: registry.version,
                registry_url: registry_url.clone(),
                digest,
                method: registry.method,
                location: Location::START,
            });
        } else if plan.keep.contains(&component)
            && let Some(locked) = lockfile.and_then(|l| {
                l.mcp_servers
                    .iter()
                    .find(|locked| locked.name == entry.server.name)
            })
        {
            written.mcp_servers.push(locked.clone());
        }
    }
    for found in matched {
        let resolved = pins
            .iter()
            .find(|(component, _)| *component == found.component)
            .map(|(_, pin)| pin.clone());
        let kept = || {
            plan.keep
                .contains(&found.component)
                .then(|| found.entry.as_ref().map(Entry::pin))
                .flatten()
        };
        let Some(pin) = resolved.or_else(kept) else {
            continue;
        };
        let source = found.source.clone();
        let revision = pin.revision.map(|commit| commit.to_string());
        match found.component {
            ComponentRef::Skill { name } => written.skills.push(LockedSkill {
                name,
                source,
                revision,
                digest: pin.digest,
                location: Location::START,
            }),
            ComponentRef::Instructions { index } => written.instructions.push(LockedInstructions {
                index,
                source,
                revision,
                digest: pin.digest,
                location: Location::START,
            }),
            ComponentRef::Prompt => {
                written.prompt = Some(LockedPrompt {
                    source,
                    revision,
                    digest: pin.digest,
                    location: Location::START,
                });
            }
            // Plugins are written by `apply_plugins`, and the base by its own lock.
            ComponentRef::McpServer { .. }
            | ComponentRef::Plugin { .. }
            | ComponentRef::Base
            | ComponentRef::Hook { .. } => {}
        }
    }
    written
}

/// Each external component of the definition, in the order skills, instructions, the initial
/// prompt, with its declared source and the pin its lockfile entry holds, if any.
pub fn pinned_components<'d>(
    definition: &'d Definition,
    lockfile: Option<&Lockfile>,
) -> Vec<(ComponentRef, &'d Source, Option<Pin>)> {
    match_entries(definition, lockfile)
        .0
        .into_iter()
        .map(|found| {
            (
                found.component,
                found.source,
                found.entry.as_ref().map(Entry::pin),
            )
        })
        .collect()
}

/// Selects the components `selector` names: a skill by its name, the key of its table, or by its
/// source as `pandra add` takes it, a plugin by its key whether or not the selector is the plugin
/// one, instructions by their source or path, and the prompt.
///
/// # Errors
///
/// [`SelectError::NotFound`] when nothing matches and [`SelectError::Ambiguous`] when several
/// components do, a skill and a plugin of the same key included, each listing the components:
/// every component for a skill, those of the kind for the others; [`SelectError::NoBase`] and [`SelectError::NoPrompt`] when the
/// definition has none.
pub fn select_components(
    definition: &Definition,
    selector: &ComponentSelector,
) -> Result<Vec<ComponentRef>, SelectError> {
    let listed = list_components(definition);
    let (text, matches): (&str, Vec<&Listed<'_>>) = match selector {
        ComponentSelector::Skill(text) => {
            let skills = listed.iter().filter(|l| l.kind == ComponentKind::Skill);
            let by_name: Vec<_> = skills
                .clone()
                .filter(|l| {
                    matches!(&l.component, ComponentRef::Skill { name } if name.as_str() == text)
                })
                .collect();
            // A plugin's key selects it as a skill's key does, as `npm uninstall` finds a package
            // in any of its dependency tables; a skill of the same key makes the name ambiguous.
            // Keys come before sources, so a skill added from a path of that name does not.
            if let Some(plugin) = definition
                .plugins()
                .iter()
                .find(|p| p.name.as_str() == text)
            {
                if by_name.is_empty() {
                    return Ok(vec![ComponentRef::Plugin {
                        name: plugin.name.clone(),
                    }]);
                }
                return Err(SelectError::Ambiguous {
                    selector: text.clone(),
                    candidates: by_name
                        .iter()
                        .map(|l| l.label.clone())
                        .chain([format!("plugin {}", plugin.name)])
                        .collect(),
                });
            }
            let matches: Vec<_> = if by_name.is_empty() {
                skills
                    .filter(|l| {
                        l.source
                            .is_some_and(|s| source_matches(s, text, ComponentKind::Skill))
                    })
                    .collect()
            } else {
                by_name
            };
            (text, matches)
        }
        ComponentSelector::Instructions(text) => (text, matching_instructions(&listed, text)?),
        ComponentSelector::Prompt => {
            return match definition.prompt() {
                Some(_) => Ok(vec![ComponentRef::Prompt]),
                None => Err(SelectError::NoPrompt),
            };
        }
        ComponentSelector::McpServer(text) => {
            let names: Vec<String> = definition
                .mcp_servers()
                .iter()
                .map(|entry| entry.server.name.to_string())
                .collect();
            if !names.contains(text) {
                return Err(SelectError::NotFound {
                    selector: text.clone(),
                    available: names,
                });
            }
            let matches = listed
                .iter()
                .filter(|l| {
                    matches!(&l.component, ComponentRef::McpServer { name } if name.as_str() == text)
                })
                .collect();
            (text, matches)
        }
        // A local plugin is selected too, so that `pandra remove --plugin` removes it; lock
        // planning reads only the external ones.
        ComponentSelector::Plugin(text) => return select_plugin(definition, text),
        // A local base is selected too, so that `pandra remove --base` removes it; lock planning
        // reads only an external one.
        ComponentSelector::Base => {
            return match definition.base() {
                Some(_) => Ok(vec![ComponentRef::Base]),
                None => Err(SelectError::NoBase),
            };
        }
        ComponentSelector::Hook(path) => return select_hooks(definition, path),
    };
    match matches.as_slice() {
        // Only a skill gets here, and every component is listed, plugins too, so a component
        // named without its flag shows it.
        [] => Err(not_found(definition, text)),
        [one] => Ok(vec![one.component.clone()]),
        _ => Err(SelectError::Ambiguous {
            selector: text.to_owned(),
            candidates: matches.iter().map(|l| l.label.clone()).collect(),
        }),
    }
}

/// The instructions `text` names by their source or path.
///
/// # Errors
///
/// [`SelectError::NotFound`] listing the instructions when none matches: `--instructions`
/// selects only instructions, so only they are listed.
fn matching_instructions<'l, 'd>(
    listed: &'l [Listed<'d>],
    text: &str,
) -> Result<Vec<&'l Listed<'d>>, SelectError> {
    let instructions = listed
        .iter()
        .filter(|l| l.kind == ComponentKind::Instructions);
    let matches: Vec<_> = instructions
        .clone()
        .filter(|l| {
            l.source.is_some_and(|s| {
                source_path(s) == Some(text) || source_matches(s, text, ComponentKind::Instructions)
            })
        })
        .collect();
    if matches.is_empty() {
        return Err(SelectError::NotFound {
            selector: text.to_owned(),
            available: instructions.map(|l| l.label.clone()).collect(),
        });
    }
    Ok(matches)
}

/// Every component of the definition as selectors' errors list it, in the order skills,
/// instructions, the prompt, plugins.
pub fn component_labels(definition: &Definition) -> Vec<(ComponentRef, String)> {
    let mut labels: Vec<(ComponentRef, String)> = list_components(definition)
        .into_iter()
        .map(|listed| (listed.component, listed.label))
        .collect();
    // Selectors find a plugin by `--plugin`; the picker lists it after the other components.
    labels.extend(definition.plugins().iter().map(|plugin| {
        let component = ComponentRef::Plugin {
            name: plugin.name.clone(),
        };
        (component, format!("plugin {}", plugin.name))
    }));
    // The base is selected with `--base`, whether it is local or external.
    labels.extend(
        definition
            .base()
            .map(|base| (ComponentRef::Base, format!("base {}", base.source.shown()))),
    );
    labels.extend(
        hook_labels(definition)
            .into_iter()
            .map(|(component, _, label)| (component, label)),
    );
    labels
}

/// The plugin whose key is `text`, or the keys there are.
fn select_plugin(definition: &Definition, text: &str) -> Result<Vec<ComponentRef>, SelectError> {
    let plugins = definition.plugins();
    if let Some(plugin) = plugins.iter().find(|plugin| plugin.name.as_str() == text) {
        return Ok(vec![ComponentRef::Plugin {
            name: plugin.name.clone(),
        }]);
    }
    let mut available: Vec<String> = plugins
        .iter()
        .map(|plugin| plugin.name.to_string())
        .collect();
    available.sort();
    Err(SelectError::NotFound {
        selector: text.to_owned(),
        available,
    })
}

/// Every `[[hooks]]` entry that runs `path`; `--hook` selects only hooks, so only they are listed
/// when none runs it.
fn select_hooks(definition: &Definition, path: &str) -> Result<Vec<ComponentRef>, SelectError> {
    let hooks = hook_labels(definition);
    let selected: Vec<ComponentRef> = hooks
        .iter()
        .filter(|(_, entry, _)| entry.command == path)
        .map(|(component, _, _)| component.clone())
        .collect();
    if selected.is_empty() {
        return Err(SelectError::NotFound {
            selector: path.to_owned(),
            available: hooks.into_iter().map(|(_, _, label)| label).collect(),
        });
    }
    Ok(selected)
}

/// Each `[[hooks]]` entry with its component and its label, `hook <event> <matcher> <command>`.
fn hook_labels(definition: &Definition) -> Vec<(ComponentRef, &HookEntry, String)> {
    (0..)
        .zip(definition.hooks())
        .map(|(index, entry)| {
            let matcher = entry
                .matcher
                .as_ref()
                .map_or_else(String::new, |matcher| format!(" {}", matcher.as_str()));
            let label = format!("hook {}{matcher} {}", entry.event.as_str(), entry.command);
            (ComponentRef::Hook { index }, entry, label)
        })
        .collect()
}

/// A component as selectors find it and errors list it.
struct Listed<'d> {
    kind: ComponentKind,
    component: ComponentRef,
    source: Option<&'d Source>,
    label: String,
}

/// The error for `selector`, which names no component, with every component listed.
fn not_found(definition: &Definition, selector: &str) -> SelectError {
    SelectError::NotFound {
        selector: selector.to_owned(),
        available: component_labels(definition)
            .into_iter()
            .map(|(_, label)| label)
            .collect(),
    }
}

/// Every component of the definition but its plugins, in the order skills, instructions, the
/// prompt.
fn list_components(definition: &Definition) -> Vec<Listed<'_>> {
    let mut listed = Vec::new();
    for skill in definition.skills() {
        listed.push(Listed {
            kind: ComponentKind::Skill,
            component: ComponentRef::Skill {
                name: skill.name.clone(),
            },
            source: Some(&skill.source),
            label: format!("{}: {}", skill.name, describe(&skill.source)),
        });
    }
    for (position, entry) in definition.instructions().iter().enumerate() {
        let source = content_source(&entry.content);
        listed.push(Listed {
            kind: ComponentKind::Instructions,
            component: ComponentRef::Instructions {
                index: u32::try_from(position).unwrap_or(u32::MAX),
            },
            source,
            label: format!(
                "instructions #{}: {}",
                position + 1,
                describe_content(source)
            ),
        });
    }
    if let Some(prompt) = definition.prompt() {
        let source = content_source(&prompt.content);
        listed.push(Listed {
            kind: ComponentKind::Prompt,
            component: ComponentRef::Prompt,
            source,
            label: format!("prompt: {}", describe_content(source)),
        });
    }
    for entry in definition.mcp_servers() {
        listed.push(Listed {
            kind: ComponentKind::McpServer,
            component: ComponentRef::McpServer {
                name: entry.server.name.clone(),
            },
            source: None,
            label: format!("MCP server {}", entry.server.name),
        });
    }
    listed
}

/// The source of instructions or the prompt, or `None` for inline text.
fn content_source(content: &Content) -> Option<&Source> {
    match content {
        Content::Source(source) => Some(source),
        Content::Text(_) => None,
    }
}

/// Instructions or the prompt as errors list them.
fn describe_content(source: Option<&Source>) -> String {
    source.map_or_else(|| "inline text".to_owned(), describe)
}

/// A source as the explicit options of `pandra add` write it, or a local path as written.
fn describe(source: &Source) -> String {
    match source {
        Source::Local { path } => path.clone(),
        Source::Git { url, path, git_ref } => {
            let mut text = format!("--git {}", url.as_written());
            if let Some(path) = path {
                let _ = write!(text, " --path {path}");
            }
            if let Some(git_ref) = git_ref {
                let (key, value) = ref_entry(git_ref);
                let _ = write!(text, " --{key} {value}");
            }
            text
        }
        Source::Https { url, path, sha256 } => {
            let mut text = format!("--url {url}");
            if let Some(path) = path {
                let _ = write!(text, " --path {path}");
            }
            if let Some(sha256) = sha256 {
                let _ = write!(text, " --sha256 {sha256}");
            }
            text
        }
        // As `pandra add --base` takes it.
        Source::Oci { written, .. } => written.clone(),
    }
}

/// The path a source names: a local path, or the path inside a repository or archive.
fn source_path(source: &Source) -> Option<&str> {
    match source {
        Source::Local { path } => Some(path),
        Source::Git { path, .. } | Source::Https { path, .. } => path.as_deref(),
        Source::Oci { .. } => None,
    }
}

/// Whether `text`, read as `pandra add` reads its input, names `source`: the same local path,
/// the same repository and path whatever ref, or the same download and member.
fn source_matches(source: &Source, text: &str, kind: ComponentKind) -> bool {
    if let Source::Local { path } = source {
        return without_current_dir(path) == without_current_dir(text);
    }
    let Ok(input) = parse_remote_input(text, kind) else {
        return false;
    };
    match (source, input) {
        (
            Source::Git {
                url,
                path,
                git_ref: declared,
            },
            AddInput::Git {
                url: input_url,
                path: input_path,
                git_ref,
            },
        ) if url.identity_key() == input_url.identity_key() => match git_ref {
            // A browser URL does not say where its ref ends; the declared ref does, so a URL
            // naming `skills/tdd` never selects the repository's root.
            Some(
                RefHint::FromBrowserPath(segments) | RefHint::FromBrowserPathOfKind(_, segments),
            ) => (1..=segments.len()).any(|from| {
                let ref_matches = declared
                    .as_ref()
                    .is_none_or(|declared| ref_entry(declared).1 == segments[..from].join("/"));
                ref_matches && path.as_deref().unwrap_or("") == segments[from..].join("/")
            }),
            _ => *path == input_path,
        },
        (
            Source::Https { url, path, .. },
            AddInput::Https {
                url: input_url,
                path: input_path,
                ..
            },
        ) => normalized_https(url) == normalized_https(&input_url) && *path == input_path,
        _ => false,
    }
}

/// A local path without its `.` components, so `./skills/x` and `skills/x` compare equal.
fn without_current_dir(path: &str) -> Vec<Component<'_>> {
    Path::new(path)
        .components()
        .filter(|component| *component != Component::CurDir)
        .collect()
}

/// Whether `pandra lock --upgrade` resolves a source again: every Git source, every HTTPS source
/// without `sha256`, and every OCI reference that names no digest.
pub(crate) fn re_resolved_by_upgrade(source: &Source) -> bool {
    match source {
        Source::Git { .. } => true,
        Source::Https { sha256, .. } => sha256.is_none(),
        Source::Oci { reference, .. } => reference.digest.is_none(),
        Source::Local { .. } => false,
    }
}

/// A lockfile entry as matching reads it.
struct Entry<'l> {
    source: &'l Source,
    revision: Option<&'l str>,
    digest: Digest,
}

impl<'l> Entry<'l> {
    fn new(source: &'l Source, revision: Option<&'l str>, digest: Digest) -> Self {
        Self {
            source,
            revision,
            digest,
        }
    }

    fn pin(&self) -> Pin {
        Pin {
            // The lockfile reader accepts only full commits.
            revision: self.revision.and_then(|hex| hex.parse().ok()),
            digest: self.digest,
            registry: None,
        }
    }
}

/// An external component of the definition with the entry it matches.
struct Matched<'d, 'l> {
    component: ComponentRef,
    source: &'d Source,
    /// Where the component's table starts.
    location: Location,
    entry: Option<Entry<'l>>,
    /// Whether the entry pins another `tag`, `branch`, `rev`, or `sha256`, or, for a skill,
    /// another source.
    changed: bool,
}

/// Matches the definition's external components with the lockfile's entries, in the order
/// skills, instructions, the prompt, and returns them with the entries no component
/// matches.
fn match_entries<'d, 'l>(
    definition: &'d Definition,
    lockfile: Option<&'l Lockfile>,
) -> (Vec<Matched<'d, 'l>>, Vec<ComponentRef>) {
    let mut matched = Vec::new();
    let mut unused = Vec::new();
    let mut skills: Vec<&LockedSkill> = lockfile.map_or_default(|l| l.skills.iter().collect());
    for skill in definition.skills() {
        let source = &skill.source;
        if !source.is_external() {
            continue;
        }
        let entry = skills
            .iter()
            .position(|locked| locked.name == skill.name)
            .map(|i| skills.remove(i));
        let component = ComponentRef::Skill {
            name: skill.name.clone(),
        };
        matched.push(found(
            component,
            skill.location,
            source,
            entry.map(|e| Entry::new(&e.source, e.revision.as_deref(), e.digest)),
        ));
    }
    unused.extend(skills.into_iter().map(|locked| ComponentRef::Skill {
        name: locked.name.clone(),
    }));

    let mut instructions: Vec<&LockedInstructions> =
        lockfile.map_or_default(|l| l.instructions.iter().collect());
    let declared: Vec<(u32, &Source, Location)> = definition
        .instructions()
        .iter()
        .enumerate()
        .filter_map(|(position, entry)| match &entry.content {
            Content::Source(source) if source.is_external() => Some((
                u32::try_from(position).unwrap_or(u32::MAX),
                source,
                entry.location,
            )),
            _ => None,
        })
        .collect();
    // Unchanged sources keep their pins first, at the same position and then at another one,
    // so a second entry of one repository and path at another ref never takes the pin of the
    // first; only then does a changed ref pair with an entry by position.
    let unchanged = |a: &Source, b: &Source| {
        same_component(a, b) && changed(ComponentRef::Prompt, a, b).is_none()
    };
    let mut entries: Vec<Option<&LockedInstructions>> = vec![None; declared.len()];
    for (same_index, same_source) in [(true, true), (false, true), (true, false), (false, false)] {
        for ((index, source, _), entry) in declared.iter().zip(&mut entries) {
            if entry.is_some() {
                continue;
            }
            let position = instructions.iter().position(|locked| {
                (!same_index || locked.index == *index)
                    && if same_source {
                        unchanged(source, &locked.source)
                    } else {
                        same_component(source, &locked.source)
                    }
            });
            *entry = position.map(|i| instructions.remove(i));
        }
    }
    for ((index, source, location), entry) in declared.into_iter().zip(entries) {
        let component = ComponentRef::Instructions { index };
        matched.push(found(
            component,
            location,
            source,
            entry.map(|e| Entry::new(&e.source, e.revision.as_deref(), e.digest)),
        ));
    }
    unused.extend(
        instructions
            .into_iter()
            .map(|locked| ComponentRef::Instructions {
                index: locked.index,
            }),
    );

    match_prompt(definition, lockfile, &mut matched, &mut unused);
    (matched, unused)
}

/// Matches the prompt with the lockfile's prompt entry.
fn match_prompt<'d, 'l>(
    definition: &'d Definition,
    lockfile: Option<&'l Lockfile>,
    matched: &mut Vec<Matched<'d, 'l>>,
    unused: &mut Vec<ComponentRef>,
) {
    let prompt = definition.prompt().and_then(|entry| match &entry.content {
        Content::Source(source) if source.is_external() => Some((source, entry.location)),
        _ => None,
    });
    let locked_prompt = lockfile.and_then(|l| l.prompt.as_ref());
    match (prompt, locked_prompt) {
        (Some((source, location)), locked) => {
            let entry = locked.filter(|locked| same_component(source, &locked.source));
            if locked.is_some() && entry.is_none() {
                unused.push(ComponentRef::Prompt);
            }
            matched.push(found(
                ComponentRef::Prompt,
                location,
                source,
                entry.map(|e| Entry::new(&e.source, e.revision.as_deref(), e.digest)),
            ));
        }
        (None, Some(_)) => unused.push(ComponentRef::Prompt),
        (None, None) => {}
    }
}

/// A matched component, with whether its entry pins another ref or checksum.
fn found<'d, 'l>(
    component: ComponentRef,
    location: Location,
    source: &'d Source,
    entry: Option<Entry<'l>>,
) -> Matched<'d, 'l> {
    let changed = entry
        .as_ref()
        .is_some_and(|entry| changed(component.clone(), source, entry.source).is_some());
    Matched {
        component,
        source,
        location,
        entry,
        changed,
    }
}
