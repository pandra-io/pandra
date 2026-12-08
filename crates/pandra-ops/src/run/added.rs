//! The instructions and skills that Pandra adds to the agent's: the user's own `AGENTS.md` and
//! `skills/` beside the configuration file, and the harness's own files of the user's home and of
//! the repository. The preflight reads and prepares them once, so a broken file fails the run
//! before anything starts and a skill that cannot be used is left out with a warning.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_config::{Resolved, RunSettings, SetBy};
use pandra_fs::error_chain;
use pandra_git::RepositoryRoot;
use pandra_harness::{
    Adapter, FileSet, Instructions, PrepareError, PreparedSkill, WorkspaceItems, prepare_skill,
};
use pandra_package::{
    Digest, Escaped, INSTRUCTIONS, Limits, Manifest, Package, SkillName, Tree, Untrusted,
};
use pandra_project::{TextError, join_parts, normalize_part};
use pandra_protocol::{
    AddedFiles, AddedRun, AddedSource, Event, FoundFiles, InstructionsMode, InteractionMode, Issue,
    IssueCode, LeftOutFile, LeftOutReason, Planned, PlannedAdded, RecordedInstructions,
};
use pandra_state::{SessionRecord, WorkspaceKind, WorkspaceRecord};
use serde_json::{Value, json};

mod guide;
mod instruction_files;
mod preload;

pub(crate) use instruction_files::Project;
use instruction_files::{Found, LeftOut, find, not_utf8, read, unreadable};
pub(crate) use preload::Preloads;

use super::dry_run::{origin, planned};
use super::ownership::new_session::PlannedWorkspace;
use super::workspace::quest_workspace;
use super::{PreflightMode, RunRequest, WorkspaceChoice};
use crate::approval::removed_item;
use crate::harness::adapter_for;
use crate::problems::{Problems, issue};
use crate::skill::{SKILL_DIRECTORY, wants_pandra_skill};
use crate::sources::skill_name_of;
use crate::{Context, OpError};

/// The Pandra-level instructions, beside the configuration file.
const AGENTS_MD: &str = "AGENTS.md";

/// The directory of the Pandra-level skills, beside the configuration file.
const SKILLS_DIR: &str = "skills";

/// The file that makes a directory below `skills/` a skill.
const SKILL_MD: &str = "SKILL.md";

/// The identity setting that maps each instruction source to the hex SHA-256 of its text.
const INSTRUCTIONS_SETTING: &str = "added_instructions";

/// The identity setting that maps each Pandra-level skill to the digest of its prepared files.
const SKILLS_SETTING: &str = "pandra_skills";

/// The identity setting that holds the preloaded skills' names and the digest of their text.
const PRELOADS_SETTING: &str = "preloaded_skills";

/// The text one instruction source gives a run.
#[derive(Debug, Clone)]
pub(crate) struct AddedText {
    pub(crate) source: AddedSource,
    /// The files it was read from, in order.
    pub(crate) paths: Vec<PathBuf>,
    /// Each file's text, normalized as a part of the instructions.
    pub(crate) parts: Vec<String>,
    /// The hex SHA-256 of the parts joined.
    pub(crate) sha256: String,
}

impl AddedText {
    fn new(source: AddedSource, paths: Vec<PathBuf>, parts: Vec<String>) -> AddedText {
        AddedText {
            source,
            paths,
            sha256: Digest::sha256(join_parts(&parts).as_bytes()).hex(),
            parts,
        }
    }
}

/// What the sources add to a run.
#[derive(Debug, Clone)]
pub(crate) struct Added {
    /// The text of each instruction source that gives any: `skill-guide`, `home`, `pandra`, then
    /// `repo`.
    pub(crate) instructions: Vec<AddedText>,
    /// The Pandra-level skills, prepared as a package's skills are, in byte order of their names.
    pub(crate) skills: Vec<PreparedSkill>,
    /// A `pandra_skill_invalid` warning for each skill left out, and an
    /// `instructions_file_skipped` warning for each instruction file left out.
    pub(crate) warnings: Vec<Issue>,
    /// Where the instructions come from, as resolved.
    pub(crate) instruction_sources: Resolved<Vec<AddedSource>>,
    /// Where the skills come from, as resolved.
    pub(crate) skill_sources: Resolved<Vec<AddedSource>>,
    /// The files each instruction source finds, the Pandra-level skills, and the user's skills
    /// directory, listed in a dry run only.
    pub(crate) files: AddedFiles,
    /// The files the chosen instruction sources leave out, listed in a dry run only.
    pub(crate) left_out: Vec<LeftOutFile>,
    /// The files the harness reads in a repository; `None` without an adapter.
    pub(crate) repo_files: Option<FileSet>,
    /// The skills the run preloads, whose text follows the agent's own instructions.
    pub(crate) preloads: Preloads,
    /// Where the preloads come from: the key that chose `preload-skills`, or the session on a
    /// resume.
    pub(crate) preload_origin: SetBy,
    /// The run's adapter, which tells which text it would not take as written; `None` without
    /// one.
    pub(crate) adapter: Option<&'static dyn Adapter>,
    /// How the run talks to the harness.
    pub(crate) interaction: InteractionMode,
    /// What the harness would load from the workspace on its own, as the workspace scan found it.
    pub(crate) workspace: WorkspaceItems,
}

