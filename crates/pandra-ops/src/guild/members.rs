//! `pandra guild add` and `pandra guild remove`: a member written into the guild file, or taken
//! out of it, with the lockfile brought up to date as `guild lock` brings it, and every check and
//! fetch made before either file is written.

use std::fs;
use std::io;
use std::path::Path;

use pandra_fs::{Budget, write_atomic};
use pandra_package::{AgentName, Digest, Escaped, NameKind, Untrusted};
use pandra_project::{
    AddInput, BasePlan, Doer, Guild, GuildEdit, GuildError, GuildLock, LockedBase, LockedMember,
    MAX_PROJECT_FILE_BYTES, Project, ProjectError, RefHint, Source, plan_guild_lock,
};
use pandra_protocol::{ComponentKind, ErrorCode, GitUrl, GuildDocument, Issue, IssueCode};
use serde_json::json;

use super::lock::{entries_by_name, resolve_pins, stale_pins, write_pins};
use super::{guild_path, require_member};
use crate::context::failpoint::{Failpoint, hit};
use crate::edit::{
    AddRequest, AddSource, add_input, local_source_path, oci_source, resolve_git_ref,
};
use crate::error::require_utf8;
use crate::harness::RESERVED_ENV;
use crate::net::Net;
use crate::project::FILE_MODE;
use crate::{Context, OpError};

/// What `guild add` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildAddRequest {
    /// The member's name.
    pub name: String,
    /// What the member comes from, as users have it at hand: a browser URL, a Git or OCI
    /// reference, or a path.
    pub source: String,
}

/// What `guild remove` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRemoveRequest {
    /// The member's name.
    pub name: String,
}

/// What a command did to the guild file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberEdit {
    /// The member is new.
    Added,
    /// The member's source changed.
    Updated,
    /// The member already had the source.
    Unchanged,
    /// The member was taken out.
    Removed,
}

/// The outcome of `guild add` or `guild remove`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildEdited {
    /// The member's name.
    pub member: String,
    /// What the command did to the guild file.
    pub edit: MemberEdit,
    /// Whether `guild add` created the guild file.
    pub created: bool,
    /// The document of `guild lock` for the lockfile brought up to date.
    pub document: GuildDocument,
}

/// The longest commit a pin records: SHA-256's, in hexadecimal.
const LONGEST_COMMIT: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

/// `pandra guild add`: writes the member `request.name` with the source `request.source` into the
/// guild file, creating the file when there is none, and brings the lockfile up to date.
///
/// # Errors
///
/// `guild_invalid` for a guild file that is invalid or an edit past the size Pandra reads;
/// `usage_error` for an invalid name or a download; `reference_without_tag`; `path_invalid`,
/// `project_not_found`, or `project_invalid` for a local path; `lockfile_invalid`; the errors of
/// asking the remote for its refs and of fetching a member; and `interrupted`, before anything is
/// written.
pub async fn guild_add(cx: &Context, request: GuildAddRequest) -> Result<GuildEdited, OpError> {
    let mut budget = cx.read_budget();
    let name: AgentName = request.name.parse().map_err(|_| {
        OpError::new(
            ErrorCode::UsageError,
            format!(
                "{} is not a member's name: a member's name {}",
                Untrusted(&request.name),
                NameKind::Agent.rule()
            ),
        )
    })?;
    // A member set aside for its own invalid keys gets new source keys; the edited file is
    // validated again before anything is written.
    let (guild, text, set_aside, created) =
        match Guild::find_for_edit(cx.current_dir(), cx.env_vars(), name.as_str()) {
            Ok((guild, text, set_aside)) => (guild, text, set_aside, false),
            // The directories are nearest first, so the last is where the search stops.
            Err(GuildError::NotFound { mut searched }) => match searched.pop() {
                Some(dir) => {
                    let (guild, text) = Guild::new_in(dir)?;
                    (guild, text, false, true)
                }
                None => return Err(GuildError::NotFound { searched }.into()),
            },
            Err(error) => return Err(error.into()),
        };
    let input = member_input(cx, &guild, &request.source)?;
    let old = guild.read_lock()?;
    // The members as they stay, so a replaced member's old path refuses nothing.
    guild_path(&guild)?;
    cx.member_identities(
        &guild,
        guild
            .file()
            .members
            .iter()
            .filter(|member| member.name != name),
    )?;

    let mut warnings = Vec::new();
    let (source, commit) = match input {
        MemberInput::Source(source) => (source, None),
        MemberInput::Git { url, path, git_ref } => {
            let resolved =
                resolve_git_ref(cx, &Net::new(cx), &url, path.as_deref(), git_ref.as_ref()).await?;
            if let Some(tag) = &resolved.shadowed_tag {
                warnings.push(member_tag_warning(&name, tag));
            }
            let source = Source::Git {
                url,
                path: resolved.path,
                git_ref: resolved.git_ref,
            };
            (source, Some(resolved.commit.to_string()))
        }
    };
    let current = guild.file().member(name.as_str());
    let (edit, edited_text) = match current {
        Some(member) if member.source == source => (MemberEdit::Unchanged, None),
        _ => {
            let mut edit = open_edit(&guild, &text)?;
            edit.set_member(&name, &source);
            let added = if current.is_some() || set_aside {
                MemberEdit::Updated
            } else {
                MemberEdit::Added
            };
            (added, Some(edit.to_text()))
        }
    };
    let chosen = commit.as_deref().map(|commit| (&name, commit));
    // A new guild file has no member, so its edit always writes it.
    let mut document =
        edit_and_lock(cx, &guild, old, edited_text.as_deref(), chosen, &mut budget).await?;
    document.warnings.splice(0..0, warnings);
    Ok(GuildEdited {
        member: name.to_string(),
        edit,
        created,
        document,
    })
}

