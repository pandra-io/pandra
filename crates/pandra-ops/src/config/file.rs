//! `pandra config path` and `pandra config validate`: the file to edit with another tool, and its
//! check afterwards.

use std::path::Path;

use pandra_config::ConfigRead;
use pandra_protocol::{ConfigFileDocument, SCHEMA_VERSION};

use super::load::{broken_rules, load, problem_error};
use crate::{Context, OpError};

/// The configuration file that commands read and write, whether or not it exists. Nothing is
/// read, so a file that is not valid and a nested invocation get the path too.
///
/// # Errors
///
/// `usage_error` with `--no-config`.
pub fn config_path(cx: &Context) -> Result<ConfigFileDocument, OpError> {
    Ok(document(cx.config_file_for("config path")?.path()))
}

/// Checks the configuration file as a run checks it, without reading a secret's value.
///
/// # Errors
///
/// `usage_error` with `--no-config`, `configuration_not_found` for a missing named file, and
/// `configuration_invalid` with one issue per problem.
pub fn config_validate(cx: &Context) -> Result<ConfigFileDocument, OpError> {
    let path = cx.config_file_for("config validate")?.path();
    // `load` returns a file that cannot be used as its error.
    let ConfigRead::Read(config) = load(cx)? else {
        return Ok(document(path));
    };
    match broken_rules(cx, &config) {
        Some(problem) => Err(problem_error(cx, &problem)),
        None => Ok(document(path)),
    }
}

/// The document for `path`, which is absolute: a relative file was joined to the current
/// directory when it was selected.
fn document(path: &Path) -> ConfigFileDocument {
    ConfigFileDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        file: path.to_string_lossy().into_owned(),
        exists: path.exists(),
        warnings: Vec::new(),
    }
}
