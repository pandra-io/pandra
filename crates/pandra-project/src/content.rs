//! Collecting a project's local content: the parts of the instructions and the prompt,
//! the skills, the bundled servers' directories, and the license files.
//!
//! The project may be a clone of anyone's repository, so no symbolic link is followed, every read
//! counts against one budget, and a directory contributes what Git would.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Component, Path, PathBuf};

use pandra_fs::{
    Budget, EntryType, EnvVars, Visit, WalkError, WalkItem, read_file_no_follow, walk,
};
use pandra_git::Repositories;
use pandra_mcp::NativeForm;
use pandra_package::bundle::MANIFEST;
use pandra_package::{
    FileMode, HOOKS_DIR, Hook, HookRun, ListedEntry, ListedKind, Listing, PackagePath, ServerName,
    SkillName, Tree, skill_name,
};
use pandra_protocol::plugin_header;

use crate::definition::{Content, HookEntry, PluginEntry, Source};
use crate::error::{BuildError, BuildWarning, HookFileProblem, Limit, SourceProblem};
use crate::external::charge_tree;
use crate::ignore_rules::{IgnoreRules, ProjectRules};
use crate::licenses::collect_licenses;
use crate::location::Location;
use crate::plugin::hooks::read_plugin_hooks;
use crate::plugin::{Plugin, PluginError, SKILL_MD, SKILLS_DIR, read_plugin};
use crate::project::{Confinement, Project, Reads};
use crate::text::normalize_part;

/// One part of the instructions or the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartSlot {
    /// A local file or inline text, normalized.
    Ready(String),
    /// A Git or HTTPS source, whose part is fetched separately and takes this place when the
    /// parts are joined.
    External,
}

/// The local content of a project, read and checked, ready to be assembled into a package.
#[derive(Debug, Default)]
pub struct LocalContent {
    /// The skills under `skills/<name>/` and the license and notice files.
    pub tree: Tree,
    /// One slot for each `[[instructions]]` entry, in definition order.
    pub instructions: Vec<PartSlot>,
    /// The slot of `[prompt]`.
    pub prompt: Option<PartSlot>,
    /// The names of the local skills, in definition order.
    pub skills: Vec<SkillName>,
    /// The hooks of the `[[hooks]]` entries, in file order, each running its file below
    /// `hooks/agents/<agent name>/` of the tree.
    pub hooks: Vec<Hook>,
    /// The plugins with a local `path`, read from their directories, in file order; each one's
    /// name is its table's key.
    pub plugins: Vec<Plugin>,
    /// The directory of each bundled server, by the server's name, with its files at the root
    /// of the tree.
    pub bundles: BTreeMap<ServerName, Tree>,
    /// The absolute path of every file read into the package, for provenance.
    pub packaged: Vec<PathBuf>,
    /// The problems that did not stop the collection.
    pub warnings: Vec<BuildWarning>,
}

