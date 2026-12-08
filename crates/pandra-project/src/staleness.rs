//! Whether a lockfile still matches the definition, decided without reading any source.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use pandra_mcp::NativeForm;
use pandra_package::{MethodId, Namespace, ServerName, SkillName};

use crate::definition::{Content, Definition, GitRef, Source};
use crate::lockfile::{LOCKFILE_VERSION, LockedMcpServer, LockedPlugin, Lockfile};
use crate::{DEFINITION_FILE, LOCKFILE};

/// The result of comparing a definition with its lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staleness {
    /// Whether the definition has components a lockfile pins, so a project without one cannot
    /// be built.
    pub requires_lockfile: bool,
    /// The version of a lockfile older than the one this Pandra writes.
    pub older_version: Option<u32>,
    /// What differs, in the order the base, skills, plugins, instructions, the prompt, and MCP
    /// servers.
    pub changes: Vec<LockChange>,
}

impl Staleness {
    /// Reports whether the lockfile needs updating: it is at an older version, something differs,
    /// or a required lockfile is missing (its entries are then all reported as missing).
    pub fn is_stale(&self) -> bool {
        self.older_version.is_some() || !self.changes.is_empty()
    }
}

/// The header of a stale lockfile's error: the older Pandra that wrote it when nothing else
/// differs, and otherwise the number of entries that differ from the definition.
impl fmt::Display for Staleness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.older_version, self.changes.len()) {
            (Some(found), 0) => write!(
                f,
                "{LOCKFILE} was written by an older Pandra (version {found}; this Pandra writes {LOCKFILE_VERSION})"
            ),
            (_, count) => write!(
                f,
                "{LOCKFILE} does not match {DEFINITION_FILE} ({count} difference{})",
                if count == 1 { "" } else { "s" }
            ),
        }
    }
}

/// One difference between the definition and the lockfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockChange {
    /// The definition has a component the lockfile has no entry for.
    Missing {
        /// The component.
        component: ComponentRef,
    },
    /// The lockfile has an entry no component of the definition matches.
    Unused {
        /// The component the entry is for.
        component: ComponentRef,
    },
    /// An entry matches a component but differs in one key.
    Changed {
        /// The component.
        component: ComponentRef,
        /// The key of the source that differs: `tag`, `branch`, `rev`, or `sha256`; for a skill
        /// also `git`, `url`, or `path` when its entry is for another source; for an MCP server,
        /// `registry`, `version`, `registry-url`, or `method`.
        field: &'static str,
        /// The key's value in the definition, as written; none when the definition does not set
        /// it.
        declared: Option<String>,
        /// The key's value in the lockfile entry; none when the entry does not set it.
        locked: Option<String>,
    },
}

/// A component of the definition, as a lockfile refers to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComponentRef {
    /// A skill, identified by its name, the key of its table.
    Skill {
        /// The name.
        name: SkillName,
    },
    /// An entry of `[[instructions]]`.
    Instructions {
        /// The position in the definition's list, from 0.
        index: u32,
    },
    /// The prompt.
    Prompt,
    /// An MCP server.
    McpServer {
        /// The server's name.
        name: ServerName,
    },
    /// The plugin with this name.
    Plugin {
        /// The plugin's name, the key of its table.
        name: Namespace,
    },
    /// The base, the `[base]` table.
    Base,
    /// An entry of `[[hooks]]`, which has no source and no pin.
    Hook {
        /// The position in the definition's list, from 0.
        index: u32,
    },
}

/// Compares `definition` with `lockfile` (none is the same as an empty one).
///
/// Sources are compared after normalization: Git repositories by their identity key, HTTPS URLs
/// with the scheme and host in lower case and without `:443`, and `path`, `tag`, `branch`, `rev`,
/// and `sha256` exactly, so a respelled source is not stale while a changed ref is.
pub fn staleness(definition: &Definition, lockfile: Option<&Lockfile>) -> Staleness {
    let empty = Lockfile::default();
    let lockfile = lockfile.unwrap_or(&empty);
    let mut changes = Vec::new();
    base(definition, lockfile, &mut changes);
    skills(definition, lockfile, &mut changes);
    plugins(definition, lockfile, &mut changes);
    instructions(definition, lockfile, &mut changes);
    prompt(definition, lockfile, &mut changes);
    mcp_servers(definition, lockfile, &mut changes);
    Staleness {
        requires_lockfile: definition.has_external_sources()
            || definition
                .mcp_servers()
                .iter()
                .any(|entry| matches!(entry.server.form, NativeForm::Registry { .. })),
        older_version: lockfile.older_version(),
        changes,
    }
}

