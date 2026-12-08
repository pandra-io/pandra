//! Shared fixtures and value builders for `pandra-project` integration tests.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_project::{GUILD_FILE, Guild, GuildError, Location, Source};
use pandra_protocol::Reference;
use pandra_test_support::{TempDir, git_env};

/// A temporary directory holding a Git repository `repo` and a sibling directory `outside`, with
/// an environment that stops repository search at the temporary root.
pub(crate) struct GuildTree {
    _temp: TempDir,
    pub(crate) repo: PathBuf,
    pub(crate) outside: PathBuf,
    pub(crate) env: EnvVars,
}

impl GuildTree {
    pub(crate) fn new() -> Self {
        let temp = TempDir::new();
        let root = fs::canonicalize(temp.path()).expect("a canonical temporary directory");
        let repo = root.join("repo");
        let outside = root.join("outside");
        write(&repo.join(".git/HEAD"), "ref: refs/heads/main\n");
        fs::create_dir_all(&outside).expect("a directory outside it");
        let env = git_env(&root);
        Self {
            _temp: temp,
            repo,
            outside,
            env,
        }
    }

    /// Writes `pandra-guild.toml` at `repo` with `text`.
    pub(crate) fn write_guild(&self, text: &str) {
        write(&self.repo.join(GUILD_FILE), text);
    }

    pub(crate) fn try_find(&self, start: &Path) -> Result<Guild, GuildError> {
        Guild::find(start, &self.env)
    }

    pub(crate) fn find(&self, start: &Path) -> Guild {
        self.try_find(start).expect("a guild is found")
    }

    pub(crate) fn searched(&self, start: &Path) -> Vec<PathBuf> {
        match self.try_find(start) {
            Err(GuildError::NotFound { searched }) => searched,
            other => panic!("no guild: {other:?}"),
        }
    }
}

/// Writes `text` to `path`, creating parent directories as needed.
pub(crate) fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("the parent directory");
    }
    fs::write(path, text).expect("the file is written");
}

/// Creates `path` and any missing parent directories, returning `path`.
pub(crate) fn mkdir(path: &Path) -> PathBuf {
    fs::create_dir_all(path).expect("the directory");
    path.to_owned()
}

pub(crate) fn at(line: u32, column: u32) -> Location {
    Location { line, column }
}

pub(crate) fn oci(text: &str) -> Source {
    let Ok(Reference::Oci(reference)) = Reference::parse(text) else {
        panic!("{text} is an OCI reference");
    };
    Source::Oci {
        written: text.to_owned(),
        reference,
    }
}

pub(crate) fn local(path: &str) -> Source {
    Source::Local {
        path: path.to_owned(),
    }
}

/// The environment Git reads, with `HOME` pointed at `home` and system Git config disabled.
pub(crate) fn git_home_env(home: &Path) -> EnvVars {
    EnvVars::from_vars(
        [
            (OsString::from("HOME"), home.as_os_str().to_os_string()),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ]
        .into_iter()
        .chain(std::env::var_os("PATH").map(|path| (OsString::from("PATH"), path))),
    )
}
