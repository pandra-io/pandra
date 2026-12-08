//! The typed error every operation fails with, and how each lower error becomes one.
//!
//! A message is the lower error's `Display` followed by each cause that `source()` returns, joined
//! with `: `; no error type both shows and returns its cause, so each cause appears once. Errors of
//! `pandra-fs` keep paths and values out of their messages, in fields, and are shown here with
//! those fields escaped. Messages escape text from projects; issues carry the exact values in
//! their details.

mod project;

use std::error::Error;
use std::fmt;
use std::path::Path;

use pandra_config::{ConfigError, EditError, SelectError};
use pandra_fs::{Cancelled, DirsError, EnvFlagError, FsError, WalkError, error_chain};
use pandra_git::{CommitError, FetchError, GitError, WorktreeError};
use pandra_package::{Escaped, LayoutError, NameError, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, ErrorObject, Issue, Origin, ReferenceError, RemediationStep, SessionId,
    SessionSelectorError, command_reference,
};
use pandra_proxy::ProxyError;
use pandra_state::{
    ApprovalSubject, EnvironmentError, OlderKind, RecordProblem, SessionError, StoreError,
    StoreRecord, VmStoreError,
};
use serde_json::{Value, json};

use crate::prompt::PromptError;

pub(crate) use project::{ChangedValue, change_issue, over_budget, warning_issue};

/// The exit code of a usage error.
const EXIT_USAGE: u8 = 2;

/// The exit code of an interrupted command: 128 plus the number of `SIGINT`, as shells report it.
const EXIT_INTERRUPTED: u8 = 130;

/// The exit code of any other failure.
const EXIT_FAILURE: u8 = 1;

/// Why an operation failed: a stable code, a message for people, every problem found together,
/// and the steps that fix the failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    code: ErrorCode,
    origin: Origin,
    message: String,
    issues: Vec<Issue>,
    details: Option<Value>,
    remediation: Vec<Remediation>,
    exit_code: Option<u8>,
    /// Whether the error is of an agent the project builds on, whose steps no caller adds to.
    of_agent: bool,
}

/// One step that fixes a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remediation {
    /// The command to run, quoted for a shell only when it is shown.
    pub command: CommandLine,
    /// Whether an AI agent must leave this step to the user.
    pub needs_user: bool,
    /// What the step does.
    pub description: String,
}

impl Remediation {
    /// The step as a document shows it, its command quoted for a shell; no command for an empty
    /// command line, a step that is not one command.
    #[must_use]
    pub fn step(&self) -> RemediationStep {
        RemediationStep {
            command: (!self.command.args().is_empty()).then(|| self.command.render()),
            needs_user: self.needs_user,
            description: self.description.clone(),
        }
    }
}