/// Matches an external base with the single `[base]` entry; an entry for another base is unused,
/// and the base is then missing.
fn base(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    let unused = LockChange::Unused {
        component: ComponentRef::Base,
    };
    let missing = LockChange::Missing {
        component: ComponentRef::Base,
    };
    let entry = definition.base().filter(|entry| entry.source.is_external());
    match (entry, &lockfile.base) {
        (None, None) => {}
        (None, Some(_)) => changes.push(unused),
        (Some(_), None) => changes.push(missing),
        (Some(entry), Some(locked)) if !same_component(&entry.source, &locked.source) => {
            changes.extend([unused, missing]);
        }
        (Some(entry), Some(locked)) => {
            changes.extend(changed(ComponentRef::Base, &entry.source, &locked.source));
        }
    }
}

/// Matches skills by their name; an entry for another source of the same name is changed.
fn skills(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    let mut unmatched: Vec<_> = lockfile.skills.iter().collect();
    for entry in definition.skills() {
        if !entry.source.is_external() {
            continue;
        }
        let component = ComponentRef::Skill {
            name: entry.name.clone(),
        };
        match take_first(&mut unmatched, |locked| locked.name == entry.name) {
            Some(locked) => changes.extend(changed(component, &entry.source, &locked.source)),
            None => changes.push(LockChange::Missing { component }),
        }
    }
    changes.extend(unmatched.into_iter().map(|locked| LockChange::Unused {
        component: ComponentRef::Skill {
            name: locked.name.clone(),
        },
    }));
}

/// Matches external plugins to their entries by name, each entry once: an entry no table takes,
/// a second one of a name included, is unused.
fn plugins(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    // The entries of each name in file order, so that a long lockfile is matched by lookups.
    let mut unmatched: BTreeMap<&Namespace, VecDeque<&LockedPlugin>> = BTreeMap::new();
    for locked in &lockfile.plugins {
        unmatched.entry(&locked.name).or_default().push_back(locked);
    }
    let external = definition
        .plugins()
        .iter()
        .filter(|plugin| plugin.source.is_external());
    for entry in external {
        let component = ComponentRef::Plugin {
            name: entry.name.clone(),
        };
        match unmatched.get_mut(&entry.name).and_then(VecDeque::pop_front) {
            Some(locked) if same_component(&entry.source, &locked.source) => {
                changes.extend(changed(component, &entry.source, &locked.source));
            }
            // Another repository under the same name: the entry is another plugin's.
            Some(_) => {
                changes.push(LockChange::Unused {
                    component: component.clone(),
                });
                changes.push(LockChange::Missing { component });
            }
            None => changes.push(LockChange::Missing { component }),
        }
    }
    for locked in unmatched.into_values().flatten() {
        changes.push(LockChange::Unused {
            component: ComponentRef::Plugin {
                name: locked.name.clone(),
            },
        });
    }
}

/// Matches instructions by their position in the definition and their source.
fn instructions(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    let mut unmatched: Vec<_> = lockfile.instructions.iter().collect();
    for (position, entry) in definition.instructions().iter().enumerate() {
        let Content::Source(source) = &entry.content else {
            continue;
        };
        if !source.is_external() {
            continue;
        }
        let index = u32::try_from(position).unwrap_or(u32::MAX);
        let component = ComponentRef::Instructions { index };
        match take_first(&mut unmatched, |locked| {
            locked.index == index && same_component(source, &locked.source)
        }) {
            Some(locked) => changes.extend(changed(component, source, &locked.source)),
            None => changes.push(LockChange::Missing { component }),
        }
    }
    changes.extend(unmatched.into_iter().map(|locked| LockChange::Unused {
        component: ComponentRef::Instructions {
            index: locked.index,
        },
    }));
}

