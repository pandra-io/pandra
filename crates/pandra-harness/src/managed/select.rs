//! Which installation of a harness a run uses.

use std::path::{Path, PathBuf};

use pandra_fs::is_executable_file;

use super::{ManagedHarness, ReleaseVersion};

/// What the configuration pins a harness to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    /// `version`: a managed harness of exactly that version.
    Version(ReleaseVersion),
    /// `path`: that program, resolved against the configuration file.
    Path(PathBuf),
}

/// What selection looks at.
#[derive(Debug, Clone)]
pub struct SelectionInput<'a> {
    /// `--harness-version`.
    pub flag_version: Option<&'a ReleaseVersion>,
    /// The configuration's `version` or `path`.
    pub pin: Option<&'a Pin>,
    /// The harness's program on `PATH`.
    pub on_path: Option<&'a Path>,
    /// The managed versions of this harness.
    pub managed: &'a [ManagedHarness],
}

/// The installation a run uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selected {
    /// A managed harness; `pinned` when a version pin or `--harness-version` named it.
    Managed {
        /// The installation.
        installation: ManagedHarness,
        /// Whether a version pin selected it.
        pinned: bool,
    },
    /// The program a `path` setting names.
    PinnedPath {
        /// The program.
        path: PathBuf,
    },
    /// The program on `PATH`.
    SearchPath {
        /// The program.
        path: PathBuf,
    },
}

/// Why no installation was selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionProblem {
    /// The pinned version is not installed.
    PinnedVersionMissing {
        /// The version.
        version: ReleaseVersion,
    },
    /// The pinned path is not an executable file.
    PinnedPathMissing {
        /// The path.
        path: PathBuf,
    },
    /// Nothing is pinned, on `PATH`, or managed.
    NotInstalled,
}

/// Decides which installation of a harness a run uses: `--harness-version`, else the
/// configuration's pin, else the program on `PATH`, else the newest managed version.
///
/// # Errors
///
/// A pin that names nothing usable, or no installation at all; the caller decides whether a
/// download may fix it.
pub fn select_installation(input: &SelectionInput<'_>) -> Result<Selected, SelectionProblem> {
    let managed_version = |version: &ReleaseVersion| -> Result<Selected, SelectionProblem> {
        match input.managed.iter().find(|i| i.version == *version) {
            Some(installation) => Ok(Selected::Managed {
                installation: installation.clone(),
                pinned: true,
            }),
            None => Err(SelectionProblem::PinnedVersionMissing {
                version: version.clone(),
            }),
        }
    };
    if let Some(version) = input.flag_version {
        return managed_version(version);
    }
    match input.pin {
        Some(Pin::Version(version)) => return managed_version(version),
        Some(Pin::Path(path)) => {
            return if is_executable_file(path) {
                Ok(Selected::PinnedPath { path: path.clone() })
            } else {
                Err(SelectionProblem::PinnedPathMissing { path: path.clone() })
            };
        }
        None => {}
    }
    if let Some(path) = input.on_path {
        return Ok(Selected::SearchPath {
            path: path.to_path_buf(),
        });
    }
    // Managed versions are `X.Y.Z` without leading zeros, so the numeric maximum is the newest
    // and never ties.
    input
        .managed
        .iter()
        .max_by(|a, b| a.version.cmp(&b.version))
        .map(|installation| Selected::Managed {
            installation: installation.clone(),
            pinned: false,
        })
        .ok_or(SelectionProblem::NotInstalled)
}