impl Added {
    /// What a record says of the instructions: each source's paths and digest.
    pub(crate) fn recorded_instructions(&self) -> Vec<RecordedInstructions> {
        self.instructions
            .iter()
            .map(|text| RecordedInstructions {
                source: text.source,
                paths: text
                    .paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect(),
                sha256: text.sha256.clone(),
            })
            .collect()
    }

    /// Reads the repository's instruction files in `project` when the instruction sources hold
    /// `repo`, after the Pandra-level text. A dry run lists a file it cannot use as a problem.
    ///
    /// # Errors
    ///
    /// In a run, `configuration_invalid` naming a file that cannot be read or is not UTF-8.
    pub(crate) fn read_repo(
        &mut self,
        project: Option<&Project>,
        mode: PreflightMode,
        problems: &mut Problems,
    ) -> Result<(), OpError> {
        let (Some(project), Some(files)) = (project, self.repo_files) else {
            return Ok(());
        };
        self.read_source(AddedSource::Repo, mode, problems, || {
            find(project.dirs(), &files, Some(project.root()))
        })
    }

    /// Reads the files `find` finds for `source` when it is chosen; a dry run lists them unread
    /// otherwise, and a run does not look for them. A dry run lists a chosen source's files that
    /// give text, or every file it found when none does.
    fn read_source(
        &mut self,
        source: AddedSource,
        mode: PreflightMode,
        problems: &mut Problems,
        find: impl FnOnce() -> Found,
    ) -> Result<(), OpError> {
        let dry_run = mode == PreflightMode::DryRun;
        if !self.instruction_sources.value.contains(&source) {
            if dry_run {
                self.list(source, &find().paths());
            }
            return Ok(());
        }
        let found = find();
        let paths = found.paths();
        let mut read = or_problem(read(found), mode, problems)?;
        self.leave_out_undeliverable(&mut read);
        self.warnings.extend(
            read.left_out
                .iter()
                .filter(|left_out| left_out.reason.warns())
                .map(|left_out| file_left_out(source, left_out)),
        );
        if dry_run {
            self.left_out
                .extend(read.left_out.iter().map(|left_out| LeftOutFile {
                    source,
                    path: left_out.path.to_string_lossy().into_owned(),
                    reason: left_out.reason,
                }));
        }
        if dry_run {
            // The files that give text; a source that gives none lists what it found.
            self.list(
                source,
                read.text.as_ref().map_or(&paths, |text| &text.paths),
            );
        }
        if let Some(text) = read.text {
            self.instructions
                .push(AddedText::new(source, text.paths, text.parts));
        }
        Ok(())
    }

    /// Moves each file of `read` whose text the harness would not take as written in the run to
    /// its files left out.
    fn leave_out_undeliverable(&self, read: &mut instruction_files::Read) {
        let (Some(adapter), Some(text)) = (self.adapter, read.text.take()) else {
            return;
        };
        let (mut parts, mut paths) = (Vec::new(), Vec::new());
        for (part, path) in text.parts.into_iter().zip(text.paths) {
            if adapter
                .undeliverable_instructions(part.as_bytes(), self.interaction)
                .is_some()
            {
                read.left_out.push(LeftOut {
                    path,
                    reason: LeftOutReason::Undeliverable,
                });
            } else {
                parts.push(part);
                paths.push(path);
            }
        }
        read.text = (!parts.is_empty()).then_some(instruction_files::SourceText { parts, paths });
    }