/// Matches the prompt with the single prompt entry.
fn prompt(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    let declared = definition.prompt().and_then(|entry| match &entry.content {
        Content::Source(source) if source.is_external() => Some(source),
        _ => None,
    });
    let component = || ComponentRef::Prompt;
    match (declared, &lockfile.prompt) {
        (Some(source), Some(locked)) if same_component(source, &locked.source) => {
            changes.extend(changed(component(), source, &locked.source));
        }
        (Some(_), Some(_)) => {
            changes.push(LockChange::Missing {
                component: component(),
            });
            changes.push(LockChange::Unused {
                component: component(),
            });
        }
        (Some(_), None) => changes.push(LockChange::Missing {
            component: component(),
        }),
        (None, Some(_)) => changes.push(LockChange::Unused {
            component: component(),
        }),
        (None, None) => {}
    }
}

/// Matches registry MCP servers by name, and compares the registry, the version when the
/// definition gives one, the registry URL, and the method selector; input adjustments never
/// count.
fn mcp_servers(definition: &Definition, lockfile: &Lockfile, changes: &mut Vec<LockChange>) {
    let mut unmatched: Vec<_> = lockfile.mcp_servers.iter().collect();
    for entry in definition.mcp_servers() {
        if !matches!(entry.server.form, NativeForm::Registry { .. }) {
            continue;
        }
        let component = ComponentRef::McpServer {
            name: entry.server.name.clone(),
        };
        let Some(locked) = take_first(&mut unmatched, |locked| locked.name == entry.server.name)
        else {
            changes.push(LockChange::Missing { component });
            continue;
        };
        if let Some((field, declared, locked)) = registry_difference(&entry.server.form, locked) {
            changes.push(LockChange::Changed {
                component,
                field,
                declared,
                locked,
            });
        }
    }
    changes.extend(unmatched.into_iter().map(|locked| LockChange::Unused {
        component: ComponentRef::McpServer {
            name: locked.name.clone(),
        },
    }));
}

/// Removes from `unmatched` the first entry that `matches` takes, and returns it.
fn take_first<'l, L>(unmatched: &mut Vec<&'l L>, matches: impl Fn(&L) -> bool) -> Option<&'l L> {
    let position = unmatched.iter().position(|locked| matches(locked))?;
    Some(unmatched.remove(position))
}

/// The key of an MCP Registry reference that its lockfile entry no longer matches: `registry`,
/// `version` when the definition gives one, `registry-url`, or `method`; `None` for another form
/// or a matching entry.
pub fn registry_change(form: &NativeForm, locked: &LockedMcpServer) -> Option<&'static str> {
    registry_difference(form, locked).map(|(field, ..)| field)
}

/// The first key of [`registry_change`] that differs, with its value in the reference and in the
/// entry.
fn registry_difference(
    form: &NativeForm,
    locked: &LockedMcpServer,
) -> Option<(&'static str, Option<String>, Option<String>)> {
    let NativeForm::Registry {
        name,
        version,
        registry_url,
        method,
        ..
    } = form
    else {
        return None;
    };
    if locked.registry != *name {
        Some((
            "registry",
            Some(name.clone()),
            Some(locked.registry.clone()),
        ))
    } else if version
        .as_ref()
        .is_some_and(|version| *version != locked.version)
    {
        Some(("version", version.clone(), Some(locked.version.clone())))
    } else if locked.registry_url != *registry_url {
        Some((
            "registry-url",
            Some(registry_url.clone()),
            Some(locked.registry_url.clone()),
        ))
    } else if !method_matches(method.as_deref(), &locked.method) {
        Some((
            "method",
            method.clone(),
            Some(locked.method.as_str().to_owned()),
        ))
    } else {
        None
    }
}

/// Whether a definition's method selector matches a locked method: none matches any, a short
/// form (`npm`, `pypi`, `oci`, `remote`) the locked id of its kind, and an id itself.
pub(crate) fn method_matches(selector: Option<&str>, locked: &MethodId) -> bool {
    match selector {
        None => true,
        Some(short @ ("npm" | "pypi" | "oci" | "remote")) => {
            locked.as_str().split(':').next() == Some(short)
        }
        Some(id) => id == locked.as_str(),
    }
}

