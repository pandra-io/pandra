//! How the errors of reading, building, and locking a project or a guild become an [`OpError`],
//! with the issues that carry their details, and the issues of lockfile changes and build warnings.

use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use pandra_fs::error_chain;
use pandra_mcp::CompileError;
use pandra_package::{Escaped, Namespace, SkillName, Untrusted};
use pandra_project::{
    BuildError, BuildWarning, ComponentRef, DEFINITION_FILE, DefinitionErrors, DefinitionProblem,
    ExclusionFix, FileProblem, GUILD_FILE, GUILD_LOCKFILE, GuildError, LOCKFILE, LOCKFILE_VERSION,
    Location, LockChange, LockfileError, MAX_PROJECT_FILE_BYTES, NamespaceUse, OmitReason,
    ProjectError, QUEST_FILE, SkillOrigin, SkipReason, UncommittedFile,
};
use pandra_protocol::{CommandLine, ErrorCode, Issue, IssueCode, RemediationStep, plugin_header};
use serde_json::{Map, Value, json};

use super::{OpError, git_code};

/// The spaces between the longest of two names and what follows, so that the lines of a
/// duplicate line up.
const ALIGN_GAP: usize = 3;

/// A path as JSON: exact when it is UTF-8, as project paths are; other bytes become U+FFFD.
fn path_value(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

impl From<ProjectError> for OpError {
    fn from(error: ProjectError) -> Self {
        let (code, issues) = match &error {
            ProjectError::NotFound { .. } => (ErrorCode::ProjectNotFound, Vec::new()),
            ProjectError::Definition(errors) => (
                ErrorCode::ProjectInvalid,
                problem_issues(DEFINITION_FILE, errors.problems()),
            ),
            ProjectError::Lockfile(errors) => (
                ErrorCode::LockfileInvalid,
                problem_issues(LOCKFILE, errors.problems()),
            ),
            ProjectError::NotRegularFile { path } | ProjectError::TooLarge { path } => {
                (project_file_code(path), Vec::new())
            }
            // Identities and recorded paths are UTF-8, so a project directory must be too.
            ProjectError::NotUtf8Path => (ErrorCode::PathInvalid, Vec::new()),
            ProjectError::Io { .. } => (ErrorCode::IoError, Vec::new()),
        };
        Self::new(code, error_chain(&error)).with_issues(issues)
    }
}

impl From<DefinitionErrors> for OpError {
    fn from(errors: DefinitionErrors) -> Self {
        ProjectError::Definition(errors).into()
    }
}

impl From<LockfileError> for OpError {
    fn from(errors: LockfileError) -> Self {
        ProjectError::Lockfile(errors).into()
    }
}

impl From<GuildError> for OpError {
    fn from(error: GuildError) -> Self {
        let message = error_chain(&error);
        match error {
            GuildError::NotFound { searched } => {
                let dirs: Vec<String> = searched
                    .iter()
                    .map(|dir| Escaped(dir.display()).to_string())
                    .collect();
                Self::new(
                    ErrorCode::GuildNotFound,
                    format!("no {GUILD_FILE} found in {}", dirs.join(", ")),
                )
            }
            GuildError::Invalid { path, errors } => {
                // The error's message names the whole path; each issue only the file's name.
                let file = if path.file_name() == Some(OsStr::new(QUEST_FILE)) {
                    QUEST_FILE
                } else {
                    GUILD_FILE
                };
                Self::new(ErrorCode::GuildInvalid, message)
                    .with_issues(problem_issues(file, errors.problems()))
            }
            GuildError::Lockfile { errors, .. } => Self::new(ErrorCode::LockfileInvalid, message)
                .with_issues(problem_issues(GUILD_LOCKFILE, errors.problems())),
            GuildError::Escapes {
                entry, location, ..
            } => Self::new(ErrorCode::GuildInvalid, message).with_issue(leads_out(
                GUILD_FILE,
                location,
                &entry.to_string(),
                &entry.key(),
                "the guild's directory",
            )),
            GuildError::QuestFilesTooLarge {
                quest, location, ..
            } => Self::new(ErrorCode::GuildInvalid, message).with_issue(Issue {
                code: IssueCode::ValueInvalid,
                message: format!(
                    "{GUILD_FILE}:{location}: the file of quest `{quest}` takes the guild's quest files past {MAX_PROJECT_FILE_BYTES} bytes in all"
                ),
                details: Some(json!({
                    "line": location.line,
                    "column": location.column,
                    "key": format!("quests.{quest}.path"),
                })),
            }),
            GuildError::SchemaEscapes(escape) => Self::new(ErrorCode::GuildInvalid, message)
                .with_issue(leads_out(
                    QUEST_FILE,
                    escape.location,
                    &format!(
                        "the `output-schema` of {} of quest `{}`",
                        escape.owner(),
                        escape.quest
                    ),
                    &escape.key,
                    "the quest's directory",
                )),
            GuildError::Unreadable { path, .. } => {
                let code = if path.file_name() == Some(OsStr::new(GUILD_LOCKFILE)) {
                    ErrorCode::LockfileInvalid
                } else {
                    ErrorCode::GuildInvalid
                };
                Self::new(code, message)
            }
        }
    }
}

/// The issue of `what`, written at `location` and `key` of `file`, leading out of `place`.
fn leads_out(file: &str, location: Location, what: &str, key: &str, place: &str) -> Issue {
    Issue {
        code: IssueCode::ValueInvalid,
        message: format!("{file}:{location}: {what} leads out of {place}"),
        details: Some(json!({
            "line": location.line,
            "column": location.column,
            "key": key,
        })),
    }
}

/// The code of a `pandra.toml` or `pandra.lock` that cannot be read as a project file, such as a
/// directory or a file that is too large.
fn project_file_code(path: &Path) -> ErrorCode {
    if path.file_name() == Some(OsStr::new(LOCKFILE)) {
        ErrorCode::LockfileInvalid
    } else {
        ErrorCode::ProjectInvalid
    }
}

/// One issue for each problem of `file`, located as `file:line:column` and with the exact key.
fn problem_issues(file: &str, problems: &[DefinitionProblem]) -> Vec<Issue> {
    problems
        .iter()
        .map(|problem| Issue {
            code: problem.kind.code(),
            message: format!("{file}:{problem}"),
            details: Some(json!({
                "line": problem.location.line,
                "column": problem.location.column,
                "key": (!problem.key.is_empty()).then_some(&problem.key),
            })),
        })
        .collect()
}

impl From<BuildError> for OpError {
    fn from(error: BuildError) -> Self {
        let (code, issues) = match &error {
            BuildError::Source { .. }
            | BuildError::HookFile { .. }
            | BuildError::AddedSource { .. }
            | BuildError::BaseFileCollision { .. }
            | BuildError::HookDirectoryTwice { .. } => (ErrorCode::SourceInvalid, Vec::new()),
            BuildError::SkillDuplicate {
                name,
                first,
                second,
                ..
            } => (
                ErrorCode::SourceInvalid,
                duplicate_issues(name, first, second),
            ),
            BuildError::NamespaceDuplicate { first, second } => {
                (ErrorCode::SourceInvalid, namespace_issues(first, second))
            }
            BuildError::SkillKeyMismatch {
                key,
                name,
                location,
            } => (
                ErrorCode::SourceInvalid,
                vec![rename_issue(
                    IssueCode::SkillNameMismatch,
                    &error,
                    (key.as_str(), name.as_str(), location.line),
                    &format!("[skills.{name}]"),
                )],
            ),
            BuildError::PluginKeyMismatch {
                key,
                name,
                location,
            } => (
                ErrorCode::SourceInvalid,
                vec![rename_issue(
                    IssueCode::PluginNameMismatch,
                    &error,
                    (key.as_str(), name.as_str(), location.line),
                    &plugin_header(name.as_str()),
                )],
            ),
            BuildError::ExcludedMissing {
                table,
                key,
                name,
                location,
                available,
            } => (
                ErrorCode::SourceInvalid,
                vec![Issue {
                    code: IssueCode::ExcludedNotFound,
                    message: format!(
                        "{DEFINITION_FILE}:{}: {}",
                        location.line,
                        error_chain(&error)
                    ),
                    details: Some(json!({
                        "table": table,
                        "key": key,
                        "name": name,
                        "line": location.line,
                        "available": available,
                    })),
                }],
            ),
            BuildError::Plugin { .. } | BuildError::AddedPlugin { .. } => {
                (ErrorCode::PluginInvalid, Vec::new())
            }
            BuildError::Limits { .. } | BuildError::TooLarge { .. } => {
                (ErrorCode::PackageTooLarge, Vec::new())
            }
            BuildError::McpServer { name, error } => (
                ErrorCode::ProjectInvalid,
                compile_issues(name.as_str(), error),
            ),
            BuildError::McpEntryMissing { .. } => (ErrorCode::LockfileStale, Vec::new()),
            BuildError::LockfileStale(staleness) => (
                ErrorCode::LockfileStale,
                staleness
                    .older_version
                    .map(version_issue)
                    .into_iter()
                    .chain(staleness.changes.iter().map(change_issue))
                    .collect(),
            ),
            BuildError::Git(git) => (git_code(git), Vec::new()),
            BuildError::Package(_) | BuildError::Layout(_) => {
                (ErrorCode::PackageInvalid, Vec::new())
            }
            BuildError::Io { .. } => (ErrorCode::IoError, Vec::new()),
        };
        build_error(&error, code, issues)
    }
}

/// The error for `error` with `code` and `issues`, with a duplicate's fix in the details.
fn build_error(error: &BuildError, code: ErrorCode, issues: Vec<Issue>) -> OpError {
    let error_object = OpError::new(code, error_chain(error)).with_issues(issues);
    match error {
        BuildError::SkillDuplicate { fix: Some(fix), .. } => {
            error_object.with_details(exclusion_details(fix))
        }
        _ => error_object,
    }
}

/// One issue for each origin of a skill name used twice: the qualified name, padded so that the
/// two line up, and where it comes from.
fn duplicate_issues(name: &SkillName, first: &SkillOrigin, second: &SkillOrigin) -> Vec<Issue> {
    let width = first
        .qualified(name)
        .len()
        .max(second.qualified(name).len())
        + ALIGN_GAP;
    [first, second]
        .into_iter()
        .map(|origin| {
            let qualified = origin.qualified(name);
            let shown = origin.shown(name);
            // A table and a qualified name are made of validated names; an added source is
            // text a person typed or a repository chose.
            let message = match origin.line() {
                Some(line) => {
                    format!("{qualified:<width$}from {shown} ({DEFINITION_FILE}:{line})")
                }
                None => format!("{qualified:<width$}from {}", Untrusted(&shown)),
            };
            let namespace = match origin {
                SkillOrigin::Plugin { plugin, .. } => Some(plugin.as_str()),
                SkillOrigin::Base { namespace, .. } => namespace.as_ref().map(Namespace::as_str),
                SkillOrigin::Own { .. } | SkillOrigin::Added { .. } => None,
            };
            Issue {
                code: IssueCode::SkillDuplicate,
                message,
                details: Some(json!({
                    "name": name.as_str(),
                    "namespace": namespace,
                    "table": shown,
                    "line": origin.line(),
                })),
            }
        })
        .collect()
}

/// One issue for each table of a namespace used twice, the namespaces padded to line up.
fn namespace_issues(first: &NamespaceUse, second: &NamespaceUse) -> Vec<Issue> {
    let width = first
        .namespace
        .as_str()
        .len()
        .max(second.namespace.as_str().len())
        + ALIGN_GAP;
    [first, second]
        .into_iter()
        .map(|used| Issue {
            code: IssueCode::NamespaceDuplicate,
            message: format!(
                "{:<width$}from {} ({DEFINITION_FILE}:{})",
                used.namespace.as_str(),
                used.table,
                used.location.line
            ),
            details: Some(json!({
                "namespace": used.namespace.as_str(),
                "table": used.table,
                "line": used.location.line,
            })),
        })
        .collect()
}

/// The details of a duplicate's fix: the table to write and the other table that could change.
fn exclusion_details(fix: &ExclusionFix) -> Value {
    let other = fix
        .other
        .as_ref()
        .map(|other| json!({"owner": other.owner, "header": other.header}));
    json!({"exclude": {"owner": fix.owner, "table": fix.table, "other": other}})
}

/// The issue of a table whose key is not the name of what it holds: `error`'s message, the key,
/// the name, the table's line, and the table to write instead.
fn rename_issue(
    code: IssueCode,
    error: &BuildError,
    (key, name, line): (&str, &str, u32),
    rename_to: &str,
) -> Issue {
    Issue {
        code,
        message: error_chain(error),
        details: Some(json!({"key": key, "name": name, "line": line, "rename_to": rename_to})),
    }
}

/// One issue for each reason an MCP server of the definition does not compile, naming the server
/// in `details.server`.
fn compile_issues(server: &str, error: &CompileError) -> Vec<Issue> {
    let issue = |code, reason: String| Issue {
        code,
        message: format!("MCP server \"{server}\": {reason}"),
        details: Some(json!({"server": server})),
    };
    match error {
        CompileError::Unsupported(reasons) => reasons
            .iter()
            .map(|reason| issue(IssueCode::ValueInvalid, reason.to_string()))
            .collect(),
        CompileError::UnknownAdjustment { input } => vec![issue(
            IssueCode::KeyUnknown,
            format!("{error}: {}", Untrusted(input)),
        )],
        CompileError::UnusedInput { input } | CompileError::SecretDefault { input } => vec![issue(
            IssueCode::ValueInvalid,
            format!("{error}: {}", Untrusted(input)),
        )],
        CompileError::Method(_) | CompileError::Bundle(_) => {
            vec![issue(IssueCode::ValueInvalid, error.to_string())]
        }
    }
}

/// The issue of a lockfile at the older version `found`.
pub(crate) fn version_issue(found: u32) -> Issue {
    Issue {
        code: IssueCode::LockfileVersionOlder,
        message: format!(
            "{LOCKFILE} is at version {found}, which an older Pandra wrote; this Pandra writes version {LOCKFILE_VERSION}"
        ),
        details: Some(json!({"found": found, "current": LOCKFILE_VERSION})),
    }
}

/// The issue that reports one difference between `pandra.toml` and `pandra.lock`.
pub(crate) fn change_issue(change: &LockChange) -> Issue {
    let (code, message, details) = match change {
        LockChange::Missing { component } => (
            IssueCode::LockfileEntryMissing,
            format!("{LOCKFILE} has no entry for {}", Component(component)),
            change_details(component, None),
        ),
        LockChange::Unused { component } => (
            IssueCode::LockfileEntryUnused,
            format!(
                "{LOCKFILE} has an entry for {}, which {DEFINITION_FILE} does not have",
                Component(component)
            ),
            change_details(component, None),
        ),
        LockChange::Changed {
            component,
            field,
            declared,
            locked,
        } => {
            let mut details = change_details(component, Some(field));
            if let Value::Object(map) = &mut details {
                map.insert("declared".to_owned(), declared.clone().into());
                map.insert("locked".to_owned(), locked.clone().into());
            }
            (
                IssueCode::LockfileEntryChanged,
                format!(
                    "{} differs from its {LOCKFILE} entry in `{field}`: {} in {DEFINITION_FILE}, {} in {LOCKFILE}",
                    Component(component),
                    ChangedValue(field, declared.as_deref()),
                    ChangedValue(field, locked.as_deref()),
                ),
                details,
            )
        }
    };
    Issue {
        code,
        message,
        details: Some(details),
    }
}

/// A value of a source key in a lockfile mismatch, through [`Untrusted`]: a commit or a SHA-256
/// shortened to 12 characters, as people read them, and `not set` for none. The issue's
/// details carry the full values.
pub(crate) struct ChangedValue<'a>(pub(crate) &'a str, pub(crate) Option<&'a str>);

impl fmt::Display for ChangedValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self(_, None) => f.write_str("not set"),
            Self("rev" | "sha256", Some(value)) => {
                write!(f, "{}", Untrusted(value.get(..12).unwrap_or(value)))
            }
            Self(_, Some(value)) => write!(f, "{}", Untrusted(value)),
        }
    }
}