/// `pandra guild remove`: takes the member `request.name` out of the guild file and brings the
/// lockfile up to date, dropping the member's pin and keeping its approval.
///
/// # Errors
///
/// `guild_not_found` and `guild_invalid` for the guild file; `member_not_found`; `member_in_use`
/// for a member that a profile or a step or check of a quest names; `lockfile_invalid`; and the
/// errors of bringing the lockfile up to date, before anything is written.
pub async fn guild_remove(
    cx: &Context,
    request: GuildRemoveRequest,
) -> Result<GuildEdited, OpError> {
    let mut budget = cx.read_budget();
    let (guild, text, set_aside) =
        Guild::find_for_edit(cx.current_dir(), cx.env_vars(), &request.name)?;
    // A member set aside for its own invalid keys is still a member, whose table goes.
    let name = match request.name.parse::<AgentName>() {
        Ok(name) if set_aside => name,
        _ => require_member(&guild, &request.name)?.name.clone(),
    };
    refuse_in_use(&guild, &name)?;
    let old = guild.read_lock()?;
    let mut edit = open_edit(&guild, &text)?;
    edit.remove_member(&name);
    let written = edit.to_text();
    let document = edit_and_lock(cx, &guild, old, Some(&written), None, &mut budget).await?;
    Ok(GuildEdited {
        member: name.to_string(),
        edit: MemberEdit::Removed,
        created: false,
        document,
    })
}

/// What SOURCE names, read without asking a remote.
enum MemberInput {
    /// A package, or a project in the guild's directory.
    Source(Source),
    /// A Git repository, whose ref the remote's refs still settle.
    Git {
        url: GitUrl,
        path: Option<String>,
        git_ref: Option<RefHint>,
    },
}

/// Reads SOURCE as `pandra add --base` reads its input; a local path is checked and written
/// relative to the guild's directory.
fn member_input(cx: &Context, guild: &Guild, text: &str) -> Result<MemberInput, OpError> {
    let request = AddRequest {
        source: AddSource::Input {
            text: text.to_owned(),
            path: None,
            git_ref: None,
        },
        kind: ComponentKind::Base,
        skills: Vec::new(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    };
    if let Some(source) = oci_source(cx, &request)? {
        return Ok(MemberInput::Source(source));
    }
    Ok(match add_input(cx, &request)? {
        AddInput::Https { .. } => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                "a member is a project (a path or a Git reference) or a package (an OCI reference)",
            ));
        }
        AddInput::Local { path } => MemberInput::Source(Source::Local {
            path: member_path(guild, &path)?,
        }),
        AddInput::Git { url, path, git_ref } => MemberInput::Git { url, path, git_ref },
    })
}

/// The `path` of a member whose project is at `path`: checked to be a project inside the guild's
/// directory, links resolved, and written relative to that directory.
fn member_path(guild: &Guild, path: &Path) -> Result<String, OpError> {
    let canonical = match fs::canonicalize(path) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ProjectError::NotFound {
                dir: path.to_owned(),
            }
            .into());
        }
        Err(source) => {
            return Err(ProjectError::Io {
                path: path.to_owned(),
                source,
            }
            .into());
        }
    };
    require_utf8(&canonical)?;
    if !canonical.starts_with(guild.dir()) {
        return Err(OpError::new(
            ErrorCode::PathInvalid,
            format!(
                "{} is outside {}, the guild's directory, and a `path` member stays inside it",
                Escaped(path.display()),
                Escaped(guild.dir().display())
            ),
        ));
    }
    // No step: `pandra init` would create a project in the current directory.
    Project::open(&canonical, &RESERVED_ENV)?;
    Ok(local_source_path(guild.dir(), &canonical))
}

/// The edit of the guild file's `text`, which [`Guild::find_for_edit`] read as TOML.
fn open_edit(guild: &Guild, text: &str) -> Result<GuildEdit, OpError> {
    // The text parsed as a guild file, so it is TOML; the mapping only names the file.
    GuildEdit::open(text).map_err(|_| {
        OpError::new(
            ErrorCode::GuildInvalid,
            format!("{} is not a TOML document", Escaped(guild.path().display())),
        )
    })
}

