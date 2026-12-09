//! `pandra add --plugin`: writing `[plugins.<name>]` and pinning the plugin, with every refusal
//! made before either file is written or any of the plugin's content is kept.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::str::FromStr;

use pandra_fs::Budget;
use pandra_git::{CommitId, Repositories};
use pandra_package::{Limits, Namespace, ShellCommand, SkillName, Untrusted};
use pandra_project::{
    AddInput, BaseReport, DefinitionEdit, GitRef, InheritedBase, LockMode, LockedPlugin, Plugin,
    PluginEntry, PluginHooks, Project, RefHint, SkillChoice, SkillOrigin, Source,
    read_local_plugin, read_local_plugins, read_plugin_hooks, resolve_ref_hint, same_component,
    skill_origins,
};
use pandra_protocol::{
    AddDocument, ComponentChange, ComponentUpdate, ErrorCode, GitUrl, Issue, IssueCode,
    SCHEMA_VERSION,
};
use serde_json::json;

use super::{
    AddRequest, add_command, add_input, commit_of, edit_error, local_source_path, read_definition,
    write_edit,
};
use crate::agents::{BuildChain, base_report_of, inherited, lock_base};
use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, resolve_lockfile};
use crate::net::{Net, naming_source};
use crate::plugin::{
    FetchedPlugin, PrepinnedPlugin, ToolsListing, hook_summary, locked_plugins, not_taken_hook,
    not_taken_text, plugin_change, plugin_hooks, plugin_invalid, plugin_of, plugin_report,
    plugin_tools, plugin_update, same_pin,
};
use crate::project::lock_project;
use crate::sources::{fetch_at, want_ref};
use crate::{
    Answer, Choice, ConfirmDefault, Context, Interaction, OpError, Question, Remediation, Selection,
};

/// Adds a plugin to `pandra.toml` in the current directory, or updates its table, and brings
/// `pandra.lock` up to date. Takes the project's lock.
pub(crate) async fn add_plugin(cx: &Context, request: &AddRequest) -> Result<AddDocument, OpError> {
    let dir = cx.current_dir();
    let (_lock, project) = lock_project(cx, dir).await?;
    let text = read_definition(dir)?;
    let input = add_input(cx, request)?;
    let net = Net::new(cx);
    let mut warnings = Vec::new();
    let mut prepinned = Prepinned::new(cx);
    let mut edit = DefinitionEdit::open(&text).map_err(|error| edit_error(&error))?;
    let requested = requested_choice(request)?;
    let (source, fetched) = read_input(
        cx,
        &net,
        &project,
        input,
        &mut prepinned.budget,
        &mut warnings,
    )
    .await?;
    let plugin = &fetched.plugin;
    let name = plugin.name.clone();
    let report = base_report(cx, &net, &project, &mut prepinned).await?;
    let base = inherited(project.definition(), report.as_ref());

    // The table as it will be: what it takes so far, with the request's names.
    let existing = project
        .definition()
        .plugins()
        .iter()
        .find(|entry| entry.name == name);
    let choice = table_choice(cx, &project, base, request, plugin, existing, requested)?;
    let hooks = table_hooks(cx, request, &source, plugin, existing)?;

    if existing.is_some() {
        edit.update_plugin(&name, &source, &choice, hooks);
    } else {
        edit.add_plugin(&name, &source, &choice, hooks);
    }
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let entry = edited_project
        .definition()
        .plugins()
        .iter()
        .find(|entry| entry.name == name)
        .expect("the edited definition has the plugin's table");
    let previous = previous_pin(&project, &name, &source);
    // The update names the plugin's old pin whatever its source; a local plugin has none.
    let old_pin = locked_plugins(project.lockfile())
        .iter()
        .find(|locked| locked.name == name);
    let version = plugin.version.clone().filter(|_| source.is_external());

    // An external plugin is prepinned, so the update does not fetch it again; nothing is kept
    // before the update's checks have passed. A local one is reported when it is new.
    // A table that only takes other skills or changes whether it takes the hooks changed too,
    // and its report shows them. The table as written is compared, as it keeps its own order
    // where the choice has the plugin's.
    let choice_changed = existing.is_some_and(|existing| table_changed(existing, entry));
    let (report, tools) = if source.is_external() {
        let locked = fetched.to_locked(entry);
        // Its report, tools, and hooks are the update's, after every read the update needs.
        let tools = if !same_pin(previous, &locked) || choice_changed {
            let report = plugin_report(entry, plugin, Some(&locked), previous);
            ToolsListing::Against(Box::new(report), previous.cloned().map(Box::new))
        } else {
            ToolsListing::Not
        };
        prepinned.plugins.push(PrepinnedPlugin {
            locked,
            plugin: fetched.plugin,
            tools,
        });
        (None, Vec::new())
    } else {
        // A local plugin has no previous pin to read.
        let (budget, reads) = (&mut prepinned.budget, &mut prepinned.previous);
        if existing.is_none() || choice_changed {
            let mut report = plugin_report(entry, plugin, None, None);
            plugin_hooks(cx, &net, entry, plugin, None, budget, reads, &mut report).await?;
            let tools = plugin_tools(cx, &net, entry, plugin, None, budget, reads).await?;
            (Some(report), tools)
        } else {
            (None, Vec::new())
        }
    };

    let pending = resolve_lockfile(cx, &net, &edited_project, &LockMode::Sync, prepinned).await?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;

    let (added, updated, unchanged) = table_changes(
        existing,
        entry,
        &name,
        &source,
        (fetched.revision.as_ref(), version, old_pin),
    );
    Ok(AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added,
        updated,
        unchanged,
        lockfile: update.changes,
        skills: tools.into_iter().chain(update.skills).collect(),
        plugins: report.into_iter().chain(update.plugins).collect(),
        previous_unavailable: update.previous_unavailable,
        base: update.base,
        mcp: None,
        plugin_command: None,
        warnings: warnings.into_iter().chain(update.warnings).collect(),
    })
}