/// Names a component of the definition, showing text from the project through [`Untrusted`].
struct Component<'a>(&'a ComponentRef);

impl fmt::Display for Component<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            ComponentRef::Skill { name } => write!(f, "[skills.{name}]"),
            // Entries count from 1 in messages, as in the other messages about entries.
            ComponentRef::Instructions { index } => {
                write!(f, "[[instructions]] #{}", u64::from(*index) + 1)
            }
            ComponentRef::Prompt => f.write_str("[prompt]"),
            ComponentRef::McpServer { name } => write!(f, "[mcp-servers.{name}]"),
            ComponentRef::Plugin { name } => f.write_str(&plugin_header(name.as_str())),
            ComponentRef::Base => f.write_str("[base]"),
            ComponentRef::Hook { index } => write!(f, "[[hooks]] #{}", u64::from(*index) + 1),
        }
    }
}

/// The exact values that identify `component`, and the source key that differs, if any.
fn change_details(component: &ComponentRef, field: Option<&str>) -> Value {
    let mut details = Map::new();
    let kind = match component {
        ComponentRef::Skill { name } => {
            details.insert("name".to_owned(), name.as_str().into());
            "skill"
        }
        ComponentRef::Instructions { index } => {
            details.insert("index".to_owned(), (*index).into());
            "instructions"
        }
        ComponentRef::Prompt => "prompt",
        ComponentRef::McpServer { name } => {
            details.insert("name".to_owned(), name.as_str().into());
            "mcp_server"
        }
        ComponentRef::Plugin { name } => {
            details.insert("name".to_owned(), name.as_str().into());
            "plugin"
        }
        ComponentRef::Base => "base",
        ComponentRef::Hook { index } => {
            details.insert("index".to_owned(), (*index).into());
            "hook"
        }
    };
    details.insert("component".to_owned(), kind.into());
    if let Some(field) = field {
        details.insert("field".to_owned(), field.into());
    }
    Value::Object(details)
}