/// Reads the project's local sources, inline text, bundled servers' directories, and license
/// files.
///
/// Local paths are resolved against the canonical project directory with `..` applied
/// lexically, so `../shared/style` works, and every component a path adds below the deepest
/// directory it shares with the project directory must not be a symbolic link. A skill directory
/// is read without what Git leaves out: `.git` everywhere and, inside a repository, what its
/// ignore rules exclude, and below a nested repository what its own rules exclude, before any
/// other check; `git` reads them in the repositories `repositories` finds, and without `git`
/// only `.git` is left out. Every file read counts
/// against `budget`, which the build shares across all its reads, except that local plugins'
/// directories are read within one budget of their own and only what the package takes of them
/// counts against `budget`: the whole directory of a plugin of which the agent takes a hook, and
/// otherwise the skills taken. External sources only keep their place in the instructions; their
/// skills are not collected here. A bundled server's directory is read as a skill's is.
///
/// # Errors
///
/// [`BuildError::Source`] names the entry whose source is missing, a link, holds links or special
/// files, is not UTF-8 or empty, is not a skill directory, is a directory or a `SKILL.md` that
/// Git's ignore rules exclude, or has a name a package cannot hold, and the bundled server whose
/// directory holds `manifest.json` at its top in any letter case or lacks its entry point;
/// [`BuildError::SkillKeyMismatch`] when a table's key is not its skill's name;
/// [`BuildError::Limits`] when the budget runs out; [`BuildError::Git`] when a repository cannot
/// be read; and [`BuildError::Io`] when the file system fails.
pub fn collect_local(
    project: &Project,
    repositories: &Repositories,
    budget: &mut Budget,
) -> Result<LocalContent, BuildError> {
    let dir = project.dir();
    let confinement = project.confinement();
    let definition = project.definition();
    let mut content = LocalContent::default();

    for (index, part) in definition.instructions().iter().enumerate() {
        let entry = EntryRef::numbered("[[instructions]]", index, part.location);
        let slot = part_slot(
            (dir, confinement),
            &part.content,
            &entry,
            budget,
            &mut content.packaged,
        )?;
        content.instructions.push(slot);
    }
    if let Some(prompt) = definition.prompt() {
        let entry = EntryRef::Definition {
            label: "[prompt]".to_owned(),
            location: prompt.location,
        };
        let slot = part_slot(
            (dir, confinement),
            &prompt.content,
            &entry,
            budget,
            &mut content.packaged,
        )?;
        content.prompt = Some(slot);
    }

    let mut skills = Vec::new();
    for skill in definition.skills() {
        let Source::Local { path } = &skill.source else {
            continue;
        };
        let entry = EntryRef::skill(&skill.name, skill.location);
        let root = skill_root((dir, confinement), path, &entry)?;
        skills.push((skill, LocalSkill { entry, root }));
    }

    let shared = ProjectRules::new(project, repositories);
    for (declared, skill) in &skills {
        let rules = shared.below(&skill.root)?;
        let (name, items) = read_skill(skill, &rules, budget)?;
        check_skill_key(&declared.name, &name, declared.location)?;
        insert_items(
            skill,
            &format!("{SKILLS_DIR}/{name}"),
            items,
            &mut content.tree,
            &mut content.packaged,
        )?;
        content.skills.push(name);
    }
    collect_hooks(project, &shared, budget, &mut content)?;

    content.bundles = local_bundles(&shared, budget, &mut content.packaged)?;

    // The plugins' directories are read within one budget of their own, of the build's size, all
    // of them together, and what the package takes of them counts against the build's budget too:
    // the whole directory of a plugin whose hooks the agent takes, as the build packages it when a
    // hook is taken, and otherwise its skills taken.
    let plugins = local_plugins(&shared, &mut budget.fresh())?;
    for (plugin, root) in plugins {
        let declared = definition
            .plugins()
            .iter()
            .find(|declared| declared.name == plugin.name);
        let packaged_whole = plugin.whole.as_ref().filter(|whole| {
            declared.is_none_or(PluginEntry::takes_hooks)
                && read_plugin_hooks(whole, &plugin).is_ok_and(|hooks| !hooks.taken.is_empty())
        });
        if let Some(whole) = packaged_whole {
            charge_tree(whole, budget)?;
            content.packaged.extend(files_of(whole, &root));
        } else {
            let filter = declared.map(PluginEntry::skill_filter);
            for skill in &plugin.skills {
                if filter
                    .as_ref()
                    .is_some_and(|filter| !filter.takes(&skill.name))
                {
                    continue;
                }
                charge_tree(&skill.tree, budget)?;
                content
                    .packaged
                    .extend(files_of(&skill.tree, &root.join(&skill.path)));
            }
        }
        content.plugins.push(plugin);
    }

    let rules = shared.below(dir)?;
    collect_licenses(dir, &rules, confinement, budget, &mut content)?;
    Ok(content)
}

/// The absolute path of each file of `tree`, which was read from `dir`.
fn files_of<'a>(tree: &'a Tree, dir: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
    tree.iter()
        .filter(|(_, node)| matches!(node, pandra_package::Node::File(_)))
        .map(move |(path, _)| dir.join(path.as_str()))
}