/// The `[[plugin]]` entry of `name` that pins the same component as `source`: a plugin moved to
/// another repository, path, or download has no previous pin, since its tools come from another
/// author.
fn previous_pin<'p>(
    project: &'p Project,
    name: &Namespace,
    source: &Source,
) -> Option<&'p LockedPlugin> {
    project.lockfile().and_then(|lockfile| {
        lockfile
            .plugins
            .iter()
            .find(|locked| locked.name == *name && same_component(source, &locked.source))
    })
}

/// What the table takes: `existing`'s choice, with `requested`'s names added when they are of
/// the same kind, or in its place when they are not, as `cargo add --features` adds to a
/// dependency's features. A new table without names takes every skill.
fn merged_choice(existing: Option<&PluginEntry>, requested: Option<SkillChoice>) -> SkillChoice {
    let joined = |mut names: Vec<SkillName>, new: Vec<SkillName>| {
        let mut known: BTreeSet<SkillName> = names.iter().cloned().collect();
        names.extend(new.into_iter().filter(|skill| known.insert(skill.clone())));
        names
    };
    match (existing.map(PluginEntry::choice), requested) {
        (existing, None) => existing.unwrap_or(SkillChoice::Except(Vec::new())),
        (Some(SkillChoice::Except(names)), Some(SkillChoice::Except(new))) => {
            SkillChoice::Except(joined(names, new))
        }
        (Some(SkillChoice::Only(names)), Some(SkillChoice::Only(new))) => {
            SkillChoice::Only(joined(names, new))
        }
        (_, Some(requested)) => requested,
    }
}