/// Writes `written`, the guild file's new text, unless it is `None` and the file stays as it is,
/// then the lockfile for the guild, after every check and fetch: both files are measured against
/// what Pandra reads of them, the lockfile with every pin it would resolve at its longest, before
/// anything is fetched.
async fn edit_and_lock(
    cx: &Context,
    guild: &Guild,
    old: Option<GuildLock>,
    written: Option<&str>,
    chosen: Option<(&AgentName, &str)>,
    budget: &mut Budget,
) -> Result<GuildDocument, OpError> {
    let edited = match written {
        Some(text) if past_limit(text) => return Err(too_long(&guild.path())),
        Some(text) => guild.with_file(text)?,
        None => guild.clone(),
    };
    if past_limit(&longest_lock(&edited, old.as_ref()).to_text()) {
        return Err(too_long(&guild.lock_path()));
    }
    let (mut document, lock) =
        resolve_pins(cx, &edited, old.as_ref(), None, chosen, budget).await?;
    cx.cancel().check()?;
    let stale = stale_pins(cx, &edited, &lock)?;
    if let Some(text) = written {
        write_atomic(&guild.path(), text.as_bytes(), FILE_MODE)?;
    }
    hit(cx, Failpoint::AfterGuildFileWritten);
    let warnings = write_pins(cx, &edited, old.as_ref(), &lock, stale).await?;
    document.warnings.extend(warnings);
    Ok(document)
}

/// The lockfile `guild` would get from `old`, each pin it resolves given the longest commit and
/// digest a pin can have.
fn longest_lock(guild: &Guild, old: Option<&GuildLock>) -> GuildLock {
    let plan = plan_guild_lock(guild.file(), old, None);
    let old_entries = entries_by_name(old);
    let longest_digest: Digest = format!("sha256:{LONGEST_COMMIT}")
        .parse()
        .expect("a SHA-256 digest");
    let members = guild
        .file()
        .members
        .iter()
        .zip(&plan.members)
        .filter_map(|(member, planned)| {
            let kept = old_entries.get(&member.name).copied();
            let pin = match (planned.plan, kept) {
                (BasePlan::Absent, _) => return None,
                (BasePlan::Keep, Some(kept)) => LockedBase {
                    source: member.source.clone(),
                    ..kept.pin.clone()
                },
                (BasePlan::Keep | BasePlan::Resolve, _) => LockedBase {
                    source: member.source.clone(),
                    revision: matches!(member.source, Source::Git { .. })
                        .then(|| LONGEST_COMMIT.to_owned()),
                    digest: longest_digest,
                    location: member.location,
                },
            };
            Some(LockedMember {
                name: member.name.clone(),
                pin,
            })
        })
        .collect();
    GuildLock { members }
}

/// Refuses to remove `name` while a profile or a step or check of a quest names it, naming each.
fn refuse_in_use(guild: &Guild, name: &AgentName) -> Result<(), OpError> {
    let mut uses: Vec<String> = guild
        .file()
        .profiles
        .iter()
        .filter(|profile| profile.members.iter().any(|entry| entry.member == *name))
        .map(|profile| format!("profile {}", Untrusted(&profile.name)))
        .collect();
    for quest in guild.quests() {
        for step in &quest.steps {
            if is_doer(&step.doer, name) {
                uses.push(format!(
                    "step {} of quest {} at line {}",
                    Untrusted(&step.name),
                    Untrusted(&quest.name),
                    step.location.line
                ));
            }
            for check in step
                .checks
                .iter()
                .filter(|check| is_doer(&check.doer, name))
            {
                uses.push(format!(
                    "check {} of quest {} at line {}",
                    Untrusted(&check.name),
                    Untrusted(&quest.name),
                    check.location.line
                ));
            }
        }
    }
    if uses.is_empty() {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::MemberInUse,
        format!(
            "{} cannot be removed while these name it: {}; change or remove them first",
            Untrusted(name),
            uses.join(", ")
        ),
    ))
}

/// Whether `doer` is the member `name`.
fn is_doer(doer: &Doer, name: &AgentName) -> bool {
    matches!(doer, Doer::Member { member, .. } if member == name)
}

/// The warning that the branch `tag` was taken over the tag of the same name, with the change to
/// the member's table that takes the tag.
fn member_tag_warning(member: &AgentName, tag: &str) -> Issue {
    Issue {
        code: IssueCode::RefAmbiguous,
        message: format!(
            "{} is both a branch and a tag; the branch was taken, and writing tag = \"{}\" in place of branch in [members.{}] takes the tag",
            Untrusted(tag),
            Untrusted(tag),
            Untrusted(member)
        ),
        details: Some(json!({ "tag": tag })),
    }
}

/// Whether `text` is longer than Pandra reads of a guild file or its lockfile.
fn past_limit(text: &str) -> bool {
    u64::try_from(text.len()).map_or(true, |len| len > MAX_PROJECT_FILE_BYTES)
}

/// The refusal of an edit that would take `path` past what Pandra reads of it.
fn too_long(path: &Path) -> OpError {
    OpError::new(
        ErrorCode::GuildInvalid,
        format!(
            "the edit would make {} longer than the {MAX_PROJECT_FILE_BYTES} bytes Pandra reads of it",
            Escaped(path.display())
        ),
    )
}