    /// Lists the files `source` finds, when it finds any.
    fn list(&mut self, source: AddedSource, paths: &[PathBuf]) {
        if !paths.is_empty() {
            self.files.instructions.push(FoundFiles {
                source,
                paths: paths
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect(),
            });
        }
    }

    /// What a dry run shows: the sources with their origins, the instructions, the skills, what
    /// preparing them removes, and the files that exist.
    pub(crate) fn planned(&self) -> PlannedAdded {
        PlannedAdded {
            instruction_sources: planned(&self.instruction_sources),
            skill_sources: planned(&self.skill_sources),
            instructions: self.recorded_instructions(),
            skills: self.skill_names(),
            removed: self
                .skills
                .iter()
                .flat_map(|skill| &skill.removals)
                .map(removed_item)
                .collect(),
            files: self.files.clone(),
            left_out: self.left_out.clone(),
            preload_skills: Planned {
                value: self.preloads.planned(),
                origin: origin(&self.preload_origin),
            },
        }
    }

    /// What a run's record says the run got; `first_launch` is the session's first launch's
    /// instructions, on a resume whose harness keeps them.
    pub(crate) fn record(&self, first_launch: Vec<RecordedInstructions>) -> AddedRun {
        AddedRun {
            instruction_sources: self.instruction_sources.value.clone(),
            skill_sources: self.skill_sources.value.clone(),
            instructions: self.recorded_instructions(),
            first_launch_instructions: first_launch,
            skills: self.skill_names(),
        }
    }

    /// What a resumed run records, including the digests of the first launch's instructions when
    /// its harness keeps them in the session's instructions mode until the conversation is
    /// compacted. Their paths stay in the session's record alone, so a run record holds one
    /// launch's paths, as a first launch's does.
    pub(crate) fn resumed_record(
        &self,
        adapter: &dyn Adapter,
        session: &SessionRecord,
    ) -> AddedRun {
        let mode = session
            .instructions_mode
            .unwrap_or(InstructionsMode::Append);
        let first_launch = if adapter.resume_keeps_instructions(mode) {
            session
                .added_instructions
                .iter()
                .map(|instructions| RecordedInstructions {
                    source: instructions.source,
                    paths: Vec::new(),
                    sha256: instructions.sha256.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.record(first_launch)
    }

    /// The names of the skills, in order.
    fn skill_names(&self) -> Vec<String> {
        self.skills
            .iter()
            .map(|skill| skill.name.to_string())
            .collect()
    }

    /// Warns of each skill and instruction file left out, in a run; a dry run lists them in its
    /// document.
    pub(crate) fn warn(&self, cx: &Context, mode: PreflightMode) {
        if mode == PreflightMode::Run {
            for warning in &self.warnings {
                cx.emit(Event::Warning(warning.clone()));
            }
        }
    }

    /// Whether the sources or the preloads give the run any text.
    pub(crate) fn has_text(&self) -> bool {
        !self.instructions.is_empty() || self.preloads.text.is_some()
    }

    /// The instructions a run of `package` passes in `mode`: the package's file unchanged without
    /// added text, else each source's files, the package's, then the preloaded skills, a blank
    /// line apart; `None` when there are neither.
    pub(crate) fn instructions<'a>(
        &self,
        package: &'a Package,
        mode: InstructionsMode,
    ) -> Option<Instructions<'a>> {
        let file = package.tree().file(INSTRUCTIONS);
        let text = match (!self.has_text(), file) {
            (true, None) => return None,
            (true, Some(file)) => Cow::Borrowed(file.contents()),
            (false, file) => {
                let package_part = file
                    .map(|file| {
                        String::from_utf8_lossy(file.contents())
                            .trim_end()
                            .to_owned()
                    })
                    .filter(|part| !part.is_empty());
                let parts: Vec<String> = self
                    .instructions
                    .iter()
                    .flat_map(|text| text.parts.iter().cloned())
                    .chain(package_part)
                    .chain(self.preloads.text.clone())
                    .collect();
                Cow::Owned(join_parts(&parts).into_bytes())
            }
        };
        Some(Instructions { text, mode })
    }

    /// Marks the settings an environment's identity hashes: each source's instructions, the
    /// prepared contents of each Pandra-level skill, and the preloaded skills' names and text.
    pub(crate) fn mark(&self, settings: &mut BTreeMap<String, Value>) {
        if let Some(text) = &self.preloads.text {
            let names: Vec<&str> = self
                .preloads
                .skills
                .iter()
                .map(|skill| skill.name.as_str())
                .collect();
            let sha256 = Digest::sha256(text.as_bytes()).hex();
            settings.insert(
                PRELOADS_SETTING.to_owned(),
                json!({"names": names, "sha256": sha256}),
            );
        }
        if !self.instructions.is_empty() {
            let instructions = self
                .instructions
                .iter()
                .map(|text| {
                    let source = text.source.as_str().to_owned();
                    (source, Value::String(text.sha256.clone()))
                })
                .collect();
            settings.insert(INSTRUCTIONS_SETTING.to_owned(), Value::Object(instructions));
        }
        if !self.skills.is_empty() {
            let skills = self
                .skills
                .iter()
                .map(|skill| {
                    let digest = skill.files.digest().to_string();
                    (skill.name.to_string(), Value::String(digest))
                })
                .collect();
            settings.insert(SKILLS_SETTING.to_owned(), Value::Object(skills));
        }
    }
}

/// The directory of the Pandra-level files: the configuration file's, as its path is given,
/// without resolving a link to the file; `None` with `--no-config`.
fn pandra_dir(cx: &Context) -> Option<&Path> {
    cx.config_path().and_then(|config| config.path().parent())
}

/// Whether `sources` hold Pandra's own directory.
fn from_pandra(sources: &Resolved<Vec<AddedSource>>) -> bool {
    sources.value.contains(&AddedSource::Pandra)
}

/// Reads the Pandra-level instructions when the instruction sources hold `pandra`: nothing for a
/// missing file or one without text.
///
/// # Errors
///
/// `configuration_invalid` naming the file when it is not UTF-8 or cannot be read.
fn read_instructions(cx: &Context, settings: &RunSettings) -> Result<Option<AddedText>, OpError> {
    let Some(dir) = pandra_dir(cx).filter(|_| from_pandra(&settings.instruction_sources)) else {
        return Ok(None);
    };
    let path = dir.join(AGENTS_MD);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(unreadable(&path, &error)),
    };
    match normalize_part(&bytes) {
        Ok(text) => Ok(Some(AddedText::new(
            AddedSource::Pandra,
            vec![path],
            vec![text],
        ))),
        Err(TextError::Empty) => Ok(None),
        Err(TextError::NotUtf8) => Err(not_utf8(&path)),
    }
}

