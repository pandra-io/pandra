//! `pandra add` and `pandra remove`: editing `pandra.toml` and bringing `pandra.lock` up to date,
//! under the project's lock, the definition written first.

mod base_add;
pub(crate) mod hook;
pub(crate) mod mcp_add;
mod mcp_choose;
mod mcpb;
mod plugin_add;
pub(crate) mod remove;
mod select;

pub(crate) use base_add::oci_source;
use mcp_add::McpAdd;
pub(crate) use mcp_add::{McpInput, derive_name};
pub(crate) use plugin_add::resolve_git_ref;
use select::{pinned_skill, select};

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use pandra_fs::{Budget, NetworkMode};
use pandra_git::{CommitId, RemoteRefs};
use pandra_package::{Materialized, Namespace, SkillName, Untrusted, skill_front_matter};
use pandra_project::{
    AddInput, AddInputError, ComponentRef, ComponentSelector, DEFINITION_FILE, DefinitionEdit,
    EditError, Fate, GitRef, LockMode, Pin, PluginEntry, Project, SkillFilter, SkillOrigin, Source,
    charge_materialized, check_local_skills, check_skill_key, git_input, outside_references,
    parse_add_input, pinned_components, read_local_skill, same_component, url_input,
};
use pandra_protocol::{
    AddDocument, CommandLine, ComponentKind, ComponentUpdate, ErrorCode, SCHEMA_VERSION, SkillTools,
};

use crate::error::over_budget;
use crate::harness::RESERVED_ENV;
use crate::lock::{
    LockUpdate, PendingLock, Prepinned, change, git_ref_text, resolve_lockfile, tools_of,
};
use crate::net::Net;
use crate::plugin::check_added_skills;
use crate::project::lock_project;
use crate::remedy::pandra_command;
use crate::sources::want_ref;
use crate::{Context, OpError, Remediation};

/// Where `pandra add` takes its source from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddSource {
    /// The `SOURCE` argument, with the `--path` beside it.
    Input {
        /// The argument as given.
        text: String,
        /// `--path`.
        path: Option<String>,
        /// `--tag`, `--branch`, or `--rev`, which only `--git` takes: `add` refuses it, showing
        /// the `--git` form of a source that names a repository and no ref.
        git_ref: Option<GitRef>,
    },
    /// `--git URL [--path P] [--tag T | --branch B | --rev R]`.
    Git {
        /// The repository.
        url: String,
        /// `--path`.
        path: Option<String>,
        /// The ref.
        git_ref: Option<GitRef>,
    },
    /// `--mcp INPUT [--method ID] [--name NAME]`; the request's kind is then `mcp_server` and
    /// it names no skills.
    Mcp(McpAdd),
    /// `--mcp FILE.mcpb [--name NAME]`: an MCP Bundle file to convert into a bundled server; the
    /// request's kind is then `mcp_server` and it names no skills.
    McpBundle {
        /// The file, relative to the current directory.
        path: PathBuf,
        /// `--name`: the table name.
        name: Option<pandra_package::ServerName>,
    },
    /// `--url URL [--path MEMBER] [--sha256 HEX]`.
    Url {
        /// The URL.
        url: String,
        /// `--path`.
        path: Option<String>,
        /// `--sha256`.
        sha256: Option<String>,
    },
}

/// What `pandra add` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddRequest {
    /// The source.
    pub source: AddSource,
    /// What kind of component the source is.
    pub kind: ComponentKind,
    /// `--skill`: the skills to take from a source with several, by name or path, or `*`.
    pub skills: Vec<String>,
    /// `--exclude-skill`: skills of the plugin to leave out.
    pub exclude_skills: Vec<String>,
    /// `--no-hooks`: the plugin's table takes none of its hooks.
    pub no_hooks: bool,
}

/// One component `add` selected, with its content and what pins it.
struct Selected {
    source: Source,
    content: Option<Materialized>,
    revision: Option<CommitId>,
    name: Option<SkillName>,
}

