//! `pandra config edit`: the user's editor on a copy of the file, checked before it replaces the
//! file under the configuration lock.

use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use pandra_backend::{ExitStatus, FileLocations, TerminalSession, process_spec};
use pandra_config::{
    ConfigError, ConfigOrigin, ConfigPath, ConfigProblem, ProblemKind, SCHEMA_LINE, parse_text,
};
use pandra_fs::{FsError, random_bytes, to_hex, write_atomic};
use pandra_harness::{FileRole, LaunchArg, LaunchDescription, StdioMode};
use pandra_package::Escaped;
use pandra_protocol::{
    ConfigEditDocument, EditAction, ErrorCode, Event, Issue, IssueCode, SCHEMA_VERSION,
};
use pandra_state::Store;
use serde_json::json;

use super::load::{issue_code, issue_message, located, rule_issues};
use super::nested::refuse_if_nested;
use crate::prompt::{Answer, ConfirmDefault, Question};
use crate::remedy::config_command;
use crate::store::{lock_config, problem_reason};
use crate::{Context, Interaction, OpError, Remediation};

/// The mode of the copy and of a configuration file `config edit` creates.
const FILE_MODE: u32 = 0o600;

/// What `pandra config edit` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRequest {
    /// The editor as the user wrote it: `$VISUAL`, else `$EDITOR`, else `vi`. The shell reads it,
    /// so quoted paths and arguments work.
    pub editor: OsString,
}

/// Opens a copy of the configuration in the user's editor, offers to edit it again while it
/// breaks a rule, and saves it under the configuration lock when the file did not change
/// meanwhile.
///
/// # Errors
///
/// `nested_refused` in a nested invocation; `usage_error` with `--no-config` and without a
/// terminal; `io_error` when the editor fails, keeping the copy; `configuration_changed` when the
/// file changed while the copy was open, keeping the copy; and the errors of reading and
/// writing.
pub async fn config_edit(
    cx: &Context,
    request: EditRequest,
) -> Result<ConfigEditDocument, OpError> {
    refuse_if_nested(cx)?;
    let path = cx.require_config_file()?;
    if cx.interaction() != Interaction::Terminal {
        return Err(no_terminal(cx));
    }
    let target = final_target(path.path())?;
    let original = read_raw(&target)?;
    let start = original
        .clone()
        .unwrap_or_else(|| format!("{SCHEMA_LINE}\n\n"));
    let copy = create_copy(cx, &start)?;
    let file = path.path().to_string_lossy().into_owned();
    // A kept copy is named in the error's details, so a document never carries one.
    let document = |action| ConfigEditDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: file.clone(),
        action,
        copy: None,
        warnings: Vec::new(),
    };
    let text = loop {
        run_editor(cx, &request.editor, &copy).await?;
        let text =
            fs::read_to_string(&copy).map_err(|source| keep(&copy, io_failure(&copy, source)))?;
        if text == start {
            remove(&copy);
            return Ok(document(EditAction::Unchanged));
        }
        let issues = problems(&target, &text, cx);
        if issues.is_empty() {
            break text;
        }
        for issue in issues {
            cx.emit(Event::Warning(issue));
        }
        let again = cx
            .prompter()
            .ask(&Question::Confirm {
                message: "Edit again?".to_owned(),
                default: ConfirmDefault::No,
            })
            .map_err(|error| keep(&copy, error.into()))?;
        match again {
            Answer::Yes => {}
            Answer::No => {
                remove(&copy);
                return Ok(document(EditAction::Discarded));
            }
            _ => {
                let cancelled = OpError::new(ErrorCode::Interrupted, "nothing was saved");
                return Err(keep(&copy, cancelled));
            }
        }
    };
    save(cx, path, &target, original.as_deref(), &text, &copy).await?;
    remove(&copy);
    Ok(document(EditAction::Saved))
}

