//! `pandra lock`: bringing `pandra.lock` up to date with `pandra.toml`, and the update that
//! `add`, `remove`, and `--lock-update` share.

use std::fs;
use std::io;
use std::path::Path;

use pandra_fs::Budget;
use pandra_git::Repositories;
use pandra_mcp::NativeForm;
use pandra_package::{
    Escaped, Limits, Materialized, MethodId, Namespace, Package, SkillFrontMatter,
    skill_front_matter,
};
use pandra_project::{
    BuildError, ComponentRef, Definition, GitRef, LOCKFILE, LOCKFILE_VERSION, LockMode, LockPlan,
    LockedBase, Lockfile, OutsideReferences, Pin, Plugin, Project, ResolveSource, SelectError,
    Source, apply_lock, charge_materialized, check_local_skills, outside_references, plan_lock,
    read_local_plugins, same_component, staleness,
};
use pandra_protocol::{
    BaseReportDocument, ComponentChange, ErrorCode, Issue, LockDocument, LockfileChanges,
    LockfileVersions, MarkedEntry, PluginReport, SCHEMA_VERSION, SkillTools,
};
use pandra_state::{ContentKind, SourceStore};

mod pending;
mod rewrite;

pub(crate) use pending::{PendingLock, kept_base};

use crate::agents::{
    BuildChain, base_changes, base_report_of, inherited, lock_base, reported_base,
};
use crate::edit::flag_steps;
use crate::error::change_issue;
use crate::mcp_registry::{Ask, RegistryRequest, not_found_step, resolve_registry};
use crate::net::Net;
use crate::plugin::{
    PrepinnedPlugin, PreviousReads, check_plugins, compare_plugins, left, plugin_changes,
    resolve_plugins,
};
use crate::project::{lock_project, open_project, step_in};
use crate::pull::DeferredRecord;
use crate::remedy::pandra_command;
use crate::sources::{fetch_pinned, resolve_source};
use crate::{Context, OpError, Remediation};

mod change;

pub(crate) use change::{change, component_source};
use change::{old_entry, old_server, old_source, update};
use rewrite::{reread_kept, with_rereads};

/// What `pandra lock` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockRequestMode {
    /// Bring the lockfile up to date, keeping or upgrading pins as the mode says.
    Run(LockMode),
    /// Change nothing and fail when the lockfile is stale or missing (`--check`).
    Check,
}

/// What `pandra lock` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockRequest {
    /// What to do.
    pub mode: LockRequestMode,
}

/// What updating the lockfile changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LockUpdate {
    /// The changes, for the documents.
    pub(crate) changes: LockfileChanges,
    /// The tools and hooks of the skills pinned.
    pub(crate) skills: Vec<SkillTools>,
    /// The problems that did not stop the update, such as a deprecated registry entry.
    pub(crate) warnings: Vec<Issue>,
    /// The reports of the plugins that were added or pinned to other content.
    pub(crate) plugins: Vec<PluginReport>,
    /// As the documents' `previous_unavailable`.
    pub(crate) previous_unavailable: Vec<String>,
    /// What the base contributes, when the update pinned it to a new or another package.
    pub(crate) base: Option<BaseReportDocument>,
}

/// A base with its package, which a command obtained itself before the lockfile is resolved, or
/// `lock_base` did.
#[derive(Debug)]
pub(crate) struct PinnedBase {
    /// The `[base]` entry to write; `None` for a local base, which has none.
    pub(crate) locked: Option<LockedBase>,
    /// Its package.
    pub(crate) package: Package,
    /// The record of its fetch, written once the update is: a refused one leaves the store as
    /// it was.
    pub(crate) record: Option<DeferredRecord>,
}

/// What a command pinned itself before the lockfile is resolved, and the budget its reads of
/// sources count against.
#[derive(Debug)]
pub(crate) struct Prepinned {
    /// Components with their pins.
    pub(crate) components: Vec<(ComponentRef, Pin)>,
    /// Plugins the command fetched itself.
    pub(crate) plugins: Vec<PrepinnedPlugin>,
    /// Content the command selected itself, kept with the plugins once every check has passed.
    pub(crate) contents: Vec<Materialized>,
    /// The operation's reads of previous pins so far, which `resolve_lockfile` goes on with.
    pub(crate) previous: PreviousReads,
    /// The base, when the command obtained it.
    pub(crate) base: Option<PinnedBase>,
    /// The one source-reading budget of the operation: what the command read itself has been
    /// charged to it, and `resolve_lockfile` reads the local skills and every plugin within what
    /// is left.
    pub(crate) budget: Budget,
}

