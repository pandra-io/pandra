//! `pandra guild`: the commands that list, pin, fetch, approve, prepare, and run the members of
//! the nearest guild, and what they share: opening the guild, checking its lockfile, the
//! reference a pin runs, and the issues a failure is listed as.

pub(crate) mod list;
pub(crate) mod lock;
pub(crate) mod members;
pub(crate) mod profile;
pub(crate) mod ps;
pub(crate) mod pull;
pub(crate) mod quest;
pub(crate) mod quest_inspect;
pub(crate) mod quest_list;
pub(crate) mod quests;
pub(crate) mod remove;
pub(crate) mod run;
pub(crate) mod sync;
pub(crate) mod trust;

pub(crate) use profile::{AppliedProfile, GuildOptions, OpenedGuild};
pub(crate) use quest::{
    QuestWork, Tail, Untold, kept_for_work, protection, readable, sweep_held_quest, sweep_quests,
    tail_waits, unlisted,
};

use std::path::{Path, PathBuf};

use pandra_fs::Budget;
use pandra_package::{Digest, Escaped, Package, Untrusted};
use pandra_project::{
    GUILD_FILE, GUILD_LOCKFILE, Guild, GuildChangeKind, GuildEntry, GuildError, GuildLock,
    LockedBase, Member, Project, Quest, Source, charge_tree, guild_staleness,
};
use pandra_protocol::{
    CommandLine, ErrorCode, GitReference, GuildMemberOutcome, Identity, Issue, IssueCode,
    MemberOutcome, OciReference, command_reference,
};
use pandra_state::{FetchHolder, RemoteRef};
use serde_json::{Value, json};

use crate::agents::AgentPin;
use crate::error::{ChangedValue, over_budget, require_utf8};
use crate::harness::RESERVED_ENV;
use crate::lock::check_fresh as check_project_lock;
use crate::pull::{Fetched, digest_mismatch, pinned_reference, recorded};
use crate::remedy::pandra_command;
use crate::{Context, OpError, Remediation};

/// Finds the guild of the current directory.
///
/// # Errors
///
/// `guild_not_found` naming the directories searched, and `guild_invalid` for a guild file that
/// is invalid or cannot be read.
pub(crate) fn open_guild(cx: &Context) -> Result<Guild, OpError> {
    Ok(Guild::find(cx.current_dir(), cx.env_vars())?)
}

/// The reference that runs exactly the package `pin` pins for the remote `member`: the OCI
/// reference with the member's tag and the pinned digest, or the Git source at the pinned commit.
///
/// # Panics
///
/// For a `path` member, which has no pin.
pub(crate) fn pin_reference(member: &Member, pin: &LockedBase) -> String {
    let (identity, _) = pinned_remote(&member.source, None, None);
    match &member.source {
        Source::Oci {
            reference: OciReference { tag: Some(tag), .. },
            ..
        } => format!("{}:{tag}@{}", command_reference(&identity), pin.digest),
        _ => pinned_reference(&identity, &pin.digest, pin.revision.as_deref()),
    }
}

/// `pandra guild VERB` followed by `args`, with `--config-file` when the command line chose the
/// file, as the steps of the guild's commands that read the configuration need.
pub(crate) fn guild_command(
    cx: &Context,
    verb: &str,
    args: impl IntoIterator<Item = String>,
) -> CommandLine {
    pandra_command(
        cx,
        ["guild", verb].map(str::to_owned).into_iter().chain(args),
    )
}

/// The member of `guild` named `name`, compared exactly.
///
/// # Errors
///
/// `member_not_found`, listing the members.
pub(crate) fn require_member<'g>(guild: &'g Guild, name: &str) -> Result<&'g Member, OpError> {
    guild.file().member(name).ok_or_else(|| {
        let names = guild
            .file()
            .members
            .iter()
            .map(|member| member.name.as_str());
        not_found(
            guild,
            ErrorCode::MemberNotFound,
            "member",
            name,
            &names.collect::<Vec<_>>(),
        )
    })
}