impl OpError {
    /// A failure of Pandra itself with `code` and `message`, without issues, details, or
    /// remediation. The message shows text from projects, packages, and remote servers only
    /// through [`Untrusted`] or [`Escaped`].
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            origin: Origin::Pandra,
            message: message.into(),
            issues: Vec::new(),
            details: None,
            remediation: Vec::new(),
            exit_code: None,
            of_agent: false,
        }
    }

    /// A usage error with `message`: the command line asks for something Pandra cannot do.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::UsageError, message)
    }

    /// The same error marked as one of an agent the project builds on.
    #[must_use]
    pub(crate) fn of_agent(mut self) -> Self {
        self.of_agent = true;
        self
    }

    /// Whether the error is of an agent the project builds on, not of the project itself.
    pub(crate) fn is_of_agent(&self) -> bool {
        self.of_agent
    }

    /// Adds a problem found together with the others.
    #[must_use]
    pub fn with_issue(mut self, issue: Issue) -> Self {
        self.issues.push(issue);
        self
    }

    /// Adds problems found together with the others.
    #[must_use]
    pub fn with_issues(mut self, issues: impl IntoIterator<Item = Issue>) -> Self {
        self.issues.extend(issues);
        self
    }

    /// The failure with only the issues that `keep` accepts.
    #[must_use]
    pub(crate) fn retain_issues(mut self, keep: impl FnMut(&Issue) -> bool) -> Self {
        self.issues.retain(keep);
        self
    }

    /// Sets the data that belongs to the code, an object.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// Adds `key` to the details, which become an object if they were none.
    #[must_use]
    pub(crate) fn with_detail(mut self, key: &str, value: Value) -> Self {
        let mut details = match self.details.take() {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        details.insert(key.to_owned(), value);
        self.details = Some(Value::Object(details));
        self
    }

    /// Adds the next step that fixes the failure.
    #[must_use]
    pub fn with_remediation(mut self, step: Remediation) -> Self {
        self.remediation.push(step);
        self
    }

    /// Adds `steps`, in order, after the steps the error has.
    #[must_use]
    pub fn with_remediations(mut self, steps: impl IntoIterator<Item = Remediation>) -> Self {
        self.remediation.extend(steps);
        self
    }

    /// The error with each step's command rewritten by `rewrite`, for a front end that knows how
    /// the commands must be started, such as with offline mode left.
    #[must_use]
    pub fn with_commands(mut self, rewrite: impl Fn(&CommandLine) -> CommandLine) -> Self {
        for step in &mut self.remediation {
            step.command = rewrite(&step.command);
        }
        self
    }

    /// Says who failed.
    #[must_use]
    pub fn with_origin(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }

    /// Makes the failed command exit with `code`, as a run whose harness failed exits with the
    /// harness's code.
    #[must_use]
    pub fn with_exit_code(mut self, code: u8) -> Self {
        self.exit_code = Some(code);
        self
    }

    /// The message for people.
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// The rule violations and warnings the failure carries.
    pub(crate) fn issues(&self) -> &[Issue] {
        &self.issues
    }

    /// The steps that fix the failure.
    pub(crate) fn remediation(&self) -> &[Remediation] {
        &self.remediation
    }

    /// The failure without its remediation steps, for a caller whose user cannot take them.
    pub(crate) fn without_remediation(mut self) -> Self {
        self.remediation.clear();
        self
    }

    /// The failure with only the remediation steps `keep` keeps.
    pub(crate) fn retain_remediation(mut self, keep: impl FnMut(&Remediation) -> bool) -> Self {
        self.remediation.retain(keep);
        self
    }

    /// The failure without the table renames its issues suggest and the table its details say to
    /// write, for a caller whose user does not own the project they would edit.
    pub(crate) fn without_renames(mut self) -> Self {
        for issue in &mut self.issues {
            if let Some(Value::Object(details)) = &mut issue.details {
                details.remove("rename_to");
            }
        }
        if let Some(Value::Object(details)) = &mut self.details {
            details.remove("exclude");
        }
        self
    }

    /// The same error with another message.
    pub(crate) fn with_message(mut self, message: String) -> Self {
        self.message = message;
        self
    }

    /// The details, an object with data that belongs to the code.
    pub(crate) fn details(&self) -> Option<&Value> {
        self.details.as_ref()
    }

    /// Whether one of the remediation steps runs exactly `command`.
    pub fn offers(&self, command: &CommandLine) -> bool {
        self.remediation.iter().any(|step| &step.command == command)
    }

    /// The stable identifier of the failure.
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// The `error` object of the JSON output, with each remediation command quoted for a shell.
    pub fn to_error_object(&self) -> ErrorObject {
        ErrorObject {
            code: self.code,
            origin: self.origin,
            message: self.message.clone(),
            issues: self.issues.clone(),
            details: self.details.clone(),
            remediation: self.remediation.iter().map(Remediation::step).collect(),
        }
    }

    /// The exit code of the command that failed: the one given with
    /// [`with_exit_code`](Self::with_exit_code), else 2 for a usage error, 130 when it was
    /// interrupted, and 1 otherwise.
    pub fn exit_code(&self) -> u8 {
        self.exit_code.unwrap_or(match self.code {
            ErrorCode::UsageError => EXIT_USAGE,
            ErrorCode::Interrupted => EXIT_INTERRUPTED,
            _ => EXIT_FAILURE,
        })
    }
}

/// Shows the message.
impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for OpError {}

impl From<GitError> for OpError {
    fn from(error: GitError) -> Self {
        Self::new(git_code(&error), error_chain(&error))
    }
}

