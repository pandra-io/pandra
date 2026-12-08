//! What a build reports: the errors that stop it and the warnings it continues after.
//!
//! Messages show local paths through [`Escaped`] and text from the project, such as the paths
//! `pandra.toml` writes, through [`Untrusted`](pandra_package::Untrusted); the fields carry the
//! exact values.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use pandra_fs::SpecialKind;
use pandra_git::{CommitError, GitError, UnheldKind};
use pandra_mcp::CompileError;
use pandra_package::{
    Escaped, LayoutError, Limits, Namespace, PackageError, PathProblem, ServerName, SkillError,
    SkillName, TreeError,
};
use pandra_protocol::plugin_header;

use crate::DEFINITION_FILE;
use crate::location::Location;
use crate::names::{ExclusionFix, NamespaceUse, SkillOrigin};
use crate::plugin::PluginError;
use crate::staleness::Staleness;
use crate::text::TextError;

/// Why a project could not be built.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// A source of the definition cannot be read or is not allowed.
    #[error("{DEFINITION_FILE}:{location}: {entry}: {problem}")]
    Source {
        /// The entry, such as `[[instructions]] #2`, `[prompt]`, or `[skills.review]`;
        /// entries of a kind count from 1 in file order.
        entry: String,
        /// Where the entry starts in `pandra.toml`.
        location: Location,
        /// What is wrong.
        problem: SourceProblem,
    },
    /// A local source given to `pandra add` cannot be read; a missing or excluded one is named once.
    #[error("{}", added_source(path, problem))]
    AddedSource {
        /// The source, as the current directory resolves it.
        path: PathBuf,
        /// What is wrong.
        problem: SourceProblem,
    },
    /// Two skills of the agent with one name.
    #[error("two skills are named `{name}`")]
    SkillDuplicate {
        /// The name both have.
        name: SkillName,
        /// The origin found first, in file order.
        first: SkillOrigin,
        /// The origin found second.
        second: SkillOrigin,
        /// The edit that leaves one of them out, when a table can; boxed to keep the error small.
        fix: Option<Box<ExclusionFix>>,
    },
    /// Two tables whose namespaces are one, or differ only in ASCII case.
    #[error("`{}` and `{}` use one namespace", .first.table, .second.table)]
    NamespaceDuplicate {
        /// The table found first, in file order.
        first: NamespaceUse,
        /// The table found second.
        second: NamespaceUse,
    },
    /// A skill table's key differs from the name its `SKILL.md` gives.
    #[error("{DEFINITION_FILE}: `[skills.{key}]` names a skill whose SKILL.md says `name: {name}`")]
    SkillKeyMismatch {
        /// The table's key.
        key: SkillName,
        /// The name in `SKILL.md`.
        name: SkillName,
        /// Where the table starts.
        location: Location,
    },
    /// A `[plugins.<key>]` table over a plugin with another name.
    #[error(
        "{DEFINITION_FILE}: `{}` names a plugin whose own name is `{name}`",
        plugin_header(.key.as_str())
    )]
    PluginKeyMismatch {
        /// The table's key.
        key: Namespace,
        /// The plugin's own name.
        name: Namespace,
        /// Where the table starts in `pandra.toml`.
        location: Location,
    },
    /// A plugin's source that cannot be taken as a plugin.
    #[error(
        "{DEFINITION_FILE}:{}: `{}` cannot be taken as a plugin",
        .location.line,
        plugin_header(.table.as_str())
    )]
    Plugin {
        /// The table's key.
        table: Namespace,
        /// Where the table starts in `pandra.toml`.
        location: Location,
        /// Why it cannot be taken.
        source: PluginError,
    },
    /// A local directory given to `pandra add --plugin` that cannot be taken as a plugin.
    #[error("{} cannot be taken as a plugin", Escaped(.path.display()))]
    AddedPlugin {
        /// The directory, as the current directory resolves it.
        path: PathBuf,
        /// Why it cannot be taken.
        source: PluginError,
    },
    /// An `exclude-` key, or a plugin's `skills`, that names something its plugin or base does
    /// not have.
    #[error(
        "`{key}` of `{table}` names `{name}`, which it does not have (it has: {})",
        .available.join(", ")
    )]
    ExcludedMissing {
        /// The table that has the key, such as `[plugins.demo]`.
        table: String,
        /// The key, such as `exclude-skills`.
        key: &'static str,
        /// The name it lists.
        name: String,
        /// Where the key is written in `pandra.toml`.
        location: Location,
        /// The names the plugin or base has.
        available: Vec<String>,
    },
    /// A file the base brings where the definition has another.
    #[error(
        "the base's `{}` differs from this project's file of the same name",
        pandra_package::Untrusted(.path)
    )]
    BaseFileCollision {
        /// The file's path in the package.
        path: String,
    },
    /// A directory of the base's inherited hooks where the agent has another of its name.
    #[error(
        "the base's `{}` differs from this agent's directory of the same name, and a package holds one",
        pandra_package::Untrusted(.path)
    )]
    HookDirectoryTwice {
        /// The directory's path in the package, such as `hooks/agents/reviewer`.
        path: String,
    },
    /// The file a `[[hooks]]` entry runs is not a file the harness can run.
    #[error(
        "{DEFINITION_FILE}:{location}: [[hooks]]: {} {problem}",
        pandra_package::Untrusted(.command)
    )]
    HookFile {
        /// Where the entry starts in `pandra.toml`.
        location: Location,
        /// The entry's `command`, as written.
        command: String,
        /// What is wrong with the file.
        problem: HookFileProblem,
    },
    /// The package's local and external files hold more entries or bytes than one build reads.
    #[error("the package's files hold more than {exceeded}")]
    Limits {
        /// The limit that was exceeded.
        exceeded: Limit,
    },
    /// An MCP server of the definition does not compile.
    #[error("MCP server \"{name}\": {error}")]
    McpServer {
        /// The server's name.
        name: ServerName,
        /// Why it does not compile.
        error: CompileError,
    },
    /// A registry server's entry is not pinned in the lockfile or not at hand.
    #[error("MCP server \"{name}\" has no pinned registry entry")]
    McpEntryMissing {
        /// The server's name.
        name: ServerName,
    },
    /// `pandra.lock` does not match `pandra.toml`, or an older Pandra wrote it.
    #[error("{0}")]
    LockfileStale(Staleness),
    /// The assembled package is larger than the limits its consumers read with.
    #[error(
        "the package holds {entries} entries and {bytes} bytes, more than the limits of {} entries and {} bytes",
        .limits.max_entries,
        .limits.max_bytes
    )]
    TooLarge {
        /// The archive's length in bytes.
        bytes: u64,
        /// The entries, files and directories together.
        entries: usize,
        /// The limits that were exceeded.
        limits: Limits,
    },
    /// A Git repository holding the project or a source cannot be read.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The package would break the package format.
    #[error(transparent)]
    Package(#[from] PackageError),
    /// The package file cannot be written.
    #[error(transparent)]
    Layout(#[from] LayoutError),
    /// Reading the file system failed; the operating system's error is the source.
    #[error("cannot read {}", Escaped(.path.display()))]
    Io {
        /// The path that failed.
        path: PathBuf,
        /// The operating system's error.
        source: io::Error,
    },
}

/// Why the file a `[[hooks]]` entry runs cannot run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HookFileProblem {
    /// No file of the project's `hooks/` that the package holds has the path.
    #[error("is not a file of the project's hooks/ directory that the package holds")]
    Missing,
    /// It is a link or a directory.
    #[error("must be a regular file, not a link or a directory")]
    NotRegular,
    /// Its owner has no execute permission.
    #[error("must be executable by its owner, so that the harness can run it")]
    NotExecutable,
}