/// The quest of `guild` named `name`, compared exactly.
///
/// # Errors
///
/// `quest_not_found`, listing the quests.
pub(crate) fn require_quest<'g>(guild: &'g Guild, name: &str) -> Result<&'g Quest, OpError> {
    guild.quest(name).ok_or_else(|| {
        let names = guild.quests().iter().map(|quest| quest.name.as_str());
        not_found(
            guild,
            ErrorCode::QuestNotFound,
            "quest",
            name,
            &names.collect::<Vec<_>>(),
        )
    })
}

/// The error `code` for `name`, which is not one of the `kind`s of `guild`, listing `names`, the
/// ones it has.
fn not_found(guild: &Guild, code: ErrorCode, kind: &str, name: &str, names: &[&str]) -> OpError {
    let plural = format!("{kind}s");
    let listed = if names.is_empty() {
        format!("it has no {plural}")
    } else {
        format!("its {plural} are {}", names.join(", "))
    };
    OpError::new(
        code,
        format!(
            "{} is not a {kind} of {}; {listed}",
            Untrusted(name),
            Escaped(guild.path().display())
        ),
    )
    .with_details(json!({ "name": name, plural: names }))
}

/// Opens the project of the `path` member `member`, and checks that the directory opened, with
/// links resolved, is inside the guild's directory: it may have become a link since
/// [`Guild::project_dir`] looked.
///
/// # Errors
///
/// `guild_invalid` when the member leads out of the guild's directory, and the errors of opening
/// the project, without a step: `pandra init` would create a project in the current directory.
///
/// # Panics
///
/// For a remote member, which has no project directory.
pub(crate) fn member_project(guild: &Guild, member: &Member) -> Result<Project, OpError> {
    let dir = guild
        .project_dir(member)?
        .expect("only a path member has a project directory");
    let project = Project::open(&dir, &RESERVED_ENV)?;
    if !project.dir().starts_with(guild.dir()) {
        return Err(GuildError::Escapes {
            path: guild.path(),
            entry: GuildEntry::Member(member.name.clone()),
            location: member.location,
        }
        .into());
    }
    Ok(project)
}

/// The problems of the `pandra.lock` of a `path` member's `project`, each with the project's
/// directory in its details as `directory`, since `pandra lock`, the step, runs there; none when
/// it is fresh.
///
/// # Errors
///
/// An error of the check that no issue can show, and `path_invalid` for a directory that is not
/// UTF-8.
pub(crate) fn project_lock_blockers(
    cx: &Context,
    project: &Project,
) -> Result<Vec<Issue>, OpError> {
    let Err(error) = check_project_lock(cx, project) else {
        return Ok(Vec::new());
    };
    let dir = Value::String(require_utf8(project.dir())?.to_owned());
    let mut issues = blockers(error)?;
    for issue in &mut issues {
        insert_detail(issue, "directory", dir.clone());
    }
    Ok(issues)
}

/// Reads the guild's lockfile and checks that it is fresh; a guild without a remote member needs
/// none, and gets an empty one.
///
/// # Errors
///
/// `lockfile_invalid` for one that cannot be read, and `lockfile_missing` or `lockfile_stale`,
/// listing what changed, with `pandra guild lock` as the step.
pub(crate) fn check_fresh(cx: &Context, guild: &Guild) -> Result<GuildLock, OpError> {
    let lock = guild.read_lock()?;
    let stale = guild_staleness(guild.file(), lock.as_ref());
    let error = match lock {
        None if stale.requires_lockfile => OpError::new(
            ErrorCode::LockfileMissing,
            format!("{GUILD_LOCKFILE} is missing, and the guild has remote members it pins"),
        ),
        _ if stale.is_stale() => OpError::new(
            ErrorCode::LockfileStale,
            format!("{GUILD_LOCKFILE} is out of date with the guild file"),
        )
        .with_issues(stale.changes.iter().map(|change| {
            let member = change.member.as_str();
            let (code, message, field) = match &change.kind {
                GuildChangeKind::Added => (
                    IssueCode::LockfileEntryMissing,
                    format!("{GUILD_LOCKFILE} has no entry for the member `{member}`"),
                    None,
                ),
                GuildChangeKind::Removed => (
                    IssueCode::LockfileEntryUnused,
                    format!(
                        "{GUILD_LOCKFILE} has an entry for `{member}`, which the guild file does not have as it is"
                    ),
                    None,
                ),
                GuildChangeKind::Changed {
                    field,
                    declared,
                    locked,
                } => (
                    IssueCode::LockfileEntryChanged,
                    format!(
                        "the member `{member}` differs from its {GUILD_LOCKFILE} entry in `{field}`: {} in the guild file, {} in {GUILD_LOCKFILE}",
                        ChangedValue(field, declared.as_deref()),
                        ChangedValue(field, locked.as_deref()),
                    ),
                    Some((field, declared, locked)),
                ),
            };
            let details = match field {
                Some((field, declared, locked)) => json!({
                    "member": member,
                    "field": field,
                    "declared": declared,
                    "locked": locked,
                }),
                None => json!({ "member": member, "field": None::<&str> }),
            };
            Issue {
                code,
                message,
                details: Some(details),
            }
        })),
        lock => return Ok(lock.unwrap_or(GuildLock { members: Vec::new() })),
    };
    Err(error.with_remediation(Remediation {
        command: guild_command(cx, "lock", []),
        needs_user: false,
        description: format!("bring {GUILD_LOCKFILE} up to date with the guild file"),
    }))
}