/// The usage error without a terminal, with the commands that change the file without an editor.
fn no_terminal(cx: &Context) -> OpError {
    let step = |args: &[&str], description: &str| Remediation {
        command: config_command(cx, args.iter().copied()),
        needs_user: false,
        description: description.to_owned(),
    };
    // Allowing a server to receive values is the user's decision.
    let users = |remediation: Remediation| Remediation {
        needs_user: true,
        ..remediation
    };
    [
        step(&["set", "KEY", "VALUE"], "set one key, or a whole list"),
        step(&["unset", "KEY"], "remove one key"),
        step(
            &["secret", "set", "NAME", "..."],
            "register a logical secret",
        ),
        step(&["target", "set", "NAME", "..."], "change a target"),
        users(step(
            &["mcp", "set", "NAME", "..."],
            "assign MCP input values",
        )),
        step(&["path"], "print the file to edit with another tool"),
        step(&["validate"], "check the file after editing it"),
    ]
    .into_iter()
    .fold(
        OpError::new(ErrorCode::UsageError, "config edit needs a terminal"),
        OpError::with_remediation,
    )
}

/// The file a link names, followed to its end; a missing file is itself.
fn final_target(path: &Path) -> Result<PathBuf, OpError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            fs::canonicalize(path).map_err(|source| io_failure(path, source))
        }
        Ok(_) => Ok(path.to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_owned()),
        Err(source) => Err(io_failure(path, source)),
    }
}

/// The file's text as it is, or `None` when it does not exist. It is not parsed: an edit may
/// repair a file that is not TOML.
fn read_raw(path: &Path) -> Result<Option<String>, OpError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_failure(path, source)),
    }
}

/// Writes the copy at `<data>/tmp/config-edit-<16 hex>.toml`, readable by the user only.
fn create_copy(cx: &Context, text: &str) -> Result<PathBuf, OpError> {
    let dir = cx.dirs().data_dir().join("tmp");
    pandra_fs::create_private_dirs(&dir).map_err(|source| io_failure(&dir, source))?;
    let copy = dir.join(format!(
        "config-edit-{}.toml",
        to_hex(&random_bytes::<8>()?)
    ));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(&copy)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|source| io_failure(&copy, source))?;
    Ok(copy)
}

/// Runs the editor on the copy as Git runs `core.editor`: `/bin/sh -c '<editor> "$@"' <editor>
/// <copy>`, on the terminal, with the environment Pandra started with.
async fn run_editor(cx: &Context, editor: &OsStr, copy: &Path) -> Result<(), OpError> {
    let mut script = editor.to_os_string();
    script.push(" \"$@\"");
    let description = LaunchDescription {
        args: vec![
            LaunchArg::Text("-c".into()),
            LaunchArg::Text(script),
            LaunchArg::Text(editor.to_os_string()),
            LaunchArg::Text(copy.as_os_str().to_owned()),
        ],
        env: Vec::new(),
        files: Vec::new(),
        cwd: FileRole::Workspace,
        home_updates: Vec::new(),
        sign_in: None,
        credential_variable: None,
    };
    // The launch makes a private directory of its own, which the editor does not use.
    let run = copy.with_extension("run");
    let locations = FileLocations {
        generation: None,
        home: cx.current_dir().to_owned(),
        workspace: cx.current_dir().to_owned(),
        pandra_bin: cx.pandra_bin().to_owned(),
        run: run.clone(),
        socket: None,
    };
    let env = cx.env_vars().to_pairs();
    let failed = |error: pandra_backend::BackendError| {
        keep(
            copy,
            OpError::new(
                ErrorCode::IoError,
                format!("cannot start the editor: {error}"),
            ),
        )
    };
    let spec = process_spec(
        Path::new("/bin/sh"),
        &description,
        &locations,
        env,
        StdioMode::Terminal,
    )
    .map_err(failed)?;
    let mut process = TerminalSession::start(&spec).map_err(|error| {
        let _ = fs::remove_dir(&run);
        failed(error)
    })?;
    let exit = process.wait().await.map_err(failed);
    let _ = fs::remove_dir(&run);
    match exit?.status {
        ExitStatus::Code(0) => Ok(()),
        ExitStatus::Code(code) => Err(keep(
            copy,
            OpError::new(
                ErrorCode::IoError,
                format!("the editor exited with status {code}"),
            ),
        )),
        ExitStatus::Signal(signal) => Err(keep(
            copy,
            OpError::new(
                ErrorCode::IoError,
                format!("the editor was killed by signal {signal}"),
            ),
        )),
    }
}

