//! Plugins in a project's lockfile: fetching a plugin's source, reading it as a plugin within the
//! operation's one budget, reporting what it brings, and keeping its skills once every check of
//! the update has passed.

use pandra_fs::{Budget, error_chain};
use pandra_git::{CommitId, Repositories};
use pandra_package::{
    Digest, Limits, Materialized, Namespace, SkillFrontMatter, SkillName, Tree, Untrusted,
    qualified_skill_name, skill_front_matter,
};
use pandra_project::{
    BuildError, InheritedBase, LockMode, LockedPlugin, Lockfile, Plugin, PluginEntry, PluginError,
    Project, SkillOrigin, Source, apply_plugins, charge_content, charge_tree, check_exclusions,
    check_names, fallback_name, plan_plugins, read_local_plugins, read_plugin, read_plugin_hooks,
    same_component, skill_origins,
};
use pandra_protocol::{
    ComponentChange, ComponentKind, ComponentUpdate, ErrorCode, Event, LockfileChanges, Phase,
    PluginReport, PluginServerReport, PluginVersion, SkillTools,
};
use pandra_state::{ContentKind, SourceStore};

use crate::error::over_budget;
use crate::lock::{git_ref_text, tools_of};
use crate::net::{Net, naming_source};
use crate::sources::{fetch_at, fetch_latest_named};
use crate::{Context, OpError};

pub(crate) mod hooks;
mod pinned;

pub(crate) use hooks::{hook_summary, not_taken_hook, not_taken_text, plugin_hooks};
pub(crate) use pinned::materialize_plugins;
use pinned::{check_pin, check_recorded, pinned_plugin};

/// A plugin that a command fetched itself.
#[derive(Debug)]
pub(crate) struct PrepinnedPlugin {
    /// Its lockfile entry.
    pub(crate) locked: LockedPlugin,
    /// Its content, kept in the source store once the lockfile's checks have passed.
    pub(crate) plugin: Plugin,
    /// Whether the update lists the plugin's tools, and against which previous pin.
    pub(crate) tools: ToolsListing,
}

/// Whether a lockfile update reports a prepinned plugin.
#[derive(Debug)]
pub(crate) enum ToolsListing {
    /// The command does not report the plugin.
    Not,
    /// Reported with this report, its tools and hooks marked new against this previous pin, or
    /// against none.
    Against(Box<PluginReport>, Option<Box<LockedPlugin>>),
}

/// A plugin read from its source, with the commit of a Git source.
#[derive(Debug)]
pub(crate) struct FetchedPlugin {
    /// The plugin.
    pub(crate) plugin: Plugin,
    /// The commit it was read at.
    pub(crate) revision: Option<CommitId>,
    /// The full name of the ref the commit was resolved from.
    pub(crate) git_ref: Option<String>,
}

impl FetchedPlugin {
    /// Pins `entry` to this plugin's content and resolved provenance.
    pub(crate) fn to_locked(&self, entry: &PluginEntry) -> LockedPlugin {
        LockedPlugin::of(
            entry,
            &self.plugin,
            self.revision.as_ref(),
            self.git_ref.as_deref(),
        )
    }
}

/// The plugins of a lockfile update, resolved and not kept yet.
#[derive(Debug)]
pub(crate) struct ResolvedPlugins {
    /// The `[[plugin]]` entries of the new lockfile, in the definition's order.
    pub(crate) entries: Vec<LockedPlugin>,
    /// The reports of the plugins the command fetched itself and reports, then of those this
    /// update resolved and found added or pinned to other content.
    pub(crate) reports: Vec<PluginReport>,
    /// The tools and hooks of the skills those plugins bring, by qualified name.
    pub(crate) tools: Vec<SkillTools>,
    /// As the documents' `previous_unavailable`, for those plugins.
    pub(crate) previous_unavailable: Vec<String>,
    /// The content fetched, kept by [`ResolvedPlugins::keep`] once every check has passed.
    fetched: Vec<Plugin>,
    /// The plugins whose tools and hooks [`compare_plugins`] lists: each one's table, its index
    /// in `fetched`, the previous pin they are marked against, and the index of its report.
    pending: Vec<(PluginEntry, usize, Option<LockedPlugin>, usize)>,
    /// The operation's reads of previous pins so far, which [`compare_plugins`] goes on with.
    reads: PreviousReads,
    /// The plugins of an older lockfile read again at their pins, which the update lists as
    /// neither added nor pinned again.
    pub(crate) reread: Vec<Namespace>,
    /// Their content, which the lockfile's writer keeps after the update's last refusals.
    reread_fetched: Vec<Plugin>,
}