/// The issues a listing shows for `error`: one with the code of the same name for an error that
/// has one, and the error's own issues otherwise, each with the first step's command in its
/// details as `step`, since an issue has no steps of its own.
///
/// # Errors
///
/// `error` itself when no issue shows it, so that it is never lost.
pub(crate) fn blockers(error: OpError) -> Result<Vec<Issue>, OpError> {
    let object = error.to_error_object();
    let step = object
        .remediation
        .first()
        .and_then(|step| step.command.clone())
        .map(Value::String);
    let own = match error.code() {
        ErrorCode::AgentNotFound => Some(IssueCode::AgentNotFound),
        ErrorCode::LockfileMissing => Some(IssueCode::LockfileMissing),
        ErrorCode::LockfileStale => Some(IssueCode::LockfileStale),
        ErrorCode::LockfileInvalid => Some(IssueCode::LockfileInvalid),
        ErrorCode::ProjectNotFound => Some(IssueCode::ProjectNotFound),
        ErrorCode::ProjectInvalid => Some(IssueCode::ProjectInvalid),
        _ => None,
    };
    let mut issues = match own {
        Some(code) => vec![Issue {
            code,
            message: object.message,
            details: None,
        }],
        None if object.issues.is_empty() => return Err(error),
        None => object.issues,
    };
    if let Some(step) = step {
        for issue in &mut issues {
            insert_detail(issue, "step", step.clone());
        }
    }
    Ok(issues)
}

/// `issues`, each naming `member` in its message and its details.
fn named(member: &Member, issues: impl IntoIterator<Item = Issue>) -> Vec<Issue> {
    issues
        .into_iter()
        .map(|mut issue| {
            issue.message = format!("{}: {}", member.name, issue.message);
            insert_detail(&mut issue, "member", member.name.as_str().into());
            issue
        })
        .collect()
}

/// Whether `code` is an issue that approving the member's package resolves.
fn is_approval(code: IssueCode) -> bool {
    matches!(
        code,
        IssueCode::PackageNotApproved | IssueCode::PackageChanged
    )
}

