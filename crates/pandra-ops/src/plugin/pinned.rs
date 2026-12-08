//! Reading a locked plugin at its pin: from the source store by the digests its entry records,
//! or fetched at its revision and checked against every one of them.

use std::path::Path;

use pandra_fs::Budget;
use pandra_git::CommitId;
use pandra_package::{Digest, Limits, Materialized, SkillName, Tree, Untrusted};
use pandra_project::{
    ComponentRef, ExternalContent, LockedPlugin, Plugin, PluginEntry, PluginHooks, Project,
    SkillFilter, Source, charge_tree, check_exclusions, read_plugin_hooks, same_component,
};
use pandra_protocol::{ErrorCode, Event, Phase};
use pandra_state::{ContentKind, SourceStore};

use super::{
    budget_exceeded, locked_plugins, plugin_invalid, plugin_of, store_plugin, within_budget,
};
use crate::net::{Net, naming_source};
use crate::sources::{declared_download, fetch_at, upgrade_remedy};
use crate::{Context, OpError};

/// What a build takes from one locked external plugin.
#[derive(Debug)]
struct MaterializedPlugin {
    /// The skills the table takes, each a name and its files.
    skills: Vec<(SkillName, Tree)>,
    /// The plugin's whole tree with its hooks, when the table takes them and the plugin has some.
    whole: Option<(Tree, PluginHooks)>,
}

/// Puts what every locked external plugin of `project` gives the agent into `external`, each tree
/// read charged to `budget`, the source-reading budget of the build.
pub(crate) async fn materialize_plugins(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    external: &mut ExternalContent,
    budget: &mut Budget,
) -> Result<(), OpError> {
    let locked = locked_plugins(project.lockfile());
    for entry in project.definition().plugins() {
        // The entry staleness matched; without one, the build reports the stale lockfile.
        let Some(locked) = locked.iter().find(|locked| {
            locked.name == entry.name && same_component(&entry.source, &locked.source)
        }) else {
            continue;
        };
        cx.cancel().check()?;
        let plugin = materialize_plugin(cx, net, entry, project.dir(), locked, budget).await?;
        external.insert_plugin(entry.name.clone(), plugin.skills, plugin.whole)?;
    }
    Ok(())
}

/// What `entry` of the project in `dir` takes from its locked plugin. The pin chooses the path: a
/// pin with a `digest`, of a plugin with hooks, reads the whole directory from the source store by
/// it, and one without reads each skill by its digest; else the plugin is fetched at the pinned
/// revision, checked against every digest the pin has, and kept. A download that declares its
/// `sha256` is always checked through `download`, never taken from the store. The hooks are read
/// and checked only when the table takes them.
async fn materialize_plugin(
    cx: &Context,
    net: &Net<'_>,
    entry: &PluginEntry,
    dir: &Path,
    locked: &LockedPlugin,
    budget: &mut Budget,
) -> Result<MaterializedPlugin, OpError> {
    let names: Vec<&SkillName> = locked.skills.iter().map(|skill| &skill.name).collect();
    check_exclusions(entry, &names)?;
    let filter = entry.skill_filter();
    let store = SourceStore::open(cx.dirs());
    let shown = Source::shown(&entry.source);
    let stored = if declared_download(&entry.source) {
        None
    } else if let Some(digest) = &locked.digest {
        stored_whole(&store, digest, &entry.source, budget)?
    } else if let Some(skills) = stored_skills(&store, locked, &filter, budget)? {
        return Ok(MaterializedPlugin {
            skills,
            whole: None,
        });
    } else {
        None
    };
    let (mut plugin, fetched) = match stored {
        Some(plugin) => (plugin, false),
        None => (
            fetch_pinned(cx, net, entry, dir, locked, budget).await?,
            true,
        ),
    };
    check_pin(&plugin, locked, &shown)?;
    if fetched {
        store_plugin(cx, &plugin)?;
    }
    let whole = match plugin.whole.take().filter(|_| entry.takes_hooks()) {
        Some(tree) => {
            let hooks = read_plugin_hooks(&tree, &plugin)
                .and_then(|hooks| hooks.check().map(|()| hooks))
                .map_err(|error| plugin_invalid(&shown, &error))?;
            Some((tree, hooks))
        }
        None => None,
    };
    let skills = plugin
        .skills
        .into_iter()
        .filter(|skill| filter.takes(&skill.name))
        .map(|skill| (skill.name, skill.tree))
        .collect();
    Ok(MaterializedPlugin { skills, whole })
}