impl ResolvedPlugins {
    /// Keeps the content fetched in the source store.
    pub(crate) fn keep(&self, cx: &Context) -> Result<(), OpError> {
        for plugin in &self.fetched {
            store_plugin(cx, plugin)?;
        }
        Ok(())
    }

    /// The content of the plugins read again at their pins, for the lockfile's writer to keep.
    pub(crate) fn take_reread(&mut self) -> Vec<Plugin> {
        std::mem::take(&mut self.reread_fetched)
    }
}

/// The reads of previous pins' content during one operation.
#[derive(Debug, Default)]
pub(crate) struct PreviousReads {
    /// Set once a previous tree did not fit what was left of the budget: no later one is read.
    exhausted: bool,
    /// As the documents' `previous_unavailable`, for plugins.
    pub(crate) unavailable: Vec<String>,
}

/// Resolves the external plugins of `project` as `mode` says, a prepinned plugin taking the
/// place of its fetch, each tree read charged to `budget`; keeps nothing, and leaves the
/// comparisons with previous pins to [`compare_plugins`].
pub(crate) async fn resolve_plugins(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    mode: &LockMode,
    prepinned: Vec<PrepinnedPlugin>,
    reads: PreviousReads,
    budget: &mut Budget,
) -> Result<ResolvedPlugins, OpError> {
    let definition = project.definition();
    let lockfile = project.lockfile();
    let plugin_plan = plan_plugins(definition, lockfile, mode);
    let mut resolved: Vec<LockedPlugin> = Vec::new();
    let mut fetched: Vec<Plugin> = Vec::new();
    let mut reports = Vec::new();
    // The plugins whose tools and hooks are listed: each one's table, its index in `fetched`,
    // the previous pin they are marked against, and the index of its report.
    let mut compare: Vec<(PluginEntry, usize, Option<LockedPlugin>, usize)> = Vec::new();
    // What the command fetched itself is the entry, also where the plan keeps the old one:
    // adding an unchanged table again pins what its ref names now. Its report is the command's
    // own.
    for prepinned in prepinned {
        if let ToolsListing::Against(report, previous) = prepinned.tools
            && let Some(entry) = definition
                .plugins()
                .iter()
                .find(|entry| entry.name == prepinned.locked.name)
        {
            compare.push((
                entry.clone(),
                fetched.len(),
                previous.map(|previous| *previous),
                reports.len(),
            ));
            reports.push(*report);
        }
        resolved.push(prepinned.locked);
        fetched.push(prepinned.plugin);
    }
    for to in &plugin_plan.resolve {
        cx.cancel().check()?;
        if resolved.iter().any(|locked| locked.name == to.entry.name) {
            continue;
        }
        let read = fetch_plugin_latest(cx, net, &to.entry.source, budget).await?;
        if read.plugin.name != to.entry.name {
            return Err(BuildError::PluginKeyMismatch {
                key: to.entry.name.clone(),
                name: read.plugin.name,
                location: to.entry.location,
            }
            .into());
        }
        let locked = read.to_locked(&to.entry);
        let previous = to.previous.as_ref();
        // Reported when added or pinned to other content, not when an upgrade found the same.
        if !same_pin(previous, &locked) {
            compare.push((
                to.entry.clone(),
                fetched.len(),
                to.previous.clone(),
                reports.len(),
            ));
            reports.push(plugin_report(
                &to.entry,
                &read.plugin,
                Some(&locked),
                previous,
            ));
        }
        resolved.push(locked);
        fetched.push(read.plugin);
    }
    let (reread, reread_fetched) =
        reread_plugins(cx, net, project, &plugin_plan.keep, &mut resolved, budget).await?;
    let entries = apply_plugins(definition, lockfile, &plugin_plan, resolved);
    Ok(ResolvedPlugins {
        entries,
        reports,
        tools: Vec::new(),
        previous_unavailable: Vec::new(),
        fetched,
        pending: compare,
        reads,
        reread,
        reread_fetched,
    })
}

