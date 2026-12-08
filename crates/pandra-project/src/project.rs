//! Opening a project directory: its definition and, when present, its lockfile.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use pandra_git::Unheld;
use pandra_package::Escaped;
use pandra_protocol::ReservedEnv;

use crate::definition::{Definition, DefinitionErrors};
use crate::licenses::{LICENSES_DIR, has_license_prefix};
use crate::lockfile::{Lockfile, LockfileError};
use crate::{DEFINITION_FILE, LOCKFILE, MAX_PROJECT_FILE_BYTES};

/// A project directory with its parsed definition and lockfile.
#[derive(Debug)]
pub struct Project {
    dir: PathBuf,
    definition: Definition,
    lockfile: Option<Lockfile>,
    confinement: Option<Confinement>,
}

/// What confines the local paths of a project written out of a fetched commit.
#[derive(Debug, Clone)]
pub struct Confinement {
    /// The directory the paths must stay in, in its canonical form: the fetched repository.
    pub boundary: PathBuf,
    /// The repository's entries that were not written out, by their paths below `boundary`.
    pub unheld: Vec<Unheld>,
}

/// How much of a local path the build reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reads {
    /// Everything below it: a skill, a plugin, a part.
    Tree,
    /// The directory itself, whose contents are read through its own definition: an agent.
    Directory,
}

impl Confinement {
    /// The unheld entry that `path` is or lies below, and for [`Reads::Tree`] also one it holds;
    /// `None` for a path outside the boundary.
    pub(crate) fn unheld_at(&self, path: &Path, reads: Reads) -> Option<&Unheld> {
        let relative = path.strip_prefix(&self.boundary).ok()?;
        self.unheld.iter().find(|left| {
            let left = Path::new(&left.path);
            relative.starts_with(left) || (reads == Reads::Tree && left.starts_with(relative))
        })
    }

    /// The unheld license candidates of the project in `dir`: its entries named as a license or
    /// notice file is, and the entries of its `LICENSES` directory.
    pub(crate) fn unheld_licenses<'a>(&'a self, dir: &'a Path) -> impl Iterator<Item = &'a Unheld> {
        let below = dir.strip_prefix(&self.boundary).ok();
        self.unheld.iter().filter(move |left| {
            let Some(relative) =
                below.and_then(|below| Path::new(&left.path).strip_prefix(below).ok())
            else {
                return false;
            };
            let mut components = relative.components().map(std::path::Component::as_os_str);
            match (components.next(), components.next(), components.next()) {
                (Some(name), None, None) => has_license_prefix(name),
                (Some(name), Some(_), None) => name == LICENSES_DIR,
                _ => false,
            }
        })
    }
}

/// Why a project could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// The directory has no `pandra.toml`, or does not exist.
    #[error("no {DEFINITION_FILE} in {}", Escaped(dir.display()))]
    NotFound {
        /// The directory, canonical when it exists.
        dir: PathBuf,
    },
    /// The canonical project path is not valid UTF-8, which Pandra's messages and records need.
    #[error("the project path is not valid UTF-8")]
    NotUtf8Path,
    /// `pandra.toml` is invalid.
    #[error("invalid {DEFINITION_FILE}: {0}")]
    Definition(DefinitionErrors),
    /// `pandra.lock` is invalid.
    #[error("{0}")]
    Lockfile(LockfileError),
    /// A project file is not a regular file.
    #[error("{} is not a regular file", Escaped(path.display()))]
    NotRegularFile {
        /// The file.
        path: PathBuf,
    },
    /// A project file is larger than [`MAX_PROJECT_FILE_BYTES`].
    #[error("{} is larger than {MAX_PROJECT_FILE_BYTES} bytes", Escaped(path.display()))]
    TooLarge {
        /// The file.
        path: PathBuf,
    },
    /// A file or directory could not be read; the operating system's error is the source.
    #[error("cannot read {}", Escaped(path.display()))]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
}

impl Project {
    /// Opens the project in `dir`: canonicalizes it, then reads `pandra.toml` and, when it
    /// exists, `pandra.lock`. Each file must be a regular file of at most
    /// [`MAX_PROJECT_FILE_BYTES`], which is checked before it is read. `reserved` holds the
    /// environment variable names the definition cannot declare.
    ///
    /// # Errors
    ///
    /// Returns [`ProjectError`] when the project has no definition, a file cannot be read, or
    /// either file is invalid.
    pub fn open(dir: &Path, reserved: &ReservedEnv) -> Result<Self, ProjectError> {
        let dir = match fs::canonicalize(dir) {
            Ok(dir) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ProjectError::NotFound {
                    dir: dir.to_owned(),
                });
            }
            Err(source) => {
                return Err(ProjectError::Io {
                    path: dir.to_owned(),
                    source,
                });
            }
        };
        if dir.to_str().is_none() {
            return Err(ProjectError::NotUtf8Path);
        }
        let text = read_file(&dir.join(DEFINITION_FILE))?
            .ok_or_else(|| ProjectError::NotFound { dir: dir.clone() })?;
        let definition = Definition::parse(&text, reserved).map_err(ProjectError::Definition)?;
        let lockfile = read_file(&dir.join(LOCKFILE))?
            .map(|text| Lockfile::parse(&text).map_err(ProjectError::Lockfile))
            .transpose()?;
        Ok(Self {
            dir,
            definition,
            lockfile,
            confinement: None,
        })
    }

    /// The same project with `text` as its definition, which an edit made and has not written
    /// yet, so the edit is checked and resolved before anything is written.
    ///
    /// # Errors
    ///
    /// [`ProjectError::Definition`] when `text` is not a valid definition.
    pub fn with_definition(
        &self,
        text: &str,
        reserved: &ReservedEnv,
    ) -> Result<Self, ProjectError> {
        Ok(Self {
            dir: self.dir.clone(),
            definition: Definition::parse(text, reserved).map_err(ProjectError::Definition)?,
            lockfile: self.lockfile.clone(),
            confinement: self.confinement.clone(),
        })
    }

    /// The same project confined as `confinement` says: for a project of a fetched repository, and
    /// for one that another confined project builds on.
    #[must_use]
    pub fn confined_to(mut self, confinement: &Confinement) -> Self {
        self.confinement = Some(confinement.clone());
        self
    }

    /// What confines the project's local paths, when they are confined.
    pub fn confinement(&self) -> Option<&Confinement> {
        self.confinement.as_ref()
    }

    /// Returns the canonical project directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the agent definition.
    pub fn definition(&self) -> &Definition {
        &self.definition
    }

    /// Returns the lockfile, when the project has one.
    pub fn lockfile(&self) -> Option<&Lockfile> {
        self.lockfile.as_ref()
    }
}

/// Reads a project file as UTF-8 text, or returns `None` when it does not exist.
pub(crate) fn read_file(path: &Path) -> Result<Option<String>, ProjectError> {
    let io_error = |source| ProjectError::Io {
        path: path.to_owned(),
        source,
    };
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error)),
    };
    if !metadata.is_file() {
        return Err(ProjectError::NotRegularFile {
            path: path.to_owned(),
        });
    }
    let too_large = || ProjectError::TooLarge {
        path: path.to_owned(),
    };
    if metadata.len() > MAX_PROJECT_FILE_BYTES {
        return Err(too_large());
    }
    // The file may grow after the check, so the read is bounded as well.
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_PROJECT_FILE_BYTES + 1)
                .read_to_string(&mut text)
        })
        .map_err(io_error)?;
    if u64::try_from(text.len()).map_or(true, |len| len > MAX_PROJECT_FILE_BYTES) {
        return Err(too_large());
    }
    Ok(Some(text))
}