/// Reads the project's `hooks/` directory into `hooks/agents/<agent name>/` of the tree when the
/// definition has a `[[hooks]]` entry, as a local skill's directory is read, and the hook of each
/// entry, after checking that the entry's file is a regular file of the directory with its
/// owner's execute permission. Without an entry, the directory is not read.
fn collect_hooks(
    project: &Project,
    shared: &ProjectRules<'_, '_>,
    budget: &mut Budget,
    content: &mut LocalContent,
) -> Result<(), BuildError> {
    let entries = project.definition().hooks();
    let Some(first) = entries.first() else {
        return Ok(());
    };
    let refused = |hook: &HookEntry, problem| BuildError::HookFile {
        location: hook.location,
        command: hook.command.clone(),
        problem,
    };
    let entry = EntryRef::numbered("[[hooks]]", 0, first.location);
    let project_dir = (project.dir(), project.confinement());
    let root = match resolve(project_dir, HOOKS_DIR, &entry, Reads::Tree) {
        Ok((root, metadata)) if metadata.is_dir() => root,
        Ok(_)
        | Err(BuildError::Source {
            problem: SourceProblem::Missing { .. },
            ..
        }) => return Err(refused(first, HookFileProblem::Missing)),
        Err(error) => return Err(error),
    };
    let rules = shared.below(&root)?;
    let walked = walk(&root, budget, &mut |relative, _| {
        if rules.ignores(relative) {
            Visit::Skip
        } else {
            Visit::Include
        }
    });
    rules.check()?;
    let items = match walked {
        Ok(items) => items,
        // A link that an entry runs is that entry's problem; any other fails the directory.
        Err(WalkError::Links { links }) => {
            let linked = entries.iter().find(|hook| {
                let relative = Path::new(&hook.command).strip_prefix(HOOKS_DIR);
                relative.is_ok_and(|relative| links.iter().any(|link| link == relative))
            });
            return Err(match linked {
                Some(hook) => refused(hook, HookFileProblem::NotRegular),
                None => entry.failure(&root, WalkError::Links { links }),
            });
        }
        Err(error) => return Err(entry.failure(&root, error)),
    };
    // Looked up by path, since a definition may have many entries and the directory many files.
    let found: BTreeMap<&Path, &WalkItem> = items
        .iter()
        .map(|(relative, item)| (relative.as_path(), item))
        .collect();
    let agent_dir = format!("{HOOKS_DIR}/agents/{}", project.definition().name());
    for hook in entries {
        let relative = Path::new(&hook.command)
            .strip_prefix(HOOKS_DIR)
            .expect("a hook's command starts with hooks/");
        match found.get(relative) {
            None => return Err(refused(hook, HookFileProblem::Missing)),
            Some(WalkItem::Dir) => return Err(refused(hook, HookFileProblem::NotRegular)),
            Some(WalkItem::File {
                executable: false, ..
            }) => return Err(refused(hook, HookFileProblem::NotExecutable)),
            Some(WalkItem::File { .. }) => {}
        }
        let path = package_path(&agent_dir, relative, &root.join(relative))
            .map_err(|problem| entry.error(problem))?;
        content.hooks.push(Hook {
            event: hook.event,
            matcher: hook.matcher.clone(),
            run: HookRun::File(path),
            timeout: hook.timeout,
        });
    }
    let dir = LocalSkill { entry, root };
    insert_items(
        &dir,
        &agent_dir,
        items,
        &mut content.tree,
        &mut content.packaged,
    )
}

/// Checks that every local skill can be read as the build reads it: its directory exists, is
/// not a link, and holds a `SKILL.md` with a valid name. Reads only those files, within `budget`.
///
/// # Errors
///
/// [`BuildError::Source`] names the table whose source fails; [`BuildError::SkillKeyMismatch`]
/// when a table's key is not its skill's name; [`BuildError::Limits`] when the budget runs out;
/// and [`BuildError::Io`] when the file system fails.
pub fn check_local_skills(project: &Project, budget: &mut Budget) -> Result<(), BuildError> {
    for skill in project.definition().skills() {
        let Source::Local { path } = &skill.source else {
            continue;
        };
        let entry = EntryRef::skill(&skill.name, skill.location);
        let name = local_skill_name(project, path, &entry, budget)?;
        check_skill_key(&skill.name, &name, skill.location)?;
    }
    Ok(())
}

/// Resolves the local path `written` of the table `label` against the project directory as a
/// local source is resolved: without following a link, and inside the repository a Git project
/// was cloned from.
///
/// # Errors
///
/// [`BuildError::Source`] naming `label` when the path is missing, a link, or not a directory.
pub fn resolve_local_dir(
    project: &Project,
    written: &str,
    label: &str,
    location: Location,
) -> Result<PathBuf, BuildError> {
    let entry = EntryRef::Definition {
        label: label.to_owned(),
        location,
    };
    let (path, metadata) = resolve(
        (project.dir(), project.confinement()),
        written,
        &entry,
        Reads::Directory,
    )?;
    if metadata.is_dir() {
        Ok(path)
    } else {
        Err(entry.error(SourceProblem::Missing { path }))
    }
}

/// Checks that the table `key` holds the skill whose `SKILL.md` says `name`.
///
/// # Errors
///
/// [`BuildError::SkillKeyMismatch`] when they differ.
pub fn check_skill_key(
    key: &SkillName,
    name: &SkillName,
    location: Location,
) -> Result<(), BuildError> {
    if key == name {
        Ok(())
    } else {
        Err(BuildError::SkillKeyMismatch {
            key: key.clone(),
            name: name.clone(),
            location,
        })
    }
}