/// A limit of the build's budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The most entries, files and directories together.
    Entries(usize),
    /// The most bytes of file contents.
    Bytes(u64),
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Entries(limit) => write!(f, "{limit} entries"),
            Self::Bytes(limit) => write!(f, "{limit} bytes"),
        }
    }
}

/// What is wrong with a source of the definition.
///
/// Paths are absolute, below the canonical project directory or the directory a `../` path
/// leads to.
#[derive(Debug, thiserror::Error)]
pub enum SourceProblem {
    /// Nothing exists at the source's path, or one of its parents is not a directory.
    #[error("{} does not exist", Escaped(.path.display()))]
    Missing {
        /// The source's path.
        path: PathBuf,
    },
    /// A local path of a project fetched from a Git repository leads out of the fetched files.
    #[error(
        "{} is outside the fetched repository, which a pulled project's local paths must stay in",
        Escaped(.path.display())
    )]
    OutsideCheckout {
        /// Where the path leads.
        path: PathBuf,
    },
    /// The path leads to, into, or over an entry of the fetched repository that a package cannot
    /// hold.
    #[error(transparent)]
    Unheld(CommitError),
    /// The file is not valid UTF-8.
    #[error("the file is not valid UTF-8")]
    NotUtf8,
    /// The file or text is empty once trailing whitespace is trimmed.
    #[error("the text is empty once trailing whitespace is trimmed")]
    Empty,
    /// The selected path, or a directory on the way to it, is a symbolic link, which is not
    /// followed.
    #[error(
        "{} is a symbolic link to {}, which is not followed",
        Escaped(.link.display()),
        Escaped(.target.display())
    )]
    Link {
        /// The link.
        link: PathBuf,
        /// What the link points to, as stored in the link.
        target: PathBuf,
    },
    /// The selected directory holds symbolic links, which are not followed.
    #[error("the directory holds symbolic links, which are not followed: {}", PathList(.0))]
    Links(Vec<PathBuf>),
    /// A skill's source is not a directory with a `SKILL.md` file.
    #[error("{} is not a skill directory, which holds a SKILL.md file", Escaped(.path.display()))]
    NotSkillDirectory {
        /// The source's path.
        path: PathBuf,
    },
    /// Git's ignore rules exclude a local directory as a whole, a skill's `SKILL.md`, or a bundled
    /// server's entry point, so what the source needs is never packaged.
    #[error("Git's ignore rules exclude {}, so it cannot be packaged", Escaped(.path.display()))]
    Ignored {
        /// The excluded directory or file.
        path: PathBuf,
    },
    /// An entry at the top of a bundled server's directory has the name `manifest.json`, in some
    /// letter case, which the package gives the server's manifest.
    #[error(
        "{} takes the name of the manifest that the package puts at the top of a bundled server's directory",
        Escaped(.path.display())
    )]
    ManifestTaken {
        /// The entry's path.
        path: PathBuf,
    },
    /// The source of instructions or the prompt is a directory, not a file.
    #[error("{} is a directory, not a file", Escaped(.path.display()))]
    Directory {
        /// The source's path.
        path: PathBuf,
    },
    /// An entry is a FIFO, a socket, a device, or another special file.
    #[error(
        "{} is a {kind}, which is neither a regular file nor a directory",
        Escaped(.path.display())
    )]
    Unsupported {
        /// The entry.
        path: PathBuf,
        /// What the entry is.
        kind: SpecialKind,
    },
    /// An entry's name is not valid UTF-8, which package paths are.
    #[error("the name of {} is not valid UTF-8", Escaped(.path.display()))]
    NotUtf8Path {
        /// The entry.
        path: PathBuf,
    },
    /// An entry's package path breaks a rule of package paths.
    #[error("{} cannot be in a package: its package path {problem}", Escaped(.path.display()))]
    InvalidPath {
        /// The entry.
        path: PathBuf,
        /// The rule its package path breaks.
        problem: PathProblem,
    },
    /// A skill's `SKILL.md` lacks a valid name or description.
    #[error(transparent)]
    Skill(SkillError),
    /// The files cannot share a package tree, such as two names that differ only in case.
    #[error(transparent)]
    Tree(TreeError),
}

