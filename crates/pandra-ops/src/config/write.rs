//! The one write path of the configuration file: under the configuration lock, the whole result
//! validated, the adapters' rules included, before it is saved.

use pandra_config::{
    ConfigEditor, ConfigIssue, ConfigProblem, Configuration, KeyPath, ProblemKind, Rule, Saved,
};
use pandra_protocol::{ErrorCode, SecretName};
use pandra_state::Store;

use crate::config::load::{refused_write, rule_issues};
use crate::config::secret::define_secret_step;
use crate::config::token_step::with_token_steps;
use crate::store::lock_config;
use crate::{Context, OpError};

/// Takes the configuration lock, opens the file, applies `edit`, checks the result against the
/// specification and the adapters' rules, and saves it. `named` holds the secrets the command's
/// own `--secret` gave: a refusal because the file does not define one of them gains the step
/// that defines it.
///
/// # Errors
///
/// `usage_error` with `--no-config`, `configuration_invalid` with every problem when the result
/// breaks a rule, except a target's missing model that the file already had and the edit left as
/// it was, and the errors of `edit`, locking, reading, and writing. The file is unchanged after an
/// error.
pub(crate) async fn with_editor<T>(
    cx: &Context,
    named: &[SecretName],
    edit: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
) -> Result<(T, Saved), OpError> {
    let (out, (), saved) = with_editor_then(cx, named, edit, async || Ok(())).await?;
    Ok((out, saved))
}

/// [`with_editor`] with `then` run between the validation and the save, under the same lock,
/// such as the keychain write of a value whose file entry the edit wrote: a file that breaks a
/// rule leaves `then` unrun, and an error of `then` leaves the file unchanged.
///
/// # Errors
///
/// As [`with_editor`], and the errors of `then`.
pub(crate) async fn with_editor_then<T, U>(
    cx: &Context,
    named: &[SecretName],
    edit: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
    then: impl AsyncFnOnce() -> Result<U, OpError>,
) -> Result<(T, U, Saved), OpError> {
    let path = cx.require_config_file()?;
    let mut locks = Store::open(cx.dirs())?.lock_dir()?;
    let lock = lock_config(cx, &mut locks, path.path()).await?;
    // A file that breaks a rule is still opened, so that `config unset` can remove the key.
    let mut editor = ConfigEditor::open(path, cx.dirs().home(), &lock)?;
    let out = checked_edit(cx, &mut editor, named, edit)?;
    let then = then().await?;
    let saved = editor.save(&lock)?;
    Ok((out, then, saved))
}

/// Opens the file without the lock, applies `edit`, and checks the result as [`with_editor`]
/// does, writing nothing: the check before a command's first change, such as a keychain write.
/// It opens no store and takes no lock, so a refusal leaves no directory behind.
///
/// # Errors
///
/// As [`with_editor`], without the errors of locking and writing.
pub(crate) fn check_edit<T>(
    cx: &Context,
    named: &[SecretName],
    edit: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
) -> Result<T, OpError> {
    let path = cx.require_config_file()?;
    let mut editor = ConfigEditor::open_to_check(path, cx.dirs().home())?;
    checked_edit(cx, &mut editor, named, edit)
}

/// Applies `edit` to `editor` and refuses a result that breaks a rule, except a target's missing
/// model that the file already had and the edit left as it was; a refusal for a secret of `named`
/// that the file does not define gains the step that defines it, and one for a token's table
/// without a required key the step that sets the whole table.
fn checked_edit<T>(
    cx: &Context,
    editor: &mut ConfigEditor,
    named: &[SecretName],
    edit: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
) -> Result<T, OpError> {
    let steps = |editor: &ConfigEditor, error| {
        with_token_steps(cx, editor, with_define_steps(cx, editor, named, error))
    };
    let baseline = RuleBaseline::of(cx, editor);
    let out = edit(editor).map_err(|error| steps(editor, error))?;
    baseline
        .check(cx, editor)
        .map_err(|error| steps(editor, error))?;
    Ok(out)
}

/// Whether `edit` would be saved: it is applied to `editor` and checked as a write is. The caller
/// refuses its command after the trial, so the editor's changes are never saved.
pub(crate) fn trial<T>(
    cx: &Context,
    editor: &mut ConfigEditor,
    edit: impl FnOnce(&mut ConfigEditor) -> Result<T, OpError>,
) -> Result<(), OpError> {
    let baseline = RuleBaseline::of(cx, editor);
    edit(editor)?;
    baseline.check(cx, editor)
}