/// What `select` found at the selected path.
struct SelectedFrom {
    /// Components to add.
    components: Vec<Selected>,
    /// Whether the path holds a plugin, whose `pandra add --plugin` command `add` shows.
    holds_plugin: bool,
}

impl SelectedFrom {
    /// Components from a path that holds no plugin.
    fn plain(components: Vec<Selected>) -> Self {
        Self {
            components,
            holds_plugin: false,
        }
    }
}

/// Adds a skill, instructions, or the prompt to `pandra.toml` in the current directory
/// and brings `pandra.lock` up to date, pinning what was added to the content it selected.
///
/// # Errors
///
/// `usage_error` or `ref_not_found` for an input that cannot be read; for `--mcp`, the MCP
/// Registry's and the version lookups' errors, `mcp_name_taken`, and the method errors, and for
/// an MCP Bundle file, `source_too_large`, `archive_invalid`, and `source_invalid`;
/// `project_not_found`; `skill_ambiguous` and `skill_not_found` for skills that need or
/// lack a choice; `source_invalid` for a source that is not a skill or a file as the kind needs,
/// a skill whose name another source has, or a table whose key is not its skill's name
/// (`skill_name_mismatch`); `usage_error` for a skill whose source names another `sha256`;
/// `prompt_exists`; and the errors of fetching and writing.
pub async fn add(cx: &Context, request: AddRequest) -> Result<AddDocument, OpError> {
    if let Some(refused) = ref_beside_source(cx, &request) {
        return Err(refused);
    }
    if let AddSource::Mcp(mcp) = &request.source {
        return Box::pin(mcp_add::add_mcp(cx, mcp)).await;
    }
    if let AddSource::McpBundle { path, name } = &request.source {
        return Box::pin(mcpb::add(cx, path, name.as_ref())).await;
    }
    if request.kind == ComponentKind::Plugin {
        return Box::pin(plugin_add::add_plugin(cx, &request)).await;
    }
    if request.kind == ComponentKind::Base {
        return Box::pin(base_add::add_base(cx, &request)).await;
    }
    let input = add_input(cx, &request)?;
    let dir = cx.current_dir();
    let (_lock, project) = lock_project(cx, dir).await?;
    if request.kind == ComponentKind::Prompt && project.definition().prompt().is_some() {
        return Err(edit_error(&EditError::PromptExists));
    }
    // What cannot be edited is refused before anything is fetched or stored.
    let (text, mut edit) = open_definition(dir)?;
    let net = Net::new(cx);
    let mut warnings = Vec::new();
    let SelectedFrom {
        components: selected,
        holds_plugin,
    } = match pinned_skill(cx, &project, &input, &request)? {
        Some(selected) => SelectedFrom::plain(vec![selected]),
        None => select(cx, &net, &project, &input, &request, &mut warnings).await?,
    };

    // Everything that can refuse this command is checked before the first content is kept.
    let mut budget = cx.read_budget();
    check_local_skills(&project, &mut budget)?;
    if request.kind == ComponentKind::Skill {
        check_selected_skills(&project, &selected)?;
        let added: Vec<(SkillName, String)> = selected
            .iter()
            .filter_map(|item| Some((item.name.clone()?, Source::shown(&item.source))))
            .collect();
        check_added_skills(cx, &project, &added, &mut budget)?;
    }

    let names: Vec<SkillName> = selected
        .iter()
        .filter_map(|item| item.name.clone())
        .collect();
    let holds_plugin = holds_plugin && !plugin_tables_hold_any(&project, &names);
    let shared = charged_selection(cx, &selected)?;
    let mut changes = pin_selected(&project, &mut edit, selected, request.kind)?;
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let mut pinned = Prepinned {
        contents: std::mem::take(&mut changes.contents),
        budget: shared,
        ..Prepinned::components(cx, std::mem::take(&mut changes.pinned))
    };
    let holds_plugin =
        holds_plugin && !base_has_any(cx, &net, &project, &mut pinned, &names).await?;
    let pending = Box::pin(resolve_lockfile(
        cx,
        &net,
        &edited_project,
        &LockMode::Sync,
        pinned,
    ))
    .await?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;
    let mut skills = local_tools(cx, &project, &changes.local_skills);
    skills.extend(update.skills);
    Ok(AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added: changes.added,
        updated: changes.updated,
        unchanged: changes.unchanged,
        lockfile: update.changes,
        skills,
        plugins: update.plugins,
        previous_unavailable: update.previous_unavailable,
        base: update.base,
        mcp: None,
        // Built from the request, so that the command keeps the source as it was given; it adds
        // the whole plugin, so the skills the request named are not carried over.
        plugin_command: holds_plugin.then(|| {
            add_command(
                cx,
                &AddRequest {
                    kind: ComponentKind::Plugin,
                    skills: Vec::new(),
                    ..request
                },
            )
            .render()
        }),
        warnings: warnings.into_iter().chain(update.warnings).collect(),
    })
}

