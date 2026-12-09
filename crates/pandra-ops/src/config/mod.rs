//! The `pandra config` commands and what every command shares about the configuration: reading
//! it, the issues of a file that breaks a rule, and the refusal of writes from nested runs.

pub(crate) mod agent_package;
pub(crate) mod apply;
pub(crate) mod change;
pub(crate) mod change_rows;
pub(crate) mod console;
pub(crate) mod edit;
pub(crate) mod file;
pub(crate) mod list;
pub(crate) mod load;
pub(crate) mod mcp;
pub(crate) mod names;
pub(crate) mod nested;
pub(crate) mod new_target;
pub(crate) mod part;
pub(crate) mod secret;
pub(crate) mod secret_check;
pub(crate) mod secret_keychain;
pub(crate) mod secret_question;
pub(crate) mod secret_source;
pub(crate) mod set;
pub(crate) mod setup;
pub(crate) mod setup_changes;
pub(crate) mod setup_scope;
pub(crate) mod setup_target;
pub(crate) mod show;
pub(crate) mod show_agent;
pub(crate) mod target;
pub(crate) mod target_credential;
pub(crate) mod template;
pub(crate) mod token_step;
pub(crate) mod unuse;
pub(crate) mod users;
pub(crate) mod write;

use std::path::{Component, Path, PathBuf};

use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{ErrorCode, is_part_name};

use crate::{Context, OpError};

/// Refuses a name that is not a part name, as the name of `noun`, such as "a target".
pub(crate) fn check_part_name(name: &str, noun: &str) -> Result<(), OpError> {
    if is_part_name(name) {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::UsageError,
        format!(
            "\"{}\" is not {noun} name: use 1 to 64 characters a-z, 0-9, and -, starting with a letter or digit",
            Untrusted(name)
        ),
    ))
}

/// `path` as a command line names it, written into the file as an absolute path: a leading `~/`
/// is the home directory, anything else is joined to the current directory, and `.` segments go,
/// lexically, with nothing resolved on disk.
pub fn absolute_path(cx: &Context, path: &Path) -> PathBuf {
    let joined = match path.strip_prefix("~") {
        Ok(rest) => cx.dirs().home().join(rest),
        Err(_) => cx.current_dir().join(path),
    };
    joined
        .components()
        .filter(|part| *part != Component::CurDir)
        .collect()
}

/// `path` for a message, with the home directory written `~`.
pub(crate) fn home_path(cx: &Context, path: &Path) -> String {
    Escaped(home_relative(cx, path)).to_string()
}

/// `path` with the home directory written `~`, unescaped, for a frontend that escapes it.
pub(crate) fn home_relative(cx: &Context, path: &Path) -> String {
    match path.strip_prefix(cx.dirs().home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}
