//! The server's directory of a converted bundle: where its table's `path` leads, what Git
//! ignores there, what it held, and how the new files replace it without following a link.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{ErrorKind, Write as _};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::process;

use pandra_fs::remove_tree;
use pandra_git::{LocalRepository, MAX_EXCLUDED_BYTES};
use pandra_package::{Escaped, FileMode, Limits, Node, Tree};
use pandra_protocol::{ErrorCode, FilesChanged};
use rustix::fs::{AtFlags, Mode, OFlags, RawMode, mkdirat, openat, renameat, statat};
use rustix::io::Errno;

use crate::{Context, OpError};

/// How a directory on the way to the server's directory is opened: never through a link, and
/// never waiting on a FIFO swapped in for it.
const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

/// The longest path, in bytes, that the operating system looks up, `PATH_MAX` less its NUL:
/// `pandra build` reads the server's files by their paths from the project directory.
#[cfg(target_os = "macos")]
const MAX_LOOKUP_BYTES: usize = 1023;
/// The longest path, in bytes, that the operating system looks up, `PATH_MAX` less its NUL:
/// `pandra build` reads the server's files by their paths from the project directory.
#[cfg(not(target_os = "macos"))]
const MAX_LOOKUP_BYTES: usize = 4095;

/// Every how many levels below the new directory the writer keeps a directory open: it holds one
/// descriptor per this many levels, and opens again at most this many less one per entry.
const KEEP_EVERY: usize = 16;

/// The server's directory: the table's `path` as written, and the directory it leads to below
/// the project directory, with each `..` applied as `pandra build` applies it.
pub(super) struct Destination {
    /// The table's `path`, as messages and the table name it.
    pub(super) written: String,
    /// The directory below the project directory, of normal components only, never empty.
    relative: PathBuf,
}

/// What of the server's directory exists, as [`Destination::check`] found it.
pub(super) struct Existing {
    /// How many components of the directory's parent exist, from the project directory down.
    parent_depth: usize,
    /// Whether the directory itself exists.
    target: bool,
}

impl Destination {
    /// The directory that the table's `path` `written` leads to below the project directory
    /// `dir`, to hold `files`.
    ///
    /// # Errors
    ///
    /// `source_invalid` when it leads to the project directory or above it, which the
    /// definition's own reader refuses first; `source_too_large` when a file's path from `dir`'s
    /// root would be longer than [`MAX_LOOKUP_BYTES`], so `pandra build` could not read it.
    pub(super) fn new(written: String, dir: &Path, files: &Tree) -> Result<Self, OpError> {
        let mut relative = PathBuf::new();
        let mut above = false;
        for component in Path::new(&written).components() {
            match component {
                Component::ParentDir => above |= !relative.pop(),
                Component::Normal(name) => relative.push(name),
                Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            }
        }
        if above || relative.file_name().is_none() {
            return Err(OpError::new(
                ErrorCode::SourceInvalid,
                format!(
                    "the server's directory {} is not below the project directory",
                    Escaped(Path::new(&written).display())
                ),
            ));
        }
        let longest = files
            .iter()
            .map(|(path, _)| path.as_str().len())
            .max()
            .unwrap_or(0);
        // `<dir>/<relative>/<longest>`.
        let total = dir
            .as_os_str()
            .len()
            .saturating_add(relative.as_os_str().len())
            .saturating_add(longest)
            .saturating_add(2);
        if total > MAX_LOOKUP_BYTES {
            return Err(OpError::new(
                ErrorCode::SourceTooLarge,
                format!(
                    "the server's directory {} would hold paths longer than {MAX_LOOKUP_BYTES} bytes, the longest the file system looks up",
                    Escaped(Path::new(&written).display())
                ),
            ));
        }
        Ok(Self { written, relative })
    }

    /// The directory below the project directory, as a command run there names it.
    pub(super) fn relative(&self) -> String {
        self.relative.to_string_lossy().into_owned()
    }