/// Whether a plugin table stands in the way of the whole-plugin command for `names`. The
/// command follows `pandra remove NAME` for each skill, which also selects a plugin of that key,
/// so a skill sharing a plugin's key gets no command. A plugin table that leaves a skill out may
/// be this plugin's, whose list `pandra add --plugin` keeps, so following the command would drop
/// the skill: none is shown either.
fn plugin_tables_hold_any(project: &Project, names: &[SkillName]) -> bool {
    let plugins = project.definition().plugins();
    let keys: BTreeSet<&str> = plugins.iter().map(|plugin| plugin.name.as_str()).collect();
    let filters: Vec<SkillFilter<'_>> = plugins.iter().map(PluginEntry::skill_filter).collect();
    names.iter().any(|name| {
        keys.contains(name.as_str()) || filters.iter().any(|filter| !filter.takes(name))
    })
}

/// The budget of the lockfile update that follows the add, with the content in `selected`
/// charged to it: what the command selected and the rest of the update are one operation, read
/// within one budget.
fn charged_selection(cx: &Context, selected: &[Selected]) -> Result<Budget, OpError> {
    let mut budget = cx.read_budget();
    for item in selected {
        if let Some(content) = &item.content {
            charge_materialized(content, &mut budget).map_err(|error| {
                over_budget(error, &Untrusted(&Source::shown(&item.source)).to_string())
            })?;
        }
    }
    Ok(budget)
}

/// Whether the base has a skill of `names` that neither `exclude-skills` leaves out nor a plugin
/// table of the project replaces by its namespace: removing the skill's table brings the base's
/// back, which the plugin's would then clash with.
async fn base_has_any(
    cx: &Context,
    net: &Net<'_>,
    project: &Project,
    pinned: &mut Prepinned,
    names: &[SkillName],
) -> Result<bool, OpError> {
    let report = plugin_add::base_report(cx, net, project, pinned).await?;
    let plugins = project.definition().plugins();
    let replaced = |namespace: Option<&Namespace>| {
        namespace.is_some_and(|namespace| plugins.iter().any(|plugin| plugin.name == *namespace))
    };
    Ok(report.is_some_and(|report| {
        report.skills.iter().any(|skill| {
            !matches!(skill.fate, Fate::LeftOut { .. })
                && !replaced(skill.namespace.as_ref())
                && names.contains(&skill.name)
        })
    }))
}

