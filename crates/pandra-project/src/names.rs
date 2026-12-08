//! A skill name and a namespace are used once in an agent: two skills of one name, from any two
//! origins, would leave a harness without namespaces to pick one, and two namespaces that differ
//! only in letter case are one directory on a file system that ignores case.

use std::collections::BTreeMap;

use pandra_package::{Namespace, SkillName, qualified_skill_name};
use pandra_protocol::plugin_header;

use crate::compose::BaseReport;
use crate::definition::{Definition, PluginEntry, SkillChoice};
use crate::error::BuildError;
use crate::location::Location;
use crate::lockfile::LockedPlugin;
use crate::lockfile_write::source_keys;
use crate::plugin::Plugin;

/// Where a skill of the agent comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillOrigin {
    /// The definition's own `[skills.<name>]` table.
    Own {
        /// Where the table starts.
        location: Location,
    },
    /// A plugin's skill, from `[plugins.<plugin>]`.
    Plugin {
        /// The plugin's name, the skill's namespace.
        plugin: Namespace,
        /// Where the plugin's table starts.
        location: Location,
    },
    /// A source given to `pandra add`, which has no table yet.
    Added {
        /// The source as it is shown.
        source: String,
    },
    /// A skill the base has and the agent inherits.
    Base {
        /// Its namespace in the base, when it has one.
        namespace: Option<Namespace>,
        /// Where `[base]` starts.
        location: Location,
    },
}

/// The base as the names check sees it.
#[derive(Debug, Clone, Copy)]
pub struct InheritedBase<'a> {
    /// What becomes of each part of the base.
    pub report: &'a BaseReport,
    /// Where `[base]` starts.
    pub location: Location,
}

impl InheritedBase<'_> {
    /// The skills the agent inherits from the base, each with its namespace.
    fn inherited(&self) -> impl Iterator<Item = (&SkillName, Option<&Namespace>)> {
        self.report
            .skills
            .iter()
            .filter(|skill| skill.fate.is_inherited())
            .map(|skill| (&skill.name, skill.namespace.as_ref()))
    }
}

impl SkillOrigin {
    /// The skill's name as a harness with namespaces shows it: `review`, or `demo:review` for a
    /// plugin's.
    pub fn qualified(&self, name: &SkillName) -> String {
        match self {
            Self::Plugin { plugin, .. } => qualified_skill_name(Some(plugin), name),
            Self::Base { namespace, .. } => qualified_skill_name(namespace.as_ref(), name),
            Self::Own { .. } | Self::Added { .. } => qualified_skill_name(None, name),
        }
    }

    /// What the origin is called in a message: `[skills.review]`, `[plugins.demo]`, or the source.
    pub fn shown(&self, name: &SkillName) -> String {
        match self {
            Self::Own { .. } => format!("[skills.{name}]"),
            Self::Plugin { plugin, .. } => plugin_header(plugin.as_str()),
            Self::Added { source } => source.clone(),
            Self::Base { .. } => BASE_HEADER.to_owned(),
        }
    }

    /// The line of `pandra.toml` that causes it, when a table does.
    pub fn line(&self) -> Option<u32> {
        match self {
            Self::Own { location }
            | Self::Plugin { location, .. }
            | Self::Base { location, .. } => Some(location.line),
            Self::Added { .. } => None,
        }
    }
}

/// The edit that resolves a duplicate: a table with the skill left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusionFix {
    /// Whose skill the edit leaves out: a plugin's name.
    pub owner: String,
    /// The table to write, as TOML.
    pub table: String,
    /// The other table that could leave the skill out instead.
    pub other: Option<OtherTable>,
}

/// A table that could leave a skill out instead of the one an [`ExclusionFix`] shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherTable {
    /// Whose skill it would leave out: a plugin's name, or `the base`.
    pub owner: String,
    /// The table's header, such as `[plugins.commit-commands]` or `[base]`.
    pub header: String,
}