/// Adds `key` to the details of `issue`, which become an object if they were none.
pub(crate) fn insert_detail(issue: &mut Issue, key: &str, value: Value) {
    let mut details = match issue.details.take() {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    details.insert(key.to_owned(), value);
    issue.details = Some(Value::Object(details));
}

/// The guild file's path as the documents give it.
///
/// # Errors
///
/// `path_invalid` for a path that is not UTF-8.
pub(crate) fn guild_path(guild: &Guild) -> Result<String, OpError> {
    Ok(require_utf8(&guild.path())?.to_owned())
}

impl Context {
    /// The identity of the guild file in the canonical directory `dir`, as [`Guild::dir`] and
    /// [`Guild::locate`] give it: the path of the guild file in the same directory of the
    /// repository's main worktree when `dir` lies in a linked worktree, as
    /// [`pandra_git::main_worktree_path`] finds it with the context's environment, else in `dir`.
    ///
    /// # Errors
    ///
    /// `path_invalid` when the path is not UTF-8.
    pub(crate) fn guild_identity(&self, dir: &Path) -> Result<String, OpError> {
        let main = pandra_git::main_worktree_path(dir, self.env_vars());
        let dir = main.as_deref().unwrap_or(dir);
        Ok(require_utf8(&dir.join(GUILD_FILE))?.to_owned())
    }

    /// The identity `member` runs under: [`source_identity`] for a remote member, and the
    /// [local identity](Context::local_identity) of a `path` member's project directory, from
    /// the path as written when it does not exist.
    ///
    /// # Errors
    ///
    /// `guild_invalid` for a `path` member that leads out of the guild's directory, and
    /// `path_invalid` for a path that is not UTF-8.
    pub(crate) fn member_identity(
        &self,
        guild: &Guild,
        member: &Member,
    ) -> Result<String, OpError> {
        Ok(self.member_identity_and_dir(guild, member)?.0)
    }

    /// The identity of each of `members`, with a `path` member's canonical directory, worked out
    /// before a command fetches or changes anything, so that a `path` member leading out of the
    /// guild refuses the command before its first change.
    ///
    /// # Errors
    ///
    /// The errors of [`Guild::project_dir`] and [`Context::local_identity`], and `path_invalid`
    /// for a directory that is not UTF-8.
    pub(crate) fn member_identities<'m>(
        &self,
        guild: &Guild,
        members: impl IntoIterator<Item = &'m Member>,
    ) -> Result<Vec<(String, Option<String>)>, OpError> {
        members
            .into_iter()
            .map(|member| {
                let (identity, dir) = self.member_identity_and_dir(guild, member)?;
                let dir = dir
                    .map(|dir| require_utf8(&dir).map(str::to_owned))
                    .transpose()?;
                Ok((identity, dir))
            })
            .collect()
    }

    /// The [identity](Context::member_identity) of `member` with a `path` member's canonical
    /// directory.
    fn member_identity_and_dir(
        &self,
        guild: &Guild,
        member: &Member,
    ) -> Result<(String, Option<PathBuf>), OpError> {
        Ok(match guild.project_dir(member)? {
            Some(dir) => (self.local_identity(&dir)?.to_string(), Some(dir)),
            None => (source_identity(&member.source), None),
        })
    }
}

/// The identity a remote agent at `source` runs under: its OCI repository, or its Git
/// repository and subdirectory.
///
/// # Panics
///
/// For a local source or a download.
pub(crate) fn source_identity(source: &Source) -> String {
    remote_identity(source).to_string()
}

/// The identity of the remote agent at `source`.
///
/// # Panics
///
/// For a local source or a download.
pub(crate) fn remote_identity(source: &Source) -> Identity {
    pinned_remote(source, None, None).0
}

/// The identity of the remote agent at `source` and the reference of the store's records that
/// names exactly the package of `digest`, built from `revision` for Git; without a digest, the
/// reference names the source as written.
fn pinned_remote(
    source: &Source,
    digest: Option<&Digest>,
    revision: Option<&str>,
) -> (Identity, RemoteRef) {
    match source {
        Source::Oci { reference, .. } => {
            let reference = OciReference {
                digest: digest.copied().or(reference.digest),
                ..reference.clone()
            };
            (Identity::of_oci(&reference), RemoteRef::of_oci(&reference))
        }
        Source::Git { url, path, .. } => {
            let reference = GitReference {
                repository: url.clone(),
                subdir: path.clone(),
                git_ref: revision.map(ToOwned::to_owned),
            };
            (Identity::of_git(&reference), RemoteRef::of_git(&reference))
        }
        Source::Local { .. } | Source::Https { .. } => {
            unreachable!("only a remote agent is fetched")
        }
    }
}

/// What a command reports for the `path` member `member`, which runs under `agent` and is built
/// from `dir`, and which it has nothing to do for. In a linked Git worktree the two differ.
pub(crate) fn local_outcome(
    member: &Member,
    agent: String,
    dir: Option<String>,
) -> GuildMemberOutcome {
    GuildMemberOutcome {
        name: member.name.to_string(),
        reference: dir,
        agent,
        package_digest: None,
        outcome: MemberOutcome::Local,
        summary: None,
    }
}