/// Pins each item of `selected` to its content's digest and adds its table to `edit`, as a
/// component of `kind`; the content itself is kept by the lockfile update, after its checks.
fn pin_selected(
    project: &Project,
    edit: &mut DefinitionEdit,
    selected: Vec<Selected>,
    kind: ComponentKind,
) -> Result<Changes, OpError> {
    let mut changes = Changes::default();
    let mut instructions = project.definition().instructions().len();
    for mut item in selected {
        // Kept by the lockfile update once every check has passed.
        let digest = item.content.take().map(|content| {
            let digest = content.digest();
            changes.contents.push(content);
            digest
        });
        let pin = digest.map(|digest| Pin {
            revision: item.revision.clone(),
            digest,
            registry: None,
        });
        match kind {
            ComponentKind::Skill => {
                let Some(name) = &item.name else {
                    continue;
                };
                add_or_update_skill(project, edit, &item, name, (digest, pin), &mut changes);
            }
            ComponentKind::Instructions => {
                edit.add_instructions(&item.source);
                let component = ComponentRef::Instructions {
                    index: u32::try_from(instructions).unwrap_or(u32::MAX),
                };
                instructions += 1;
                changes.add(component, &item.source, pin);
            }
            ComponentKind::Plugin => unreachable!("add takes --plugin before it selects"),
            ComponentKind::Base => unreachable!("add takes --base before it reads a source"),
            ComponentKind::Hook => unreachable!("add takes --hook before it reads a source"),
            ComponentKind::Prompt | ComponentKind::McpServer => {
                edit.add_prompt(&item.source)
                    .map_err(|error| edit_error(&error))?;
                changes.add(ComponentRef::Prompt, &item.source, pin);
            }
        }
    }
    Ok(changes)
}

/// The tools and hooks of the local skills at `paths`, as `pandra.toml` writes them, and their
/// references to files outside their directories; a skill that cannot be read or whose
/// `SKILL.md` cannot be parsed lists nothing, since the build reports it.
fn local_tools(cx: &Context, project: &Project, paths: &[String]) -> Vec<SkillTools> {
    let mut budget = cx.read_budget();
    paths
        .iter()
        .filter_map(|path| {
            let root = project.dir().join(path);
            let (_, tree) = read_local_skill(&root, cx.env_vars(), &mut budget).ok()?;
            let front_matter = skill_front_matter(tree.file("SKILL.md")?.contents()).ok()?;
            Some(tools_of(&front_matter, None, outside_references(&tree)))
        })
        .collect()
}

/// What `add` changed so far.
#[derive(Default)]
struct Changes {
    added: Vec<pandra_protocol::ComponentChange>,
    updated: Vec<ComponentUpdate>,
    unchanged: Vec<pandra_protocol::ComponentChange>,
    pinned: Vec<(ComponentRef, Pin)>,
    /// The paths of the local skills added, whose tools are listed like those of pinned ones.
    local_skills: Vec<String>,
    /// The content selected, which the lockfile update keeps after its checks.
    contents: Vec<Materialized>,
}

impl Changes {
    /// Records `component`, added from `source`, with its pin when it has one.
    fn add(&mut self, component: ComponentRef, source: &Source, pin: Option<Pin>) {
        self.added
            .push(change(&component, Some(source), pin.as_ref()));
        self.pinned.extend(pin.map(|pin| (component, pin)));
    }
}