/// A text that is no UTF-8 or is empty is a problem of the source it came from.
impl From<TextError> for SourceProblem {
    fn from(error: TextError) -> Self {
        match error {
            TextError::NotUtf8 => Self::NotUtf8,
            TextError::Empty => Self::Empty,
        }
    }
}

/// Shows paths escaped and separated by commas.
struct PathList<'a>(&'a [PathBuf]);

impl fmt::Display for PathList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, path) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}", Escaped(path.display()))?;
        }
        Ok(())
    }
}

/// A problem that does not stop a build.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildWarning {
    /// A license or notice file that the package format does not allow was left out.
    #[error("left out the license file {}: {reason}", Escaped(.path.display()))]
    LicenseFileSkipped {
        /// The file, by its path in the project, such as `LICENSES/README.md`.
        path: PathBuf,
        /// Why the package cannot hold it.
        reason: SkipReason,
    },
    /// The package records no source repository.
    #[error("the package records no source repository: {reason}")]
    ProvenanceOmitted {
        /// Why.
        reason: OmitReason,
    },
}

/// Why a license or notice file was left out of the package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// It is a symbolic link.
    Link {
        /// What the link points to, as stored in the link.
        target: PathBuf,
    },
    /// It is a directory.
    Directory,
    /// It is a FIFO, a socket, a device, or another special file.
    Unsupported(SpecialKind),
    /// It is executable.
    Executable,
    /// Its name starts with `LICENSE`, `LICENCE`, `COPYING`, or `NOTICE` only without regard to
    /// case, such as `license.md`.
    CaseMismatch,
    /// It is under `LICENSES/` but not named by a license identifier, with `.txt`, `.md`, or no
    /// extension.
    NotLicenseText,
    /// Its name is not valid UTF-8 or not a valid package path, such as one ending in `.`.
    InvalidName,
    /// Its package path collides with another license file's on a case-insensitive file system.
    Collision,
    /// The fetched repository has it as an entry a package cannot hold.
    Unheld(UnheldKind),
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link { target } => write!(
                f,
                "it is a symbolic link to {}",
                Escaped(target.display())
            ),
            Self::Directory => f.write_str("it is a directory"),
            Self::Unsupported(kind) => write!(f, "it is a {kind}"),
            Self::Executable => f.write_str("it is executable"),
            Self::CaseMismatch => f.write_str(
                "its name must start with LICENSE, LICENCE, COPYING, or NOTICE in capital letters",
            ),
            Self::NotLicenseText => f.write_str(
                "LICENSES/ holds only files named by a license identifier with .txt, .md, or no extension",
            ),
            Self::InvalidName => f.write_str("its name cannot be a package path"),
            Self::Collision => f.write_str(
                "its name collides with another license file's on a case-insensitive file system",
            ),
            Self::Unheld(kind) => {
                f.write_str(match kind {
                    UnheldKind::Link => "it is a symbolic link",
                    UnheldKind::Submodule => "it is a submodule",
                    UnheldKind::Lfs => "it is a Git LFS pointer",
                    UnheldKind::InvalidName => "its name is not one a package can hold",
                })?;
                f.write_str(" in the fetched repository")
            }
        }
    }
}

