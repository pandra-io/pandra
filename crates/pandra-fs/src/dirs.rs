//! The directories Pandra keeps its files in.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::EnvVars;

/// The directories could not be determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DirsError {
    /// `HOME` is unset or empty, and an empty value counts as unset. It is required even when
    /// every `XDG_*_HOME` variable is set, because the home directory is part of the result.
    #[error("HOME is not set")]
    NoHome,
}

/// The user's home, configuration, data, and cache directories.
///
/// Nothing is created here; the code that writes into a directory creates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    home: PathBuf,
    config: PathBuf,
    data: PathBuf,
    cache: PathBuf,
}

/// The name of the directory Pandra uses inside each base directory.
const APP_DIR: &str = "pandra";

impl Dirs {
    /// Resolves the directories from the environment snapshot: `$XDG_CONFIG_HOME/pandra`,
    /// `$XDG_DATA_HOME/pandra`, and `$XDG_CACHE_HOME/pandra`, falling back to `~/.config/pandra`,
    /// `~/.local/share/pandra`, and `~/.cache/pandra`. An empty or relative `XDG_*` value is
    /// ignored, as the XDG specification says.
    ///
    /// # Errors
    ///
    /// [`DirsError::NoHome`] when `HOME` is unset or empty.
    pub fn from_env(env: &EnvVars) -> Result<Self, DirsError> {
        let home = env
            .get("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from)
            .ok_or(DirsError::NoHome)?;
        let resolve = |variable: &str, fallback: &[&str]| {
            let base = env
                .get(variable)
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .map_or_else(
                    || home.join(fallback.iter().collect::<PathBuf>()),
                    Path::to_path_buf,
                );
            base.join(APP_DIR)
        };
        Ok(Self {
            config: resolve("XDG_CONFIG_HOME", &[".config"]),
            data: resolve("XDG_DATA_HOME", &[".local", "share"]),
            cache: resolve("XDG_CACHE_HOME", &[".cache"]),
            home,
        })
    }

    /// The user's home directory.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The directory for configuration.
    pub fn config_dir(&self) -> &Path {
        &self.config
    }

    /// The directory for data that must be kept.
    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    /// The directory for data that can be fetched or built again.
    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(pairs: &[(&str, &str)]) -> Result<Dirs, DirsError> {
        Dirs::from_env(&EnvVars::from_vars(
            pairs
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
        ))
    }

    #[test]
    fn resolves_each_directory() {
        // (environment, [config, data, cache])
        let cases: [(&[(&str, &str)], _); 4] = [
            (
                &[("HOME", "/h")],
                [
                    "/h/.config/pandra",
                    "/h/.local/share/pandra",
                    "/h/.cache/pandra",
                ],
            ),
            (
                &[("HOME", "/h"), ("XDG_DATA_HOME", "/x")],
                ["/h/.config/pandra", "/x/pandra", "/h/.cache/pandra"],
            ),
            (
                &[
                    ("HOME", "/h"),
                    ("XDG_DATA_HOME", ""),
                    ("XDG_CACHE_HOME", "rel"),
                ],
                [
                    "/h/.config/pandra",
                    "/h/.local/share/pandra",
                    "/h/.cache/pandra",
                ],
            ),
            (
                &[
                    ("HOME", "/h"),
                    ("XDG_CONFIG_HOME", "/c"),
                    ("XDG_CACHE_HOME", "/k"),
                ],
                ["/c/pandra", "/h/.local/share/pandra", "/k/pandra"],
            ),
        ];
        for (env, [config, data, cache]) in cases {
            let dirs = dirs(env).expect("HOME is set");
            assert_eq!(dirs.home(), Path::new("/h"), "{env:?}");
            assert_eq!(dirs.config_dir(), Path::new(config), "{env:?}");
            assert_eq!(dirs.data_dir(), Path::new(data), "{env:?}");
            assert_eq!(dirs.cache_dir(), Path::new(cache), "{env:?}");
        }
    }

    #[test]
    fn a_missing_or_empty_home_is_an_error() {
        assert_eq!(dirs(&[]), Err(DirsError::NoHome));
        assert_eq!(dirs(&[("HOME", "")]), Err(DirsError::NoHome));
        assert_eq!(dirs(&[("XDG_DATA_HOME", "/x")]), Err(DirsError::NoHome));
    }
}