impl Prepinned {
    /// Nothing pinned or read yet, with the operation's whole read budget.
    pub(crate) fn new(cx: &Context) -> Self {
        Self {
            components: Vec::new(),
            plugins: Vec::new(),
            contents: Vec::new(),
            previous: PreviousReads::default(),
            base: None,
            budget: cx.read_budget(),
        }
    }

    /// The components a command pinned itself, and nothing else read yet.
    pub(crate) fn components(cx: &Context, components: Vec<(ComponentRef, Pin)>) -> Self {
        Self {
            components,
            ..Self::new(cx)
        }
    }
}

/// Brings `pandra.lock` in the current directory up to date, or with `--check` reports whether
/// it is.
///
/// # Errors
///
/// `project_not_found` without `pandra.toml`; with `--check`, `lockfile_missing` or
/// `lockfile_stale` listing what changed; `component_not_found` or `component_ambiguous` for an
/// unknown or ambiguous `--upgrade NAME`; and the errors of fetching and writing.
pub async fn lock(cx: &Context, request: LockRequest) -> Result<LockDocument, OpError> {
    let dir = cx.current_dir();
    let update = match request.mode {
        LockRequestMode::Check => {
            let project = open_project(cx, dir)?;
            check_fresh(cx, &project)?;
            let mut update = LockUpdate::default();
            update.changes.needed = project.lockfile().is_some()
                || staleness(project.definition(), project.lockfile()).requires_lockfile;
            update
        }
        LockRequestMode::Run(mode) => {
            let (_lock, project) = lock_project(cx, dir).await?;
            update_lockfile(cx, &Net::new(cx), &project, &mode, Prepinned::new(cx)).await?
        }
    };
    Ok(LockDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        lockfile: update.changes,
        skills: update.skills,
        plugins: update.plugins,
        previous_unavailable: update.previous_unavailable,
        base: update.base,
        warnings: update.warnings,
    })
}

/// Fails when `project`'s lockfile is missing although its external sources need one, or
/// stale, listing what changed, with `pandra lock` as the remedy, run in the project's directory.
pub(crate) fn check_fresh(cx: &Context, project: &Project) -> Result<(), OpError> {
    let stale = staleness(project.definition(), project.lockfile());
    let only_older = stale.older_version.is_some() && stale.changes.is_empty();
    let error = if stale.requires_lockfile && project.lockfile().is_none() {
        OpError::new(
            ErrorCode::LockfileMissing,
            format!("{LOCKFILE} is missing, and pandra.toml has sources it pins"),
        )
        .with_issues(stale.changes.iter().map(change_issue))
    } else if stale.is_stale() {
        BuildError::LockfileStale(stale).into()
    } else {
        return Ok(());
    };
    // A lockfile that differs only in its version keeps every pin when it is rewritten.
    let description = if only_older {
        "rewrite pandra.lock in the current version, keeping every pin"
    } else {
        "bring pandra.lock up to date with pandra.toml"
    };
    Err(error.with_remediation(Remediation {
        command: pandra_command(cx, ["lock"]),
        needs_user: false,
        description: step_in(cx, project.dir(), description),
    }))
}

/// Brings `project`'s lockfile up to date as `mode` says and writes it when it changed. The
/// components in `pinned` take those pins instead of being resolved.
pub(crate) async fn update_lockfile(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    mode: &LockMode,
    pinned: Prepinned,
) -> Result<LockUpdate, OpError> {
    resolve_lockfile(cx, net, project, mode, pinned)
        .await?
        .write(cx)
        .await
}