/// Why a package records no source repository although its project is in one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmitReason {
    /// The repository has no commit yet.
    NoCommit,
    /// No remote has a URL that the package format accepts.
    NoRemote,
    /// Packaged files, `pandra.toml`, or `pandra.lock` are not committed as they were packaged:
    /// every such file, in the order the build lists them, never none.
    Files(Vec<UncommittedFile>),
    /// The project's path is not valid UTF-8, which the provenance's `path` is.
    NotUtf8Path,
}

/// A file that keeps the provenance's `source` out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncommittedFile {
    /// The file, by its absolute path.
    pub path: PathBuf,
    /// How it differs from the commit.
    pub problem: FileProblem,
}

/// How a file differs from the commit a package would record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileProblem {
    /// The file or the index differs from the commit.
    Modified,
    /// Git's index marks the file assume-unchanged, so Git does not compare it with the commit.
    AssumeUnchanged,
    /// Git's index marks the file skip-worktree, so Git does not compare it with the commit.
    SkipWorktree,
    /// The file is not in the commit.
    Untracked,
    /// The file is outside the repository's work tree.
    Outside,
}

/// The most files the message of [`OmitReason::Files`] names; the reason keeps them all.
const MAX_FILES_SHOWN: usize = 10;

impl fmt::Display for UncommittedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let problem = match self.problem {
            FileProblem::Modified => "is modified",
            FileProblem::AssumeUnchanged => "is marked assume-unchanged in Git's index",
            FileProblem::SkipWorktree => "is marked skip-worktree in Git's index",
            FileProblem::Untracked => "is not committed",
            FileProblem::Outside => "is outside the repository",
        };
        write!(f, "{} {problem}", Escaped(self.path.display()))
    }
}

impl fmt::Display for OmitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCommit => f.write_str("the repository has no commit"),
            Self::NoRemote => f.write_str("no remote has a URL that a package can record"),
            Self::Files(files) => {
                let shown = files.len().min(MAX_FILES_SHOWN);
                let rest = files.len() - shown;
                // The parts of the list: the files shown, then the count of the others.
                let parts = shown + usize::from(rest > 0);
                for (index, file) in files.iter().take(shown).enumerate() {
                    f.write_str(separator(index, parts))?;
                    write!(f, "{file}")?;
                }
                match rest {
                    0 => Ok(()),
                    1 => write!(f, "{}1 other file has a problem", separator(shown, parts)),
                    rest => write!(
                        f,
                        "{}{rest} other files have a problem",
                        separator(shown, parts)
                    ),
                }
            }
            Self::NotUtf8Path => f.write_str("the project path is not valid UTF-8"),
        }
    }
}

/// What comes before the part at `index` of a list of `parts` parts: `a`, `a and b`, `a, b,
/// and c`.
fn separator(index: usize, parts: usize) -> &'static str {
    match (index, parts) {
        (0, _) => "",
        (1, 2) => " and ",
        (index, parts) if index + 1 == parts => ", and ",
        _ => ", ",
    }
}

/// The message of [`BuildError::AddedSource`]: `path`, written without the `./` a current
/// directory's join leaves inside, and `problem`, or only that it does not exist when the
/// problem is that `path` itself is missing.
fn added_source(path: &Path, problem: &SourceProblem) -> String {
    let path: PathBuf = path.components().collect();
    match problem {
        SourceProblem::Missing { path: missing }
            if missing.components().collect::<PathBuf>() == path =>
        {
            format!("{} does not exist", Escaped(path.display()))
        }
        SourceProblem::Ignored { path: ignored }
            if ignored.components().collect::<PathBuf>() == path =>
        {
            problem.to_string()
        }
        problem => format!("{}: {problem}", Escaped(path.display())),
    }
}