/// What `--skill` or `--exclude-skill` asks the table to take, `None` without either.
fn requested_choice(request: &AddRequest) -> Result<Option<SkillChoice>, OpError> {
    // A name given twice is kept once: the table refuses a list that repeats a name.
    let names = |flag: &str, values: &[String]| -> Result<Vec<SkillName>, OpError> {
        let mut names: Vec<SkillName> = Vec::new();
        let mut known = BTreeSet::new();
        for value in values {
            let name = SkillName::from_str(value).map_err(|error| {
                OpError::new(
                    ErrorCode::UsageError,
                    format!("{flag} {}: {error}", Untrusted(value)),
                )
            })?;
            if known.insert(name.clone()) {
                names.push(name);
            }
        }
        Ok(names)
    };
    match (request.skills.is_empty(), request.exclude_skills.is_empty()) {
        (true, true) => Ok(None),
        (false, false) => Err(OpError::new(
            ErrorCode::UsageError,
            "--skill and --exclude-skill cannot be given together: a plugin's table names the \
             skills it takes or those it leaves out",
        )),
        (false, true) if request.skills.iter().any(|value| value == "*") => Err(OpError::new(
            ErrorCode::UsageError,
            "--skill '*' cannot be given with --plugin: the table takes every skill without \
             --skill",
        )),
        (false, true) => Ok(Some(SkillChoice::Only(names("--skill", &request.skills)?))),
        (true, false) => Ok(Some(SkillChoice::Except(names(
            "--exclude-skill",
            &request.exclude_skills,
        )?))),
    }
}

/// The source `input` names, the plugin read from it, and the commit of a Git source. A fetched
/// plugin is charged to `budget`, the operation's; a local one is read within a budget of its
/// own, since `resolve_lockfile` reads the local plugins again within the operation's budget.
async fn read_input(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    input: AddInput,
    budget: &mut Budget,
    warnings: &mut Vec<Issue>,
) -> Result<(Source, FetchedPlugin), OpError> {
    let (source, commit, full_ref) = match input {
        AddInput::Local { path } => {
            let own = &mut cx.read_budget();
            let plugin = read_local_plugin(&path, cx.env_vars(), own)?;
            let path = local_source_path(project.dir(), &path);
            return Ok((
                Source::Local { path },
                FetchedPlugin {
                    plugin,
                    revision: None,
                    git_ref: None,
                },
            ));
        }
        AddInput::Git { url, path, git_ref } => {
            let hint = git_ref.as_ref();
            let ResolvedGit {
                git_ref,
                path,
                commit,
                full_ref,
                shadowed_tag,
            } = resolve_git_ref(cx, net, &url, path.as_deref(), hint).await?;
            warnings.extend(shadowed_tag.as_deref().map(shadowed_tag_warning));
            (Source::Git { url, path, git_ref }, Some(commit), full_ref)
        }
        AddInput::Https { url, path, sha256 } => (Source::Https { url, path, sha256 }, None, None),
    };
    let content = fetch_at(net, &source, commit.as_ref(), &Limits::default())
        .await
        .map_err(|error| naming_source(error, &Source::shown(&source)))?;
    let plugin = plugin_of(content, &source, budget)?;
    Ok((
        source,
        FetchedPlugin {
            plugin,
            revision: commit,
            git_ref: full_ref,
        },
    ))
}

/// What the project's base contributes, read as the lockfile update obtains it, so the choice
/// sees the skills the agent inherits. The base goes into `prepinned`, so the update uses it and
/// does not fetch it again.
pub(crate) async fn base_report(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    prepinned: &mut Prepinned,
) -> Result<Option<BaseReport>, OpError> {
    let chain = BuildChain::default().entering(project.dir())?;
    let (mode, budget) = (&LockMode::Sync, &mut prepinned.budget);
    prepinned.base = Box::pin(lock_base(cx, net, project, mode, None, &chain, budget)).await?;
    base_report_of(project.definition(), prepinned.base.as_ref()).map_err(OpError::from)
}

