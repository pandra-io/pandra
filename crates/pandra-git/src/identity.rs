//! The user's Git identity from the host's global configuration, which a VM's guest gets.

use std::path::Path;

use pandra_fs::EnvVars;

use crate::GitError;
use crate::git::Git;

/// `user.name` and `user.email` of a Git configuration, each `None` when it is not set.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitIdentity {
    /// `user.name`.
    pub name: Option<String>,
    /// `user.email`.
    pub email: Option<String>,
}

/// `user.name` and `user.email` of the global configuration that `env` selects, with the files
/// it includes followed, read by `git` in `/` with hooks off, so no repository's configuration
/// counts. A value that is not UTF-8 counts as not set.
///
/// # Errors
///
/// [`GitError`] when `git` cannot run or fails other than by finding no value.
pub fn global_identity(env: &EnvVars) -> Result<GitIdentity, GitError> {
    let git = Git::plain(Path::new("/"), env);
    let value = |key: &str| -> Result<Option<String>, GitError> {
        let output = git.output(["config", "--global", "--includes", "--get", key])?;
        Ok(git.answer(output)?.and_then(|bytes| {
            let mut text = String::from_utf8(bytes).ok()?;
            if text.ends_with('\n') {
                text.pop();
            }
            Some(text)
        }))
    };
    Ok(GitIdentity {
        name: value("user.name")?,
        email: value("user.email")?,
    })
}
