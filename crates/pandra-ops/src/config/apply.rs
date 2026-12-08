//! `config_apply`: a list of `config` changes applied in one edit under one configuration lock,
//! the whole file validated before any keychain write and before the save, so a refusal anywhere
//! in the list writes nothing; or checked on a copy, for its changes as a diff of the parts and the
//! commands a frontend shows before it saves. A cancellation stops a save only before its first write, never between
//! its writes, which it marks on the context's cancel token as they start
//! ([`CancelToken::start_writes`](pandra_fs::CancelToken::start_writes)).

use pandra_config::{AllowedServer, ConfigEditor};
use pandra_fs::CancelToken;
use pandra_protocol::{CommandLine, ErrorCode, Issue, SecretName};
use pandra_secrets::{Secrets, SecretsParts};

use super::change::{self, ChangeOutcome, ConfigChange, Read, Staged};
use super::change_rows::{ChangeGroup, Copied, allowances, config_diff};
use super::home_relative;
use super::load::{load_for_write, refuse_literal_credentials};
use super::mcp::allowance::AllowanceView;
use super::nested::refuse_if_nested;
use super::secret::{check_secret, secrets_for, secrets_parts};
use super::secret_keychain::{RemovedItem, delete_removed};
use super::target::shown;
use super::write::{check_edit, validated, with_editor_then};
use crate::{Context, OpError};

/// A list of changes to apply.
#[derive(Debug)]
pub struct ApplyRequest {
    /// The changes, in the order they apply: a later change sees what an earlier one wrote.
    pub changes: Vec<ConfigChange>,
    /// Whether to save, or only check.
    pub mode: ApplyMode,
    /// For a save, what its check showed: the save writes nothing when the file, or what an MCP
    /// server would receive, changed since.
    pub expected: Option<Reviewed>,
}

/// What [`config_apply`] does with the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    /// Apply the list and save the file.
    Save,
    /// Apply the list to a copy of the file: no lock, no source read, no keychain written, and
    /// nothing saved.
    Check,
}

/// What a list did.
#[derive(Debug, Clone)]
pub struct ApplyOutcome {
    /// What each change wrote, in the list's order.
    pub outcomes: Vec<ChangeOutcome>,
    /// The warnings of the changes' registration reads, such as a variable not set here, and of
    /// the keychain items a save could not delete.
    pub warnings: Vec<Issue>,
    /// For a check, what a save would write.
    pub preview: Option<Preview>,
}

/// What a save of the list would write.
#[derive(Debug, Clone)]
pub struct Preview {
    /// What the list changes, as a diff of the parts, raw: a frontend escapes each name and value.
    pub changes: Vec<ChangeGroup>,
    /// The configuration file, with the home directory written `~`, raw: a frontend escapes it.
    pub file: String,
    /// The commands that make the same changes.
    pub commands: Vec<CommandLine>,
    /// What the check read and showed, which the save compares.
    pub reviewed: Reviewed,
}

/// What a check read and showed, which a save given it as [`ApplyRequest::expected`] compares.
#[derive(Debug, Clone)]
pub struct Reviewed {
    /// The file's text as the check read it.
    pub text: String,
    /// What each MCP server the list allows would receive, as `config mcp set` prints it above
    /// `Allow it?`.
    pub servers: Vec<AllowanceView>,
    /// The allowance records the list would write, full values included, which a summary may cut.
    records: Vec<AllowedServer>,
    /// The file's text as the list would leave it, which a save compares.
    edited: String,
}

/// What a save is held to: the file's text before the list and after it, and the allowance
/// records the list writes, each with the refusal it gives when it differs.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Expected<'a> {
    pub(crate) text: Option<&'a str>,
    pub(crate) edited: Option<&'a str>,
    pub(crate) records: Option<(&'a [AllowedServer], &'static str)>,
}

impl<'a> Expected<'a> {
    /// What a save given `reviewed` is held to.
    pub(crate) fn of(reviewed: &'a Reviewed) -> Self {
        Self {
            text: Some(&reviewed.text),
            edited: Some(&reviewed.edited),
            records: Some((&reviewed.records, PREVIEW_RECORDS_CHANGED)),
        }
    }
}

/// The refusal of a save whose allowance records differ from its preview's.
const PREVIEW_RECORDS_CHANGED: &str = "what an MCP server would receive changed since its preview";