/// The name the `SKILL.md` of the local skill at `path` gives.
fn local_skill_name(
    project: &Project,
    path: &str,
    entry: &EntryRef,
    budget: &mut Budget,
) -> Result<SkillName, BuildError> {
    let root = skill_root((project.dir(), project.confinement()), path, entry)?;
    let skill_md = root.join(SKILL_MD);
    let file = read_file_no_follow(&skill_md, budget).map_err(|error| match error {
        WalkError::Io { source, .. } if source.kind() == io::ErrorKind::NotFound => {
            entry.error(SourceProblem::NotSkillDirectory { path: root.clone() })
        }
        error => entry.failure(&skill_md, error),
    })?;
    skill_name(&file.contents).map_err(|error| entry.error(SourceProblem::Skill(error)))
}

/// Lists the local source at `root` for skill discovery: its directories and the regular files
/// named `SKILL.md`, without what Git leaves out (as [`collect_local`] reads a skill) and without
/// following or listing any link, so a link elsewhere in the source never stops discovery.
///
/// # Errors
///
/// [`BuildError::AddedSource`] when `root` is missing, a link, not a directory, or excluded by
/// Git's ignore rules, or its own `SKILL.md` is; [`BuildError::Limits`] when the budget runs out; [`BuildError::Git`] when a
/// repository cannot be read; and [`BuildError::Io`] when the file system fails.
pub fn list_local(root: &Path, env: &EnvVars, budget: &mut Budget) -> Result<Listing, BuildError> {
    let entry = EntryRef::Added {
        path: root.to_owned(),
    };
    let root = added_root(root, &entry)?;
    let repositories = Repositories::new(env);
    let rules = IgnoreRules::read(&root, &repositories)?;
    if rules.exclude_all() {
        return Err(entry.error(SourceProblem::Ignored { path: root }));
    }
    // The source is one skill when it holds `SKILL.md`, so one the rules exclude is named rather
    // than leaving the source without a skill.
    let skill_md = root.join(SKILL_MD);
    if rules.ignores(Path::new(SKILL_MD))
        && fs::symlink_metadata(&skill_md).is_ok_and(|meta| meta.is_file())
    {
        return Err(entry.error(SourceProblem::Ignored { path: skill_md }));
    }
    let items = walk(&root, budget, &mut |relative, kind| {
        if rules.ignores(relative) {
            return Visit::Skip;
        }
        let regular_skill_md = || {
            relative.file_name() == Some(OsStr::new(SKILL_MD))
                && fs::symlink_metadata(root.join(relative)).is_ok_and(|meta| meta.is_file())
        };
        match kind {
            EntryType::Dir => Visit::Include,
            EntryType::File if regular_skill_md() => Visit::Include,
            EntryType::File => Visit::Skip,
        }
    });
    rules.check()?;
    let items = items.map_err(|error| entry.failure(&root, error))?;
    let mut entries: Vec<ListedEntry> = items
        .into_iter()
        .filter_map(|(relative, item)| {
            let path = relative.to_str()?.to_owned();
            let kind = match item {
                WalkItem::Dir => ListedKind::Dir,
                WalkItem::File { .. } => ListedKind::File,
            };
            Some(ListedEntry { path, kind })
        })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Listing { entries })
}

/// Reads the local skill directory `root` as [`collect_local`] reads a skill, and returns the
/// name its `SKILL.md` gives with its files at the root of the tree.
///
/// # Errors
///
/// [`BuildError::AddedSource`] when `root` is missing, a link, not a skill directory, excluded by
/// Git's ignore rules (or its `SKILL.md` is), or holds what a package cannot;
/// [`BuildError::Limits`] when the budget runs out; [`BuildError::Git`] when a repository cannot
/// be read; and [`BuildError::Io`] when the file system fails.
pub fn read_local_skill(
    root: &Path,
    env: &EnvVars,
    budget: &mut Budget,
) -> Result<(SkillName, Tree), BuildError> {
    let entry = EntryRef::Added {
        path: root.to_owned(),
    };
    let root = added_root(root, &entry)?;
    let repositories = Repositories::new(env);
    let rules = IgnoreRules::read(&root, &repositories)?;
    let skill = LocalSkill { entry, root };
    let (name, items) = read_skill(&skill, &rules, budget)?;
    let mut tree = Tree::new();
    insert_items(&skill, "", items, &mut tree, &mut Vec::new())?;
    Ok((name, tree))
}