impl From<FetchError> for OpError {
    fn from(error: FetchError) -> Self {
        let code = match &error {
            FetchError::Offline { .. } => ErrorCode::OfflineUnavailable,
            FetchError::RefNotFound { .. } => ErrorCode::RefNotFound,
            FetchError::RevisionNotFound { .. } => ErrorCode::RevisionNotFound,
            FetchError::Fetch { .. } | FetchError::Unadvertised { .. } => {
                ErrorCode::SourceUnreachable
            }
            FetchError::Sha256Unsupported { .. } => ErrorCode::NotSupportedYet,
            FetchError::Cancelled => ErrorCode::Interrupted,
            FetchError::TooLarge => ErrorCode::SourceTooLarge,
            FetchError::Git(error) => git_code(error),
        };
        Self::new(code, error_chain(&error))
    }
}

impl From<CommitError> for OpError {
    fn from(error: CommitError) -> Self {
        let code = match &error {
            CommitError::PathNotFound { .. }
            | CommitError::SelectedLink { .. }
            | CommitError::Links { .. }
            | CommitError::InvalidName { .. } => ErrorCode::SourceInvalid,
            CommitError::Submodule { .. } => ErrorCode::SubmoduleUnsupported,
            CommitError::Lfs { .. } => ErrorCode::LfsUnsupported,
            CommitError::TooLarge => ErrorCode::SourceTooLarge,
            CommitError::Object { .. } => ErrorCode::IoError,
            CommitError::Git(git) => git_code(git),
        };
        Self::new(code, error_chain(&error))
    }
}

impl From<WorktreeError> for OpError {
    fn from(error: WorktreeError) -> Self {
        let code = match &error {
            WorktreeError::Git(git) => git_code(git),
            WorktreeError::Protected(_) => ErrorCode::WorkspaceProtected,
            // The worktree went and its branch stayed: the same removal finishes it.
            WorktreeError::BranchKept { .. } => ErrorCode::RemovalIncomplete,
            // The checks before a run report these as issues; seen later, the repository changed
            // while the run started.
            WorktreeError::NoCommit | WorktreeError::BranchExists { .. } => ErrorCode::IoError,
        };
        Self::new(code, error_chain(&error))
    }
}

/// A repository Pandra cannot read as a project's repository is unsupported; any other failure
/// to read it is an I/O error.
fn git_code(error: &GitError) -> ErrorCode {
    match error {
        GitError::WorkTreeElsewhere { .. } => ErrorCode::RepositoryUnsupported,
        GitError::CommandMissing => ErrorCode::GitNotFound,
        GitError::RelativePath { .. } | GitError::Repository { .. } => ErrorCode::IoError,
    }
}

/// A variable of the environment holds a value Pandra does not take, which is found before the
/// command does anything, so it is a usage error.
impl From<EnvFlagError> for OpError {
    fn from(error: EnvFlagError) -> Self {
        let message = format!(
            "{}={}: {}",
            error.name,
            Untrusted(error.value.to_string_lossy()),
            error_chain(&error)
        );
        Self::new(ErrorCode::UsageError, message)
    }
}

/// An edit the configuration's shape does not allow, such as a key below a value.
impl From<EditError> for OpError {
    fn from(error: EditError) -> Self {
        let (EditError::NotATable { key }
        | EditError::ArrayOfTables { key }
        | EditError::NotAList { key }) = &error;
        let message = format!("\"{}\": {}", Untrusted(key), error_chain(&error));
        Self::new(ErrorCode::ConfigurationInvalid, message)
    }
}

/// The options and variables that choose the configuration contradict each other, which is
/// found before the command does anything, so it is a usage error.
impl From<SelectError> for OpError {
    fn from(error: SelectError) -> Self {
        match error {
            SelectError::Flag(error) => error.into(),
            conflict @ SelectError::Conflict { .. } => {
                Self::new(ErrorCode::UsageError, error_chain(&conflict))
            }
        }
    }
}

/// The environment has no home directory, which is found before the command does anything, so
/// it is a usage error.
impl From<DirsError> for OpError {
    fn from(error: DirsError) -> Self {
        Self::new(ErrorCode::UsageError, error_chain(&error))
    }
}

/// `error` about the unusable record of the session `id`, with the step that removes the session
/// unless `problem` is that a newer Pandra wrote the record.
pub(crate) fn with_removal_step(
    error: OpError,
    id: &SessionId,
    problem: &RecordProblem,
) -> OpError {
    if problem.is_removable() {
        error.with_remediation(remove_session_step(id))
    } else {
        error
    }
}