/// Applies `request.changes` in one edit. With [`ApplyMode::Save`]: every change staged and then
/// read, in order; then, under the configuration lock, every edit in order, the whole file
/// validated, every keychain write in order, and the save; after it, the keychain item of each
/// removed secret that no other secret names, whose failed deletion is a warning. The lock is
/// held through the keychain writes, never through a registration read, which may wait on a
/// password manager's unlock or a command's timeout. With [`ApplyMode::Check`]: every change staged and applied to a copy, and the
/// copy validated, with the changes in the words of the parts and the commands that make them.
///
/// # Errors
///
/// `nested_refused` in a nested invocation, `usage_error` with `--no-config`, the first error of
/// any change, of the validation, or of a keychain write, and `configuration_changed` for a save
/// whose `expected` no longer holds; the file is unchanged after an error, and no keychain item
/// is written or deleted after a refusal of the file.
pub async fn config_apply(cx: &Context, request: ApplyRequest) -> Result<ApplyOutcome, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    // A check stages as a dry run does: it reads the store without creating anything in it.
    let planning = cx.for_planning();
    let staging = match request.mode {
        ApplyMode::Check => &planning,
        ApplyMode::Save => cx,
    };
    let changes = &request.changes;
    let mut staged: Vec<Staged> = Vec::with_capacity(changes.len());
    for change in changes {
        staged.push(change::stage(staging, change).await?);
    }
    let expected = request.expected.as_ref().map_or_default(Expected::of);
    apply_staged(cx, changes, &staged, request.mode, expected).await
}

/// [`config_apply`] of `changes` already staged as `staged`, held to `expected`.
///
/// # Errors
///
/// As [`config_apply`], except the errors of staging.
pub(crate) async fn apply_staged(
    cx: &Context,
    changes: &[ConfigChange],
    staged: &[Staged],
    mode: ApplyMode,
    expected: Expected<'_>,
) -> Result<ApplyOutcome, OpError> {
    refuse_if_nested(cx)?;
    cx.require_config_file()?;
    let named: Vec<SecretName> = staged.iter().flat_map(change::named).cloned().collect();
    if mode == ApplyMode::Check {
        return check(cx, changes, staged, &named, expected).await;
    }
    // The file's `[fnox] path` serves a secret's registration read; no other change reads one.
    let registers = changes
        .iter()
        .any(|change| matches!(change, ConfigChange::SecretSet(_)));
    let file = if registers {
        Some(load_for_write(cx)?)
    } else {
        None
    };
    let config = file.as_ref().and_then(|file| file.configuration());
    let secrets = secrets_for(cx, config)?;
    let mut reads: Vec<Read> = Vec::with_capacity(changes.len());
    for (change, staged) in changes.iter().zip(staged) {
        reads.push(change::read(cx, &secrets, change, staged).await?);
    }
    // From its first keychain write on, the save runs to the end, so the keychain and the file
    // never disagree.
    let committing = Secrets::new(SecretsParts {
        cancel: CancelToken::new(),
        ..secrets_parts(cx, config)
    });
    let (outcomes, writes, _) = with_editor_then(
        cx,
        &named,
        |editor| held_edit(cx, editor, changes, staged, expected, |_, _, _| {}),
        async || {
            // The last point a cancellation stops the save, under the lock it may have waited
            // for and after the validation: nothing is written yet. From here on whoever
            // cancelled sees the writes and can wait for them, through the file's save.
            let writes = cx.cancel().start_writes()?;
            for ((change, staged), read) in changes.iter().zip(staged).zip(&reads) {
                change::store(&committing, change, staged, read).await?;
            }
            Ok(writes)
        },
    )
    .await?;
    let mut warnings: Vec<Issue> = reads.iter().filter_map(change::warning).cloned().collect();
    // A removed secret's keychain item goes once the file no longer names it.
    for (change, outcome) in changes.iter().zip(&outcomes) {
        if let (ConfigChange::SecretRemove(name, _), ChangeOutcome::SecretRemove { item, .. }) =
            (change, outcome)
        {
            warnings.extend(delete_removed(&committing, name, item).await.1);
        }
    }
    drop(writes);
    Ok(ApplyOutcome {
        outcomes,
        warnings,
        preview: None,
    })
}

/// Every change's edit, held to `expected`: the file's text before it, the allowance records the
/// edits wrote, and the text they leave; `before` is called before each edit, as [`edit_all`] calls
/// it.
pub(crate) fn held_edit(
    cx: &Context,
    editor: &mut ConfigEditor,
    changes: &[ConfigChange],
    staged: &[Staged],
    expected: Expected<'_>,
    before: impl FnMut(&ConfigChange, &Staged, &ConfigEditor),
) -> Result<Vec<ChangeOutcome>, OpError> {
    if expected.text.is_some_and(|text| editor.original() != text) {
        return Err(changed("the configuration file changed since its preview"));
    }
    let outcomes = edit_all(cx, editor, changes, staged, before)?;
    if let Some((records_expected, message)) = expected.records
        && records(&outcomes) != records_expected.iter().collect::<Vec<_>>()
    {
        return Err(changed(message));
    }
    // What the edits write beside the records, such as a version a replacement resolved again.
    if expected
        .edited
        .is_some_and(|edited| editor.text() != edited)
    {
        return Err(changed(
            "what the save would write changed since its preview",
        ));
    }
    Ok(outcomes)
}

