//! `pandra harness use` and `pandra harness unuse`: the `version` or `path` in
//! `[harnesses.<name>]` that makes runs use one installation, written and removed through the
//! configuration writer.

use std::path::PathBuf;

use pandra_config::{ConfigEditor, ConfigRead, Configuration, KeyPath};
use pandra_harness::managed::{ReleaseVersion, SelectionProblem};
use pandra_protocol::{
    HarnessKind, HarnessPinRecord, HarnessUnuseDocument, HarnessUseDocument, Issue, SCHEMA_VERSION,
};

use super::adapter_for;
use super::install::configured_selection;
use super::rm::missing_pin;
use crate::run::installation;

use crate::config::load::{load, load_for_write};
use crate::config::nested::refuse_if_nested;
use crate::config::write::with_editor;
use crate::error::require_utf8;
use crate::{Context, OpError};

/// What `pandra harness use` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UseRequest {
    /// `use NAME@VERSION`.
    Version {
        /// The harness.
        harness: HarnessKind,
        /// The version.
        version: ReleaseVersion,
    },
    /// `use NAME --path PATH`, with the path absolute.
    Path {
        /// The harness.
        harness: HarnessKind,
        /// The program.
        path: PathBuf,
    },
}

/// The key path of `key` in `[harnesses.<harness>]`.
fn key(harness: HarnessKind, key: &str) -> KeyPath {
    KeyPath::new(["harnesses", harness.as_str(), key])
}

/// Refuses a pin `harness use` cannot write before anything is written: a path that is not UTF-8.
///
/// # Errors
///
/// The error of `require_utf8`.
pub(crate) fn check_use(request: &UseRequest) -> Result<(), OpError> {
    if let UseRequest::Path { path, .. } = request {
        require_utf8(path)?;
    }
    Ok(())
}

/// The edit of `harness use`: the pin's key set before the other is removed, so the table is never
/// emptied and keeps its place, its form, and the comments above it.
///
/// # Errors
///
/// The errors of editing; `usage_error` for a path that is not UTF-8, which [`check_use`] refuses
/// first.
pub(crate) fn edit_use(editor: &mut ConfigEditor, request: &UseRequest) -> Result<(), OpError> {
    match request {
        UseRequest::Version { harness, version } => {
            editor.set(&key(*harness, "version"), version.as_str().into())?;
            editor.remove(&key(*harness, "path"))?;
        }
        UseRequest::Path { harness, path } => {
            editor.set(&key(*harness, "path"), require_utf8(path)?.into())?;
            editor.remove(&key(*harness, "version"))?;
        }
    }
    Ok(())
}

/// The edit of `harness unuse`: `version` and `path` removed, and the table when that empties it.
///
/// # Errors
///
/// The errors of editing.
pub(crate) fn edit_unuse(editor: &mut ConfigEditor, harness: HarnessKind) -> Result<(), OpError> {
    editor.remove(&key(harness, "version"))?;
    editor.remove(&key(harness, "path"))?;
    Ok(())
}

/// `pandra harness use`: writes the pin; the document holds the pin in effect afterwards.
/// `version` and `path` replace each other, since a table cannot have both. A pin already as
/// asked leaves the file as it is.
///
/// # Errors
///
/// `nested_refused` from a nested run, the error of `require_utf8` for a path that is not UTF-8,
/// and the configuration's errors.
pub async fn harness_use(
    cx: &Context,
    request: &UseRequest,
) -> Result<HarnessUseDocument, OpError> {
    let harness = match request {
        UseRequest::Version { harness, .. } | UseRequest::Path { harness, .. } => *harness,
    };
    refuse_if_nested(cx)?;
    let config = load_for_write(cx)?;
    let settings = config
        .configuration()
        .and_then(|config| config.harness_settings(harness));
    let version_now = settings
        .and_then(|s| s.version.as_ref())
        .map(|v| v.value.as_str());
    let path_now = settings
        .and_then(|s| s.path.as_ref())
        .map(|p| p.value.as_path());
    let unchanged = match request {
        UseRequest::Version { version, .. } => {
            version_now == Some(version.as_str()) && path_now.is_none()
        }
        UseRequest::Path { path, .. } => path_now == Some(path.as_path()) && version_now.is_none(),
    };
    if unchanged {
        return Ok(use_document(cx, harness, &config));
    }
    check_use(request)?;
    with_editor(cx, &[], |editor| edit_use(editor, request)).await?;
    let config = load(cx)?;
    Ok(use_document(cx, harness, &config))
}

/// `pandra harness unuse`: removes `version` and `path`, and the table when that empties it; the
/// document holds the pin it removed. Without either key, or without the file, the file is left as
/// it is.
///
/// # Errors
///
/// `nested_refused` from a nested run, and the configuration's errors.
pub async fn harness_unuse(
    cx: &Context,
    harness: HarnessKind,
) -> Result<HarnessUnuseDocument, OpError> {
    refuse_if_nested(cx)?;
    let config = load_for_write(cx)?;
    let removed = pin_of(config.configuration(), harness);
    if removed.is_some() {
        with_editor(cx, &[], |editor| edit_unuse(editor, harness)).await?;
    }
    Ok(HarnessUnuseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        removed,
        warnings: Vec::new(),
    })
}

/// The document of `harness use`: the pin `config` holds, and the warning when it selects no
/// installation.
fn use_document(cx: &Context, harness: HarnessKind, config: &ConfigRead) -> HarnessUseDocument {
    HarnessUseDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        pin: pin_of(config.configuration(), harness),
        warnings: pinned_but_missing(cx, harness, config),
    }
}

/// The warning that the version `config` pins is not installed, or that its `path` is not an
/// executable file, decided as a run selects the installation; nothing when the pin selects one.
fn pinned_but_missing(cx: &Context, harness: HarnessKind, config: &ConfigRead) -> Vec<Issue> {
    let Some(adapter) = adapter_for(harness) else {
        return Vec::new();
    };
    match configured_selection(cx, adapter, config.configuration())
        .map(|selection| selection.result)
    {
        Ok(Err(SelectionProblem::PinnedVersionMissing { version })) => {
            vec![missing_pin(
                cx,
                harness,
                &version,
                None,
                config.configuration(),
            )]
        }
        Ok(Err(problem @ SelectionProblem::PinnedPathMissing { .. })) => {
            vec![installation::selection_issue(cx, harness, &problem, None, None).0]
        }
        _ => Vec::new(),
    }
}

/// The pin of `harness` as the configuration has it, with the file and line of its key.
pub(crate) fn pin_of(
    config: Option<&Configuration>,
    harness: HarnessKind,
) -> Option<HarnessPinRecord> {
    let settings = config?.harness_settings(harness)?;
    if let Some(version) = &settings.version {
        return Some(HarnessPinRecord {
            version: Some(version.value.clone()),
            path: None,
            file: version.at.file.to_string_lossy().into_owned(),
            line: version.at.line,
        });
    }
    settings.path.as_ref().map(|path| HarnessPinRecord {
        version: None,
        path: Some(path.value.to_string_lossy().into_owned()),
        file: path.at.file.to_string_lossy().into_owned(),
        line: path.at.line,
    })
}