/// Reads what the sources add to a run of `package`: the skill guide, the home and Pandra-level
/// instructions, each skill prepared, or left out with a warning, and the skills it preloads,
/// which on a resume of `resumed` are the session's own; `read_repo` adds the repository's
/// instructions once the workspace is known. A dry run lists a file it cannot use as a problem and
/// plans without it, and finds the files its sources leave out.
///
/// # Errors
///
/// In a run, `configuration_invalid` naming the file when an instruction file cannot be used or
/// `skills/` cannot be read as a directory; `package_invalid` when a preloaded package skill
/// cannot be prepared; `record_invalid` when the resumed session's kept preload text is missing or
/// not as its record says.
pub(crate) fn read_added(
    cx: &Context,
    settings: &RunSettings,
    (package, interaction): (&Package, InteractionMode),
    resumed: Option<&SessionRecord>,
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<Added, OpError> {
    let manifest = package.manifest();
    let adapter = settings.harness().and_then(adapter_for);
    let files = adapter.map(|adapter| adapter.instruction_files(cx.env_vars(), cx.dirs().home()));
    let mut added = Added {
        instructions: Vec::new(),
        skills: Vec::new(),
        warnings: Vec::new(),
        instruction_sources: settings.instruction_sources.clone(),
        skill_sources: settings.skill_sources.clone(),
        files: AddedFiles::default(),
        left_out: Vec::new(),
        repo_files: files.as_ref().map(|files| files.repo),
        preloads: Preloads::default(),
        preload_origin: settings.preload_skills.origin.clone(),
        adapter,
        interaction,
        workspace: WorkspaceItems::NONE,
    };
    added
        .instructions
        .extend(guide::read(&settings.instruction_sources.value, adapter));
    if let Some(files) = files {
        let home = &files.home;
        added.read_source(AddedSource::Home, mode, problems, || {
            find(std::slice::from_ref(&home.dir), &home.files, None)
        })?;
    }
    let pandra = or_problem(read_instructions(cx, settings), mode, problems)?;
    added.instructions.extend(pandra);
    if let Some(dir) = pandra_dir(cx).filter(|_| from_pandra(&settings.skill_sources)) {
        let (skills, left_out) =
            or_problem(read_skills(&dir.join(SKILLS_DIR), manifest), mode, problems)?;
        added.skills = skills;
        added.warnings.extend(left_out);
    }
    if let Some(record) = resumed {
        // The session's text, whatever the configuration names now; nothing is looked up again.
        added.preloads = Preloads::of_session(cx, record)?;
        added.preload_origin = SetBy::Session;
    } else {
        added.preloads = preload::preloads(
            &settings.preload_skills.value,
            package,
            &added.skills,
            wants_pandra_skill(&manifest.skills),
            adapter,
        )?;
        added.warnings.extend(preload::not_found(
            &added.preloads,
            &settings.preload_skills.origin,
        ));
    }
    if mode == PreflightMode::DryRun {
        let (agents_md, pandra_skills) = pandra_files(cx);
        added.list(AddedSource::Pandra, agents_md.as_slice());
        added.files.pandra_skills = pandra_skills;
        added.files.home_skills = adapter
            .and_then(Adapter::home_skill_dir)
            .map(|dir| cx.dirs().home().join(dir).to_string_lossy().into_owned());
    }
    Ok(added)
}

/// The repository a new run reads: the workspace's project for a directory the user named,
/// the repository a worktree is created from, in a run and a dry run alike, and the shared
/// workspace's as a resume of its session reads it; none for a generated workspace.
///
/// # Errors
///
/// `quest_id_not_found` when the quest whose workspace is shared is gone, and `io_error` and
/// `record_invalid` for its record.
pub(crate) fn run_project(
    cx: &Context,
    request: &RunRequest,
    workspace: Option<&PlannedWorkspace>,
) -> Result<Option<Project>, OpError> {
    let env = cx.env_vars();
    Ok(match (&request.workspace, workspace) {
        (WorkspaceChoice::Worktree, _) => RepositoryRoot::find(cx.current_dir(), env)
            .and_then(RepositoryRoot::owned)
            .and_then(|root| Project::of_workspace(&root, env)),
        (_, Some(PlannedWorkspace::External(dir))) => Project::of_workspace(dir, env),
        (_, Some(PlannedWorkspace::Quest(id))) => {
            resumed_project(cx, &quest_workspace(&cx.sessions()?, id)?.workspace)
        }
        _ => None,
    })
}

/// The repository a resume of `record` reads: its workspace's project, the worktree alone
/// for a worktree, which its agent can change, so the root it reads is never one above it; none
/// for a generated workspace.
pub(crate) fn resumed_project(cx: &Context, record: &WorkspaceRecord) -> Option<Project> {
    let workspace = Path::new(&record.path);
    match record.kind {
        WorkspaceKind::Generated => None,
        WorkspaceKind::External => Project::of_workspace(workspace, cx.env_vars()),
        WorkspaceKind::Worktree(_) => Project::of_worktree(workspace),
    }
}

/// The Pandra-level files that exist, found without reading them: `AGENTS.md`, and the names of
/// the skills in `skills/`, none when that directory cannot be listed. Nothing with
/// `--no-config`.
fn pandra_files(cx: &Context) -> (Option<PathBuf>, Vec<String>) {
    let Some(dir) = pandra_dir(cx) else {
        return (None, Vec::new());
    };
    let agents_md = dir.join(AGENTS_MD);
    let skills = skill_dirs(&dir.join(SKILLS_DIR)).unwrap_or_default();
    (
        agents_md.exists().then_some(agents_md),
        skills
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect(),
    )
}

/// `result`, or in a dry run, nothing with its error listed as a `configuration_invalid` problem.
fn or_problem<T: Default>(
    result: Result<T, OpError>,
    mode: PreflightMode,
    problems: &mut Problems,
) -> Result<T, OpError> {
    match result {
        Err(error) if mode == PreflightMode::DryRun => {
            problems.add(unusable_problem(&error), []);
            Ok(T::default())
        }
        result => result,
    }
}

/// Whether a run under `settings` may get added instructions, for the reports that check
/// `replace` without preparing a run: the skill guide, Pandra-level ones, the harness's own
/// files, or skills to preload, which only a run reads or looks up and these reports cannot know
/// to give no text. An `AGENTS.md` that cannot be used is a
/// `configuration_invalid` problem, which every run fails on, and counts as instructions so it is
/// not reported missing as well.
pub(crate) fn has_added_instructions(
    cx: &Context,
    settings: &RunSettings,
    problems: &mut Problems,
) -> bool {
    let pandra = read_instructions(cx, settings).map_or_else(
        |error| {
            problems.add(unusable_problem(&error), []);
            true
        },
        |text| text.is_some(),
    );
    let sources = &settings.instruction_sources.value;
    let adapter = settings.harness().and_then(adapter_for);
    pandra
        || guide::read(sources, adapter).is_some()
        || sources
            .iter()
            .any(|source| matches!(source, AddedSource::Home | AddedSource::Repo))
        || !settings.preload_skills.value.is_empty()
}

/// The `configuration_invalid` problem of a Pandra-level file that cannot be used.
fn unusable_problem(error: &OpError) -> Issue {
    Issue {
        code: IssueCode::ConfigurationInvalid,
        message: error.message().to_owned(),
        details: None,
    }
}

/// Each directory directly below `dir` that holds a `SKILL.md`, in byte order of its name, as a
/// skill or as the warning that leaves it out; nothing when `dir` is missing.
fn read_skills(
    dir: &Path,
    manifest: &Manifest,
) -> Result<(Vec<PreparedSkill>, Vec<Issue>), OpError> {
    let mut skills = Vec::new();
    let mut left_out = Vec::new();
    for (name, path) in skill_dirs(dir)? {
        match read_skill(&name, &path, manifest) {
            Ok(prepared) => skills.push(prepared),
            Err(reason) => left_out.push(skill_left_out(&name, &path, &reason)),
        }
    }
    Ok((skills, left_out))
}

/// Each directory directly below `dir` that holds a `SKILL.md`, with its name, in byte order of
/// the name; nothing when `dir` is missing.
fn skill_dirs(dir: &Path) -> Result<Vec<(OsString, PathBuf)>, OpError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unreadable(dir, &error)),
    };
    let mut candidates: Vec<(OsString, PathBuf)> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| unreadable(dir, &error))?;
        let path = entry.path();
        // Following a link, as the spec allows at this level; an entry that is not a directory
        // holding a `SKILL.md` is not a skill.
        if path.is_dir() && fs::symlink_metadata(path.join(SKILL_MD)).is_ok() {
            candidates.push((entry.file_name(), path));
        }
    }
    candidates.sort();
    Ok(candidates)
}