/// Reads the plugins of `project` that have a local `path`, as the build reads them, with the
/// repositories `found` finds.
///
/// # Errors
///
/// [`BuildError::Plugin`] when a directory is no plugin, [`BuildError::PluginKeyMismatch`]
/// when a table's key is not its plugin's name, and the errors of reading a local skill.
pub fn read_local_plugins(
    project: &Project,
    found: &Repositories,
    budget: &mut Budget,
) -> Result<Vec<Plugin>, BuildError> {
    Ok(local_plugins(&ProjectRules::new(project, found), budget)?
        .into_iter()
        .map(|(plugin, _)| plugin)
        .collect())
}

/// Reads the local directory `root`, given to `pandra add`, as a plugin.
///
/// # Errors
///
/// [`BuildError::AddedSource`] when `root` is missing, a link, excluded by Git's ignore rules, or
/// holds what a package cannot; [`BuildError::AddedPlugin`] when it is no plugin;
/// [`BuildError::Limits`], [`BuildError::Git`], and [`BuildError::Io`] as for a skill.
pub fn read_local_plugin(
    root: &Path,
    env: &EnvVars,
    budget: &mut Budget,
) -> Result<Plugin, BuildError> {
    let given = root.to_owned();
    let entry = EntryRef::Added {
        path: root.to_owned(),
    };
    let root = added_root(root, &entry)?;
    let repositories = Repositories::new(env);
    let rules = IgnoreRules::read(&root, &repositories)?;
    local_plugin(entry, &root, &rules, budget, |source| {
        BuildError::AddedPlugin {
            path: given,
            source,
        }
    })
}

/// The local plugins of `project`, each with its canonical directory, in file order; each
/// plugin's name is its table's key.
fn local_plugins(
    shared: &ProjectRules<'_, '_>,
    budget: &mut Budget,
) -> Result<Vec<(Plugin, PathBuf)>, BuildError> {
    let project = shared.project;
    let mut plugins = Vec::new();
    for plugin in project.definition().plugins() {
        let Source::Local { path } = &plugin.source else {
            continue;
        };
        let entry = EntryRef::Definition {
            label: plugin_header(plugin.name.as_str()),
            location: plugin.location,
        };
        let invalid = |source| BuildError::Plugin {
            table: plugin.name.clone(),
            location: plugin.location,
            source,
        };
        let (root, metadata) = resolve(
            (project.dir(), project.confinement()),
            path,
            &entry,
            Reads::Tree,
        )?;
        if !metadata.is_dir() {
            return Err(invalid(PluginError::NotAPlugin));
        }
        let rules = shared.below(&root)?;
        let read = local_plugin(entry, &root, &rules, budget, invalid)?;
        if read.name != plugin.name {
            return Err(BuildError::PluginKeyMismatch {
                key: plugin.name.clone(),
                name: read.name,
                location: plugin.location,
            });
        }
        plugins.push((read, root));
    }
    Ok(plugins)
}

/// Reads the local directory `root`, named by `entry` in errors, as a plugin; `invalid` is the
/// error for a directory that is no plugin.
fn local_plugin(
    entry: EntryRef,
    root: &Path,
    rules: &IgnoreRules<'_>,
    budget: &mut Budget,
    invalid: impl FnOnce(PluginError) -> BuildError,
) -> Result<Plugin, BuildError> {
    let dir = LocalSkill {
        entry,
        root: root.to_owned(),
    };
    let items = read_dir(&dir, rules, budget)?;
    let mut tree = Tree::new();
    insert_items(&dir, "", items, &mut tree, &mut Vec::new())?;
    let fallback = root.file_name().and_then(|name| name.to_str());
    let mut plugin = read_plugin(&tree, fallback).map_err(invalid)?;
    plugin.whole = plugin.has_hooks.then_some(tree);
    Ok(plugin)
}

/// The canonical path of a local source given to `pandra add`, which must not be a link.
fn added_root(path: &Path, entry: &EntryRef) -> Result<PathBuf, BuildError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|source| missing_or_io(entry, path, path, source))?;
    if metadata.is_symlink() {
        return Err(link_error(entry, path.to_owned()));
    }
    fs::canonicalize(path).map_err(|source| BuildError::Io {
        path: path.to_owned(),
        source,
    })
}

/// What errors name: an entry of the definition, or a local source given to `pandra add`.
pub(crate) enum EntryRef {
    /// An entry of the definition.
    Definition { label: String, location: Location },
    /// A local source given to `pandra add`, which the definition does not hold yet.
    Added { path: PathBuf },
}

impl EntryRef {
    /// The entry at `index`, counted from 0, of the array of tables `table`; messages count from
    /// 1, as people do.
    pub(crate) fn numbered(table: &str, index: usize, location: Location) -> Self {
        Self::Definition {
            label: format!("{table} #{}", index + 1),
            location,
        }
    }