/// Refuses, before any content is kept, a selected skill that the definition cannot take: one
/// whose source a table already holds under a key that is not the skill's name or with another
/// `sha256`, and one whose name another source has, a table of the definition or another skill of
/// this selection.
fn check_selected_skills(project: &Project, selected: &[Selected]) -> Result<(), OpError> {
    let mut seen: Vec<(&SkillName, &Source, SkillOrigin)> = project
        .definition()
        .skills()
        .iter()
        .map(|skill| {
            let origin = SkillOrigin::Own {
                location: skill.location,
            };
            (&skill.name, &skill.source, origin)
        })
        .collect();
    for item in selected {
        let Some(name) = &item.name else {
            continue;
        };
        // A table that already holds this source must have the skill's name as its key.
        let holder = project
            .definition()
            .skills()
            .iter()
            .find(|skill| same_component(&skill.source, &item.source));
        if let Some(skill) = holder {
            check_skill_key(&skill.name, name, skill.location)?;
            if let (Source::Https { sha256: old, .. }, Source::Https { sha256: new, .. }) =
                (&skill.source, &item.source)
                && old != new
            {
                return Err(OpError::new(
                    ErrorCode::UsageError,
                    format!(
                        "{} is in pandra.toml with another sha256; change it there",
                        Untrusted(&Source::shown(&skill.source))
                    ),
                ));
            }
        }
        let added = || SkillOrigin::Added {
            source: Source::shown(&item.source),
        };
        match seen.iter().find(|(known, _, _)| *known == name) {
            Some((_, first, origin)) if !same_component(first, &item.source) => {
                return Err(pandra_project::BuildError::SkillDuplicate {
                    name: name.clone(),
                    first: origin.clone(),
                    second: added(),
                    fix: None,
                }
                .into());
            }
            // The table this source already has: `add` updates its ref or leaves it.
            Some(_) => {}
            None => seen.push((name, &item.source, added())),
        }
    }
    Ok(())
}

/// Adds the skill `item` as the table `[skills.<name>]`, or updates that table to the ref of
/// `item`, or leaves an identical table as it is (decision 21). [`check_selected_skills`] has
/// refused a table of this name that holds another source.
fn add_or_update_skill(
    project: &Project,
    edit: &mut DefinitionEdit,
    item: &Selected,
    name: &SkillName,
    (digest, pin): (Option<pandra_package::Digest>, Option<Pin>),
    changes: &mut Changes,
) {
    let existing = project
        .definition()
        .skills()
        .iter()
        .find(|skill| skill.name == *name);
    let Some(skill) = existing else {
        edit.add_skill(name, &item.source);
        let component = ComponentRef::Skill { name: name.clone() };
        changes.add(component, &item.source, pin);
        if let Source::Local { path } = &item.source {
            changes.local_skills.push(path.clone());
        }
        return;
    };
    // The entry keeps its own spelling of the source; only its ref changes.
    let declared = match (&skill.source, &item.source) {
        (Source::Git { url, path, .. }, Source::Git { git_ref, .. }) => Source::Git {
            url: url.clone(),
            path: path.clone(),
            git_ref: git_ref.clone(),
        },
        _ => skill.source.clone(),
    };
    let component = ComponentRef::Skill {
        name: skill.name.clone(),
    };
    if declared == skill.source {
        changes
            .unchanged
            .push(change(&component, Some(&declared), pin.as_ref()));
        return;
    }
    let git_ref = match &declared {
        Source::Git { git_ref, .. } => git_ref.as_ref(),
        _ => None,
    };
    edit.update_git_ref(&component, git_ref);
    let old = old_pin(project, &skill.name);
    changes.updated.push(ComponentUpdate {
        component: ComponentKind::Skill,
        name: Some(name.to_string()),
        index: None,
        source: declared.shown(),
        old_source: skill.source.shown(),
        old_ref: git_ref_text(&skill.source),
        new_ref: git_ref_text(&declared),
        old_version: None,
        new_version: None,
        old_method: None,
        new_method: None,
        old_revision: old.as_ref().and_then(|(revision, _)| revision.clone()),
        new_revision: item.revision.as_ref().map(ToString::to_string),
        old_digest: old.map(|(_, digest)| digest),
        new_digest: digest,
        hook: None,
    });
    changes.pinned.extend(pin.map(|pin| (component, pin)));
}