/// A table that gives skills a namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceUse {
    /// The namespace.
    pub namespace: Namespace,
    /// The table's header, such as `[plugins.demo]`.
    pub table: String,
    /// Where the table starts.
    pub location: Location,
}

/// The agent's skills with their origins: the skills it inherits from `base`, the first table, then
/// the definition's own tables, then each plugin's skills less its exclusions, in file order. An
/// external plugin's come from its entry in `locked` (the lockfile's `[[plugin]]` entries, or
/// those a lock is about to write), a local one's from `local`.
pub fn skill_origins(
    definition: &Definition,
    locked: &[LockedPlugin],
    local: &[Plugin],
    base: Option<InheritedBase<'_>>,
) -> Vec<(SkillName, SkillOrigin)> {
    let inherited = base.iter().flat_map(|base| {
        base.inherited().map(|(name, namespace)| {
            let origin = SkillOrigin::Base {
                namespace: namespace.cloned(),
                location: base.location,
            };
            (name.clone(), origin)
        })
    });
    let own = definition.skills().iter().map(|skill| {
        let origin = SkillOrigin::Own {
            location: skill.location,
        };
        (skill.name.clone(), origin)
    });
    let mut origins: Vec<(SkillName, SkillOrigin)> = inherited.chain(own).collect();
    for entry in definition.plugins() {
        let names: Vec<SkillName> = if entry.source.is_external() {
            locked
                .iter()
                .filter(|locked| locked.name == entry.name)
                .flat_map(|locked| locked.skills.iter().map(|skill| skill.name.clone()))
                .collect()
        } else {
            local
                .iter()
                .filter(|plugin| plugin.name == entry.name)
                .flat_map(|plugin| plugin.skills.iter().map(|skill| skill.name.clone()))
                .collect()
        };
        let filter = entry.skill_filter();
        for name in names {
            if filter.takes(&name) {
                let origin = SkillOrigin::Plugin {
                    plugin: entry.name.clone(),
                    location: entry.location,
                };
                origins.push((name, origin));
            }
        }
    }
    origins
}

/// The namespaces the definition's plugin tables give, in file order.
pub fn namespace_uses(definition: &Definition) -> Vec<NamespaceUse> {
    definition
        .plugins()
        .iter()
        .map(|entry| NamespaceUse {
            namespace: entry.name.clone(),
            table: plugin_header(entry.name.as_str()),
            location: entry.location,
        })
        .collect()
}

/// Fails on the first two of `uses` from different tables whose namespaces are one, or differ
/// only in ASCII case.
///
/// # Errors
///
/// [`BuildError::NamespaceDuplicate`] with the two uses in the order given.
pub fn check_namespaces(uses: &[NamespaceUse]) -> Result<(), BuildError> {
    // A harness writes a namespace as a directory name, so names that differ only in letter case
    // are one on a file system that ignores case.
    let mut seen: BTreeMap<String, &NamespaceUse> = BTreeMap::new();
    for used in uses {
        let folded = used.namespace.as_str().to_ascii_lowercase();
        match seen.get(&folded) {
            Some(first) if first.table != used.table => {
                return Err(BuildError::NamespaceDuplicate {
                    first: (*first).clone(),
                    second: used.clone(),
                });
            }
            // A table that gives one namespace twice does not clash with itself.
            Some(_) => {}
            None => {
                seen.insert(folded, used);
            }
        }
    }
    Ok(())
}