/// The issue that reports `warning`, with the exact path and a reason code in its details.
pub(crate) fn warning_issue(warning: &BuildWarning) -> Issue {
    let (code, details) = match warning {
        BuildWarning::LicenseFileSkipped { path, reason } => (
            IssueCode::LicenseFileSkipped,
            json!({"path": path_value(path), "reason": skip_reason(reason)}),
        ),
        BuildWarning::ProvenanceOmitted { reason } => {
            (IssueCode::ProvenanceOmitted, omit_details(reason))
        }
    };
    Issue {
        code,
        message: error_chain(warning),
        details: Some(details),
    }
}

/// The `snake_case` name of why a license file was left out.
fn skip_reason(reason: &SkipReason) -> &'static str {
    match reason {
        SkipReason::Link { .. } => "link",
        SkipReason::Directory => "directory",
        SkipReason::Unsupported(_) => "unsupported",
        SkipReason::Executable => "executable",
        SkipReason::CaseMismatch => "case_mismatch",
        SkipReason::NotLicenseText => "not_license_text",
        SkipReason::InvalidName => "invalid_name",
        SkipReason::Collision => "collision",
        SkipReason::Unheld(_) => "unheld",
    }
}

/// `details` of `provenance_omitted`: `reason`, and for files every file with its problem and
/// the steps that clear the index marks that keep Git from comparing some of them.
fn omit_details(reason: &OmitReason) -> Value {
    let name = match reason {
        OmitReason::NoCommit => "no_commit",
        OmitReason::NoRemote => "no_remote",
        OmitReason::Files(files) => {
            let listed: Vec<Value> = files
                .iter()
                .map(|file| {
                    let problem = match file.problem {
                        FileProblem::Modified => "modified",
                        FileProblem::AssumeUnchanged => "assume_unchanged",
                        FileProblem::SkipWorktree => "skip_worktree",
                        FileProblem::Untracked => "untracked",
                        FileProblem::Outside => "outside",
                    };
                    json!({"path": path_value(&file.path), "problem": problem})
                })
                .collect();
            let mut details = json!({"reason": "files", "files": listed});
            let steps: Vec<RemediationStep> = [
                (FileProblem::AssumeUnchanged, "assume-unchanged"),
                (FileProblem::SkipWorktree, "skip-worktree"),
            ]
            .into_iter()
            .filter_map(|(problem, mark)| unmark_step(files, problem, mark))
            .collect();
            if !steps.is_empty() {
                details["remediation"] = json!(steps);
            }
            return details;
        }
        OmitReason::NotUtf8Path => "not_utf8_path",
    };
    json!({"reason": name})
}