/// Reports whether two sources are one component's: the same local path, or the same repository
/// or download and path after normalization, whatever ref or checksum each names.
pub fn same_component(a: &Source, b: &Source) -> bool {
    match (a, b) {
        (Source::Local { path: a }, Source::Local { path: b }) => a == b,
        (
            Source::Git {
                url: a,
                path: a_path,
                ..
            },
            Source::Git {
                url: b,
                path: b_path,
                ..
            },
        ) => a.identity_key() == b.identity_key() && a_path == b_path,
        (
            Source::Https {
                url: a,
                path: a_path,
                ..
            },
            Source::Https {
                url: b,
                path: b_path,
                ..
            },
        ) => normalized_https(a) == normalized_https(b) && a_path == b_path,
        (Source::Oci { reference: a, .. }, Source::Oci { reference: b, .. }) => {
            a.registry == b.registry && a.repository == b.repository
        }
        _ => false,
    }
}

/// An HTTPS URL with its scheme and host in lower case and without the default port.
pub(crate) fn normalized_https(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let authority = authority.to_ascii_lowercase();
    let authority = authority.trim_suffix(":443");
    format!("{}://{authority}{tail}", scheme.to_ascii_lowercase())
}

/// The ref or checksum key in which two sources of one component differ, if any.
fn ref_changed(declared: &Source, locked: &Source) -> Option<&'static str> {
    match (declared, locked) {
        (Source::Git { git_ref: a, .. }, Source::Git { git_ref: b, .. }) if a != b => a
            .as_ref()
            .or(b.as_ref())
            .map(|git_ref| ref_entry(git_ref).0),
        (Source::Https { sha256: a, .. }, Source::Https { sha256: b, .. }) if a != b => {
            Some("sha256")
        }
        (Source::Oci { reference: a, .. }, Source::Oci { reference: b, .. })
            if a.tag != b.tag || a.digest != b.digest =>
        {
            Some("oci")
        }
        _ => None,
    }
}

/// Returns the change when two sources of one component differ: in their reference or checksum,
/// or, for a skill, whose entry is matched by name, in their repository or download (`git` or
/// `url`) or `path`.
pub(crate) fn changed(
    component: ComponentRef,
    declared: &Source,
    locked: &Source,
) -> Option<LockChange> {
    let field = match component {
        ComponentRef::Skill { .. } if !same_component(declared, locked) => {
            match (declared, locked) {
                (Source::Git { url: a, .. }, Source::Git { url: b, .. })
                    if a.identity_key() == b.identity_key() =>
                {
                    "path"
                }
                (Source::Https { url: a, .. }, Source::Https { url: b, .. })
                    if normalized_https(a) == normalized_https(b) =>
                {
                    "path"
                }
                (Source::Git { .. }, _) => "git",
                (Source::Https { .. }, _) => "url",
                // A local skill has no entry; callers skip it before they get here.
                (Source::Local { .. }, _) => return None,
                (Source::Oci { .. }, _) => unreachable!("only [base] takes oci"),
            }
        }
        _ => ref_changed(declared, locked)?,
    };
    Some(LockChange::Changed {
        component,
        field,
        declared: source_value(declared, field),
        locked: source_value(locked, field),
    })
}

/// The value of the source key `field` in `source`, as `pandra.toml` and `pandra.lock` write it.
fn source_value(source: &Source, field: &str) -> Option<String> {
    match (source, field) {
        (Source::Git { url, .. }, "git") => Some(url.as_written().to_owned()),
        (Source::Https { url, .. }, "url") => Some(url.clone()),
        (Source::Git { path, .. } | Source::Https { path, .. }, "path") => path.clone(),
        (Source::Git { git_ref, .. }, _) => git_ref
            .as_ref()
            .map(ref_entry)
            .filter(|(key, _)| *key == field)
            .map(|(_, value)| value.to_owned()),
        (Source::Https { sha256, .. }, "sha256") => sha256.clone(),
        (Source::Oci { written, .. }, "oci") => Some(written.clone()),
        _ => None,
    }
}

/// The key that writes `git_ref` in `pandra.toml` and `pandra.lock`, and its value.
pub(crate) fn ref_entry(git_ref: &GitRef) -> (&'static str, &str) {
    match git_ref {
        GitRef::Tag(tag) => ("tag", tag),
        GitRef::Branch(branch) => ("branch", branch),
        GitRef::Rev(rev) => ("rev", rev),
    }
}