/// The local plugins of `project`, read through what the build that resolves its lockfile found
/// with `git`, when a build does, as `pandra lock` reads them otherwise.
fn local_plugins(
    cx: &Context,
    project: &Project,
    budget: &mut Budget,
) -> Result<Vec<Plugin>, BuildError> {
    match cx.builds() {
        Some(builds) => builds.build(|found| read_local_plugins(project, found, budget)),
        None => read_local_plugins(project, &Repositories::new(cx.env_vars()), budget),
    }
}

/// Resolves what [`update_lockfile`] writes, writing nothing, so a failed fetch leaves both
/// files as they were.
pub(crate) async fn resolve_lockfile(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    mode: &LockMode,
    pinned: Prepinned,
) -> Result<PendingLock, OpError> {
    let definition = project.definition();
    let lockfile = project.lockfile();
    let Prepinned {
        components,
        plugins: prepinned,
        contents,
        mut budget,
        previous: reads,
        base: pinned_base,
    } = pinned;
    // `Project::open` made the directory canonical; a base whose chain comes back here is a
    // cycle.
    let chain = BuildChain::default().entering(project.dir())?;
    // A selection that names nothing is refused before anything is read.
    let (plan, previous) = plan_update(cx, project, mode, &components)?;
    check_local_skills(project, &mut budget)?;
    // Read, and their keys checked, before any previous pin is compared, so a comparison never
    // takes the budget they need; the build reads them the same way.
    let local = local_plugins(cx, project, &mut budget)?;
    // The base before the plugins, whose previous pins are optional reads that must not take
    // the budget it needs; what their names refuse is refused before any skill is fetched and
    // kept.
    let base = Box::pin(lock_base(
        cx,
        net,
        project,
        mode,
        pinned_base,
        &chain,
        &mut budget,
    ))
    .await?;
    // After the base and before every optional read.
    let (rereads, mut warnings) =
        reread_kept(cx, net, project, &plan, &components, &mut budget).await?;
    let mut plugins =
        resolve_plugins(cx, net, project, mode, prepinned, reads, &mut budget).await?;
    let report = base_report_of(definition, base.as_ref())?;
    let inherited = inherited(definition, report.as_ref());
    // What the names refuse is refused before any skill is fetched and kept.
    check_plugins(project, &plugins.entries, &local, inherited)?;
    let mut pins = components;
    let (resolved, resolve_warnings) =
        resolve_sources(cx, net, project.dir(), definition, &plan, &mut budget).await?;
    pins.extend(resolved);
    warnings.extend(resolve_warnings);
    // Every required read comes before the plugins' comparisons with their previous pins, which
    // read only what is left of the budget; `pinned_tools` and `reported_base` come last.
    compare_plugins(cx, net, &mut plugins, &mut budget).await?;
    // A re-read pin is written, never listed or reported: its entry keeps its source and commit.
    let (written_pins, rewritten) = with_rereads(&pins, rereads);
    let mut written_lockfile = apply_lock(definition, lockfile, &plan, &written_pins);
    written_lockfile.plugins.clone_from(&plugins.entries);
    written_lockfile.base = base.as_ref().and_then(|base| base.locked.clone());
    // Kept after every refusal of this update, those of `resolve_sources` included.
    plugins.keep(cx)?;
    let store = SourceStore::open(cx.dirs());
    for content in &contents {
        store.put(content)?;
    }

    let path = project.dir().join(LOCKFILE);
    let text = written_lockfile.to_text();
    let written = differs(&path, &text, &written_lockfile)?;
    let mut changes = changes(definition, lockfile, &plan, &pins, &previous);
    plugin_and_base_changes(lockfile, &written_lockfile, &plugins.reread, &mut changes);
    let rewritten_plugins = plugins.take_reread();
    changes.written = written;
    // With no lockfile, one is written exactly when something is pinned.
    changes.needed = lockfile.is_some() || written;
    changes.version_rewritten = older_versions(lockfile).filter(|_| written);
    let mut previous_unavailable = Vec::new();
    let mut skills = pinned_tools(
        cx,
        net,
        project,
        &pins,
        &previous,
        &mut previous_unavailable,
        &mut budget,
    )
    .await?;
    skills.extend(plugins.tools);
    previous_unavailable.extend(plugins.previous_unavailable);
    // Read last, after every read the update needs, within what is left of the budget.
    let pinned = base.as_ref().zip(report.as_ref());
    let reported = Box::pin(reported_base(cx, net, project, pinned, &chain, &mut budget)).await?;
    let base_record = base.and_then(|base| base.record);
    let base_report = reported.map(|(document, tools, unavailable)| {
        skills.extend(tools);
        previous_unavailable.extend(unavailable);
        document
    });
    Ok(PendingLock {
        path,
        text,
        write: written,
        definition: None,
        rewritten,
        rewritten_plugins,
        keep: kept_base(written_lockfile.base.as_ref()),
        update: LockUpdate {
            changes,
            skills,
            warnings,
            plugins: plugins.reports,
            previous_unavailable,
            base: base_report,
        },
        base_record,
    })
}