    /// The table of the skill `name`, which errors name as `[skills.<name>]`.
    pub(crate) fn skill(name: &SkillName, location: Location) -> Self {
        Self::Definition {
            label: format!("[skills.{name}]"),
            location,
        }
    }

    pub(crate) fn error(&self, problem: SourceProblem) -> BuildError {
        match self {
            Self::Definition { label, location } => BuildError::Source {
                entry: label.clone(),
                location: *location,
                problem,
            },
            Self::Added { path } => BuildError::AddedSource {
                path: path.clone(),
                problem,
            },
        }
    }

    /// The error for `error`, which stopped reading this entry's source at `root`.
    fn failure(&self, root: &Path, error: WalkError) -> BuildError {
        match source_failure(root, error) {
            Ok(problem) => self.error(problem),
            Err(error) => error,
        }
    }
}

/// A local `[skills.<name>]` table whose path is resolved.
struct LocalSkill {
    entry: EntryRef,
    /// The canonical directory.
    root: PathBuf,
}

/// Returns the slot of an instructions entry or the prompt: local files and inline text
/// are read and normalized, and external sources keep their place.
fn part_slot(
    project_dir: (&Path, Option<&Confinement>),
    content: &Content,
    entry: &EntryRef,
    budget: &mut Budget,
    packaged: &mut Vec<PathBuf>,
) -> Result<PartSlot, BuildError> {
    let part = match content {
        Content::Text(text) => normalize_part(text.as_bytes()),
        Content::Source(Source::Local { path }) => {
            let (path, metadata) = resolve(project_dir, path, entry, Reads::Tree)?;
            if metadata.is_dir() {
                return Err(entry.error(SourceProblem::Directory { path }));
            }
            let file =
                read_file_no_follow(&path, budget).map_err(|error| entry.failure(&path, error))?;
            packaged.push(path);
            normalize_part(&file.contents)
        }
        Content::Source(Source::Oci { .. }) => unreachable!("only [base] takes oci"),
        Content::Source(Source::Git { .. } | Source::Https { .. }) => {
            return Ok(PartSlot::External);
        }
    };
    part.map(PartSlot::Ready)
        .map_err(|error| entry.error(error.into()))
}

/// Walks the local directory of `skill` and returns what the walk read; a directory that Git's
/// ignore rules exclude as a whole fails, since nothing of it would be packaged.
fn read_dir(
    skill: &LocalSkill,
    rules: &IgnoreRules<'_>,
    budget: &mut Budget,
) -> Result<Vec<(PathBuf, WalkItem)>, BuildError> {
    let LocalSkill { entry, root, .. } = skill;
    if rules.exclude_all() {
        return Err(entry.error(SourceProblem::Ignored { path: root.clone() }));
    }
    let items = walk(root, budget, &mut |relative, _| {
        if rules.ignores(relative) {
            Visit::Skip
        } else {
            Visit::Include
        }
    });
    rules.check()?;
    items.map_err(|error| entry.failure(root, error))
}

/// Reads the directory of each bundled server of the project, as a skill's directory is read,
/// recording each file read in `packaged`.
fn local_bundles(
    shared: &ProjectRules<'_, '_>,
    budget: &mut Budget,
    packaged: &mut Vec<PathBuf>,
) -> Result<BTreeMap<ServerName, Tree>, BuildError> {
    let project = shared.project;
    let (dir, confinement) = (project.dir(), project.confinement());
    let mut bundles = BTreeMap::new();
    for server in project.definition().mcp_servers() {
        let NativeForm::Bundled { path, entry, .. } = &server.server.form else {
            continue;
        };
        let name = &server.server.name;
        let source = EntryRef::Definition {
            label: format!("[mcp-servers.{name}]"),
            location: server.location,
        };
        let (root, metadata) = resolve((dir, confinement), path, &source, Reads::Tree)?;
        if !metadata.is_dir() {
            return Err(source.error(SourceProblem::Missing { path: root }));
        }
        let rules = shared.below(&root)?;
        let directory = LocalSkill {
            entry: source,
            root,
        };
        let items = read_dir(&directory, &rules, budget)?;
        check_bundle(&directory, entry, &items, &rules)?;
        let mut tree = Tree::new();
        insert_items(&directory, "", items, &mut tree, packaged)?;
        bundles.insert(name.clone(), tree);
    }
    Ok(bundles)
}