/// The step that clears `mark` from the files of `files` whose problem is `problem`, one
/// `git update-index` for them all, run in the first one's directory so that it works from any
/// directory; `None` when no such file's path is UTF-8, which a command line is.
fn unmark_step(
    files: &[UncommittedFile],
    problem: FileProblem,
    mark: &str,
) -> Option<RemediationStep> {
    let paths: Vec<&str> = files
        .iter()
        .filter(|file| file.problem == problem)
        .filter_map(|file| file.path.to_str())
        .collect();
    let dir = Path::new(*paths.first()?).parent()?.to_str()?;
    let unmark = format!("--no-{mark}");
    let command = CommandLine::new(
        ["git", "-C", dir, "update-index", unmark.as_str(), "--"]
            .into_iter()
            .chain(paths),
    );
    Some(RemediationStep {
        command: Some(command.render()),
        needs_user: false,
        description: format!("clear the {mark} mark"),
    })
}

/// `error` of charging what was read for `what` (already escaped) to the operation's budget,
/// named as the sources the command reads rather than as the package it builds.
pub(crate) fn over_budget(error: BuildError, what: &str) -> OpError {
    match error {
        BuildError::Limits { exceeded } => OpError::new(
            ErrorCode::PackageTooLarge,
            format!("the sources this command reads, up to {what}, hold more than {exceeded}"),
        ),
        error => error.into(),
    }
}