/// Each component a lockfile update resolves, with the pin its entry had, when it had one.
type PreviousPins = Vec<(ComponentRef, Option<Pin>)>;

/// The plan of `project`'s lockfile update as `mode` says, without the components the command
/// pinned itself, which `pinned` holds, and the previous pin of each component it resolves, those
/// included.
fn plan_update(
    cx: &Context,
    project: &Project,
    mode: &LockMode,
    pinned: &[(ComponentRef, Pin)],
) -> Result<(LockPlan, PreviousPins), OpError> {
    let definition = project.definition();
    let mut plan = plan_lock(definition, project.lockfile(), mode)
        .map_err(|error| selection_error(cx, definition, mode, &error))?;
    let previous = plan
        .resolve
        .iter()
        .map(|to| (to.component.clone(), to.previous.clone()))
        .collect();
    plan.resolve.retain(|to| {
        !pinned
            .iter()
            .any(|(component, _)| *component == to.component)
    });
    Ok((plan, previous))
}

/// The version `lockfile` is in and the one this Pandra writes, when an older Pandra wrote it.
fn older_versions(lockfile: Option<&Lockfile>) -> Option<LockfileVersions> {
    lockfile
        .and_then(Lockfile::older_version)
        .map(|found| LockfileVersions {
            found,
            current: LOCKFILE_VERSION,
        })
}

/// Adds to `changes` what the update changes in the plugins and the base, from `lockfile` to
/// `written_lockfile`, leaving out the plugins in `reread`, which the rewrite read again.
fn plugin_and_base_changes(
    lockfile: Option<&Lockfile>,
    written_lockfile: &Lockfile,
    reread: &[Namespace],
    changes: &mut LockfileChanges,
) {
    plugin_changes(lockfile, &written_lockfile.plugins, reread, changes);
    base_changes(
        lockfile.and_then(|lockfile| lockfile.base.as_ref()),
        written_lockfile.base.as_ref(),
        changes,
    );
}

/// Whether `text`, the lockfile resolved for the file at `path`, differs from the file, or, when
/// there is none, holds an entry.
fn differs(path: &Path, text: &str, resolved: &Lockfile) -> Result<bool, OpError> {
    let old = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(OpError::new(
                ErrorCode::IoError,
                format!("cannot read {}: {source}", Escaped(path.display())),
            ));
        }
    };
    let empty = resolved.skills.is_empty()
        && resolved.instructions.is_empty()
        && resolved.prompt.is_none()
        && resolved.mcp_servers.is_empty()
        && resolved.plugins.is_empty()
        && resolved.base.is_none();
    Ok(match &old {
        Some(old) => *old != text.as_bytes(),
        None => !empty,
    })
}

/// The tools and hooks of the skills in `pins` that were added or pinned to other content,
/// marked against their previous pins in `previous`.
async fn pinned_tools(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    pins: &[(ComponentRef, Pin)],
    previous: &[(ComponentRef, Option<Pin>)],
    previous_unavailable: &mut Vec<String>,
    budget: &mut Budget,
) -> Result<Vec<SkillTools>, OpError> {
    let (definition, lockfile) = (project.definition(), project.lockfile());
    let mut skills = Vec::new();
    for (component, pin) in pins {
        if !matches!(component, ComponentRef::Skill { .. }) {
            continue;
        }
        let Some(source) = component_source(definition, component) else {
            continue;
        };
        // A skill whose source moved to another repository, path, or download has no previous
        // pin: its tools come from another author.
        let before = previous
            .iter()
            .find(|(known, _)| known == component)
            .and_then(|(_, pin)| pin.as_ref())
            .filter(|before| {
                old_source(lockfile, component, before)
                    .is_some_and(|old| same_component(old, &source))
            });
        // Listed when added or pinned again, not when an upgrade found the same content.
        if before.is_some_and(|before| before.digest == pin.digest) {
            continue;
        }
        skills.extend(
            skill_tools(cx, net, &source, pin, before, previous_unavailable, budget).await?,
        );
    }
    Ok(skills)
}

