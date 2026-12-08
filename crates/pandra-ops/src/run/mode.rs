//! The checks that a harness has the permission mode a run asks for, and that the session's home
//! holds nothing that would take the harness beyond it.

use std::fmt::Display;
use std::fs;
use std::io;
use std::path::Path;

use pandra_config::{Configuration, configured_permission};
use pandra_harness::Adapter;
use pandra_package::Escaped;
use pandra_protocol::{ErrorCode, HarnessKind, IssueCode, PermissionMode};
use pandra_state::{SessionRecord, generated_entries, home_dir};
use serde_json::json;

use crate::Context;
use crate::error::OpError;
use crate::harness::adapter_for;
use crate::problems::{Problems, issue};

/// Whether `harness` lacks `permission`, so a run in it is refused whatever else holds.
pub(crate) fn lacks_mode(harness: HarnessKind, permission: PermissionMode) -> bool {
    adapter_for(harness)
        .is_some_and(|adapter| !adapter.rules().permission_modes.contains(&permission))
}

/// The modes a run on a harness without the requested mode is offered instead, in this order: the
/// ones an agent may take first, `bypass` last.
pub(crate) const ALTERNATIVES: [PermissionMode; 3] = [
    PermissionMode::Auto,
    PermissionMode::ReadOnly,
    PermissionMode::Bypass,
];

/// The modes of [`ALTERNATIVES`] that `harness` has.
pub(crate) fn alternatives(harness: HarnessKind) -> impl Iterator<Item = PermissionMode> {
    ALTERNATIVES
        .into_iter()
        .filter(move |mode| !lacks_mode(harness, *mode))
}

/// The [`alternatives`] of `harness` in which a resume of a session whose harness home is `home`
/// passes [`widening_home_entry`], with the error of a check that could not read the home: the
/// mode it checked is left out, since nothing shows that a resume in it would start.
pub(crate) fn home_alternatives(
    harness: HarnessKind,
    home: &Path,
) -> (Vec<PermissionMode>, Option<OpError>) {
    let Some(adapter) = adapter_for(harness) else {
        return (alternatives(harness).collect(), None);
    };
    let mut unreadable = None;
    let modes = alternatives(harness)
        .filter(|&mode| match widening_home_entry(adapter, mode, home) {
            Ok(entry) => entry.is_none(),
            Err(error) => {
                unreadable = Some(error);
                false
            }
        })
        .collect();
    (modes, unreadable)
}

/// The `--permission-mode` of a step that resumes the session of `record` in place of an
/// invocation that gave `permission`, and whether only the user takes the step. The option stays
/// as given when a resume of that session would start in the mode it takes, which `config` gives
/// that session when `permission` is none: its harness has the mode and its home allows it.
/// Otherwise the step names the first of the [`home_alternatives`] of that session. The step is
/// the user's when it runs in `bypass`, or in another mode than the one its harness has and its
/// home refuses, as the resume's own refusal of the home leaves to the user.
pub(crate) fn resume_step_mode(
    cx: &Context,
    config: Option<&Configuration>,
    record: &SessionRecord,
    permission: Option<PermissionMode>,
) -> (Option<PermissionMode>, bool) {
    let harness = record.harness;
    let resumed = permission.unwrap_or_else(|| {
        configured_permission(config, &record.agent.identity.to_string(), Some(harness)).value
    });
    // That session's own resume reports a home it cannot read.
    let (modes, _) = home_alternatives(harness, &home_dir(cx.dirs().data_dir(), record.home_id()));
    if modes.contains(&resumed) {
        return (permission, resumed == PermissionMode::Bypass);
    }
    let refused_by_home = !lacks_mode(harness, resumed);
    match modes.first() {
        Some(&mode) => (
            Some(mode),
            refused_by_home || mode == PermissionMode::Bypass,
        ),
        None => (permission, resumed == PermissionMode::Bypass),
    }
}

/// The modes `modes` as a message names them, such as `bypass or read-only`.
pub(crate) fn modes_text(modes: &[PermissionMode]) -> String {
    let names: Vec<&str> = modes.iter().map(|mode| mode.as_str()).collect();
    names.join(" or ")
}

/// Adds the problem when `harness` cannot run in `permission`, such as a harness without
/// a permission system asked for `auto`, and returns the harness the pinned steps must name then.
/// The caller ends the steps with the command in each mode the harness has.
pub(crate) fn check_mode(
    harness: HarnessKind,
    permission: PermissionMode,
    problems: &mut Problems,
) -> Option<HarnessKind> {
    if !lacks_mode(harness, permission) {
        return None;
    }
    let rules = adapter_for(harness)?.rules();
    let issue = issue(
        IssueCode::PermissionModeUnavailable,
        format!(
            "{harness} has no permission mode {}; it runs in {}",
            permission.as_str(),
            modes_text(rules.permission_modes)
        ),
        json!({
            "harness": harness.as_str(),
            "permission_mode": permission,
            "modes": rules.permission_modes,
        }),
    );
    problems.add(issue, []);
    Some(harness)
}

/// Refuses a run in `permission` while [`widening_home_entry`] finds an entry.
///
/// # Errors
///
/// `permission_mode_unavailable` naming the entry, and the errors of [`widening_home_entry`].
pub(crate) fn refuse_widening_home(
    adapter: &dyn Adapter,
    permission: PermissionMode,
    home: &Path,
) -> Result<(), OpError> {
    match widening_home_entry(adapter, permission, home)? {
        Some(message) => Err(OpError::new(ErrorCode::PermissionModeUnavailable, message)),
        None => Ok(()),
    }
}

/// The message naming the first entry of a directory of the session's `home` that `adapter`
/// lists for a `read-only` run and that neither Pandra generated nor the harness manages, since
/// its files would let the harness act beyond `read-only`; the user removes it, or runs in `auto`
/// where the harness has it. Another `permission`, or a missing directory, passes.
///
/// # Errors
///
/// `launch_failed` when a directory or the record of the generated entries cannot be read.
pub(crate) fn widening_home_entry(
    adapter: &dyn Adapter,
    permission: PermissionMode,
    home: &Path,
) -> Result<Option<String>, OpError> {
    let dirs = adapter.read_only_home_dirs();
    if permission != PermissionMode::ReadOnly || dirs.is_empty() {
        return Ok(None);
    }
    let unreadable = |path: &Path, error: &dyn Display| {
        OpError::new(
            ErrorCode::LaunchFailed,
            format!("{}: {error}", Escaped(path.display())),
        )
    };
    let generated = generated_entries(home).map_err(|error| unreadable(home, &error))?;
    let managed = adapter.harness_home_entries();
    for name in dirs {
        let dir = home.join(name);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(unreadable(&dir, &error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| unreadable(&dir, &error))?;
            let path = format!("{name}/{}", entry.file_name().to_string_lossy());
            if generated.contains(&path) || managed.contains(&path.as_str()) {
                continue;
            }
            let auto = adapter
                .rules()
                .permission_modes
                .contains(&PermissionMode::Auto);
            return Ok(Some(format!(
                "{} would let the harness act beyond read-only; remove it{}",
                Escaped(entry.path().display()),
                if auto { ", or run in auto" } else { "" }
            )));
        }
    }
    Ok(None)
}