/// [`ApplyMode::Check`]: the list applied to a copy, which only a keychain look-up reads beside.
async fn check(
    cx: &Context,
    changes: &[ConfigChange],
    staged: &[Staged],
    named: &[SecretName],
    expected: Expected<'_>,
) -> Result<ApplyOutcome, OpError> {
    // A value the keychain item would refuse is refused here as the save refuses it.
    let secrets = secrets_for(cx, None)?;
    for (change, staged) in changes.iter().zip(staged) {
        if let (ConfigChange::SecretSet(request), Staged::Secret(source)) = (change, staged) {
            check_secret(cx, &secrets, request, source).await?;
        }
    }
    let mut commands = Vec::new();
    let (outcomes, text, original, before, after) = check_edit(cx, named, |editor| {
        // A credential written as text would reach the preview's lines and its review, so the
        // file as read must be valid for its credentials to be checked before any line is shown.
        let before = validated(cx, editor)?;
        refuse_literal_credentials(cx, &before)?;
        let mut index = 0;
        let mut outcomes = held_edit(
            cx,
            editor,
            changes,
            staged,
            expected,
            |change, own, editor| {
                index += 1;
                commands.extend(change.command(cx, own, editor, &changes[index..]));
            },
        )?;
        // A target shows as the whole list leaves it, since a later change of the list, such as
        // the setup's credential, writes keys of its table.
        let after = validated(cx, editor)?;
        for outcome in &mut outcomes {
            if let ChangeOutcome::TargetSet { target, .. } = outcome
                && let Some(located) = after.target(&target.name)
            {
                *target = shown(&target.name, located);
            }
        }
        Ok((
            outcomes,
            editor.text(),
            editor.original().to_owned(),
            before,
            after,
        ))
    })?;
    let servers = outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            ChangeOutcome::McpSet { server, .. } | ChangeOutcome::McpUse { server, .. } => {
                Some(server.view.clone())
            }
            _ => None,
        })
        .collect();
    let records = records(&outcomes).into_iter().cloned().collect();
    // No lock is held while the agents' packages are read.
    let allowed = allowances(cx, &before, &after, staged).await?;
    let copies: Vec<Copied<'_>> = changes
        .iter()
        .filter_map(|change| match change {
            ConfigChange::Copy { part, from, to } => Some(Copied {
                part,
                from: from.as_str(),
                to: to.as_str(),
            }),
            _ => None,
        })
        .collect();
    let mut groups = config_diff(&before, &after, &copies, &allowed);
    // Decided from the file alone, since a preview reads no secret.
    for (change, outcome) in changes.iter().zip(&outcomes) {
        if let (
            ConfigChange::SecretRemove(name, _),
            ChangeOutcome::SecretRemove {
                item: RemovedItem::Delete { .. },
                ..
            },
        ) = (change, outcome)
        {
            for group in &mut groups {
                if group.kind == "Secret"
                    && group.name == name.as_str()
                    && let Some(mark) = &mut group.mark
                {
                    mark.push_str(" and its value in the OS keychain");
                }
            }
        }
    }
    let file = cx.require_config_file()?;
    Ok(ApplyOutcome {
        preview: Some(Preview {
            changes: groups,
            file: home_relative(cx, file.path()),
            commands,
            reviewed: Reviewed {
                text: original,
                servers,
                records,
                edited: text,
            },
        }),
        outcomes,
        warnings: Vec::new(),
    })
}

/// Checks `changes`, each with its staging, as [`config_apply`] applies them, on a copy of the
/// file: the check before a frontend's first change, such as a source read.
///
/// # Errors
///
/// The first error of any change or of the validation.
pub(crate) fn check_changes(
    cx: &Context,
    changes: &[(&ConfigChange, &Staged)],
) -> Result<(), OpError> {
    let named: Vec<SecretName> = changes
        .iter()
        .flat_map(|(_, staged)| change::named(staged))
        .cloned()
        .collect();
    check_edit(cx, &named, |editor| {
        for (change, staged) in changes {
            change::edit(cx, editor, change, staged)?;
        }
        Ok(())
    })
}

/// Every change's edit in order, `before` called with the change, what it staged, and the editor as
/// the earlier changes left it.
fn edit_all(
    cx: &Context,
    editor: &mut ConfigEditor,
    changes: &[ConfigChange],
    staged: &[Staged],
    mut before: impl FnMut(&ConfigChange, &Staged, &ConfigEditor),
) -> Result<Vec<ChangeOutcome>, OpError> {
    changes
        .iter()
        .zip(staged)
        .map(|(change, staged)| {
            before(change, staged, editor);
            change::edit(cx, editor, change, staged)
        })
        .collect()
}

/// The allowance records `outcomes` wrote, in order.
fn records(outcomes: &[ChangeOutcome]) -> Vec<&AllowedServer> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            ChangeOutcome::McpSet { server, .. } | ChangeOutcome::McpUse { server, .. } => {
                Some(&server.record)
            }
            _ => None,
        })
        .collect()
}

/// `configuration_changed` for a save whose preview no longer holds, or a check of a file that
/// kept changing; a frontend checks the list again.
pub(crate) fn changed(message: &str) -> OpError {
    OpError::new(ErrorCode::ConfigurationChanged, message)
}