/// The skill in the directory `path`, named `name`, prepared; or why it is left out.
fn read_skill(name: &OsString, path: &Path, manifest: &Manifest) -> Result<PreparedSkill, String> {
    let name: SkillName = name
        .to_str()
        .ok_or("its name is not UTF-8")?
        .parse()
        .map_err(|error| format!("its name is not a skill name: {error}"))?;
    if name.as_str() == SKILL_DIRECTORY {
        return Err("its name is Pandra's own skill's".to_owned());
    }
    if let Some(namespace) = manifest.skill_namespaces().get(name.as_str()) {
        return Err(format!(
            "its name is a skill of the agent's plugin {}",
            Untrusted(namespace)
        ));
    }
    // The link to the directory is followed, and no link below it.
    let files = Tree::from_directory(path, &Limits::default())
        .map_err(|error| format!("cannot be read: {}", error_chain(&error)))?;
    let named = skill_name_of(&files)?;
    if named != name {
        return Err(format!(
            "its SKILL.md names it {}, not its directory's name",
            Untrusted(&named)
        ));
    }
    prepare_skill(&name, &files).map_err(|error| match error {
        PrepareError::Skill { source, .. } => {
            format!("cannot be prepared: {}", error_chain(&source))
        }
        PrepareError::Path { source, .. } => format!("has a path that is too long: {source}"),
    })
}

/// The `pandra_skill_invalid` warning for the skill `name` in `path`, left out for `reason`.
fn skill_left_out(name: &OsString, path: &Path, reason: &str) -> Issue {
    let name = name.to_string_lossy();
    issue(
        IssueCode::PandraSkillInvalid,
        format!(
            "Pandra-level skill {} was left out: {reason}",
            Untrusted(&name)
        ),
        json!({"skill": name, "path": path.to_string_lossy()}),
    )
}

/// The `instructions_file_skipped` warning for a file of `source` left out.
fn file_left_out(source: AddedSource, left_out: &LeftOut) -> Issue {
    let path = left_out.path.to_string_lossy();
    issue(
        IssueCode::InstructionsFileSkipped,
        format!(
            "{} instructions file {} was left out: {}",
            source.as_str(),
            Escaped(&path),
            left_out.reason
        ),
        json!({"source": source.as_str(), "path": path}),
    )
}