/// What the plugin's table will take: the skills chosen on a terminal, else `existing`'s choice
/// with `requested`'s names. Refuses a skill to take whose name the agent already uses.
fn table_choice(
    cx: &Context,
    project: &Project,
    base: Option<InheritedBase<'_>>,
    request: &AddRequest,
    plugin: &Plugin,
    existing: Option<&PluginEntry>,
    requested: Option<SkillChoice>,
) -> Result<SkillChoice, OpError> {
    let used = used_names(cx, project, base, plugin)?;
    let choice = match requested {
        None => ask_choice(cx, plugin, existing, &used)?,
        Some(_) => None,
    };
    let choice = choice.unwrap_or_else(|| merged_choice(existing, requested));
    check_clash(cx, request, plugin, existing, &choice, &used)?;
    Ok(choice)
}

/// The skill names the agent uses other than through `plugin`'s own table, with where each
/// first comes from. The base's skills in `plugin`'s namespace are not used: its table replaces
/// them.
fn used_names(
    cx: &Context,
    project: &Project,
    base: Option<InheritedBase<'_>>,
    plugin: &Plugin,
) -> Result<BTreeMap<SkillName, SkillOrigin>, OpError> {
    let own = &mut cx.read_budget();
    let local = read_local_plugins(project, &Repositories::new(cx.env_vars()), own)?;
    let locked = locked_plugins(project.lockfile());
    let mut used = BTreeMap::new();
    for (name, origin) in skill_origins(project.definition(), locked, &local, base) {
        let replaced = match &origin {
            SkillOrigin::Plugin { plugin: owner, .. } => *owner == plugin.name,
            SkillOrigin::Base { namespace, .. } => namespace.as_ref() == Some(&plugin.name),
            SkillOrigin::Own { .. } | SkillOrigin::Added { .. } => false,
        };
        if !replaced {
            used.entry(name).or_insert(origin);
        }
    }
    Ok(used)
}

/// On a terminal, when `plugin` has several skills, asks which of them to take, and gives them
/// in the form `existing` has: the checked ones for a table with `skills`, else the unchecked
/// ones left out. Every skill starts checked except those the table already leaves out and
/// those whose names `used` holds. `None` when nothing is asked.
fn ask_choice(
    cx: &Context,
    plugin: &Plugin,
    existing: Option<&PluginEntry>,
    used: &BTreeMap<SkillName, SkillOrigin>,
) -> Result<Option<SkillChoice>, OpError> {
    if cx.interaction() != Interaction::Terminal || plugin.skills.len() < 2 {
        return Ok(None);
    }
    let current = existing.map_or(SkillChoice::Except(Vec::new()), PluginEntry::choice);
    let filter = current.filter();
    let mut choices = Vec::new();
    let mut checked = Vec::new();
    for (index, skill) in plugin.skills.iter().enumerate() {
        let origin = used.get(&skill.name);
        if origin.is_none() && filter.takes(&skill.name) {
            checked.push(index);
        }
        let note = origin.map_or_default(|origin| {
            let line = origin
                .line()
                .map_or_default(|line| format!(", pandra.toml:{line}"));
            format!(" (already used by {}{line})", origin.shown(&skill.name))
        });
        choices.push(Choice {
            cells: vec![format!("{}:{}{note}", plugin.name, skill.name)],
        });
    }
    let answer = cx.prompter().ask(&Question::Select {
        message: format!("Which skills of the plugin `{}` to take?", plugin.name),
        header: vec!["NAME".to_owned()],
        choices,
        selection: Selection::Many,
        cuttable: vec![0],
        checked,
        kept: 0,
    })?;
    let taken = match answer {
        Answer::Selected(taken) if !taken.is_empty() => taken,
        _ => return Err(OpError::new(ErrorCode::Interrupted, "no skill was chosen")),
    };
    let only = matches!(current, SkillChoice::Only(_));
    let names = plugin
        .skills
        .iter()
        .enumerate()
        .filter(|(index, _)| taken.contains(index) == only)
        .map(|(_, skill)| skill.name.clone())
        .collect();
    Ok(Some(if only {
        SkillChoice::Only(names)
    } else {
        SkillChoice::Except(names)
    }))
}

