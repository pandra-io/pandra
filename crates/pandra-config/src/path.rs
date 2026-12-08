//! Which configuration file is used.

use std::fmt;
use std::path::{Path, PathBuf};

use pandra_fs::{Dirs, EnvFlagError, EnvVars};

/// The name of the file in the configuration directory.
const FILE_NAME: &str = "config.toml";

/// The environment variable that names the configuration file.
const ENV_NAME: &str = "PANDRA_CONFIG_FILE";

/// The environment variable that chooses no configuration file, as `--no-config` does.
pub const NO_CONFIG_ENV: &str = "PANDRA_NO_CONFIG";

/// What chose the configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigOrigin {
    /// The `--config-file` option.
    Flag,
    /// The `PANDRA_CONFIG_FILE` environment variable.
    Environment,
    /// The default location, `config.toml` in the configuration directory.
    Default,
}

impl fmt::Display for ConfigOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Flag => "--config-file",
            Self::Environment => "PANDRA_CONFIG_FILE",
            Self::Default => "the default location",
        })
    }
}

/// The selected configuration file and what chose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPath {
    path: PathBuf,
    origin: ConfigOrigin,
}

impl ConfigPath {
    /// Selects the file: `flag` first, then `PANDRA_CONFIG_FILE` (an empty value is unset), then
    /// `config.toml` in the configuration directory. A relative path is resolved against
    /// `current_dir`, without its `.` components; `..` stays, since a link may come before it.
    pub fn select(flag: Option<&Path>, env: &EnvVars, dirs: &Dirs, current_dir: &Path) -> Self {
        let named = flag.map(|path| (path, ConfigOrigin::Flag)).or_else(|| {
            env.get(ENV_NAME)
                .filter(|value| !value.is_empty())
                .map(|value| (Path::new(value), ConfigOrigin::Environment))
        });
        match named {
            Some((path, origin)) => Self {
                path: current_dir.join(path).components().collect(),
                origin,
            },
            None => Self {
                path: dirs.config_dir().join(FILE_NAME),
                origin: ConfigOrigin::Default,
            },
        }
    }

    /// The path of the file, which may not exist.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What chose the file.
    pub fn origin(&self) -> ConfigOrigin {
        self.origin
    }
}

/// Which configuration a command uses: a file, or none (`--no-config`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// The configuration file, which may not exist.
    File(ConfigPath),
    /// No configuration: every value takes its default, and writes are refused.
    NoConfig,
}

/// The two global flags that choose the configuration.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConfigFlags<'a> {
    /// `--config-file`.
    pub file: Option<&'a Path>,
    /// `--no-config`.
    pub no_config: bool,
}

/// The settings that choose the configuration contradict each other.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    /// Both no configuration and a named file were chosen; `none` is `--no-config` or
    /// `PANDRA_NO_CONFIG`, `file` is `--config-file` or `PANDRA_CONFIG_FILE`.
    #[error("{none} cannot be combined with {file}")]
    Conflict {
        /// What chose no configuration.
        none: &'static str,
        /// What named a file.
        file: &'static str,
    },
    /// `PANDRA_NO_CONFIG` holds neither a true nor a false value.
    #[error(transparent)]
    Flag(#[from] EnvFlagError),
}

impl ConfigSource {
    /// Chooses the configuration. Choosing none and choosing a file are separate settings, each
    /// from its flag and then its variable (`PANDRA_NO_CONFIG` read as a boolean, an empty
    /// `PANDRA_CONFIG_FILE` unset); both chosen, in any combination, is a conflict naming the two.
    ///
    /// # Errors
    ///
    /// [`SelectError::Conflict`] as above, and [`SelectError::Flag`] when `PANDRA_NO_CONFIG` is
    /// not a boolean word.
    pub fn select(
        flags: ConfigFlags<'_>,
        env: &EnvVars,
        dirs: &Dirs,
        current_dir: &Path,
    ) -> Result<Self, SelectError> {
        let asked_none = flags.no_config || env.flag(NO_CONFIG_ENV)? == Some(true);
        let file_variable = env.get(ENV_NAME).is_some_and(|value| !value.is_empty());
        if asked_none && (flags.file.is_some() || file_variable) {
            return Err(SelectError::Conflict {
                none: if flags.no_config {
                    "--no-config"
                } else {
                    NO_CONFIG_ENV
                },
                file: if flags.file.is_some() {
                    "--config-file"
                } else {
                    ENV_NAME
                },
            });
        }
        if asked_none {
            return Ok(Self::NoConfig);
        }
        Ok(Self::File(ConfigPath::select(
            flags.file,
            env,
            dirs,
            current_dir,
        )))
    }

    /// The configuration file, or `None` for no configuration.
    pub fn path(&self) -> Option<&ConfigPath> {
        match self {
            Self::File(path) => Some(path),
            Self::NoConfig => None,
        }
    }

    /// Whether no configuration was chosen; nested children then get `PANDRA_NO_CONFIG=1` and no
    /// `PANDRA_CONFIG_FILE`.
    pub fn is_no_config(&self) -> bool {
        matches!(self, Self::NoConfig)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            pairs
                .iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
    }

    /// A row's name, `--config-file`, `--no-config`, the variables, and the expected result.
    type Row<'a> = (
        &'a str,
        Option<&'a str>,
        bool,
        &'a [(&'a str, &'a str)],
        Result<ConfigSource, SelectError>,
    );

    #[test]
    fn select_rows() {
        let dirs = Dirs::from_env(&env(&[("HOME", "/home/u")])).expect("dirs");
        let current = Path::new("/work");
        let conflict = |none, file| Err(SelectError::Conflict { none, file });
        let rows: [Row<'_>; 7] = [
            ("flag none", None, true, &[], Ok(ConfigSource::NoConfig)),
            (
                "variable none",
                None,
                false,
                &[("PANDRA_NO_CONFIG", "true")],
                Ok(ConfigSource::NoConfig),
            ),
            (
                "both flags",
                Some("a.toml"),
                true,
                &[],
                conflict("--no-config", "--config-file"),
            ),
            (
                "file flag, none variable",
                Some("a.toml"),
                false,
                &[("PANDRA_NO_CONFIG", "1")],
                conflict("PANDRA_NO_CONFIG", "--config-file"),
            ),
            (
                "none flag, file variable",
                None,
                true,
                &[("PANDRA_CONFIG_FILE", "/x/config.toml")],
                conflict("--no-config", "PANDRA_CONFIG_FILE"),
            ),
            (
                "both variables",
                None,
                false,
                &[
                    ("PANDRA_NO_CONFIG", "1"),
                    ("PANDRA_CONFIG_FILE", "/x/config.toml"),
                ],
                conflict("PANDRA_NO_CONFIG", "PANDRA_CONFIG_FILE"),
            ),
            (
                "empty file variable is unset",
                None,
                true,
                &[("PANDRA_CONFIG_FILE", "")],
                Ok(ConfigSource::NoConfig),
            ),
        ];
        for (name, file, no_config, vars, expected) in rows {
            let flags = ConfigFlags {
                file: file.map(Path::new),
                no_config,
            };
            assert_eq!(
                ConfigSource::select(flags, &env(vars), &dirs, current),
                expected,
                "{name}"
            );
        }
    }
}