/// The problems of the edited text, each as `<file name>:<line>: <message>`.
fn problems(target: &Path, text: &str, cx: &Context) -> Vec<Issue> {
    let issues = match parse_text(target, text, cx.dirs().home()) {
        Ok(config) => rule_issues(cx, &config),
        Err(ConfigProblem {
            kind: ProblemKind::Invalid(issues),
            ..
        }) => issues,
        Err(ConfigProblem {
            kind: ProblemKind::NotToml { line },
            ..
        }) => {
            return vec![Issue {
                code: IssueCode::ConfigurationInvalid,
                message: located(target, Some(line), "the file is not TOML"),
                details: Some(json!({ "line": line })),
            }];
        }
        Err(problem) => {
            let file = target.file_name().unwrap_or(target.as_os_str());
            return vec![Issue {
                code: IssueCode::ConfigurationInvalid,
                message: format!(
                    "{}: {}",
                    Escaped(file.to_string_lossy()),
                    problem_reason(&problem.kind)
                ),
                details: None,
            }];
        }
    };
    issues
        .iter()
        .map(|issue| Issue {
            code: issue_code(&issue.rule),
            message: located(target, Some(issue.line), &issue_message(issue)),
            details: Some(json!({ "key": issue.key, "line": issue.line })),
        })
        .collect()
}

/// Saves `text` over `target`, the file at the end of `path`'s links, under `path`'s configuration
/// lock, unless the file changed since it was read as `original`.
async fn save(
    cx: &Context,
    path: &ConfigPath,
    target: &Path,
    original: Option<&str>,
    text: &str,
    copy: &Path,
) -> Result<(), OpError> {
    let mut locks = Store::open(cx.dirs())?.lock_dir()?;
    let _lock = lock_config(cx, &mut locks, path.path()).await?;
    if read_raw(target)?.as_deref() != original {
        return Err(keep(
            copy,
            OpError::new(
                ErrorCode::ConfigurationChanged,
                format!(
                    "{} changed while the copy was open; your edit is kept at {}",
                    Escaped(target.display()),
                    Escaped(copy.display())
                ),
            ),
        ));
    }
    let mode = match fs::metadata(target) {
        Ok(metadata) => metadata.permissions().mode() & 0o777,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = target.parent().unwrap_or(Path::new("/"));
            if !parent.is_dir() {
                if path.origin() != ConfigOrigin::Default {
                    return Err(keep(
                        copy,
                        ConfigError::DirectoryMissing {
                            path: target.to_owned(),
                        }
                        .into(),
                    ));
                }
                pandra_fs::create_private_dirs(parent)
                    .map_err(|source| keep(copy, io_failure(parent, source)))?;
            }
            FILE_MODE
        }
        Err(source) => return Err(keep(copy, io_failure(target, source))),
    };
    write_atomic(target, text.as_bytes(), mode).map_err(|error| keep(copy, error.into()))
}

/// `error` with the kept copy named in its details.
fn keep(copy: &Path, error: OpError) -> OpError {
    error.with_details(json!({ "copy": copy.to_string_lossy() }))
}

/// Removes the copy; a copy left behind is only a file in Pandra's own `tmp`.
fn remove(copy: &Path) {
    let _ = fs::remove_file(copy);
}

/// An I/O failure on `path`.
fn io_failure(path: &Path, source: io::Error) -> OpError {
    FsError::Io {
        operation: "use the file",
        path: path.to_owned(),
        source,
    }
    .into()
}