/// `error` of a name that selects no skill or plugin, or several, with the step that runs `command`
/// (`remove`, or `lock --upgrade`) on the plugin or the base the name stands for, which both
/// select with `--plugin` and `--base`, built with [`pandra_command`]; `verb` says what the step
/// does.
pub(crate) fn flag_steps(
    cx: &Context,
    definition: &pandra_project::Definition,
    selector: &ComponentSelector,
    mut error: OpError,
    (command, verb): (&[&str], &str),
) -> OpError {
    let ComponentSelector::Skill(text) = selector else {
        return error;
    };
    if definition
        .plugins()
        .iter()
        .any(|plugin| plugin.name.as_str() == text)
    {
        // A plugin's key selects the plugin unless a skill has it too, so the name stood for
        // one of those two, and not for the base.
        return error.with_remediation(Remediation {
            command: pandra_command(
                cx,
                command.iter().copied().chain(["--plugin", text.as_str()]),
            ),
            needs_user: false,
            description: format!("{verb} the plugin"),
        });
    }
    if definition
        .base()
        .is_some_and(|base| text == "base" || base.source.shown() == *text)
    {
        error = error.with_remediation(Remediation {
            command: pandra_command(cx, command.iter().copied().chain(["--base"])),
            needs_user: false,
            description: format!("{verb} the base"),
        });
    }
    error
}

/// Reads the request's source as an input of `pandra add`.
pub(crate) fn add_input(cx: &Context, request: &AddRequest) -> Result<AddInput, OpError> {
    let parsed = match &request.source {
        AddSource::Input { text, path, .. } => {
            parse_add_input(text, path.as_deref(), request.kind, cx.current_dir())
        }
        AddSource::Git { url, path, git_ref } => git_input(url, path.as_deref(), git_ref.clone()),
        AddSource::Url { url, path, sha256 } => url_input(url, path.as_deref(), sha256.as_deref()),
        AddSource::Mcp(_) | AddSource::McpBundle { .. } => {
            unreachable!("add takes --mcp before reading a source")
        }
    };
    parsed.map_err(|error| input_error(&error))
}

/// The error of an input `pandra add` cannot read.
fn input_error(error: &AddInputError) -> OpError {
    let code = match error {
        AddInputError::ShortCommit { .. } | AddInputError::RefNotFound { .. } => {
            ErrorCode::RefNotFound
        }
        _ => ErrorCode::UsageError,
    };
    OpError::new(code, error.to_string())
}

/// The refusal of `--tag`, `--branch`, or `--rev` beside `SOURCE`, when `request` has one: the
/// options belong to `--git`, and a source that names a repository without a ref gets the `--git`
/// form that pins it.
fn ref_beside_source(cx: &Context, request: &AddRequest) -> Option<OpError> {
    let AddSource::Input {
        text,
        path,
        git_ref: Some(git_ref),
    } = &request.source
    else {
        return None;
    };
    let (flag, _) = ref_option(git_ref);
    let refusal = |why: &str| {
        OpError::new(
            ErrorCode::UsageError,
            format!("{flag} applies only to --git{why}"),
        )
    };
    // `--base` takes an OCI reference before any other input.
    if request.kind == ComponentKind::Base && !matches!(base_add::oci_source(cx, request), Ok(None))
    {
        return Some(refusal(", and SOURCE is an OCI reference"));
    }
    Some(
        match parse_add_input(text, path.as_deref(), request.kind, cx.current_dir()) {
            Ok(AddInput::Git {
                url,
                path,
                git_ref: None,
            }) => {
                let url = url.to_string();
                // The step runs as printed only when `--git` takes the ref.
                if let Err(error) = git_input(&url, path.as_deref(), Some(git_ref.clone())) {
                    return Some(input_error(&error));
                }
                let named = match git_ref {
                    GitRef::Tag(_) => "tag",
                    GitRef::Branch(_) => "branch",
                    GitRef::Rev(_) => "commit",
                };
                refusal(", not to SOURCE").with_remediation(Remediation {
                    command: add_command(
                        cx,
                        &AddRequest {
                            source: AddSource::Git {
                                url,
                                path,
                                git_ref: Some(git_ref.clone()),
                            },
                            ..request.clone()
                        },
                    ),
                    needs_user: false,
                    description: format!("add the repository at that {named}"),
                })
            }
            // Only a Git URL, which holds no credentials or query, is repeated: an HTTPS URL can
            // carry a signed query.
            Ok(AddInput::Git { .. }) => refusal(", and SOURCE names its ref already"),
            Ok(AddInput::Local { .. }) => refusal(", and SOURCE is a local path"),
            Ok(AddInput::Https { .. }) => refusal(", and SOURCE is an HTTPS download"),
            // The source's own problem, which the options do not change.
            Err(error) => input_error(&error),
        },
    )
}