/// Whether the plugin's table takes its hooks: `Some(false)` with `--no-hooks`, the answer on a
/// terminal, and `None`, which leaves the table's `hooks` as it is, when nothing is asked. The
/// plugin's hooks are read only to ask about them.
///
/// # Errors
///
/// `plugin_invalid` when the plugin's hooks files cannot be read, and before the question, with
/// the step that adds the plugin with `--no-hooks`, when a package cannot hold its hooks;
/// `interrupted` when the question is cancelled.
fn table_hooks(
    cx: &Context,
    request: &AddRequest,
    source: &Source,
    plugin: &Plugin,
    existing: Option<&PluginEntry>,
) -> Result<Option<bool>, OpError> {
    if request.no_hooks {
        return Ok(Some(false));
    }
    let Some(tree) = plugin.whole.as_ref() else {
        return Ok(None);
    };
    if cx.interaction() != Interaction::Terminal {
        return Ok(None);
    }
    let hooks =
        read_plugin_hooks(tree, plugin).map_err(|error| plugin_invalid(&source.shown(), &error))?;
    // A yes would only be refused, and the list of hooks past the bounds is not whole.
    hooks.check().map_err(|error| {
        plugin_invalid(&source.shown(), &error).with_remediation(Remediation {
            command: add_command(
                cx,
                &AddRequest {
                    no_hooks: true,
                    ..request.clone()
                },
            ),
            needs_user: true,
            description: "add the plugin without its hooks".to_owned(),
        })
    })?;
    ask_hooks(cx, &plugin.name, &hooks, existing)
}

/// When `hooks`, those of the plugin `name`, has a hook an agent takes, asks whether the table
/// takes them, listing them and those not taken; the default keeps what `existing` takes. `None`
/// when nothing is asked.
fn ask_hooks(
    cx: &Context,
    name: &Namespace,
    hooks: &PluginHooks,
    existing: Option<&PluginEntry>,
) -> Result<Option<bool>, OpError> {
    if hooks.taken.is_empty() {
        return Ok(None);
    }
    let mut message = format!(
        "The hooks of the plugin `{name}` run these commands on this machine as the agent works:\n"
    );
    for hook in &hooks.taken {
        let _ = writeln!(message, "  {}", ShellCommand(&hook_summary(hook).line()));
    }
    if !hooks.not_taken.is_empty() {
        message.push_str("Not taken:\n");
    }
    for not_taken in hooks.not_taken.iter().map(not_taken_hook) {
        let _ = writeln!(message, "  {}", not_taken_text(&not_taken));
    }
    let _ = write!(message, "Take the hooks of `{name}`?");
    let default = if existing.is_none_or(PluginEntry::takes_hooks) {
        ConfirmDefault::Yes
    } else {
        ConfirmDefault::No
    };
    match cx.prompter().ask(&Question::Confirm { message, default })? {
        Answer::Yes => Ok(Some(true)),
        Answer::No => Ok(Some(false)),
        _ => Err(OpError::new(
            ErrorCode::Interrupted,
            "the hooks of the plugin were not chosen",
        )),
    }
}

/// Refuses `plugin` when a skill that `choice` takes has a name that `used` holds.
fn check_clash(
    cx: &Context,
    request: &AddRequest,
    plugin: &Plugin,
    existing: Option<&PluginEntry>,
    choice: &SkillChoice,
    used: &BTreeMap<SkillName, SkillOrigin>,
) -> Result<(), OpError> {
    let filter = choice.filter();
    let clashing: Vec<(&SkillName, &SkillOrigin)> = plugin
        .skills
        .iter()
        .filter(|skill| filter.takes(&skill.name))
        .filter_map(|skill| used.get(&skill.name).map(|origin| (&skill.name, origin)))
        .collect();
    if clashing.is_empty() {
        Ok(())
    } else {
        Err(clash_error(
            cx, request, plugin, existing, choice, &clashing,
        ))
    }
}