/// The harness rules' issues that a file breaks before an edit and that the edit may leave: a
/// target that needs a model can break without an edit, when Pi's own settings change, so an edit
/// that leaves such a target as it was (one step of the remediation among them) is not refused
/// for it. Every other issue, and an edit of that target, is.
struct RuleBaseline(Vec<(ConfigIssue, Option<String>)>);

impl RuleBaseline {
    /// The `ModelRequired` issues of the file `editor` holds, each with its target's table.
    fn of(cx: &Context, editor: &ConfigEditor) -> Self {
        Self(
            editor
                .validate()
                .map_or_default(|config| rule_issues(cx, &config))
                .into_iter()
                .filter(|issue| matches!(issue.rule, Rule::ModelRequired { .. }))
                .map(|issue| {
                    let table = table_text(editor, &issue.key);
                    (issue, table)
                })
                .collect(),
        )
    }

    /// Validates the configuration `editor` holds and checks it against the harness rules, except
    /// for the issues of the baseline whose table is unchanged.
    ///
    /// # Errors
    ///
    /// `configuration_invalid` with every problem.
    fn check(&self, cx: &Context, editor: &ConfigEditor) -> Result<(), OpError> {
        let config = validated(cx, editor)?;
        let mut issues: Vec<_> = rule_issues(cx, &config)
            .into_iter()
            .filter(|issue| {
                !self.0.iter().any(|(old, table)| {
                    old.key == issue.key
                        && old.rule == issue.rule
                        && *table == table_text(editor, &issue.key)
                })
            })
            .collect();
        if !issues.is_empty() {
            // The file as read is checked only on this path.
            if let Ok(before) = editor.validate_original() {
                at_lines_before(&mut issues, &rule_issues(cx, &before));
            }
            return Err(refused_write(
                cx,
                &ConfigProblem {
                    path: config.path().to_owned(),
                    kind: ProblemKind::Invalid(issues),
                },
                editor.written(),
            ));
        }
        Ok(())
    }
}

/// The text of the value at `key` in `editor`, such as a target's table.
fn table_text(editor: &ConfigEditor, key: &str) -> Option<String> {
    KeyPath::parse(key)
        .ok()
        .and_then(|key| editor.get(&key).map(ToString::to_string))
}

/// `error` with the step that defines each secret of `named` that the file `editor` holds does
/// not define, when `error` refuses the file. An edit can refuse through its own validation, so
/// the file is validated again here, only on this path, to read the problem's rules.
fn with_define_steps(
    cx: &Context,
    editor: &ConfigEditor,
    named: &[SecretName],
    error: OpError,
) -> OpError {
    if named.is_empty() || error.code() != ErrorCode::ConfigurationInvalid {
        return error;
    }
    let Err(ConfigProblem {
        kind: ProblemKind::Invalid(issues),
        ..
    }) = editor.validate()
    else {
        return error;
    };
    let undefined = named.iter().filter(|name| {
        issues.iter().any(|issue| {
            matches!(&issue.rule, Rule::UndefinedReference { kind: "secret", name: used } if used == name.as_str())
        })
    });
    error.with_remediations(undefined.map(|name| define_secret_step(cx, name)))
}

/// The configuration `editor` holds, validated against the specification's rules; a problem is
/// refused as [`refused_write`] refuses it, naming no line for a key the edit wrote, and a problem
/// the file already had at its line in the file.
///
/// # Errors
///
/// `configuration_invalid` with every problem.
pub(crate) fn validated(cx: &Context, editor: &ConfigEditor) -> Result<Configuration, OpError> {
    editor
        .validate()
        .map_err(|problem| refused_write(cx, &at_original_lines(editor, problem), editor.written()))
}

/// `problem` with each issue the file had before the edit at the line the file has it on, as
/// [`at_lines_before`] puts it. The file as read is validated only on this path.
fn at_original_lines(editor: &ConfigEditor, mut problem: ConfigProblem) -> ConfigProblem {
    if let (
        ProblemKind::Invalid(issues),
        Err(ConfigProblem {
            kind: ProblemKind::Invalid(before),
            ..
        }),
    ) = (&mut problem.kind, editor.validate_original())
    {
        at_lines_before(issues, &before);
    }
    problem
}

/// Puts each of `issues` that `before`, the issues of the file as read, also has (the same key
/// and rule) at the line `before` gives: the edited document's lines move when the edit writes
/// above them, and that document is never saved.
fn at_lines_before(issues: &mut [ConfigIssue], before: &[ConfigIssue]) {
    for issue in issues {
        if let Some(old) = before
            .iter()
            .find(|old| old.key == issue.key && old.rule == issue.rule)
        {
            issue.line = old.line;
        }
    }
}