/// Resolves each component of `plan.resolve` of the project in `dir`, one at a time, each read
/// within what is left of `budget` and charged to it, with the warnings of the registry entries
/// it fetched.
///
/// # Errors
///
/// `package_too_large` when the sources pass `budget`, and the errors of fetching, naming the
/// source.
pub(crate) async fn resolve_sources(
    cx: &Context,
    net: &Net<'_>,
    dir: &Path,
    definition: &Definition,
    plan: &LockPlan,
    budget: &mut Budget,
) -> Result<(Vec<(ComponentRef, Pin)>, Vec<Issue>), OpError> {
    let mut pins = Vec::new();
    let mut warnings = Vec::new();
    for to in &plan.resolve {
        cx.cancel().check()?;
        let pin = match &to.source {
            ResolveSource::External(source) => resolve_source(cx, net, to, source, budget).await?,
            ResolveSource::Registry {
                name,
                registry_url,
                version,
                method,
            } => {
                let ComponentRef::McpServer { name: server } = &to.component else {
                    unreachable!("plan_lock resolves registry sources only for MCP servers")
                };
                let previous = to
                    .previous
                    .as_ref()
                    .and_then(|pin| pin.registry.as_ref())
                    .map(|registry| &registry.method);
                // Without a selector of its own, the definition keeps the locked method.
                let selector = method.as_deref().or_else(|| previous.map(MethodId::as_str));
                let not_found = not_found_step(cx, dir, definition, server);
                let request = RegistryRequest {
                    server,
                    name,
                    registry_url,
                    version: version.as_deref(),
                    method: selector,
                    previous,
                    ask: Ask::Never,
                    not_found: Some(&not_found),
                    project_dir: dir,
                    add: None,
                };
                let resolved = resolve_registry(cx, net, &request, &mut warnings, budget).await?;
                SourceStore::open(cx.dirs()).put(&resolved.content())?;
                resolved.pin()
            }
        };
        pins.push((to.component.clone(), pin));
    }
    Ok((pins, warnings))
}

/// What the update changed: components pinned for the first time, pinned again to other
/// content, and entries removed.
fn changes(
    definition: &pandra_project::Definition,
    lockfile: Option<&Lockfile>,
    plan: &LockPlan,
    pins: &[(ComponentRef, Pin)],
    previous: &[(ComponentRef, Option<Pin>)],
) -> LockfileChanges {
    let mut added = Vec::new();
    let mut repinned = Vec::new();
    for (component, pin) in pins {
        // A component the command pinned itself is not among the resolved ones: its previous pin
        // is its lockfile entry's.
        let before = match previous.iter().find(|(known, _)| known == component) {
            Some((_, pin)) => pin.clone(),
            None => match component {
                ComponentRef::Base | ComponentRef::Plugin { .. } => None,
                _ => old_entry(lockfile, component).1,
            },
        };
        let source = component_source(definition, component);
        let source = source.as_ref();
        let registry = registry_name(definition, None, component);
        match before {
            None => added.push(with_registry(
                change(component, source, Some(pin)),
                registry,
            )),
            Some(before) => {
                let old_source = old_source(lockfile, component, &before);
                // The planner clears the previous pin's registry state when the server's entry or
                // method changed, so the old lockfile's entry tells what it was.
                let old_server = old_server(lockfile, component);
                let methods = old_server
                    .zip(pin.registry.as_ref())
                    .filter(|(old, new)| old.method != new.method)
                    .map(|(old, new)| {
                        (
                            old.method.as_str().to_owned(),
                            new.method.as_str().to_owned(),
                        )
                    });
                let moved = before.digest != pin.digest
                    || before.revision != pin.revision
                    || methods.is_some()
                    || old_source.zip(source).is_some_and(|(old, new)| {
                        !same_component(old, new) || git_ref(old) != git_ref(new)
                    });
                if !moved {
                    continue;
                }
                let mut update = update(component, source, old_source, &before, pin);
                if let Some(registry) = registry {
                    update.old_source =
                        old_server.map_or_else(|| registry.clone(), |old| old.registry.clone());
                    update.old_version = old_server
                        .map(|old| old.version.clone())
                        .or_else(|| before.registry.as_ref().map(|r| r.version.clone()));
                    update.new_version = pin.registry.as_ref().map(|r| r.version.clone());
                    (update.old_method, update.new_method) = methods.unzip();
                    update.source = registry;
                }
                repinned.push(update);
            }
        }
    }
    let removed = plan
        .dropped
        .iter()
        .map(|component| {
            let (source, pin) = old_entry(lockfile, component);
            let registry = registry_name(definition, lockfile, component);
            with_registry(change(component, source, pin.as_ref()), registry)
        })
        .collect();
    LockfileChanges {
        added,
        repinned,
        removed,
        written: false,
        needed: false,
        version_rewritten: None,
    }
}