/// Reads each plugin of `keep` that `resolved` lacks again at the pin `project`'s lockfile records,
/// when an older Pandra wrote it, and adds its entry to `resolved`, so that it records what this
/// Pandra records, such as the whole `digest`; returns their names and content. Each read is
/// checked against every digest its entry records, against the whole digest too for a download
/// without a declared `sha256`, and charged to `budget`, and the hooks its table takes are
/// checked as a build checks them.
async fn reread_plugins(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    keep: &[Namespace],
    resolved: &mut Vec<LockedPlugin>,
    budget: &mut Budget,
) -> Result<(Vec<Namespace>, Vec<Plugin>), OpError> {
    let (definition, lockfile) = (project.definition(), project.lockfile());
    let mut reread = Vec::new();
    let mut fetched = Vec::new();
    if lockfile.and_then(Lockfile::older_version).is_none() {
        return Ok((reread, fetched));
    }
    for name in keep {
        if resolved.iter().any(|locked| locked.name == *name) {
            continue;
        }
        cx.cancel().check()?;
        let entry = definition
            .plugins()
            .iter()
            .find(|entry| entry.name == *name);
        let old = locked_plugins(lockfile)
            .iter()
            .find(|locked| locked.name == *name);
        let (Some(entry), Some(old)) = (entry, old) else {
            continue;
        };
        let plugin = pinned_plugin(cx, net, entry, project.dir(), old, budget).await?;
        let shown = Source::shown(&entry.source);
        // A commit or a declared `sha256` fixes what the pin reads, so a whole digest the entry
        // lacks is filled in; a download without one may have gained hooks since, so it must
        // match the entry, as a build checks it.
        if matches!(entry.source, Source::Https { sha256: None, .. }) {
            check_pin(&plugin, old, &shown)?;
        } else {
            check_recorded(&plugin, old, &shown)?;
        }
        // The build checks the hooks it takes the same way, and so does a new pin.
        if let Some(tree) = plugin.whole.as_ref().filter(|_| entry.takes_hooks()) {
            read_plugin_hooks(tree, &plugin)
                .and_then(|hooks| hooks.check())
                .map_err(|error| plugin_invalid(&shown, &error))?;
        }
        // The lockfile reader accepts only full commits.
        let revision: Option<CommitId> = old.revision.as_deref().and_then(|hex| hex.parse().ok());
        resolved.push(LockedPlugin::of(
            entry,
            &plugin,
            revision.as_ref(),
            old.git_ref.as_deref(),
        ));
        reread.push(name.clone());
        fetched.push(plugin);
    }
    Ok((reread, fetched))
}

/// Lists the tools and hooks of the plugins that [`resolve_plugins`] found added or pinned to
/// other content, against their previous pins, which it reads only within what is left of
/// `budget`: called after every required read of the update, so a comparison never takes the
/// budget one needs.
pub(crate) async fn compare_plugins(
    cx: &Context,
    net: &Net<'_>,
    plugins: &mut ResolvedPlugins,
    budget: &mut Budget,
) -> Result<(), OpError> {
    let reads = &mut plugins.reads;
    for (entry, index, previous, report) in &plugins.pending {
        let plugin = &plugins.fetched[*index];
        let previous = previous.as_ref();
        plugins
            .tools
            .extend(plugin_tools(cx, net, entry, plugin, previous, budget, reads).await?);
        let report = &mut plugins.reports[*report];
        plugin_hooks(cx, net, entry, plugin, previous, budget, reads, report).await?;
    }
    plugins.previous_unavailable = std::mem::take(&mut reads.unavailable);
    Ok(())
}

/// The refusals of a lockfile update: every plugin's `exclude-skills` against the skills it has,
/// the hooks of each local plugin whose table takes them, and every name and namespace used once
/// in the agent that `plugins`, the `[[plugin]]` entries the update is about to write, and
/// `local`, the definition's local plugins, give.
pub(crate) fn check_plugins(
    project: &Project,
    plugins: &[LockedPlugin],
    local: &[Plugin],
    base: Option<InheritedBase<'_>>,
) -> Result<(), OpError> {
    let definition = project.definition();
    for entry in definition.plugins() {
        let names: Vec<&SkillName> = if entry.source.is_external() {
            plugins
                .iter()
                .filter(|locked| locked.name == entry.name)
                .flat_map(|locked| locked.skills.iter().map(|skill| &skill.name))
                .collect()
        } else {
            let plugin = local.iter().find(|plugin| plugin.name == entry.name);
            // The build checks them the same way; a pinned plugin's are checked as it is pinned.
            if let Some(plugin) = plugin
                && let Some(tree) = plugin.whole.as_ref().filter(|_| entry.takes_hooks())
            {
                read_plugin_hooks(tree, plugin)
                    .and_then(|hooks| hooks.check())
                    .map_err(|error| plugin_invalid(&Source::shown(&entry.source), &error))?;
            }
            plugin
                .iter()
                .flat_map(|plugin| plugin.skills.iter().map(|skill| &skill.name))
                .collect()
        };
        check_exclusions(entry, &names)?;
    }
    check_names(
        definition,
        &skill_origins(definition, plugins, local, base),
        base,
    )?;
    Ok(())
}

