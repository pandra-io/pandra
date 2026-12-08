//! The base in what commands report and in a lockfile update: its document, the tools and
//! servers an agent inherits from it, its pin as a lock locks it, and its previous pin.

use std::collections::{BTreeMap, BTreeSet};

use pandra_fs::Budget;
use pandra_package::{
    Digest, Hook, Manifest, Package, ServerName, SkillName, hook_dir, hook_dir_digests,
    qualified_skill_name, skill_front_matter,
};
use pandra_project::{
    BasePlan, BaseReport, BuildError, Definition, Fate, InheritedBase, Location, LockMode,
    LockedBase, OutsideReferences, Project, Source, base_report, charge_tree, plan_base,
    same_component,
};
use pandra_protocol::{
    BasePart, BasePartKind, BaseReportDocument, ComponentChange, ComponentKind, ComponentUpdate,
    ErrorCode, GitReference, HookSummary, Identity, InheritedServer, LockfileChanges, MarkedHook,
    PartFate, RegistryNameState, ServerSummary, SkillTools,
};

use crate::approval::{hook_summary, server_summary};
use crate::lock::{PinnedBase, git_ref, git_ref_text, ref_text, tools_of};
use crate::net::Net;
use crate::resolve::fetched_package;
use crate::server_block::{ServerRows, server_lines};
use crate::unreadable::{Reached, read_package};
use crate::{Context, OpError};

use super::{AgentPin, BuildChain, ObtainedAgent, obtain_agent};

/// The document of `report` for the base at `source`.
pub(crate) fn base_document(
    source: &Source,
    report: &BaseReport,
    digest: &Digest,
    revision: Option<&str>,
) -> BaseReportDocument {
    let part = |kind, name: Option<String>, namespace: Option<String>, fate: &Fate| {
        let (fate, cause, line) = match fate {
            Fate::Inherited => (PartFate::Inherited, None, None),
            Fate::Replaced { table, location } => {
                (PartFate::Replaced, Some(table.clone()), Some(location.line))
            }
            Fate::LeftOut { key, location } => (
                PartFate::LeftOut,
                Some((*key).to_owned()),
                Some(location.line),
            ),
        };
        BasePart {
            kind,
            name,
            namespace,
            hook: None,
            fate,
            cause,
            line,
        }
    };
    let mut parts = Vec::new();
    if let Some(fate) = &report.instructions {
        parts.push(part(BasePartKind::Instructions, None, None, fate));
    }
    if let Some(fate) = &report.prompt {
        parts.push(part(BasePartKind::Prompt, None, None, fate));
    }
    for skill in &report.skills {
        let namespace = skill.namespace.as_ref().map(ToString::to_string);
        parts.push(part(
            BasePartKind::Skill,
            Some(skill.name.to_string()),
            namespace,
            &skill.fate,
        ));
    }
    for (name, fate) in &report.mcp_servers {
        parts.push(part(
            BasePartKind::McpServer,
            Some(name.to_string()),
            None,
            fate,
        ));
    }
    for (name, fate) in &report.env {
        parts.push(part(BasePartKind::Env, Some(name.to_string()), None, fate));
    }
    for (hook, fate) in &report.hooks {
        parts.push(BasePart {
            hook: Some(hook_summary(hook)),
            ..part(BasePartKind::Hook, None, None, fate)
        });
    }
    BaseReportDocument {
        source: source.shown(),
        name: report.name.to_string(),
        digest: *digest,
        revision: revision.map(str::to_owned),
        previous_digest: None,
        parts,
        own_instructions: u32::try_from(report.own_instructions).unwrap_or(u32::MAX),
        servers: Vec::new(),
        hooks: Vec::new(),
        hook_files_changed: Vec::new(),
    }
}