/// The skills `filter` takes of `locked`, from `store` by their digests, each charged to `budget`;
/// `None` when the store lacks one, before anything is charged.
fn stored_skills(
    store: &SourceStore,
    locked: &LockedPlugin,
    filter: &SkillFilter<'_>,
    budget: &mut Budget,
) -> Result<Option<Vec<(SkillName, Tree)>>, OpError> {
    let wanted = || {
        locked
            .skills
            .iter()
            .filter(|skill| filter.takes(&skill.name))
    };
    if !wanted().all(|skill| store.contains(&skill.digest)) {
        return Ok(None);
    }
    let limits = Limits::default();
    let mut taken = Vec::new();
    for skill in wanted() {
        let Some(Materialized::Dir(tree)) = store.get(&skill.digest, ContentKind::Dir, &limits)?
        else {
            return Ok(None);
        };
        // What was read stays charged: it was read.
        charge_tree(&tree, budget)?;
        if tree.file("SKILL.md").is_none() {
            return Ok(None);
        }
        taken.push((skill.name.clone(), tree));
    }
    Ok(Some(taken))
}

/// The plugin of `source` whose whole directory `store` holds by `digest`, read within what is
/// left of `budget` and charged once to it, its skills taken from it; `None` when the store does
/// not hold it.
fn stored_whole(
    store: &SourceStore,
    digest: &Digest,
    source: &Source,
    budget: &mut Budget,
) -> Result<Option<Plugin>, OpError> {
    if !store.contains(digest) {
        return Ok(None);
    }
    let Some(content) = store.get(digest, ContentKind::Dir, &within_budget(budget))? else {
        return Ok(None);
    };
    plugin_of(content, source, budget).map(Some)
}

/// Fetches `entry`'s plugin at the revision `locked` pins and reads it, within what is left of
/// `budget` and charged to it.
async fn fetch_pinned(
    cx: &Context,
    net: &Net<'_>,
    entry: &PluginEntry,
    dir: &Path,
    locked: &LockedPlugin,
    budget: &mut Budget,
) -> Result<Plugin, OpError> {
    let shown = Source::shown(&entry.source);
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(shown.clone()),
    });
    // The lockfile reader accepts only full commits; without one, `fetch_at` refuses a Git source.
    let revision: Option<CommitId> = locked.revision.as_deref().and_then(|hex| hex.parse().ok());
    let component = ComponentRef::Plugin {
        name: entry.name.clone(),
    };
    let what = Untrusted(&shown).to_string();
    let content = fetch_at(
        net,
        &entry.source,
        revision.as_ref(),
        &within_budget(budget),
    )
    .await
    .map_err(|error| {
        let error = budget_exceeded(naming_source(error, &shown), budget, &what);
        upgrade_remedy(cx, dir, error, &component, &entry.source)
    })?;
    plugin_of(content, &entry.source, budget)
}

/// `entry`'s plugin at the pin `locked` records, for the rewrite of an older lockfile: the whole
/// directory from the source store by the entry's `digest`, unless the source is a declared
/// download, else fetched at the pinned revision; read within what is left of `budget` and charged
/// to it. It keeps nothing, and checks nothing against the pin.
pub(crate) async fn pinned_plugin(
    cx: &Context,
    net: &Net<'_>,
    entry: &PluginEntry,
    dir: &Path,
    locked: &LockedPlugin,
    budget: &mut Budget,
) -> Result<Plugin, OpError> {
    let stored = match &locked.digest {
        Some(digest) if !declared_download(&entry.source) => {
            let store = SourceStore::open(cx.dirs());
            stored_whole(&store, digest, &entry.source, budget)?
        }
        _ => None,
    };
    match stored {
        Some(plugin) => Ok(plugin),
        None => fetch_pinned(cx, net, entry, dir, locked, budget).await,
    }
}

/// Fails unless `plugin` has exactly the skills `locked` pins, each with its digest, and the whole
/// directory's digest the pin has, or none when the pin has none.
pub(super) fn check_pin(
    plugin: &Plugin,
    locked: &LockedPlugin,
    shown: &str,
) -> Result<(), OpError> {
    check_recorded(plugin, locked, shown)?;
    if plugin.whole_digest == locked.digest {
        return Ok(());
    }
    Err(pin_mismatch(locked, shown))
}

/// Fails unless `plugin` has exactly the skills `locked` records, each with its digest, and, when
/// `locked` records the whole directory's digest, that one: a pin an older Pandra wrote without
/// it is checked against what it records.
pub(crate) fn check_recorded(
    plugin: &Plugin,
    locked: &LockedPlugin,
    shown: &str,
) -> Result<(), OpError> {
    let same = plugin.skills.len() == locked.skills.len()
        && plugin
            .skills
            .iter()
            .zip(&locked.skills)
            .all(|(skill, pinned)| skill.name == pinned.name && skill.digest == pinned.digest)
        && locked
            .digest
            .is_none_or(|digest| plugin.whole_digest == Some(digest));
    if same {
        return Ok(());
    }
    Err(pin_mismatch(locked, shown))
}

/// The refusal of a plugin read at `locked`'s pin whose content differs from what it records.
fn pin_mismatch(locked: &LockedPlugin, shown: &str) -> OpError {
    OpError::new(
        ErrorCode::DigestMismatch,
        format!(
            "{} no longer has the content pandra.lock pins for the plugin `{}`",
            Untrusted(shown),
            locked.name,
        ),
    )
}