    /// Refuses a directory whose existing part, below the project directory `dir`, passes
    /// through a link or a file, as a local source's path may not; what exists otherwise.
    pub(super) fn check(&self, dir: &Path) -> Result<Existing, OpError> {
        let mut path = dir.to_owned();
        let mut depth = 0;
        for name in &self.relative {
            path.push(name);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => break,
                Err(error) => {
                    return Err(OpError::new(
                        ErrorCode::IoError,
                        format!("cannot read {}: {error}", Escaped(path.display())),
                    ));
                }
            };
            if !metadata.is_dir() {
                let what = if metadata.is_symlink() {
                    "a link"
                } else {
                    "not a directory"
                };
                return Err(self.passes_through(&path, what));
            }
            depth += 1;
        }
        let components = self.relative.iter().count();
        Ok(Existing {
            parent_depth: depth.min(components - 1),
            target: depth == components,
        })
    }

    /// The refusal of a directory whose path passes through `path`, which is `what`.
    fn passes_through(&self, path: &Path, what: &str) -> OpError {
        OpError::new(
            ErrorCode::SourceInvalid,
            format!(
                "the server's directory {} passes through {}, which is {what}",
                Escaped(Path::new(&self.written).display()),
                Escaped(path.display())
            ),
        )
    }

    /// Refuses the files of `files` that Git would ignore at their place in the directory,
    /// which `pandra build` would leave out. The rules are those of the repository around the
    /// directory's nearest existing parent, which `existing` gives, since the directory itself is
    /// replaced, as `pandra build` asks the repository around the directory. What `git` is given
    /// and what it prints share one budget of [`MAX_EXCLUDED_BYTES`].
    pub(super) fn check_ignored(
        &self,
        cx: &Context,
        existing: &Existing,
        files: &Tree,
    ) -> Result<(), OpError> {
        let project = cx.canonical_current_dir();
        let start: PathBuf = self.relative.iter().take(existing.parent_depth).collect();
        let start = project.join(start);
        let Some(repository) = LocalRepository::discover(&start, cx.env_vars())? else {
            return Ok(());
        };
        let target = project.join(&self.relative);
        let below = target
            .strip_prefix(repository.work_dir())
            .unwrap_or(Path::new(""));
        let names: Vec<&str> = files
            .iter()
            .filter(|(_, node)| matches!(node, Node::File(_)))
            .map(|(path, _)| path.as_str())
            .collect();
        // Each path goes to `git` as `./<below>/<name>` and a NUL; charged before any is built,
        // since `below` is repeated for every file.
        let prefix = below.as_os_str().len().saturating_add(4);
        let input = names.iter().fold(0_usize, |total, name| {
            total.saturating_add(prefix).saturating_add(name.len())
        });
        let Some(left) = MAX_EXCLUDED_BYTES.checked_sub(input) else {
            return Err(self.too_large_for_git());
        };
        let paths: Vec<PathBuf> = names.iter().map(|name| below.join(name)).collect();
        let Some(excluded) = repository.excluded(&paths, left)? else {
            return Err(self.too_large_for_git());
        };
        if excluded.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = excluded
            .iter()
            .map(|path| {
                let relative = path.strip_prefix(below).unwrap_or(path);
                Escaped(relative.display()).to_string()
            })
            .collect();
        Err(OpError::new(
            ErrorCode::SourceInvalid,
            format!(
                "Git ignores these files of the bundle in {}, so pandra build would leave them out: {}",
                Escaped(Path::new(&self.written).display()),
                names.join(", ")
            ),
        ))
    }

    /// The refusal of a question about ignored files, or its answer, over the budget.
    fn too_large_for_git(&self) -> OpError {
        OpError::new(
            ErrorCode::SourceTooLarge,
            format!(
                "the bundle's paths in {} are too many or too long to ask Git which it ignores",
                Escaped(Path::new(&self.written).display())
            ),
        )
    }

    /// The files of the directory below the project directory `dir` before the conversion, or
    /// none when `existing` found no directory.
    pub(super) fn existing_files(&self, dir: &Path, existing: &Existing) -> Result<Tree, OpError> {
        if !existing.target {
            return Ok(Tree::new());
        }
        let path = dir.join(&self.relative);
        Tree::from_directory(&path, &Limits::default()).map_err(|error| {
            OpError::new(
                ErrorCode::SourceInvalid,
                format!("cannot read {}: {error}", Escaped(path.display())),
            )
        })
    }

    /// Writes `files` into a new directory beside the server's directory, below the project
    /// directory `dir`, then puts it in place of the old one, which it removes. Every directory
    /// on the way is opened from the one above it without following a link, so a link swapped in
    /// after [`check`](Self::check) is not followed either.
    pub(super) fn write(&self, dir: &Path, files: &Tree) -> Result<(), OpError> {
        let parent = self.relative.parent().unwrap_or(Path::new(""));
        let leaf = self
            .relative
            .file_name()
            .expect("the directory is never empty");
        let parent_path = dir.join(parent);
        let root = rustix::fs::open(dir, DIR_FLAGS.difference(OFlags::NOFOLLOW), Mode::empty())
            .map_err(|errno| io_error("open", dir, errno))?;
        let parent_dir = self.descend(root.as_fd(), parent.iter(), dir)?;
        let sibling = |suffix: &str| {
            let mut name = OsString::from(".");
            name.push(leaf);
            name.push(format!(".{}.{suffix}", process::id()));
            name
        };
        let staging = sibling("new");
        let staging_path = parent_path.join(&staging);
        mkdirat(&parent_dir, &staging, mode(0o755))
            .map_err(|errno| io_error("create", &staging_path, errno))?;
        if let Err(error) = self.write_files(&parent_dir, &staging, &staging_path, files) {
            let _ = remove_tree(&staging_path);
            return Err(error);
        }
        let target = parent_path.join(leaf);
        match statat(&parent_dir, leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => {
                return renameat(&parent_dir, &staging, &parent_dir, leaf)
                    .map_err(|errno| io_error("create", &target, errno));
            }
            Err(errno) => return Err(io_error("read", &target, errno)),
            Ok(_) => {}
        }
        let aside = sibling("old");
        renameat(&parent_dir, leaf, &parent_dir, &aside)
            .map_err(|errno| io_error("replace", &target, errno))?;
        if let Err(errno) = renameat(&parent_dir, &staging, &parent_dir, leaf) {
            // Best effort: the old directory goes back where it was.
            let _ = renameat(&parent_dir, &aside, &parent_dir, leaf);
            let _ = remove_tree(&staging_path);
            return Err(io_error("replace", &target, errno));
        }
        // Removed by its path, which only a link swapped in above the directory since it was
        // opened could send elsewhere, to a place that holds no entry of this name.
        remove_tree(&parent_path.join(&aside))?;
        Ok(())
    }

    /// Writes each entry of `files` into the new directory `staging` of `parent`, at `at`. Each
    /// directory is opened from one above it that the writer opened, never through `..`, so the writer
    /// never reaches the new parent of a directory moved while the files are written, though it
    /// can finish writing inside that directory where it now is. Every
    /// [`KEEP_EVERY`]th directory on the way to the last entry stays open, and the next entry
    /// starts from the deepest of them on the part of its path that the two share.
    fn write_files(
        &self,
        parent: &OwnedFd,
        staging: &OsStr,
        at: &Path,
        files: &Tree,
    ) -> Result<(), OpError> {
        let parent_path = at.parent().unwrap_or(at);
        // `kept[i]` is the directory `i * KEEP_EVERY` levels below `staging` on the way to
        // `current`, which is `chain` below `staging`.
        let mut kept = vec![self.descend(parent.as_fd(), [staging], parent_path)?];
        let duplicate =
            |dir: &OwnedFd| dir.try_clone().map_err(|error| io_error("open", at, error));
        let mut current = duplicate(&kept[0])?;
        let mut chain: Vec<&str> = Vec::new();
        for (path, node) in files.iter() {
            let target = at.join(path.as_str());
            let mut names: Vec<&str> = path.as_str().split('/').collect();
            let name = names.pop().expect("a package path has a name");
            let shared = chain
                .iter()
                .zip(&names)
                .take_while(|(open, name)| open == name)
                .count();
            if shared < chain.len() {
                kept.truncate(shared / KEEP_EVERY + 1);
                chain.truncate(shared);
                current = duplicate(kept.last().expect("the new directory stays"))?;
                for depth in (kept.len() - 1) * KEEP_EVERY..shared {
                    current =
                        self.open_or_create(current.as_fd(), OsStr::new(chain[depth]), || {
                            at.join(chain[..=depth].join("/"))
                        })?;
                }
            }
            for (depth, dir) in names.iter().enumerate().skip(shared) {
                current = self.open_or_create(current.as_fd(), OsStr::new(dir), || {
                    at.join(names[..=depth].join("/"))
                })?;
                chain.push(dir);
                if chain.len().is_multiple_of(KEEP_EVERY) {
                    kept.push(duplicate(&current)?);
                }
            }
            match node {
                Node::Directory => mkdirat(&current, name, mode(0o755))
                    .map_err(|errno| io_error("create", &target, errno))?,
                Node::File(contents) => {
                    let permissions = match contents.mode() {
                        FileMode::Executable => 0o755,
                        FileMode::Regular => 0o644,
                    };
                    let flags = OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC;
                    let opened = openat(&current, name, flags, mode(permissions))
                        .map_err(|errno| io_error("write", &target, errno))?;
                    File::from(opened)
                        .write_all(contents.contents())
                        .map_err(|error| io_error("write", &target, error))?;
                }
            }
        }
        Ok(())
    }

    /// The directory reached from `from`, at `at`, through `names`, each opened without following
    /// a link and created when it is missing.
    fn descend<'n>(
        &self,
        from: BorrowedFd<'_>,
        names: impl IntoIterator<Item = &'n OsStr>,
        at: &Path,
    ) -> Result<OwnedFd, OpError> {
        let mut path = at.to_owned();
        let mut dir = openat(from, ".", DIR_FLAGS, Mode::empty())
            .map_err(|errno| io_error("open", at, errno))?;
        for name in names {
            path.push(name);
            dir = self.open_or_create(dir.as_fd(), name, || path.clone())?;
        }
        Ok(dir)
    }

    /// The directory `name` of `from`, opened without following a link and created when it is
    /// missing; `path` gives where it is for a message.
    fn open_or_create(
        &self,
        from: BorrowedFd<'_>,
        name: &OsStr,
        path: impl FnOnce() -> PathBuf,
    ) -> Result<OwnedFd, OpError> {
        let opened = match openat(from, name, DIR_FLAGS, Mode::empty()) {
            Err(Errno::NOENT) => match mkdirat(from, name, mode(0o755)) {
                Ok(()) | Err(Errno::EXIST) => openat(from, name, DIR_FLAGS, Mode::empty()),
                Err(errno) => Err(errno),
            },
            opened => opened,
        };
        match opened {
            Ok(dir) => Ok(dir),
            Err(Errno::LOOP | Errno::NOTDIR) => {
                Err(self.passes_through(&path(), "a link or not a directory"))
            }
            Err(errno) => Err(io_error("open", &path(), errno)),
        }
    }
}