/// The option of `--git` that names `git_ref`, and its value.
fn ref_option(git_ref: &GitRef) -> (&'static str, &String) {
    match git_ref {
        GitRef::Tag(tag) => ("--tag", tag),
        GitRef::Branch(branch) => ("--branch", branch),
        GitRef::Rev(rev) => ("--rev", rev),
    }
}

/// The command that `request` was, with `--config-file` as every step [`pandra_command`] builds
/// has it, and `--no-config` when this command read no configuration file.
pub(crate) fn add_command(cx: &Context, request: &AddRequest) -> CommandLine {
    let mut command: Vec<String> = Vec::new();
    if cx.no_config_flag() {
        command.push("--no-config".to_owned());
    }
    command.push("add".to_owned());
    let kind = match request.kind {
        ComponentKind::Skill => None,
        ComponentKind::Instructions => Some("--instructions"),
        ComponentKind::Prompt => Some("--prompt"),
        ComponentKind::Plugin => Some("--plugin"),
        ComponentKind::Base => Some("--base"),
        ComponentKind::McpServer => unreachable!("add takes --mcp before reading a source"),
        ComponentKind::Hook => unreachable!("add takes --hook before reading a source"),
    };
    command.extend(kind.map(str::to_owned));
    let mut options: Vec<(&str, &String)> = Vec::new();
    // A source that starts with a dash would read as an option, so it comes last, after `--`.
    let mut last = None;
    match &request.source {
        AddSource::Input { text, path, .. } => {
            if text.starts_with('-') {
                last = Some(text);
            } else {
                command.push(text.clone());
            }
            options.extend(path.iter().map(|path| ("--path", path)));
        }
        AddSource::Git { url, path, git_ref } => {
            options.push(("--git", url));
            options.extend(path.iter().map(|path| ("--path", path)));
            options.extend(git_ref.as_ref().map(ref_option));
        }
        AddSource::Url { url, path, sha256 } => {
            options.push(("--url", url));
            options.extend(path.iter().map(|path| ("--path", path)));
            options.extend(sha256.iter().map(|sha256| ("--sha256", sha256)));
        }
        AddSource::Mcp(_) | AddSource::McpBundle { .. } => {
            unreachable!("add takes --mcp before reading a source")
        }
    }
    options.extend(request.skills.iter().map(|name| ("--skill", name)));
    options.extend(
        request
            .exclude_skills
            .iter()
            .map(|name| ("--exclude-skill", name)),
    );
    for (flag, value) in options {
        // A value that starts with a dash would read as an option of its own.
        if value.starts_with('-') {
            command.push(format!("{flag}={value}"));
        } else {
            command.extend([flag.to_owned(), value.clone()]);
        }
    }
    if request.no_hooks {
        command.push("--no-hooks".to_owned());
    }
    // The command keeps this one's offline mode, so following it fetches nothing new.
    if cx.network() == NetworkMode::Offline {
        command.push("--offline".to_owned());
    }
    if let Some(text) = last {
        command.extend(["--".to_owned(), text.clone()]);
    }
    pandra_command(cx, command)
}