/// Whether the plugin's table `entry` takes other skills or hooks than `existing` did.
fn table_changed(existing: &PluginEntry, entry: &PluginEntry) -> bool {
    existing.choice() != entry.choice() || existing.takes_hooks() != entry.takes_hooks()
}

/// The plugin's table `entry` as the document lists it: added, updated with another source,
/// other exclusions, or another choice of hooks, or unchanged.
fn table_changes(
    existing: Option<&PluginEntry>,
    entry: &PluginEntry,
    name: &Namespace,
    source: &Source,
    (commit, version, previous): (Option<&CommitId>, Option<String>, Option<&LockedPlugin>),
) -> (
    Vec<ComponentChange>,
    Vec<ComponentUpdate>,
    Vec<ComponentChange>,
) {
    let revision = commit.map(ToString::to_string);
    let change = || plugin_change(name, source, revision.clone());
    match existing {
        None => (vec![change()], Vec::new(), Vec::new()),
        Some(existing) if existing.source != *source || table_changed(existing, entry) => {
            let update = plugin_update(
                name,
                (
                    &existing.source,
                    previous.and_then(|previous| previous.revision.clone()),
                    previous.and_then(|previous| previous.version.clone()),
                ),
                (source, revision.clone(), version),
            );
            (Vec::new(), vec![update], Vec::new())
        }
        Some(_) => (Vec::new(), Vec::new(), vec![change()]),
    }
}

/// The refusal of a plugin with skills whose names the agent already uses, with the command that
/// adds it without them when there is one.
fn clash_error(
    cx: &Context,
    request: &AddRequest,
    plugin: &Plugin,
    existing: Option<&PluginEntry>,
    choice: &SkillChoice,
    clashing: &[(&SkillName, &SkillOrigin)],
) -> OpError {
    // A name the plugin lacks would refuse the command shown, so the command leaves it out.
    // Sets, as a hand-written list can be long.
    let has: BTreeSet<&SkillName> = plugin.skills.iter().map(|skill| &skill.name).collect();
    let clashes: BTreeSet<&SkillName> = clashing.iter().map(|(name, _)| *name).collect();
    // The command names the whole choice without the clash. `--skill` and `--exclude-skill` add
    // to a list of their kind, so it is shown only when the table's list of that kind is part of
    // the choice: otherwise, as for a name already in `skills` or one the plugin no longer has,
    // no flag gives the choice. A choice that takes no skill gets no command either.
    let (only, names): (bool, Vec<&SkillName>) = match choice {
        SkillChoice::Except(names) => (
            false,
            names
                .iter()
                .chain(clashing.iter().map(|(name, _)| *name))
                .collect(),
        ),
        SkillChoice::Only(names) => (
            true,
            names
                .iter()
                .filter(|name| !clashes.contains(name))
                .collect(),
        ),
    };
    let names: Vec<&SkillName> = names
        .into_iter()
        .filter(|name| has.contains(name))
        .collect();
    let in_command: BTreeSet<&SkillName> = names.iter().copied().collect();
    let kept = match existing.map(PluginEntry::choice) {
        Some(SkillChoice::Only(listed)) if only => Some(listed),
        Some(SkillChoice::Except(listed)) if !only => Some(listed),
        _ => None,
    }
    .is_none_or(|listed| listed.iter().all(|name| in_command.contains(name)));
    let takes_one = (plugin.skills.iter()).any(|skill| in_command.contains(&skill.name) == only);
    let names: Vec<String> = names.into_iter().map(ToString::to_string).collect();
    let command = (kept && takes_one).then(|| {
        let (skills, exclude_skills) = if only {
            (names, Vec::new())
        } else {
            (Vec::new(), names)
        };
        add_command(
            cx,
            &AddRequest {
                skills,
                exclude_skills,
                ..request.clone()
            },
        )
    });
    let names: Vec<String> = clashing.iter().map(|(name, _)| name.to_string()).collect();
    let issues = clashing.iter().map(|(name, origin)| {
        let line = origin
            .line()
            .map_or_default(|line| format!(" (pandra.toml:{line})"));
        Issue {
            code: IssueCode::SkillDuplicate,
            message: format!("`{name}` is already used by {}{line}", origin.shown(name)),
            details: Some(json!({
                "name": name.as_str(),
                "table": origin.shown(name),
                "line": origin.line(),
            })),
        }
    });
    let error = OpError::new(
        ErrorCode::SourceInvalid,
        format!(
            "the plugin `{}` has skills whose names the agent already uses: {}",
            plugin.name,
            names.join(", ")
        ),
    )
    .with_issues(issues);
    match command {
        Some(command) => error.with_remediation(Remediation {
            command,
            needs_user: true,
            description: "add the plugin without them".to_owned(),
        }),
        None => error,
    }
}