/// The step that removes the session `id`, whose record cannot be used, with `--force`, the only
/// removal that acts on such a record.
fn remove_session_step(id: &SessionId) -> Remediation {
    Remediation {
        command: CommandLine::new([
            "pandra",
            "session",
            "remove",
            "--force",
            id.to_string().as_str(),
        ]),
        // It removes a session the user did not name, with its workspace and harness home.
        needs_user: true,
        description: "remove the session".to_owned(),
    }
}

/// `text` after the path it is about, escaped.
fn at(path: &Path, text: &str) -> String {
    format!("{}: {text}", Escaped(path.display()))
}

impl From<FsError> for OpError {
    fn from(error: FsError) -> Self {
        Self::new(ErrorCode::IoError, at(error.path(), &error_chain(&error)))
    }
}

/// The walk's budget is the package's limits, so running out of it means the package would be
/// too large.
impl From<WalkError> for OpError {
    fn from(error: WalkError) -> Self {
        let text = error_chain(&error);
        let (code, message) = match &error {
            WalkError::TooManyEntries { .. } | WalkError::TooManyBytes { .. } => {
                (ErrorCode::PackageTooLarge, text)
            }
            WalkError::RootIsLink { root, target } => (
                ErrorCode::IoError,
                format!(
                    "{}: {text} to {}",
                    Escaped(root.display()),
                    Escaped(target.display())
                ),
            ),
            WalkError::Links { links } => {
                let links: Vec<String> = links
                    .iter()
                    .map(|link| Escaped(link.display()).to_string())
                    .collect();
                (ErrorCode::IoError, format!("{text}: {}", links.join(", ")))
            }
            WalkError::RootInvalid { root: path }
            | WalkError::RootNotDirectory { root: path }
            | WalkError::IsDirectory { path }
            | WalkError::Unsupported { path, .. }
            | WalkError::Io { path, .. } => (ErrorCode::IoError, at(path, &text)),
        };
        Self::new(code, message)
    }
}

impl From<Cancelled> for OpError {
    fn from(error: Cancelled) -> Self {
        Self::new(ErrorCode::Interrupted, error_chain(&error))
    }
}

impl From<LayoutError> for OpError {
    fn from(error: LayoutError) -> Self {
        Self::new(ErrorCode::PackageInvalid, error_chain(&error))
    }
}

impl From<PromptError> for OpError {
    fn from(error: PromptError) -> Self {
        // An operation asks only when the interaction is `Terminal`, and otherwise reports what it
        // would have asked as an issue of its own, so a prompter without a terminal is a fault in
        // Pandra; the terminal is where it failed, so the I/O code is the closest there is.
        Self::new(ErrorCode::IoError, error_chain(&error))
    }
}

impl From<VmStoreError> for OpError {
    fn from(error: VmStoreError) -> Self {
        match error {
            VmStoreError::CloneUnsupported { path } => Self::new(
                ErrorCode::VmDiskCloneUnsupported,
                "the data directory's volume cannot clone files; move pandra's data directory to an APFS volume",
            )
            .with_details(json!({ "path": path })),
            VmStoreError::Io { path, source } => StoreError::Io { path, source }.into(),
            VmStoreError::Record(error) => error.into(),
        }
    }
}