/// The skills the agent inherits from `report`'s base, each with its qualified name.
fn inherited_skills(report: &BaseReport) -> Vec<(SkillName, String)> {
    report
        .skills
        .iter()
        .filter(|skill| skill.fate == Fate::Inherited)
        .map(|skill| {
            (
                skill.name.clone(),
                qualified_skill_name(skill.namespace.as_ref(), &skill.name),
            )
        })
        .collect()
}

/// The MCP servers the agent inherits from `report`'s base.
fn inherited_servers(report: &BaseReport) -> Vec<ServerName> {
    report
        .mcp_servers
        .iter()
        .filter(|(_, fate)| *fate == Fate::Inherited)
        .map(|(name, _)| name.clone())
        .collect()
}

/// The tools and removed hooks of the skills of `package` that an agent inherits, each skill with
/// its qualified name, entries marked new against the same skill of `previous`; a skill with
/// nothing new is left out.
fn inherited_tools(
    package: &Package,
    inherited: &[(SkillName, String)],
    previous: Option<&Package>,
) -> Vec<SkillTools> {
    let front_matter = |package: &Package, name: &SkillName| {
        let skill_md = package.tree().file(&format!("skills/{name}/SKILL.md"))?;
        skill_front_matter(skill_md.contents()).ok()
    };
    inherited
        .iter()
        .filter_map(|(name, qualified)| {
            let now = front_matter(package, name)?;
            let old = previous.and_then(|previous| front_matter(previous, name));
            let tools = SkillTools {
                name: qualified.clone(),
                ..tools_of(&now, old.as_ref(), OutsideReferences::default())
            };
            let new = tools
                .allowed_tools
                .iter()
                .chain(&tools.removed_hooks)
                .any(|entry| entry.new);
            new.then_some(tools)
        })
        .collect()
}

/// The summaries of the servers `inherited` of `manifest`, as the approval summary describes
/// them, each registry entry in the state `recorded` holds for it.
fn server_summaries(
    manifest: &Manifest,
    inherited: &[ServerName],
    recorded: Option<&BTreeMap<ServerName, RegistryNameState>>,
) -> Vec<ServerSummary> {
    inherited
        .iter()
        .filter_map(|name| {
            let server = manifest.mcp_servers.get(name)?;
            let state = recorded.and_then(|states| states.get(name)).cloned();
            Some(server_summary(name, server, state).0)
        })
        .collect()
}

/// Whether `now` is new against the previous pin's server of its name: `before` is `None`, the
/// two have other destinations, or they show other rows, so a field the rows never print, such as
/// a remote's method beside the same URL, does not mark it. The destinations are compared as
/// they are, since the rows escape two arguments that differ, such as a TAB and a backslash
/// followed by `t`, to one text.
fn is_new(now: &ServerSummary, before: Option<&ServerSummary>) -> bool {
    before.is_none_or(|before| {
        now.destination != before.destination
            || server_lines(&ServerRows::of_summary(now), 0)
                != server_lines(&ServerRows::of_summary(before), 0)
    })
}