/// The members `names` selects, in the guild's order, or every member when `names` is empty.
///
/// # Errors
///
/// `member_not_found` for the first name that is not a member.
pub(crate) fn selected<'g>(guild: &'g Guild, names: &[String]) -> Result<Vec<&'g Member>, OpError> {
    for name in names {
        require_member(guild, name)?;
    }
    Ok(guild
        .file()
        .members
        .iter()
        .filter(|member| names.is_empty() || names.iter().any(|name| name == member.name.as_str()))
        .collect())
}

/// The pins of a command's members, read only when one of them is remote.
pub(crate) struct Pins(Option<GuildLock>);

impl Pins {
    /// Reads and checks the guild's lockfile when one of `members` is remote.
    ///
    /// # Errors
    ///
    /// The errors of [`check_fresh`].
    pub(crate) fn read(cx: &Context, guild: &Guild, members: &[&Member]) -> Result<Self, OpError> {
        if members.iter().any(|member| member.source.is_external()) {
            Ok(Self(Some(check_fresh(cx, guild)?)))
        } else {
            Ok(Self(None))
        }
    }

    /// The pin of `member`; `None` for a `path` member.
    ///
    /// # Panics
    ///
    /// For a remote member that is not one of the members the pins were read for.
    pub(crate) fn of(&self, member: &Member) -> Option<&LockedBase> {
        if !member.source.is_external() {
            return None;
        }
        let lock = self
            .0
            .as_ref()
            .expect("the pins of a remote member were read");
        let entry = lock
            .member(member.name.as_str())
            .expect("a fresh lockfile pins every remote member");
        Some(&entry.pin)
    }
}

/// What the lockfile records for a remote member, as the pin a fetch is checked against.
pub(crate) fn locked_pin(pin: &LockedBase) -> AgentPin<'_> {
    AgentPin::Locked {
        revision: pin.revision.as_deref(),
        digest: &pin.digest,
    }
}

/// The package `pin` pins for the remote `member`, when the installed reference or a pin of the
/// member's identity holds it; it is not read or verified.
///
/// # Errors
///
/// `digest_mismatch` when the pinned commit is recorded with another package, and the errors of
/// reading the store.
pub(crate) fn stored_pin(
    cx: &Context,
    member: &Member,
    pin: &LockedBase,
) -> Result<Option<Fetched>, OpError> {
    let (identity, remote) =
        pinned_remote(&member.source, Some(&pin.digest), pin.revision.as_deref());
    let Some(fetched) = recorded(&cx.store()?, &identity, &remote, &FetchHolder::Installed)? else {
        return Ok(None);
    };
    // A package that only a session holds is fetched by the pin, which records the pin from the
    // store without a request, so the run that follows finds it.
    if !fetched.unchanged {
        return Ok(None);
    }
    if fetched.digest != pin.digest {
        return Err(digest_mismatch(
            &member.source.shown(),
            &fetched.digest,
            &pin.digest,
            GUILD_LOCKFILE,
        ));
    }
    Ok(Some(fetched))
}

/// Charges the stored package `package` of `member` to the command's `budget`.
///
/// # Errors
///
/// `package_too_large` naming the member when `budget` has too little left.
pub(crate) fn charge_member(
    package: &Package,
    budget: &mut Budget,
    member: &Member,
) -> Result<(), OpError> {
    charge_tree(package.tree(), budget)
        .map_err(|error| over_budget(error, &format!("the member {}", member.name)))
}

/// `agent_not_found` for a pinned package of `reference` that the store lacks, with
/// `pandra guild pull` of the members `names` given as the step.
pub(crate) fn not_in_store(cx: &Context, reference: &str, names: &[String]) -> OpError {
    OpError::new(
        ErrorCode::AgentNotFound,
        format!("{} is not in the store", Untrusted(reference)),
    )
    .with_remediation(Remediation {
        command: guild_command(cx, "pull", names.iter().cloned()),
        needs_user: false,
        description: "fetch the guild's pinned packages".to_owned(),
    })
}
