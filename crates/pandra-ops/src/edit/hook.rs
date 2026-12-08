//! `pandra add --hook`: a `[[hooks]]` entry that runs a file of the project's `hooks/`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use pandra_fs::{Opened, open_regular_below};
use pandra_package::{HOOKS_DIR, HookEvent, Matcher, PackagePath, Untrusted};
use pandra_project::{HookWrite, LockMode};
use pandra_protocol::{
    AddDocument, CommandLine, ComponentChange, ComponentKind, ComponentUpdate, ErrorCode,
    HookSummary, SCHEMA_VERSION,
};

use super::{open_definition, write_edit};
use crate::harness::RESERVED_ENV;
use crate::lock::{Prepinned, resolve_lockfile};
use crate::net::Net;
use crate::project::lock_project;
use crate::{Context, OpError, Remediation};

/// What `pandra add --hook` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddHookRequest {
    /// The file the hook runs, from the current directory or absolute.
    pub file: PathBuf,
    /// The event it runs on.
    pub event: HookEvent,
    /// Which values of the event run it, as written.
    pub matcher: Option<String>,
    /// How long it may run, in seconds.
    pub timeout: Option<u32>,
}

/// Writes the `[[hooks]]` entry `request` describes in the project of the current directory and
/// brings the lockfile up to date, as `pandra remove` does.
///
/// # Errors
///
/// `usage_error` for a file outside the project's `hooks/`, one that is missing or not a regular
/// file, and a matcher the event does not take or that is refused; `source_invalid`, with the
/// step `chmod u+x`, for a file without its owner's execute permission; and the errors of reading
/// the project and of the lockfile's update. Every refusal comes before `pandra.toml` is written.
pub async fn add_hook(cx: &Context, request: AddHookRequest) -> Result<AddDocument, OpError> {
    let dir = cx.current_dir();
    let (_lock, project) = lock_project(cx, dir).await?;
    let (command, path) = hook_command(dir, &request.file).ok_or_else(|| {
        OpError::new(
            ErrorCode::UsageError,
            format!(
                "{} is not a file of the project's hooks/ directory; a hook runs a file of hooks/",
                Untrusted(&request.file.display().to_string())
            ),
        )
    })?;
    check_runnable(dir, &path)?;
    let matcher = hook_matcher(request.event, request.matcher.as_deref())?;

    let (text, mut edit) = open_definition(dir)?;
    let written = edit.add_hook(request.event, matcher.as_ref(), &command, request.timeout);
    let edited = edit.to_text();
    let edited_project = project.with_definition(&edited, &RESERVED_ENV)?;
    let net = Net::new(cx);
    let pending = Box::pin(resolve_lockfile(
        cx,
        &net,
        &edited_project,
        &LockMode::Sync,
        Prepinned::new(cx),
    ))
    .await?;
    let update = write_edit(cx, dir, &text, &edited, pending).await?;

    let hook = entry_summary(request.event, matcher.as_ref(), &command);
    let change = ComponentChange {
        component: ComponentKind::Hook,
        name: None,
        index: None,
        source: String::new(),
        revision: None,
        version: None,
        digest: None,
        hook: Some(hook.clone()),
    };
    let (mut added, mut updated, mut unchanged) = (Vec::new(), Vec::new(), Vec::new());
    match written {
        HookWrite::Added => added.push(change),
        HookWrite::Unchanged => unchanged.push(change),
        HookWrite::Updated => updated.push(ComponentUpdate {
            component: ComponentKind::Hook,
            name: None,
            index: None,
            source: String::new(),
            old_source: String::new(),
            old_ref: None,
            new_ref: None,
            old_version: None,
            new_version: None,
            old_method: None,
            new_method: None,
            old_revision: None,
            new_revision: None,
            old_digest: None,
            new_digest: None,
            hook: Some(hook),
        }),
    }
    Ok(AddDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        added,
        updated,
        unchanged,
        lockfile: update.changes,
        skills: update.skills,
        plugins: update.plugins,
        previous_unavailable: update.previous_unavailable,
        base: update.base,
        mcp: None,
        plugin_command: None,
        warnings: update.warnings,
    })
}

/// A `[[hooks]]` entry as the documents list it.
pub(crate) fn entry_summary(
    event: HookEvent,
    matcher: Option<&Matcher>,
    command: &str,
) -> HookSummary {
    HookSummary {
        event: event.as_str().to_owned(),
        matcher: matcher.map(|matcher| matcher.as_str().to_owned()),
        runs: command.to_owned(),
        plugin: None,
    }
}

/// The path from the project's directory `dir` that `file`, from `dir` or absolute, names after
/// `.` and `..` are resolved without reading the file system, and the absolute path, when it is
/// below `dir`'s `hooks/` and is a package path.
pub(crate) fn hook_command(dir: &Path, file: &Path) -> Option<(String, PathBuf)> {
    let dir = normalized(dir);
    let path = normalized(&dir.join(file));
    let relative = path.strip_prefix(&dir).ok()?.to_str()?.to_owned();
    let below = relative.strip_prefix(HOOKS_DIR)?.strip_prefix('/')?;
    (!below.is_empty() && PackagePath::try_new(&relative).is_ok()).then_some((relative, path))
}

/// `path` with `.` dropped and each `..` taking off the name before it.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Fails unless `path`, below the project's directory `dir`, is a regular file with its owner's
/// execute permission, reached without following a link below `dir`, as the build reads it.
fn check_runnable(dir: &Path, path: &Path) -> Result<(), OpError> {
    let shown = Untrusted(&path.display().to_string()).to_string();
    let file = match open_regular_below(&normalized(dir), path)? {
        Opened::File(file) => file,
        Opened::Missing => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!("{shown} does not exist"),
            ));
        }
        Opened::NotRegular => {
            return Err(OpError::new(
                ErrorCode::UsageError,
                format!("{shown} must be a regular file, not a link or a directory"),
            ));
        }
    };
    let mode = file.metadata().map_err(|error| {
        OpError::new(ErrorCode::IoError, format!("cannot read {shown}: {error}"))
    })?;
    if mode.permissions().mode() & 0o100 != 0 {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::SourceInvalid,
        format!("{shown} has no execute permission for its owner, which a hook's file needs"),
    )
    .with_remediation(Remediation {
        command: CommandLine::new(["chmod", "u+x"].into_iter().chain(path.to_str())),
        needs_user: true,
        description: "let its owner run the file".to_owned(),
    }))
}

/// The matcher `text` for `event`, as the definition's `matcher` key takes it.
fn hook_matcher(event: HookEvent, text: Option<&str>) -> Result<Option<Matcher>, OpError> {
    let Some(text) = text else {
        return Ok(None);
    };
    if !event.takes_matcher() {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "--matcher is not taken by {}: only SessionStart, PreToolUse, and PostToolUse take a matcher",
                event.as_str()
            ),
        ));
    }
    Matcher::parse(text)
        .map_err(|error| OpError::new(ErrorCode::UsageError, format!("--matcher {error}")))
}