/// Refuses, before their content is kept, the skills `add` selected (each name with its source
/// as shown) whose names a plugin of `project` has.
pub(crate) fn check_added_skills(
    cx: &Context,
    project: &Project,
    added: &[(SkillName, String)],
    budget: &mut Budget,
) -> Result<(), OpError> {
    let definition = project.definition();
    let local = read_local_plugins(project, &Repositories::new(cx.env_vars()), budget)?;
    let locked = locked_plugins(project.lockfile());
    let mut origins: Vec<(SkillName, SkillOrigin)> =
        skill_origins(definition, locked, &local, None)
            .into_iter()
            .filter(|(_, origin)| matches!(origin, SkillOrigin::Plugin { .. }))
            .collect();
    origins.extend(added.iter().map(|(name, source)| {
        let origin = SkillOrigin::Added {
            source: source.clone(),
        };
        (name.clone(), origin)
    }));
    check_names(definition, &origins, None)?;
    Ok(())
}

/// Adds to `changes` the plugins `new` adds, pins again, and drops against `old`, leaving out the
/// plugins in `reread`, which the rewrite of an older lockfile read again at their pins.
pub(crate) fn plugin_changes(
    old: Option<&Lockfile>,
    new: &[LockedPlugin],
    reread: &[Namespace],
    changes: &mut LockfileChanges,
) {
    let old = locked_plugins(old);
    for locked in new.iter().filter(|locked| !reread.contains(&locked.name)) {
        match old.iter().find(|previous| previous.name == locked.name) {
            None => changes.added.push(plugin_change(
                &locked.name,
                &locked.source,
                locked.revision.clone(),
            )),
            Some(previous)
                if !same_pin(Some(previous), locked)
                    || !same_component(&previous.source, &locked.source) =>
            {
                changes.repinned.push(plugin_update(
                    &locked.name,
                    (
                        &previous.source,
                        previous.revision.clone(),
                        previous.version.clone(),
                    ),
                    (
                        &locked.source,
                        locked.revision.clone(),
                        locked.version.clone(),
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    for previous in old {
        if !new.iter().any(|locked| locked.name == previous.name) {
            changes.removed.push(plugin_change(
                &previous.name,
                &previous.source,
                previous.revision.clone(),
            ));
        }
    }
}

/// The plugin `name` of `source` at `revision`, as the documents list a component.
pub(crate) fn plugin_change(
    name: &Namespace,
    source: &Source,
    revision: Option<String>,
) -> ComponentChange {
    ComponentChange {
        component: ComponentKind::Plugin,
        name: Some(name.to_string()),
        index: None,
        source: source.shown(),
        revision,
        version: None,
        digest: None,
        hook: None,
    }
}

/// The plugin `name` moved from `old` to `new`, each a source with its revision and its
/// manifest's version, as the documents list an updated component.
pub(crate) fn plugin_update(
    name: &Namespace,
    (old_source, old_revision, old_version): (&Source, Option<String>, Option<String>),
    (source, new_revision, new_version): (&Source, Option<String>, Option<String>),
) -> ComponentUpdate {
    ComponentUpdate {
        component: ComponentKind::Plugin,
        name: Some(name.to_string()),
        index: None,
        source: source.shown(),
        old_source: old_source.shown(),
        old_ref: git_ref_text(old_source),
        new_ref: git_ref_text(source),
        old_version,
        new_version,
        old_method: None,
        new_method: None,
        old_revision,
        new_revision,
        old_digest: None,
        new_digest: None,
        hook: None,
    }
}

/// The `[[plugin]]` entries of `lockfile`, none without one.
pub(crate) fn locked_plugins(lockfile: Option<&Lockfile>) -> &[LockedPlugin] {
    lockfile.map_or(&[], |lockfile| lockfile.plugins.as_slice())
}

/// Reads fetched content as the plugin of `source`, after charging its tree to `budget`: a file
/// and a tree that is no plugin are `plugin_invalid`.
pub(crate) fn plugin_of(
    content: Materialized,
    source: &Source,
    budget: &mut Budget,
) -> Result<Plugin, OpError> {
    let shown = Source::shown(source);
    let tree = match content {
        Materialized::File(_) => {
            return Err(OpError::new(
                ErrorCode::PluginInvalid,
                format!(
                    "{} is a file, and a plugin is a directory",
                    Untrusted(&shown)
                ),
            ));
        }
        Materialized::Dir(tree) => tree,
    };
    charge_tree(&tree, budget)?;
    let mut plugin = read_plugin(&tree, fallback_name(source).as_deref())
        .map_err(|error| plugin_invalid(&shown, &error))?;
    plugin.whole = plugin.has_hooks.then_some(tree);
    Ok(plugin)
}

/// Fetches the newest content `source`'s ref names and reads it as a plugin.
pub(crate) async fn fetch_plugin_latest(
    cx: &Context,
    net: &Net<'_>,
    source: &Source,
    budget: &mut Budget,
) -> Result<FetchedPlugin, OpError> {
    let shown = Source::shown(source);
    cx.emit(Event::Progress {
        phase: Phase::Fetching,
        subject: Some(shown.clone()),
    });
    let (content, revision, git_ref) = fetch_latest_named(net, source, &within_budget(budget))
        .await
        .map_err(|error| {
            budget_exceeded(
                naming_source(error, &shown),
                budget,
                &Untrusted(&shown).to_string(),
            )
        })?;
    let plugin = plugin_of(content, source, budget)?;
    Ok(FetchedPlugin {
        plugin,
        revision,
        git_ref,
    })
}

/// The `plugin_invalid` error for a source shown as `shown` that is no plugin.
pub(crate) fn plugin_invalid(shown: &str, error: &PluginError) -> OpError {
    OpError::new(
        ErrorCode::PluginInvalid,
        format!(
            "{} cannot be taken as a plugin: {}",
            Untrusted(shown),
            error_chain(error)
        ),
    )
}

/// Keeps each skill of `plugin` in the source store, by its digest, and its whole tree when it
/// has hooks.
pub(crate) fn store_plugin(cx: &Context, plugin: &Plugin) -> Result<(), OpError> {
    let store = SourceStore::open(cx.dirs());
    for skill in &plugin.skills {
        store.put(&Materialized::Dir(skill.tree.clone()))?;
    }
    if let Some(whole) = &plugin.whole {
        store.put(&Materialized::Dir(whole.clone()))?;
    }
    Ok(())
}

/// Whether `locked` pins what `previous` pinned: the same commit from the same ref, the same
/// skills, and the same whole directory.
pub(crate) fn same_pin(previous: Option<&LockedPlugin>, locked: &LockedPlugin) -> bool {
    previous.is_some_and(|previous| {
        previous.revision == locked.revision
            && previous.git_ref == locked.git_ref
            && previous.skills == locked.skills
            && previous.digest == locked.digest
    })
}

/// The report of `plugin` as `entry` takes it, compared with `previous`.
pub(crate) fn plugin_report(
    entry: &PluginEntry,
    plugin: &Plugin,
    locked: Option<&LockedPlugin>,
    previous: Option<&LockedPlugin>,
) -> PluginReport {
    let filter = entry.skill_filter();
    let (taken, not_taken): (Vec<_>, Vec<_>) = plugin
        .skills
        .iter()
        .partition(|skill| filter.takes(&skill.name));
    // The skills not taken are those `exclude-skills` leaves out, or those `skills` does not
    // name, which an upgrade lists when they are new.
    let (excluded, unlisted) = if entry.skills.is_some() {
        (Vec::new(), not_taken)
    } else {
        (not_taken, Vec::new())
    };
    let names = |skills: &[&pandra_project::PluginSkill]| -> Vec<String> {
        skills.iter().map(|skill| skill.name.to_string()).collect()
    };
    let (mut added, mut changed, mut removed) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(previous) = previous {
        for skill in &plugin.skills {
            match previous.skills.iter().find(|old| old.name == skill.name) {
                None => added.push(skill.name.to_string()),
                Some(old) if old.digest != skill.digest => changed.push(skill.name.to_string()),
                Some(_) => {}
            }
        }
        for old in &previous.skills {
            if !plugin.skills.iter().any(|skill| skill.name == old.name) {
                removed.push(old.name.to_string());
            }
        }
    }
    PluginReport {
        name: entry.name.to_string(),
        now: PluginVersion {
            version: plugin.version.clone(),
            revision: locked.and_then(|locked| locked.revision.clone()),
            git_ref: locked.and_then(|locked| locked.git_ref.clone()),
        },
        previous: previous.map(|previous| PluginVersion {
            version: previous.version.clone(),
            revision: previous.revision.clone(),
            git_ref: previous.git_ref.clone(),
        }),
        skills: names(&taken),
        excluded: names(&excluded),
        unlisted: names(&unlisted),
        added,
        changed,
        removed,
        left_out: plugin.left_out.parts.clone(),
        mcp_servers: plugin
            .left_out
            .mcp_servers
            .iter()
            .map(|server| PluginServerReport {
                name: server.name.clone(),
                runs: server.runs.clone(),
            })
            .collect(),
        more_servers: plugin.left_out.more_servers,
        dependencies: plugin.left_out.dependencies.clone(),
        refers_outside: taken
            .iter()
            .filter(|skill| !skill.refers_outside.listed.is_empty())
            .map(|skill| skill.name.to_string())
            .collect(),
        hooks: Vec::new(),
        hooks_not_taken: Vec::new(),
        hook_files_changed: false,
        hooks_left_out: entry
            .hooks
            .filter(|(take, _)| !take && plugin.has_hooks)
            .map(|(_, location)| format!("hooks = false (pandra.toml:{})", location.line)),
    }
}

/// The tools and hooks of the skills `entry` takes from `plugin`, by qualified name, entries
/// marked new against the previous pin's content: from the source store by each skill's
/// digest, else from `previous` fetched again at its revision, and checked against those
/// digests. Every previous tree, stored or fetched, is read with limits set to what is left of
/// `budget` and charged to it; once one did not fit, no previous content is read for the rest of
/// the operation. When that content cannot be obtained or is not read, every entry is new and
/// `plugin <name>` is pushed to `reads.unavailable`.
pub(crate) async fn plugin_tools(
    cx: &Context,
    net: &Net<'_>,
    entry: &PluginEntry,
    plugin: &Plugin,
    previous: Option<&LockedPlugin>,
    budget: &mut Budget,
    reads: &mut PreviousReads,
) -> Result<Vec<SkillTools>, OpError> {
    let store = SourceStore::open(cx.dirs());
    let filter = entry.skill_filter();
    // The previous plugin fetched again, once: `None` before the fetch, `Some(None)` when it
    // could not be obtained.
    let mut refetched: Option<Option<Plugin>> = None;
    let mut unavailable = false;
    let mut tools = Vec::new();
    for skill in plugin
        .skills
        .iter()
        .filter(|skill| filter.takes(&skill.name))
    {
        // The plugin reader accepted the skill's name; the build reports the rest.
        let Some(now) = front_matter(&skill.tree) else {
            continue;
        };
        let old_digest = previous.and_then(|previous| {
            previous
                .skills
                .iter()
                .find(|old| old.name == skill.name)
                .map(|old| old.digest)
        });
        let old = match (previous, old_digest) {
            (Some(previous), Some(digest)) => {
                let old = match stored_previous(&store, &digest, budget, reads) {
                    Some(tree) => front_matter(&tree),
                    // Past the budget, nothing more is read.
                    None if reads.exhausted => None,
                    None => {
                        if refetched.is_none() {
                            refetched = Some(refetch(net, previous, budget, reads).await);
                        }
                        refetched
                            .as_ref()
                            .and_then(Option::as_ref)
                            .and_then(|old| old.skills.iter().find(|old| old.name == skill.name))
                            .filter(|old| old.digest == digest)
                            .and_then(|old| front_matter(&old.tree))
                    }
                };
                unavailable |= old.is_none();
                old
            }
            // A skill new in this pin has nothing to compare with.
            _ => None,
        };
        let mut listed = tools_of(&now, old.as_ref(), skill.refers_outside.clone());
        listed.name = qualified_skill_name(Some(&entry.name), &skill.name);
        tools.push(listed);
    }
    if unavailable {
        reads.unavailable.push(format!("plugin {}", entry.name));
    }
    Ok(tools)
}

/// The front matter of a skill directory's `SKILL.md`.
fn front_matter(tree: &Tree) -> Option<SkillFrontMatter> {
    skill_front_matter(tree.file("SKILL.md")?.contents()).ok()
}

/// What is left of `budget`, as limits of one read.
pub(crate) fn left(budget: &Budget) -> Limits {
    Limits {
        max_entries: budget.remaining_entries(),
        max_bytes: budget.remaining_bytes(),
    }
}

/// The limits of one required read: what is left of `budget`, and never more than one read
/// takes alone.
pub(crate) fn within_budget(budget: &Budget) -> Limits {
    let default = Limits::default();
    Limits {
        max_entries: default.max_entries.min(budget.remaining_entries()),
        max_bytes: default.max_bytes.min(budget.remaining_bytes()),
    }
}

/// `error` of a read made [`within_budget`]: a read refused as `source_too_large` while what is
/// left of `budget` was below what one read takes is the operation's budget running out, so it is
/// `package_too_large` with [`over_budget`]'s message for `what`, as the charge after the read
/// would be. Any other error is returned as it is.
pub(crate) fn budget_exceeded(error: OpError, budget: &mut Budget, what: &str) -> OpError {
    if error.code() != ErrorCode::SourceTooLarge {
        return error;
    }
    let default = Limits::default();
    // A charge one past what is left fails, counting nothing, with the budget's own bound.
    let past = if budget.remaining_bytes() < default.max_bytes {
        charge_content(0, budget.remaining_bytes() + 1, budget)
    } else if budget.remaining_entries() < default.max_entries {
        charge_content(budget.remaining_entries() + 1, 0, budget)
    } else {
        return error;
    };
    match past {
        Err(exceeded) => over_budget(exceeded, what),
        Ok(()) => error,
    }
}

/// Whether `error` is a read that went past its limits.
fn too_large(error: &OpError) -> bool {
    matches!(
        error.code(),
        ErrorCode::SourceTooLarge | ErrorCode::PackageTooLarge
    )
}

/// `previous` fetched again at its revision and read as a plugin within what is left of
/// `budget`; `None` when it cannot be, with `reads.exhausted` set when it did not fit, and when
/// its whole directory is not the one the pin's `digest` names. An error is not the command's:
/// the previous pin is only compared.
async fn refetch(
    net: &Net<'_>,
    previous: &LockedPlugin,
    budget: &mut Budget,
    reads: &mut PreviousReads,
) -> Option<Plugin> {
    let revision: Option<CommitId> = previous
        .revision
        .as_deref()
        .and_then(|hex| hex.parse().ok());
    let fetched = fetch_at(net, &previous.source, revision.as_ref(), &left(budget))
        .await
        .and_then(|content| plugin_of(content, &previous.source, budget));
    match fetched {
        Ok(plugin) => (plugin.whole_digest == previous.digest).then_some(plugin),
        Err(error) => {
            reads.exhausted |= too_large(&error);
            None
        }
    }
}

/// The previous tree of `digest` from `store`, read with limits set to what is left of `budget`
/// and charged to it; `None`, with `reads.exhausted` set, when it does not fit, and `None` without
/// a read once `reads.exhausted` is set. The one read of a stored previous tree.
fn stored_previous(
    store: &SourceStore,
    digest: &Digest,
    budget: &mut Budget,
    reads: &mut PreviousReads,
) -> Option<Tree> {
    if reads.exhausted {
        return None;
    }
    match store.get(digest, ContentKind::Dir, &left(budget)) {
        Ok(Some(Materialized::Dir(tree))) => {
            if charge_tree(&tree, budget).is_err() {
                reads.exhausted = true;
                return None;
            }
            Some(tree)
        }
        // A stored tree is a canonical archive, so reading it fails only past its limits, and a
        // blob the store still holds after giving nothing was over them in bytes.
        Err(pandra_state::StoreError::Corrupt { .. }) => {
            reads.exhausted = true;
            None
        }
        Ok(None) if store.contains(digest) => {
            reads.exhausted = true;
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use pandra_fs::{Budget, Dirs, EnvVars};
    use pandra_package::{FileMode, MAX_BYTES, Materialized, PackagePath, Tree};
    use pandra_state::SourceStore;
    use pandra_test_support::TempDir;

    use super::{PreviousReads, budget_exceeded, stored_previous};
    use crate::OpError;
    use pandra_package::{Limits, MAX_ENTRIES};
    use pandra_protocol::ErrorCode;

    fn tree_of(count: usize) -> Tree {
        let mut tree = Tree::new();
        for i in 0..count {
            let path = PackagePath::try_new(&format!("f{i:02}")).expect("a package path");
            tree.insert_file(path, b"x".to_vec(), FileMode::Regular)
                .expect("a free path");
        }
        tree
    }

    #[test]
    fn a_previous_read_stops_at_what_is_left() {
        let home = TempDir::new();
        let dirs = Dirs::from_env(&EnvVars::from_vars([(
            "HOME".into(),
            home.path().as_os_str().to_owned(),
        )]))
        .expect("directories");
        let store = SourceStore::open(&dirs);
        let big = store.put(&Materialized::Dir(tree_of(20))).expect("stored");
        let small = store.put(&Materialized::Dir(tree_of(5))).expect("stored");
        let mut budget = Budget::new(10, MAX_BYTES);
        let mut reads = PreviousReads::default();

        assert!(stored_previous(&store, &big, &mut budget, &mut reads).is_none());
        assert_eq!(budget.remaining_entries(), 10, "nothing is charged");
        assert!(reads.exhausted);
        assert!(stored_previous(&store, &small, &mut budget, &mut reads).is_none());
        assert_eq!(budget.remaining_entries(), 10);
    }

    #[test]
    fn a_previous_read_past_the_bytes_left_stops_too() {
        let home = TempDir::new();
        let dirs = Dirs::from_env(&EnvVars::from_vars([(
            "HOME".into(),
            home.path().as_os_str().to_owned(),
        )]))
        .expect("directories");
        let store = SourceStore::open(&dirs);
        let mut fat = Tree::new();
        fat.insert_file(
            PackagePath::try_new("SKILL.md").expect("a package path"),
            vec![b'x'; 64 * 1024],
            FileMode::Regular,
        )
        .expect("a free path");
        let big = store.put(&Materialized::Dir(fat)).expect("stored");
        let small = store.put(&Materialized::Dir(tree_of(1))).expect("stored");
        let mut budget = Budget::new(10, 4096);
        let mut reads = PreviousReads::default();

        assert!(stored_previous(&store, &big, &mut budget, &mut reads).is_none());
        assert!(reads.exhausted);
        assert!(stored_previous(&store, &small, &mut budget, &mut reads).is_none());
        assert_eq!(budget.remaining_bytes(), 4096, "nothing is read after it");
    }

    /// A read refused past its limits is the operation's budget running out only when what is
    /// left of the budget was the smaller bound, in bytes or in entries.
    #[test]
    fn a_refused_read_names_the_budget_it_ran_past() {
        let too_large = || OpError::new(ErrorCode::SourceTooLarge, "too large");
        let default = Limits::default();
        let rows = [
            (
                "the bytes left are fewer",
                Budget::new(MAX_ENTRIES, 100),
                too_large(),
                ErrorCode::PackageTooLarge,
                "the sources this command reads, up to s, hold more than 100 bytes",
            ),
            (
                "the entries left are fewer",
                Budget::new(10, MAX_BYTES),
                too_large(),
                ErrorCode::PackageTooLarge,
                "the sources this command reads, up to s, hold more than 10 entries",
            ),
            (
                "the budget holds a whole read",
                Budget::new(default.max_entries, default.max_bytes),
                too_large(),
                ErrorCode::SourceTooLarge,
                "too large",
            ),
            (
                "another error",
                Budget::new(10, 100),
                OpError::new(ErrorCode::OfflineUnavailable, "offline"),
                ErrorCode::OfflineUnavailable,
                "offline",
            ),
        ];
        for (label, mut budget, error, code, message) in rows {
            let mapped = budget_exceeded(error, &mut budget, "s").to_error_object();
            assert_eq!(
                (mapped.code, mapped.message.as_str()),
                (code, message),
                "{label}"
            );
            assert_eq!(
                (budget.remaining_entries(), budget.remaining_bytes()),
                (
                    budget.fresh().remaining_entries(),
                    budget.fresh().remaining_bytes()
                ),
                "{label}: nothing is charged"
            );
        }
    }
}