/// The commit `git_ref` names among the remote's refs: the default branch without one.
fn commit_of(
    refs: &RemoteRefs,
    git_ref: Option<&GitRef>,
    source: &str,
) -> Result<CommitId, OpError> {
    let commit = match git_ref {
        Some(GitRef::Rev(rev)) => rev.parse().ok(),
        other => refs.find(&want_ref(other)?).cloned(),
    };
    commit.ok_or_else(|| {
        let missing = git_ref.map_or_else(
            || "a default branch".to_owned(),
            |git_ref| match git_ref {
                GitRef::Tag(name) => format!("the tag {}", Untrusted(name)),
                GitRef::Branch(name) => format!("the branch {}", Untrusted(name)),
                GitRef::Rev(name) => format!("the commit {}", Untrusted(name)),
            },
        );
        OpError::new(
            ErrorCode::RefNotFound,
            format!("{} has no {missing}", Untrusted(source)),
        )
    })
}

/// `path` relative to the project directory with `/`, `..` included, as `pandra.toml` writes
/// a local source.
fn relative_to(project: &Path, path: &Path) -> String {
    let path: PathBuf = path
        .components()
        .filter(|component| *component != Component::CurDir)
        .collect();
    let shared = project
        .components()
        .zip(path.components())
        .take_while(|(a, b)| a == b)
        .count();
    let ups = project.components().count() - shared;
    let mut parts: Vec<String> = vec!["..".to_owned(); ups];
    parts.extend(
        path.components()
            .skip(shared)
            .map(|component| component.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

/// [`relative_to`] for a local source, with the project directory itself as `.`, which has no
/// relative path.
pub(crate) fn local_source_path(project: &Path, path: &Path) -> String {
    let relative = relative_to(project, path);
    if relative.is_empty() {
        ".".to_owned()
    } else {
        relative
    }
}

/// The commit and digest the lockfile pins for the skill `name`.
fn old_pin(
    project: &Project,
    name: &SkillName,
) -> Option<(Option<String>, pandra_package::Digest)> {
    let component = ComponentRef::Skill { name: name.clone() };
    pinned_components(project.definition(), project.lockfile())
        .into_iter()
        .find(|(known, _, _)| *known == component)
        .and_then(|(_, _, pin)| pin)
        .map(|pin| (pin.revision.map(|commit| commit.to_string()), pin.digest))
}

/// The definition's text in `dir` and an edit of it; a definition that cannot be edited is
/// refused before anything is fetched or stored.
fn open_definition(dir: &Path) -> Result<(String, DefinitionEdit), OpError> {
    let text = read_definition(dir)?;
    let edit = DefinitionEdit::open(&text).map_err(|error| edit_error(&error))?;
    Ok((text, edit))
}

fn read_definition(dir: &Path) -> Result<String, OpError> {
    let path = dir.join(DEFINITION_FILE);
    std::fs::read_to_string(&path).map_err(|error| {
        OpError::new(
            ErrorCode::IoError,
            format!(
                "cannot read {}: {error}",
                pandra_package::Escaped(path.display())
            ),
        )
    })
}

/// Ends an add: writes `edited` over the definition in `dir` when it differs from `text`, then the
/// lockfile and the store `pending` holds, as [`PendingLock::write`] does.
async fn write_edit(
    cx: &Context,
    dir: &Path,
    text: &str,
    edited: &str,
    pending: PendingLock,
) -> Result<LockUpdate, OpError> {
    let pending = if edited == text {
        pending
    } else {
        pending.with_definition(dir.join(DEFINITION_FILE), edited.to_owned())
    };
    pending.write(cx).await
}

fn edit_error(error: &EditError) -> OpError {
    let code = match error {
        EditError::PromptExists => {
            return OpError::new(ErrorCode::PromptExists, error.to_string()).with_remediation(
                Remediation {
                    command: CommandLine::new(["pandra", "remove", "--prompt"]),
                    needs_user: true,
                    description: "remove the prompt first; no command replaces one".to_owned(),
                },
            );
        }
        EditError::Invalid { .. } => ErrorCode::ProjectInvalid,
    };
    OpError::new(code, error.to_string())
}