/// The registry name of the MCP server `component`: the definition's, else the entry `lockfile`
/// had for a removed one; `None` for other components.
fn registry_name(
    definition: &pandra_project::Definition,
    lockfile: Option<&Lockfile>,
    component: &ComponentRef,
) -> Option<String> {
    let ComponentRef::McpServer { name } = component else {
        return None;
    };
    let declared = definition
        .mcp_servers()
        .iter()
        .find(|entry| entry.server.name == *name)
        .and_then(|entry| match &entry.server.form {
            NativeForm::Registry { name, .. } => Some(name.clone()),
            NativeForm::Package { .. } | NativeForm::Remote { .. } | NativeForm::Bundled { .. } => {
                None
            }
        });
    declared.or_else(|| {
        lockfile?
            .mcp_servers
            .iter()
            .find(|entry| entry.name == *name)
            .map(|entry| entry.registry.clone())
    })
}

/// `change` with `registry` as its source, when it is an MCP server's.
fn with_registry(change: ComponentChange, registry: Option<String>) -> ComponentChange {
    match registry {
        Some(source) => ComponentChange { source, ..change },
        None => change,
    }
}

/// The ref a Git source names; `None` for every other source.
pub(crate) fn git_ref(source: &Source) -> Option<&GitRef> {
    match source {
        Source::Git { git_ref, .. } => git_ref.as_ref(),
        _ => None,
    }
}

/// The ref a Git source names, as `[[plugin]]`'s `ref` names it: `refs/tags/<name>` for a tag,
/// `refs/heads/<name>` for a branch, or the commit as written for a `rev`; `None` for every
/// other source.
pub(crate) fn git_ref_text(source: &Source) -> Option<String> {
    git_ref(source).map(|git_ref| match git_ref {
        GitRef::Tag(name) => format!("refs/tags/{name}"),
        GitRef::Branch(name) => format!("refs/heads/{name}"),
        GitRef::Rev(commit) => commit.clone(),
    })
}

/// The tag, branch, or commit a Git source names, and the tag (or else the digest) an OCI
/// source names.
pub(crate) fn ref_text(source: &Source) -> Option<String> {
    match source {
        Source::Git {
            git_ref: Some(git_ref),
            ..
        } => Some(match git_ref {
            pandra_project::GitRef::Tag(name)
            | pandra_project::GitRef::Branch(name)
            | pandra_project::GitRef::Rev(name) => name.clone(),
        }),
        Source::Oci { reference, .. } => reference
            .tag
            .clone()
            .or_else(|| reference.digest.map(|digest| digest.to_string())),
        _ => None,
    }
}