/// What a Git input resolves to.
pub(crate) struct ResolvedGit {
    /// The ref to write.
    pub(crate) git_ref: Option<GitRef>,
    /// The path inside the repository.
    pub(crate) path: Option<String>,
    /// The commit the ref names.
    pub(crate) commit: CommitId,
    /// The full name of the ref the commit was resolved from; `None` for a `rev`.
    pub(crate) full_ref: Option<String>,
    /// A tag with the branch's name, which the branch was preferred to.
    pub(crate) shadowed_tag: Option<String>,
}

/// The warning that the branch `tag` was taken over the tag of the same name, which `--tag`
/// selects.
pub(crate) fn shadowed_tag_warning(tag: &str) -> Issue {
    Issue {
        code: IssueCode::RefAmbiguous,
        message: format!(
            "{} is both a branch and a tag; the branch was taken, and --tag {} selects the tag",
            Untrusted(tag),
            Untrusted(tag)
        ),
        details: Some(json!({ "tag": tag })),
    }
}

/// Resolves the ref a Git input names to the ref to write, the path, the commit, the full name of
/// the ref, and a tag the branch was preferred to, which the caller warns about.
pub(crate) async fn resolve_git_ref(
    cx: &Context,
    net: &Net<'_>,
    url: &GitUrl,
    path: Option<&str>,
    git_ref: Option<&RefHint>,
) -> Result<ResolvedGit, OpError> {
    let path = path.map(str::to_owned);
    let source_shown = url.as_written().to_owned();
    let fetcher = net.fetcher();
    let named = |error: OpError| naming_source(error, &source_shown);
    cx.emit(pandra_protocol::Event::Progress {
        phase: pandra_protocol::Phase::Fetching,
        subject: Some(source_shown.clone()),
    });
    Ok(match git_ref {
        Some(RefHint::Explicit(GitRef::Rev(rev))) => {
            let commit = rev.parse().map_err(|_| {
                OpError::new(
                    ErrorCode::UsageError,
                    format!("{} is not a commit", Untrusted(rev)),
                )
            })?;
            ResolvedGit {
                git_ref: Some(GitRef::Rev(rev.clone())),
                path,
                commit,
                full_ref: None,
                shadowed_tag: None,
            }
        }
        hint => {
            let refs = fetcher
                .list_refs(url)
                .await
                .map_err(|error| named(error.into()))?;
            let tags: BTreeSet<String> = refs.tags.iter().map(|(n, _)| n.clone()).collect();
            let branches: BTreeSet<String> = refs.branches.iter().map(|(n, _)| n.clone()).collect();
            let resolved = resolve_ref_hint(hint, &tags, &branches)
                .map_err(|error| OpError::new(ErrorCode::RefNotFound, error.to_string()))?;
            let commit = commit_of(&refs, resolved.git_ref.as_ref(), &source_shown)?;
            let full_ref = refs.full_name(&want_ref(resolved.git_ref.as_ref())?);
            ResolvedGit {
                git_ref: resolved.git_ref,
                path: path.or(resolved.path),
                commit,
                full_ref,
                shadowed_tag: resolved.shadowed_tag,
            }
        }
    })
}