/// Refuses what [`read_dir`] read of a bundled server's directory when an entry at its top takes
/// the name `manifest.json` in any letter case, as the package tree folds it, or when the walk did not take the entry point
/// `entry`: Git ignores it, or a directory above it, or it is not there.
fn check_bundle(
    directory: &LocalSkill,
    entry: &str,
    items: &[(PathBuf, WalkItem)],
    rules: &IgnoreRules<'_>,
) -> Result<(), BuildError> {
    let LocalSkill {
        entry: source,
        root,
    } = directory;
    // The package tree's own collision key, so a name such as `manifeſt.json` is refused here
    // rather than colliding with the manifest the build writes.
    let manifest = PackagePath::try_new(MANIFEST)
        .expect("manifest.json is a package path")
        .fold_key();
    let taken = items.iter().find(|(relative, _)| {
        relative.components().count() == 1
            && relative
                .to_str()
                .and_then(|name| PackagePath::try_new(name).ok())
                .is_some_and(|name| name.fold_key() == manifest)
    });
    if let Some((relative, _)) = taken {
        return Err(source.error(SourceProblem::ManifestTaken {
            path: root.join(relative),
        }));
    }
    let entry = Path::new(entry);
    if items.iter().any(|(relative, _)| relative == entry) {
        return Ok(());
    }
    let path = root.join(entry);
    // Git is asked about each directory before what it holds, as the walk asks.
    let mut ancestors: Vec<&Path> = entry.ancestors().collect();
    ancestors.reverse();
    let ignored = ancestors
        .into_iter()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
        .any(|ancestor| rules.ignores(ancestor));
    Err(source.error(if ignored {
        SourceProblem::Ignored { path }
    } else {
        SourceProblem::Missing { path }
    }))
}

/// Walks the skill directory and returns the name its `SKILL.md` gives with what the walk read.
fn read_skill(
    skill: &LocalSkill,
    rules: &IgnoreRules<'_>,
    budget: &mut Budget,
) -> Result<(SkillName, Vec<(PathBuf, WalkItem)>), BuildError> {
    let LocalSkill { entry, root, .. } = skill;
    let items = read_dir(skill, rules, budget)?;
    let skill_md = items.iter().find_map(|(relative, item)| match item {
        WalkItem::File { contents, .. } if relative == Path::new(SKILL_MD) => Some(contents),
        _ => None,
    });
    let not_skill = || {
        let problem = if rules.ignores(Path::new(SKILL_MD)) {
            SourceProblem::Ignored {
                path: root.join(SKILL_MD),
            }
        } else {
            SourceProblem::NotSkillDirectory { path: root.clone() }
        };
        entry.error(problem)
    };
    let name = skill_name(skill_md.ok_or_else(not_skill)?)
        .map_err(|error| entry.error(SourceProblem::Skill(error)))?;
    Ok((name, items))
}

/// Inserts what [`read_skill`] read into `tree` below `prefix`, or at its root when `prefix` is
/// empty, recording each file read in `packaged`.
fn insert_items(
    skill: &LocalSkill,
    prefix: &str,
    items: Vec<(PathBuf, WalkItem)>,
    tree: &mut Tree,
    packaged: &mut Vec<PathBuf>,
) -> Result<(), BuildError> {
    let LocalSkill { entry, root, .. } = skill;
    for (relative, item) in items {
        let path = root.join(&relative);
        let package_path =
            package_path(prefix, &relative, &path).map_err(|problem| entry.error(problem))?;
        let inserted = match item {
            WalkItem::Dir => tree.insert_dir(package_path),
            WalkItem::File {
                contents,
                executable,
            } => {
                packaged.push(path);
                let mode = if executable {
                    FileMode::Executable
                } else {
                    FileMode::Regular
                };
                tree.insert_file(package_path, contents, mode)
            }
        };
        inserted.map_err(|error| entry.error(SourceProblem::Tree(error)))?;
    }
    Ok(())
}

/// The package path `prefix/relative` of the entry at `path`.
fn package_path(prefix: &str, relative: &Path, path: &Path) -> Result<PackagePath, SourceProblem> {
    let relative = relative
        .to_str()
        .ok_or_else(|| SourceProblem::NotUtf8Path {
            path: path.to_owned(),
        })?;
    let joined = if prefix.is_empty() {
        relative.to_owned()
    } else {
        format!("{prefix}/{relative}")
    };
    PackagePath::try_new(&joined).map_err(|error| SourceProblem::InvalidPath {
        path: path.to_owned(),
        problem: error.problem,
    })
}