/// The tools a pinned skill pre-approves and the hooks preparation removes, each marked when
/// the previous pin's `SKILL.md` lacked it; a previous pin whose content cannot be read within
/// what is left of `budget`, which it is charged to, counts as having none and is named in
/// `unavailable`.
pub(crate) async fn skill_tools(
    cx: &Context,
    net: &Net<'_>,
    source: &Source,
    pin: &Pin,
    before: Option<&Pin>,
    unavailable: &mut Vec<String>,
    budget: &mut Budget,
) -> Result<Option<SkillTools>, OpError> {
    let store = SourceStore::open(cx.dirs());
    let limits = Limits::default();
    let Some(Materialized::Dir(tree)) = store.get(&pin.digest, ContentKind::Dir, &limits)? else {
        return Ok(None);
    };
    let Some(skill_md) = tree.file("SKILL.md") else {
        return Ok(None);
    };
    let Ok(now) = skill_front_matter(skill_md.contents()) else {
        return Ok(None);
    };
    let old = match before {
        Some(before) => {
            let old = previous_front_matter(&store, net, source, before, budget).await;
            if old.is_none() {
                unavailable.push(now.name().to_string());
            }
            old
        }
        None => None,
    };
    Ok(Some(tools_of(
        &now,
        old.as_ref(),
        outside_references(&tree),
    )))
}

/// The tools the skill `now` pre-approves and the hooks preparation removes, each marked when
/// `old`, the skill's previous `SKILL.md`, lacked it (with no `old`, every entry is new), and its
/// references `outside` to files outside its directory.
pub(crate) fn tools_of(
    now: &SkillFrontMatter,
    old: Option<&SkillFrontMatter>,
    outside: OutsideReferences,
) -> SkillTools {
    let marked = |entries: &[String], old: Option<&[String]>| {
        entries
            .iter()
            .map(|value| MarkedEntry {
                value: value.clone(),
                new: old.is_none_or(|old| !old.contains(value)),
            })
            .collect()
    };
    SkillTools {
        name: now.name().to_string(),
        allowed_tools: marked(
            now.allowed_tools(),
            old.map(SkillFrontMatter::allowed_tools),
        ),
        removed_hooks: marked(now.hook_events(), old.map(SkillFrontMatter::hook_events)),
        refers_outside: outside.listed,
        more_outside: outside.more,
    }
}

/// The front matter of a previous pin's `SKILL.md`, from the source store or, when the store does
/// not hold the pin, fetched by it, read within what is left of `budget` and charged to it,
/// content of another digest included.
async fn previous_front_matter(
    store: &SourceStore,
    net: &Net<'_>,
    source: &Source,
    before: &Pin,
    budget: &mut Budget,
) -> Option<SkillFrontMatter> {
    let limits = left(budget);
    let content = match store.get(&before.digest, ContentKind::Dir, &limits) {
        Ok(Some(content)) => content,
        Ok(None) if !store.contains(&before.digest) => {
            fetch_pinned(net, source, before, &limits).await.ok()?
        }
        // A pin the store holds but gives nothing for was past what is left, as a plugin's
        // previous tree is, and one it cannot read is unavailable too: neither is fetched again.
        _ => return None,
    };
    charge_materialized(&content, budget).ok()?;
    if content.digest() != before.digest {
        return None;
    }
    let Materialized::Dir(tree) = content else {
        return None;
    };
    skill_front_matter(tree.file("SKILL.md")?.contents()).ok()
}

/// `error` of the component `mode` selects, with the step that upgrades the plugin or the base a
/// skill's name stands for.
fn selection_error(
    cx: &Context,
    definition: &Definition,
    mode: &LockMode,
    error: &SelectError,
) -> OpError {
    let error = component_select_error(error);
    match mode {
        LockMode::Upgrade(Some(selector)) => flag_steps(
            cx,
            definition,
            selector,
            error,
            (&["lock", "--upgrade"], "upgrade"),
        ),
        LockMode::Upgrade(None) | LockMode::Sync => error,
    }
}

/// A selector that names no single component.
pub(crate) fn component_select_error(error: &SelectError) -> OpError {
    let code = match &error {
        SelectError::NotFound { .. } | SelectError::NoBase | SelectError::NoPrompt => {
            ErrorCode::ComponentNotFound
        }
        SelectError::Ambiguous { .. } => ErrorCode::ComponentAmbiguous,
    };
    OpError::new(code, error.to_string())
}