/// The base of `project`'s definition as `mode` locks it: its package and the `[base]` entry to
/// write, which is `prepinned`'s when a command obtained the base itself. `None` when the
/// definition has no base.
///
/// # Errors
///
/// The errors of [`obtain_agent`].
pub(crate) async fn lock_base(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    mode: &LockMode,
    prepinned: Option<PinnedBase>,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<Option<PinnedBase>, OpError> {
    let Some(entry) = project.definition().base() else {
        return Ok(None);
    };
    // What the command pinned itself is used whatever the plan says, so that adding the same
    // base again after its branch moved records the new package.
    if let Some(pinned) = prepinned {
        return Ok(Some(pinned));
    }
    let lockfile = project.lockfile();
    let (source, location) = (&entry.source, entry.location);
    let plan = plan_base(project.definition(), lockfile, mode);
    let kept = match plan {
        BasePlan::Keep => Some(
            lockfile
                .and_then(|lockfile| lockfile.base.as_ref())
                .expect("a kept base has an entry"),
        ),
        BasePlan::Resolve | BasePlan::Absent => None,
    };
    let pin = kept.map_or(AgentPin::Latest, |kept| AgentPin::Locked {
        revision: kept.revision.as_deref(),
        digest: &kept.digest,
    });
    let obtained = obtain_agent(cx, net, project, source, location, pin, chain, budget).await?;
    let locked = match plan {
        // A kept base was obtained by its entry's pin, which refuses another digest, so its entry
        // is built from what was read, with the source as the definition spells it.
        BasePlan::Resolve | BasePlan::Keep => Some(base_entry(source, &obtained)),
        // A local base: it is built as it is and has no entry.
        BasePlan::Absent => None,
    };
    Ok(Some(PinnedBase {
        locked,
        package: obtained.package,
        record: obtained.record,
    }))
}

/// The `[base]` entry of the base at `source`, as obtained: the one place a new pin and the
/// rewrite of an older lockfile build the entry from what was read.
fn base_entry(source: &Source, obtained: &ObtainedAgent) -> LockedBase {
    LockedBase {
        source: source.clone(),
        revision: obtained.revision.clone(),
        digest: obtained.digest,
        location: Location::START,
    }
}

/// The package `previous` pins: the store's, or obtained again by that pin when the store lacks
/// it, as a skill's previous front matter is; read within what is left of `budget`, after every
/// read the operation needs. A package obtained again is not kept, since no project builds that
/// pin any more, and comes with the registry-name states its fetch found.
///
/// # Errors
///
/// The error that kept the package from being obtained.
async fn previous_base(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    previous: &LockedBase,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<(Package, Option<BTreeMap<ServerName, RegistryNameState>>), OpError> {
    if let Some(stored) = cx.store()?.package(&previous.digest)? {
        let package = read_package(cx, &stored, Reached::Digest)?;
        charge_tree(package.tree(), budget)?;
        return Ok((package, None));
    }
    let pin = AgentPin::Locked {
        revision: previous.revision.as_deref(),
        digest: &previous.digest,
    };
    let obtained = obtain_agent(
        cx,
        net,
        project,
        &previous.source,
        Location::START,
        pin,
        chain,
        budget,
    )
    .await?;
    // Never written: the staged package goes with it.
    let states = obtained
        .record
        .as_ref()
        .map(|record| record.registry_names().clone());
    Ok((obtained.package, states))
}

/// The identity under which the store records a fetch of the Git or OCI base `source`; `None`
/// for a local base, which no fetch records.
fn fetched_identity(source: &Source) -> Option<Identity> {
    match source {
        Source::Local { .. } | Source::Https { .. } => None,
        Source::Git { url, path, .. } => Some(Identity::of_git(&GitReference {
            repository: url.clone(),
            subdir: path.clone(),
            git_ref: None,
        })),
        Source::Oci { reference, .. } => Some(Identity::of_oci(reference)),
    }
}

/// The report of the base this call pinned to `locked`, and the tools of the skills the agent
/// keeps from it, marked against `previous_package`, the package of the previous pin or what kept
/// it from being obtained; in that case everything is new and `unavailable` gets `base`. Each
/// pin's registry names are in the states its fetch recorded (`recorded`, and the third part of
/// `previous`), so the marks compare texts read the same way.
pub(crate) fn base_update(
    source: &Source,
    report: &BaseReport,
    (digest, revision): (&Digest, Option<&str>),
    package: &Package,
    recorded: Option<&BTreeMap<ServerName, RegistryNameState>>,
    previous: Option<PreviousBase<'_>>,
    unavailable: &mut Vec<String>,
) -> (BaseReportDocument, Vec<SkillTools>) {
    let mut document = base_document(source, report, digest, revision);
    document.previous_digest = previous.map(|(previous, _, _)| previous.digest);
    let inherited = inherited_servers(report);
    let (previous_package, old) = match previous {
        // Indexed by name once, so each server is compared without a search of the others.
        Some((_, Ok(package), states)) => (
            Some(package),
            Some(
                server_summaries(package.manifest(), &inherited, states)
                    .into_iter()
                    .map(|server| (server.name.clone(), server))
                    .collect::<BTreeMap<_, _>>(),
            ),
        ),
        Some((_, Err(_), _)) => {
            unavailable.push("base".to_owned());
            (None, None)
        }
        None => (None, None),
    };
    document.servers = server_summaries(package.manifest(), &inherited, recorded)
        .into_iter()
        .map(|server| {
            let new = old
                .as_ref()
                .is_none_or(|old| is_new(&server, old.get(&server.name)));
            InheritedServer { server, new }
        })
        .collect();
    (document.hooks, document.hook_files_changed) = base_hooks(report, package, previous_package);
    let tools = inherited_tools(package, &inherited_skills(report), previous_package);
    (document, tools)
}

/// The hooks the agent keeps of `report`'s base, `package`, each marked new unless the previous
/// pin's package has it, and the directories of those hooks whose files differ from that
/// package's.
fn base_hooks(
    report: &BaseReport,
    package: &Package,
    previous: Option<&Package>,
) -> (Vec<MarkedHook>, Vec<String>) {
    let kept: Vec<&Hook> = report.inherited_hooks().collect();
    let old: Option<Vec<HookSummary>> =
        previous.map(|previous| previous.manifest().hooks.iter().map(hook_summary).collect());
    let hooks = kept
        .iter()
        .map(|hook| {
            let hook = hook_summary(hook);
            let new = old.as_ref().is_none_or(|old| !old.contains(&hook));
            MarkedHook { hook, new }
        })
        .collect();
    let Some(previous) = previous else {
        return (hooks, Vec::new());
    };
    let (now, before) = (
        hook_dir_digests(package.tree()),
        hook_dir_digests(previous.tree()),
    );
    let dirs: BTreeSet<String> = kept.into_iter().map(hook_dir).collect();
    let changed = dirs
        .into_iter()
        .filter(|dir| {
            before
                .get(dir)
                .is_some_and(|digest| now.get(dir) != Some(digest))
        })
        .collect();
    (hooks, changed)
}

/// The lockfile's changes for the base: its entry added, pinned again, or removed, between
/// `before` and `after`.
pub(crate) fn base_changes(
    before: Option<&LockedBase>,
    after: Option<&LockedBase>,
    changes: &mut LockfileChanges,
) {
    let change = |locked: &LockedBase| ComponentChange {
        component: ComponentKind::Base,
        name: None,
        index: None,
        source: locked.source.shown(),
        revision: locked.revision.clone(),
        version: None,
        digest: Some(locked.digest),
        hook: None,
    };
    match (before, after) {
        (None, Some(after)) => changes.added.push(change(after)),
        (Some(before), None) => changes.removed.push(change(before)),
        (Some(before), Some(after))
            if !same_component(&before.source, &after.source)
                || before.digest != after.digest
                || before.revision != after.revision
                || ref_text(&before.source) != ref_text(&after.source)
                || git_ref(&before.source) != git_ref(&after.source) =>
        {
            changes.repinned.push(ComponentUpdate {
                component: ComponentKind::Base,
                name: None,
                index: None,
                source: after.source.shown(),
                old_source: before.source.shown(),
                old_ref: git_ref_text(&before.source),
                new_ref: git_ref_text(&after.source),
                old_version: None,
                new_version: None,
                old_method: None,
                new_method: None,
                old_revision: before.revision.clone(),
                new_revision: after.revision.clone(),
                old_digest: Some(before.digest),
                new_digest: Some(after.digest),
                hook: None,
            });
        }
        _ => {}
    }
}

/// The report and the tools of the base an update pinned as `pinned` says, with what its
/// previous pin's content was unavailable for, when the update pinned it to a new or another
/// package; the previous package is read within what is left of `budget`.
pub(crate) async fn reported_base(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    pinned: Option<(&PinnedBase, &BaseReport)>,
    chain: &BuildChain,
    budget: &mut Budget,
) -> Result<Option<(BaseReportDocument, Vec<SkillTools>, Vec<String>)>, OpError> {
    let Some(entry) = project.definition().base() else {
        return Ok(None);
    };
    let Some((pinned, report)) = pinned else {
        return Ok(None);
    };
    let Some(locked) = pinned.locked.as_ref() else {
        return Ok(None);
    };
    // A base moved to another source has no previous pin: its parts come from another author.
    let before = project
        .lockfile()
        .and_then(|lockfile| lockfile.base.as_ref())
        .filter(|before| same_component(&before.source, &entry.source));
    if before.is_some_and(|before| before.digest == locked.digest) {
        return Ok(None);
    }
    let (previous, fetched_states) = match before {
        Some(before) => {
            let read = previous_base(cx, net, project, before, chain, budget).await;
            // An interrupted read stops the command rather than marking everything new.
            if let Err(error) = &read
                && error.code() == ErrorCode::Interrupted
            {
                return Err(error.clone());
            }
            let (package, states) = match read {
                Ok((package, states)) => (Ok(package), states),
                Err(error) => (Err(error), None),
            };
            (Some((before, package)), states)
        }
        None => (None, None),
    };
    // The new pin's fetch is recorded once the update is written; until then its record has them.
    let recorded = match &pinned.record {
        Some(record) => Some(record.registry_names().clone()),
        None => recorded_registry_names(cx, &entry.source, &locked.digest)?,
    };
    // The store records the previous pin until the update is written; a pin it no longer holds
    // has the states its fetch found again.
    let previous_recorded = match before {
        Some(before) => {
            recorded_registry_names(cx, &before.source, &before.digest)?.or(fetched_states)
        }
        None => None,
    };
    let mut unavailable = Vec::new();
    let (document, tools) = base_update(
        &entry.source,
        report,
        (&locked.digest, locked.revision.as_deref()),
        &pinned.package,
        recorded.as_ref(),
        previous
            .as_ref()
            .map(|(before, package)| (*before, package.as_ref(), previous_recorded.as_ref())),
        &mut unavailable,
    );
    Ok(Some((document, tools, unavailable)))
}

/// A base's previous pin, its package or what kept it from being read, and the registry states
/// its fetch recorded.
type PreviousBase<'a> = (
    &'a LockedBase,
    Result<&'a Package, &'a OpError>,
    Option<&'a BTreeMap<ServerName, RegistryNameState>>,
);

/// The states of the registry names the store recorded when it fetched the Git or OCI base
/// `source` at `digest`, as `agent trust` reads them; `None` for a local base, which no fetch
/// checked, or a package the store has no record of.
///
/// # Errors
///
/// The errors of reading the store.
fn recorded_registry_names(
    cx: &Context,
    source: &Source,
    digest: &Digest,
) -> Result<Option<BTreeMap<ServerName, RegistryNameState>>, OpError> {
    let Some(identity) = fetched_identity(source) else {
        return Ok(None);
    };
    Ok(fetched_package(&cx.store()?, &identity, digest)?.map(|fetched| fetched.registry_names))
}

/// What the base `pinned` contributes to `definition`, when it has one.
///
/// # Errors
///
/// [`BuildError::ExcludedMissing`] when `[base]` excludes something the base does not have.
pub(crate) fn base_report_of(
    definition: &Definition,
    pinned: Option<&PinnedBase>,
) -> Result<Option<BaseReport>, BuildError> {
    definition
        .base()
        .zip(pinned)
        .map(|(entry, pinned)| base_report(definition, entry, &pinned.package))
        .transpose()
}

/// The base `report` describes, as the names checks see it.
pub(crate) fn inherited<'r>(
    definition: &Definition,
    report: Option<&'r BaseReport>,
) -> Option<InheritedBase<'r>> {
    report
        .zip(definition.base())
        .map(|(report, entry)| InheritedBase {
            report,
            location: entry.location,
        })
}