/// The permission bits `bits` as `mkdirat` and `openat` take them.
fn mode(bits: u16) -> Mode {
    Mode::from(RawMode::from(bits))
}

/// The failure to `what` the entry at `path`.
fn io_error(what: &str, path: &Path, error: impl Into<std::io::Error>) -> OpError {
    OpError::new(
        ErrorCode::IoError,
        format!(
            "cannot {what} {}: {}",
            Escaped(path.display()),
            error.into()
        ),
    )
}

/// The files `new` adds, changes, and removes against `old`, each list sorted.
pub(super) fn files_changed(old: &Tree, new: &Tree) -> FilesChanged {
    fn files(tree: &Tree) -> BTreeMap<&str, (&[u8], FileMode)> {
        tree.iter()
            .filter_map(|(path, node)| match node {
                Node::File(file) => Some((path.as_str(), (file.contents(), file.mode()))),
                Node::Directory => None,
            })
            .collect()
    }
    let (old, new) = (files(old), files(new));
    let mut changed = FilesChanged {
        added: Vec::new(),
        changed: Vec::new(),
        removed: Vec::new(),
    };
    for (path, file) in &new {
        match old.get(path) {
            None => changed.added.push((*path).to_owned()),
            Some(before) if before != file => changed.changed.push((*path).to_owned()),
            Some(_) => {}
        }
    }
    changed.removed = old
        .keys()
        .filter(|path| !new.contains_key(*path))
        .map(|path| (*path).to_owned())
        .collect();
    changed
}