/// The canonical path of the local skill directory `written`, resolved as [`resolve`] does.
fn skill_root(
    project: (&Path, Option<&Confinement>),
    written: &str,
    entry: &EntryRef,
) -> Result<PathBuf, BuildError> {
    let (root, metadata) = resolve(project, written, entry, Reads::Tree)?;
    if metadata.is_dir() {
        Ok(root)
    } else {
        Err(entry.error(SourceProblem::NotSkillDirectory { path: root }))
    }
}

/// The error for the link at `link`, naming its target, or the error reading the target.
fn link_error(entry: &EntryRef, link: PathBuf) -> BuildError {
    match fs::read_link(&link) {
        Ok(target) => entry.error(SourceProblem::Link { link, target }),
        Err(source) => BuildError::Io { path: link, source },
    }
}

/// Resolves the local path `written` against the canonical project directory without following
/// any link, and returns the canonical path with its metadata. `project_dir` comes with what
/// confines its local paths, when they are confined, and `reads` says how much of the path the
/// build reads, which decides whether an unheld entry inside it refuses it.
///
/// `..` is applied lexically. Every component the path adds below the deepest directory it shares
/// with the project directory, whose own components are canonical, must exist and not be a
/// symbolic link, so a linked directory on the way fails like a linked selected path.
fn resolve(
    (project_dir, confinement): (&Path, Option<&Confinement>),
    written: &str,
    entry: &EntryRef,
    reads: Reads,
) -> Result<(PathBuf, Metadata), BuildError> {
    let mut lexical = project_dir.to_path_buf();
    for component in Path::new(written).components() {
        match component {
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(name) => lexical.push(name),
            // `.` adds nothing, and the definition accepts only relative paths.
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if let Some(confinement) = confinement {
        if !lexical.starts_with(&confinement.boundary) {
            return Err(entry.error(SourceProblem::OutsideCheckout { path: lexical }));
        }
        if let Some(left) = confinement.unheld_at(&lexical, reads) {
            return Err(entry.error(SourceProblem::Unheld(left.error())));
        }
    }

    let shared = lexical
        .components()
        .zip(project_dir.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut current: PathBuf = lexical.components().take(shared).collect();
    for component in lexical.components().skip(shared) {
        current.push(component);
        let metadata = fs::symlink_metadata(&current)
            .map_err(|source| missing_or_io(entry, &lexical, &current, source))?;
        if metadata.is_symlink() {
            return Err(link_error(entry, current));
        }
    }

    // Without links on the way, the canonical path differs at most in the letter case a
    // case-insensitive file system ignores; it is the spelling Git's work tree uses.
    let io_error = |source| BuildError::Io {
        path: lexical.clone(),
        source,
    };
    let canonical = fs::canonicalize(&lexical).map_err(io_error)?;
    let metadata = fs::symlink_metadata(&canonical).map_err(io_error)?;
    Ok((canonical, metadata))
}

/// The error for `source`, which reading `failed` on the way to the source's `path` returned:
/// the source is missing when a component does not exist or is not a directory.
fn missing_or_io(entry: &EntryRef, path: &Path, failed: &Path, source: io::Error) -> BuildError {
    match source.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            entry.error(SourceProblem::Missing {
                path: path.to_owned(),
            })
        }
        _ => BuildError::Io {
            path: failed.to_owned(),
            source,
        },
    }
}

/// Sorts a failure to read the source at `root` into a problem of the source, or a failure of the
/// budget or the file system.
pub(crate) fn source_failure(root: &Path, error: WalkError) -> Result<SourceProblem, BuildError> {
    // A walk reports the entries below `root` relative to it; a file read reports its own
    // absolute path, which `join` keeps as it is.
    Ok(match error {
        WalkError::RootIsLink { root, target } => SourceProblem::Link { link: root, target },
        // Once resolved, only the file system root has no name, and it is a directory.
        WalkError::RootInvalid { root } | WalkError::RootNotDirectory { root } => {
            SourceProblem::NotSkillDirectory { path: root }
        }
        WalkError::IsDirectory { path } => SourceProblem::Directory { path },
        WalkError::Links { links } => {
            SourceProblem::Links(links.iter().map(|link| root.join(link)).collect())
        }
        WalkError::Unsupported { path, kind } => SourceProblem::Unsupported {
            path: root.join(path),
            kind,
        },
        WalkError::TooManyEntries { limit } => {
            return Err(BuildError::Limits {
                exceeded: Limit::Entries(limit),
            });
        }
        WalkError::TooManyBytes { limit } => {
            return Err(BuildError::Limits {
                exceeded: Limit::Bytes(limit),
            });
        }
        WalkError::Io { path, source } => return Err(BuildError::Io { path, source }),
    })
}