/// Fails when two plugin tables, or a plugin table and the skills the agent inherits from `base`,
/// use one namespace, and then on the first name, in name order, that two of `origins` have.
///
/// # Errors
///
/// [`BuildError::NamespaceDuplicate`], or [`BuildError::SkillDuplicate`] with the two origins in
/// the order given and the fix.
pub fn check_names(
    definition: &Definition,
    origins: &[(SkillName, SkillOrigin)],
    base: Option<InheritedBase<'_>>,
) -> Result<(), BuildError> {
    let mut uses = namespace_uses(definition);
    if let Some(base) = base {
        uses.extend(
            base.inherited()
                .filter_map(|(_, namespace)| namespace)
                .map(|namespace| NamespaceUse {
                    namespace: namespace.clone(),
                    table: BASE_HEADER.to_owned(),
                    location: base.location,
                }),
        );
    }
    check_namespaces(&uses)?;
    let mut first_of: BTreeMap<&SkillName, &SkillOrigin> = BTreeMap::new();
    let mut duplicates: BTreeMap<&SkillName, (&SkillOrigin, &SkillOrigin)> = BTreeMap::new();
    for (name, origin) in origins {
        match first_of.get(name) {
            Some(first) => {
                duplicates.entry(name).or_insert((first, origin));
            }
            None => {
                first_of.insert(name, origin);
            }
        }
    }
    let Some((name, (first, second))) = duplicates.into_iter().next() else {
        return Ok(());
    };
    Err(BuildError::SkillDuplicate {
        name: name.clone(),
        first: first.clone(),
        second: second.clone(),
        fix: exclusion_fix(definition, name, first, second).map(Box::new),
    })
}

/// `entry`'s table as TOML with `skill` left out: added to `exclude-skills`, or dropped from
/// `skills` when the table names the skills it takes.
pub fn table_excluding(entry: &PluginEntry, skill: &SkillName) -> String {
    let mut text = plugin_header(entry.name.as_str());
    text.push('\n');
    source_keys(&mut text, &entry.source);
    let (key, names): (&str, Vec<String>) = match entry.choice() {
        SkillChoice::Only(taken) => (
            "skills",
            taken
                .iter()
                .filter(|name| *name != skill)
                .map(|name| format!("\"{name}\""))
                .collect(),
        ),
        SkillChoice::Except(excluded) => (
            "exclude-skills",
            excluded
                .iter()
                .chain([skill])
                .map(|name| format!("\"{name}\""))
                .collect(),
        ),
    };
    text.push_str(key);
    text.push_str(" = [");
    text.push_str(&names.join(", "));
    text.push(']');
    text
}

/// The header of the base's table.
const BASE_HEADER: &str = "[base]";

/// The edit that leaves the skill `name` out of the later plugin of the two origins, or of the
/// one plugin among them; `None` when neither is a plugin. The base is never the table to change:
/// its skills come first among the origins, and the definition's own skill of a name replaces
/// the base's, so a duplicate with the base has a plugin as its other origin.
fn exclusion_fix(
    definition: &Definition,
    name: &SkillName,
    first: &SkillOrigin,
    second: &SkillOrigin,
) -> Option<ExclusionFix> {
    let plugin_of = |origin: &SkillOrigin| match origin {
        SkillOrigin::Plugin { plugin, .. } => Some(plugin.clone()),
        SkillOrigin::Own { .. } | SkillOrigin::Added { .. } | SkillOrigin::Base { .. } => None,
    };
    let (changed, other) = match (plugin_of(first), plugin_of(second)) {
        (first_plugin, Some(second_plugin)) => (second_plugin, first_plugin),
        (Some(first_plugin), None) => (first_plugin, None),
        (None, None) => return None,
    };
    let entry = definition
        .plugins()
        .iter()
        .find(|entry| entry.name == changed)?;
    let other = match other {
        Some(plugin) => Some(OtherTable {
            owner: plugin.to_string(),
            header: plugin_header(plugin.as_str()),
        }),
        None => [first, second]
            .into_iter()
            .any(|origin| matches!(origin, SkillOrigin::Base { .. }))
            .then(|| OtherTable {
                owner: "the base".to_owned(),
                header: BASE_HEADER.to_owned(),
            }),
    };
    Some(ExclusionFix {
        owner: changed.to_string(),
        table: table_excluding(entry, name),
        other,
    })
}