impl From<StoreError> for OpError {
    fn from(error: StoreError) -> Self {
        let text = error_chain(&error);
        let (code, message) = match &error {
            StoreError::Io { path, .. } | StoreError::Unpack { path, .. } => {
                (ErrorCode::IoError, at(path, &text))
            }
            StoreError::SessionsUnreadable(record) => {
                let error = Self::new(
                    ErrorCode::RecordInvalid,
                    format!(
                        "{}, so no package it may name is deleted",
                        at(&record.path, &text)
                    ),
                );
                // A forced removal of its session removes any record but a newer Pandra's.
                return match &record.removable {
                    Some(id) => error.with_remediation(remove_session_step(id)),
                    None => error,
                };
            }
            // Neither gets a step: a newer Pandra's record needs that Pandra, and `rm` deletes no
            // directory, which Pandra never puts in a record's place.
            StoreError::Newer { record, .. } | StoreError::NotRegular { record, .. } => {
                return Self::new(ErrorCode::RecordInvalid, at(record, &text))
                    .with_details(record_details(record));
            }
            StoreError::InvalidRecord { record, reason } => {
                return unusable_record(record, reason);
            }
            StoreError::Damaged(damaged) => {
                return unusable_record(&damaged.path, &damaged.reason)
                    .with_remediations(delete_record_step(&damaged.path, damaged.kind));
            }
            StoreError::OlderForm(older) => {
                return unusable_record(&older.path, &older.reason)
                    .with_remediation(older_record_step(&older.kind));
            }
            StoreError::Corrupt { .. } => (ErrorCode::StoreCorrupt, text),
            StoreError::NameInUse { .. } => (ErrorCode::NameInUse, text),
            StoreError::NameNotFound { .. } => (ErrorCode::AgentNotFound, text),
            StoreError::NameMoved { .. } => (ErrorCode::NameMoved, text),
            StoreError::InUse { users } => {
                let sessions: Vec<&str> =
                    users.iter().map(|user| user.session_id.as_str()).collect();
                (
                    ErrorCode::PackageInUse,
                    format!("{text}: {}", sessions.join(", ")),
                )
            }
            // Tags and refs come from registries and repositories, so each is shown inert.
            StoreError::SeveralReferences { references } => {
                let shown: Vec<String> = references
                    .iter()
                    .map(|reference| Untrusted(reference).to_string())
                    .collect();
                return Self::new(
                    ErrorCode::SeveralReferences,
                    format!("{text}: {}", shown.join(", ")),
                )
                .with_details(json!({ "references": references }));
            }
            StoreError::ReferenceNotFound { reference } => (
                ErrorCode::AgentNotFound,
                format!("{}: {text}", Untrusted(reference)),
            ),
            StoreError::RecordTooLarge { identity } => (
                ErrorCode::RecordTooLarge,
                format!(
                    "{} has too many pins to record another: its record would pass 4 MiB",
                    Untrusted(identity)
                ),
            ),
        };
        Self::new(code, message)
    }
}

/// The error of a store record that cannot be used, at `path`, with `details.record`. The reason
/// can quote the damaged file, so it is shown inert.
fn unusable_record(path: &Path, reason: &str) -> OpError {
    OpError::new(
        ErrorCode::RecordInvalid,
        format!(
            "{}: the record cannot be used: {}",
            Escaped(path.display()),
            Untrusted(reason)
        ),
    )
    .with_details(record_details(path))
}

/// The `details` of a store record's error: the record's file.
fn record_details(path: &Path) -> Value {
    json!({ "record": path.to_string_lossy() })
}

/// The step that deletes the damaged store record of `kind` at `path`, as the store's layout gave
/// it to the reader, so that it deletes a link and never what the link points to; none for a path
/// that is not UTF-8, which a step's text cannot give as it is, so that a step never names
/// another file.
fn delete_record_step(path: &Path, kind: StoreRecord) -> Option<Remediation> {
    let path = path.to_str()?;
    let description = match kind {
        StoreRecord::Names => {
            "delete the local names' record, which removes every local name; `pandra build` names each project's agent again, and a name `pandra agent load --name` gave needs that command again"
        }
        StoreRecord::Reference => {
            "delete the remote agent's record, which removes its installed reference and pins; `pandra pull` installs it again, and the next fetch for each lockfile pins it again"
        }
        StoreRecord::Approval => "delete the approval, which `pandra agent trust` gives again",
    };
    Some(Remediation {
        command: CommandLine::new(["rm".to_owned(), "--".to_owned(), path.to_owned()]),
        // It deletes what the user did not name.
        needs_user: true,
        description: description.to_owned(),
    })
}

