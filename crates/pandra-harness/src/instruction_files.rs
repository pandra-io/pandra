//! The instruction files a harness reads for itself, and the other tools' skill directories it
//! loads.

use std::path::PathBuf;

/// The instruction files a harness reads for itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFiles {
    /// The user's files, in their directory.
    pub home: HomeFiles,
    /// A repository's files, relative to each directory from its root down to the workspace.
    pub repo: FileSet,
}

/// The user's instruction files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeFiles {
    /// The directory the files are in, such as `~/.claude`.
    pub dir: PathBuf,
    /// The files, relative to `dir`.
    pub files: FileSet,
}

/// Which files of a directory a harness reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSet {
    /// Every file that exists, in this order.
    Each(&'static [InstructionFile]),
    /// The first name that exists as a file, following a link.
    First(&'static [&'static str]),
}

/// An instruction file or directory, relative to the directory it is read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionFile {
    /// One file.
    File(&'static str),
    /// A directory whose `.md` files are read recursively, in byte order of their relative paths.
    Rules(&'static str),
    /// A directory whose `.md` files, not those of its subdirectories, are read in byte order of
    /// their names, each only when its front matter sets `key` to the string `value`.
    Triggered {
        /// The directory.
        dir: &'static str,
        /// The front matter's key.
        key: &'static str,
        /// The value that makes the harness read the file.
        value: &'static str,
    },
}

/// Directories of skills that are not the package's, relative to where they are looked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForeignSkillDirs {
    /// Relative to the workspace and each directory above it up to the nearest `.git` the
    /// harness stops at, or the project root when that is higher, such as `.agents/skills`.
    pub workspace: &'static [&'static str],
    /// Relative to the user's home directory.
    pub home: &'static [&'static str],
}

impl ForeignSkillDirs {
    /// No directories: the harness loads no other tool's skills.
    pub const NONE: ForeignSkillDirs = ForeignSkillDirs {
        workspace: &[],
        home: &[],
    };
}