/// The step that removes a store record of an older form, or its entries: `--force` removes what
/// its normal removal would need the record for.
fn older_record_step(kind: &OlderKind) -> Remediation {
    let mut args = vec!["pandra".to_owned(), "agent".to_owned()];
    let description = match kind {
        OlderKind::Names(names) => {
            args.extend(["remove".to_owned(), "--force".to_owned()]);
            args.extend(names.iter().map(ToString::to_string));
            "remove the local names whose entries this version cannot use"
        }
        OlderKind::Reference(identity) => {
            args.extend([
                "remove".to_owned(),
                "--force".to_owned(),
                command_reference(identity),
            ]);
            "remove the remote agent's record, with its installed reference and pins"
        }
        OlderKind::Approval(subject) => {
            args.push("untrust".to_owned());
            args.push(match subject {
                ApprovalSubject::Source(identity) => command_reference(identity),
                ApprovalSubject::Digest(digest) => digest.to_string(),
            });
            "remove the approval"
        }
    };
    Remediation {
        command: CommandLine::new(args),
        // It removes what the user did not name.
        needs_user: true,
        description: description.to_owned(),
    }
}

impl From<SessionError> for OpError {
    fn from(error: SessionError) -> Self {
        let text = error_chain(&error);
        let (code, message) = match error {
            SessionError::Store(error) => return error.into(),
            SessionError::Io { ref path, .. } | SessionError::LockExists { ref path } => {
                (ErrorCode::IoError, at(path, &text))
            }
            SessionError::Invalid { ref path, .. } => (ErrorCode::RecordInvalid, at(path, &text)),
            SessionError::NameTaken { .. } => (ErrorCode::SessionNameTaken, text),
            // A write refused before it reached the file.
            SessionError::WrongLock => (ErrorCode::IoError, text),
        };
        Self::new(code, message)
    }
}

impl From<EnvironmentError> for OpError {
    fn from(error: EnvironmentError) -> Self {
        let text = error_chain(&error);
        match error {
            EnvironmentError::Store(error) => error.into(),
            EnvironmentError::Session(error) => error.into(),
            EnvironmentError::Io { ref path, .. } => Self::new(ErrorCode::IoError, at(path, &text)),
            // Both are refused before anything is written.
            EnvironmentError::InvalidPath { .. } | EnvironmentError::WrongLock => {
                Self::new(ErrorCode::IoError, text)
            }
        }
    }
}

impl From<ConfigError> for OpError {
    fn from(error: ConfigError) -> Self {
        let (code, path) = match &error {
            ConfigError::NamedFileMissing { path, .. } => (ErrorCode::ConfigurationNotFound, path),
            ConfigError::DirectoryMissing { path } => {
                return Self::new(
                    ErrorCode::IoError,
                    format!(
                        "the directory of {} does not exist",
                        Escaped(path.display())
                    ),
                );
            }
            ConfigError::Io { path, .. }
            | ConfigError::Write { path, .. }
            | ConfigError::NotAFile { path } => (ErrorCode::IoError, path),
            ConfigError::Invalid(problem) => return problem.clone().into(),
        };
        Self::new(code, at(path, &error_chain(&error)))
    }
}

/// A reference that cannot be parsed is found before the command does anything, so it is a usage
/// error.
impl From<ReferenceError> for OpError {
    fn from(error: ReferenceError) -> Self {
        Self::new(ErrorCode::UsageError, error_chain(&error))
    }
}

/// A name given on the command line that breaks its grammar is a usage error.
impl From<NameError> for OpError {
    fn from(error: NameError) -> Self {
        Self::new(ErrorCode::UsageError, error_chain(&error))
    }
}

/// Text that is no session selector is found before the command does anything, so it is a usage
/// error.
impl From<SessionSelectorError> for OpError {
    fn from(error: SessionSelectorError) -> Self {
        Self::new(ErrorCode::UsageError, error_chain(&error))
    }
}

/// The secret proxy could not start; the message names what failed.
impl From<ProxyError> for OpError {
    fn from(error: ProxyError) -> Self {
        Self::new(
            ErrorCode::SecretProxyFailed,
            format!(
                "Pandra's secret proxy could not start: {}",
                error_chain(&error)
            ),
        )
    }
}

/// Returns `path` as text, or `path_invalid` when it is not UTF-8: identities and the paths the
/// store records are UTF-8.
pub(crate) fn require_utf8(path: &Path) -> Result<&str, OpError> {
    path.to_str().ok_or_else(|| {
        OpError::new(
            ErrorCode::PathInvalid,
            format!(
                "{}: the path is not valid UTF-8, which identities and recorded paths must be",
                Escaped(path.display())
            ),
        )
    })
}

#[cfg(test)]
mod tests;
