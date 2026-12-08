//! The harness's own instruction files that `home` and `repo` add to a run: which exist, found
//! without opening them, and their text, read within the repository's bounds. A repository is
//! not trusted: a link that leads outside its root, a file too large, and a walk past its bounds
//! are left out with a warning, and nothing waits on a FIFO.

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Component, Path, PathBuf};

use pandra_fs::{EnvVars, OpenMode, Opened, error_chain, open_regular, open_regular_below};
use pandra_harness::{FileSet, InstructionFile};
use pandra_package::{Escaped, front_matter_has_key, front_matter_string};
use pandra_project::{TextError, normalize_part};
use pandra_protocol::{ErrorCode, LeftOutReason};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use crate::OpError;

/// The most bytes one repository file may hold.
const MAX_REPO_FILE_BYTES: u64 = 1 << 20;

/// The most bytes a source's repository files may hold together.
const MAX_REPO_BYTES: u64 = 4 << 20;

/// The most bytes the paths of a source's repository files whose text a run gets may take
/// together as JSON strings, so the names a repository chooses keep the records that list them
/// far below the 4 MiB their reader takes.
const MAX_REPO_PATH_BYTES: usize = 256 << 10;

/// The most levels of directories below a rules directory that a walk enters.
const MAX_RULES_DEPTH: usize = 6;

/// The bounds of the walks and link lookups of one source's repository files.
#[derive(Debug, Clone, Copy)]
struct WalkBounds {
    /// The most directory entries the rules walks list together.
    entries: usize,
    /// The most path components the lookups take together to follow links.
    link_steps: usize,
}

/// The bounds users get.
const WALK_BOUNDS: WalkBounds = WalkBounds {
    entries: 1000,
    link_steps: 10_000,
};

/// The most links one path resolves through, as Linux allows (`MAXSYMLINKS`).
const MAX_LINKS: usize = 40;

/// The front matter key that makes a rule apply only to some paths, which a run leaves out.
const PATHS_KEY: &str = "paths";

/// The extension of the files a rules directory holds.
const RULE_EXTENSION: &str = "md";

/// The directories `repo` reads, the project root first, down to the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Project {
    /// The canonical directories, the project root first; never empty.
    dirs: Vec<PathBuf>,
}

impl Project {
    /// The project of `workspace`: from the root of the work tree whose `HEAD` tracks it down to
    /// it, or the workspace alone when no work tree does, so that a directory nothing tracks,
    /// such as a download under a home kept in Git, never reads above itself. `None` when the
    /// workspace cannot be canonicalized.
    pub(crate) fn of_workspace(workspace: &Path, env: &EnvVars) -> Option<Project> {
        let workspace = fs::canonicalize(workspace).ok()?;
        let tracked = pandra_git::tracking_work_tree(&workspace, env);
        let root = tracked.as_deref().unwrap_or(&workspace);
        let mut dirs: Vec<PathBuf> = workspace
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .map(Path::to_path_buf)
            .collect();
        dirs.reverse();
        Some(Project { dirs })
    }

    /// The project of a worktree: the worktree alone, as its root, whatever its `.git` file holds
    /// now. `None` when the worktree cannot be canonicalized.
    pub(crate) fn of_worktree(worktree: &Path) -> Option<Project> {
        let worktree = fs::canonicalize(worktree).ok()?;
        Some(Project {
            dirs: vec![worktree],
        })
    }

    /// The canonical directories, the project root first.
    pub(crate) fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// The project root.
    pub(crate) fn root(&self) -> &Path {
        &self.dirs[0]
    }
}

/// Which `InstructionFile` named a candidate: a rule may be left out for its front matter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Rule,
    /// A rule read only when its front matter sets `key` to `value`.
    Triggered {
        key: &'static str,
        value: &'static str,
    },
}

/// A file `find` found: its path as named, its canonical path, and its kind.
#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    canonical: PathBuf,
    kind: Kind,
}

/// A file left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftOut {
    /// The path as the harness names it.
    pub(crate) path: PathBuf,
    pub(crate) reason: LeftOutReason,
}

/// What `find` lists: the candidates, each with its kind, the files left out, and the root that
/// turns on the repository rules.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    candidates: Vec<Candidate>,
    left_out: Vec<LeftOut>,
    root: Option<PathBuf>,
}

impl Found {
    /// The files found, as the harness names them, in the order they are read.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.candidates.iter().map(|c| c.path.clone()).collect()
    }
}

/// A source's text: each file's normalized text, and the files that gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceText {
    pub(crate) parts: Vec<String>,
    pub(crate) paths: Vec<PathBuf>,
}

/// What `read` read: the text, `None` when no file has any, and every file left out.
#[derive(Debug, Clone, Default)]
pub(crate) struct Read {
    pub(crate) text: Option<SourceText>,
    pub(crate) left_out: Vec<LeftOut>,
}

/// Lists the files of `files` in each of `dirs`, canonicalizes them, drops the missing ones,
/// deduplicates them by canonical path, and walks the rules directories; opens no file. `root`
/// turns on the repository rules: a file or directory whose canonical path is outside it is
/// left out.
pub(crate) fn find(dirs: &[PathBuf], files: &FileSet, root: Option<&Path>) -> Found {
    find_within(dirs, files, root, WALK_BOUNDS)
}

/// As [`find`], within `bounds`.
fn find_within(
    dirs: &[PathBuf],
    files: &FileSet,
    root: Option<&Path>,
    bounds: WalkBounds,
) -> Found {
    let mut finder = Finder {
        root: root.map(|root| fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())),
        seen: BTreeSet::new(),
        dirs_seen: BTreeSet::new(),
        entries: 0,
        max_entries: bounds.entries,
        // The user's own files are not bounded.
        link_steps: if root.is_some() {
            bounds.link_steps
        } else {
            usize::MAX
        },
        found: Vec::new(),
        left_out: Vec::new(),
    };
    for dir in dirs {
        // The project's directories are canonical already; a home directory may not be.
        let Ok(canonical_dir) = fs::canonicalize(dir) else {
            continue;
        };
        match files {
            FileSet::Each(each) => {
                for file in *each {
                    match file {
                        InstructionFile::File(name) => {
                            finder.file(dir, &canonical_dir, Path::new(name));
                        }
                        InstructionFile::Rules(name) => {
                            finder.rules(dir, &canonical_dir, Path::new(name), Kind::Rule);
                        }
                        InstructionFile::Triggered {
                            dir: name,
                            key,
                            value,
                        } => {
                            let kind = Kind::Triggered { key, value };
                            finder.rules(dir, &canonical_dir, Path::new(name), kind);
                        }
                    }
                }
            }
            FileSet::First(names) => finder.first(dir, &canonical_dir, names),
        }
    }
    Found {
        candidates: finder.found,
        left_out: finder.left_out,
        root: finder.root,
    }
}

/// The state of one `find`, whose rules walks share one budget.
struct Finder {
    root: Option<PathBuf>,
    /// The canonical files found, so that one named twice is read once.
    seen: BTreeSet<PathBuf>,
    /// The canonical directories walked, so that each is walked once.
    dirs_seen: BTreeSet<PathBuf>,
    entries: usize,
    /// The most entries the walks list together.
    max_entries: usize,
    /// The path components the walks may still look up to follow links.
    link_steps: usize,
    found: Vec<Candidate>,
    left_out: Vec<LeftOut>,
}

impl Finder {
    /// Whether `canonical` is inside the root, or there is no root.
    fn inside(&self, canonical: &Path) -> bool {
        self.root
            .as_ref()
            .is_none_or(|root| canonical.starts_with(root))
    }

    fn leave_out(&mut self, path: PathBuf, reason: LeftOutReason) {
        self.left_out.push(LeftOut { path, reason });
    }

    /// Adds the file `name` in `dir`, whose canonical path is `canonical_dir`, unless it is
    /// missing, found already, or outside the root.
    fn file(&mut self, dir: &Path, canonical_dir: &Path, name: &Path) {
        let path = dir.join(name);
        match resolve(canonical_dir, name, &mut self.link_steps) {
            // A directory is not a file the harness reads; a FIFO is passed over when it is
            // opened.
            Resolved::Found(canonical, false) => self.candidate(path, canonical, Kind::File),
            Resolved::Found(_, true) | Resolved::Missing => {}
            Resolved::OutOfSteps => self.leave_out(path, LeftOutReason::WalkBounds),
        }
    }

    /// Adds the first of `names` in `dir` that is a file, as the harness picks it, unless it is
    /// found already or outside the root. A name past the budget is left out, and no later name
    /// is tried, since the harness would not pick it.
    fn first(&mut self, dir: &Path, canonical_dir: &Path, names: &[&str]) {
        for name in names {
            match resolve(canonical_dir, Path::new(name), &mut self.link_steps) {
                // The canonical path has no link left to follow.
                Resolved::Found(canonical, false) if canonical.is_file() => {
                    self.candidate(dir.join(name), canonical, Kind::File);
                    return;
                }
                Resolved::Found(..) | Resolved::Missing => {}
                Resolved::OutOfSteps => {
                    self.leave_out(dir.join(name), LeftOutReason::WalkBounds);
                    return;
                }
            }
        }
    }

    /// Adds the file at `path`, whose canonical path is `canonical`, unless it is found already or
    /// outside the root.
    fn candidate(&mut self, path: PathBuf, canonical: PathBuf, kind: Kind) {
        if !self.inside(&canonical) {
            self.leave_out(path, LeftOutReason::OutsideRoot);
        } else if self.seen.insert(canonical.clone()) {
            self.found.push(Candidate {
                path,
                canonical,
                kind,
            });
        }
    }

    /// Walks the rules directory `rules`, which may not exist, and adds its `.md` files as rules
    /// of `kind`, in byte order of their paths relative to it: those of its subdirectories too for
    /// [`Kind::Rule`], and only its own for [`Kind::Triggered`]. Past a bound the walk stops, and
    /// one warning names the rules directory.
    fn rules(&mut self, dir: &Path, canonical_dir: &Path, name: &Path, kind: Kind) {
        let rules = dir.join(name);
        let canonical = match resolve(canonical_dir, name, &mut self.link_steps) {
            Resolved::Found(canonical, true) => canonical,
            Resolved::Found(_, false) | Resolved::Missing => return,
            Resolved::OutOfSteps => {
                self.leave_out(rules, LeftOutReason::WalkBounds);
                return;
            }
        };
        if !self.inside(&canonical) {
            self.leave_out(rules, LeftOutReason::OutsideRoot);
            return;
        }
        if !self.dirs_seen.insert(canonical.clone()) {
            return;
        }
        let mut files = Vec::new();
        // `stop` ends the walk; a directory too deep is only not entered, and warned of.
        let (mut stop, mut bounded) = (false, false);
        // Each directory as named below `rules`, its canonical path, and its depth.
        let mut pending = vec![(rules.clone(), canonical, 0)];
        while let Some((dir, canonical_dir, depth)) = pending.pop() {
            // A directory that cannot be read holds nothing the harness reads either.
            let Ok(entries) = fs::read_dir(&canonical_dir) else {
                continue;
            };
            // Counted as they are listed, so that a huge directory is never held whole.
            let mut names = Vec::new();
            for entry in entries.flatten() {
                self.entries += 1;
                if self.entries > self.max_entries {
                    (stop, bounded) = (true, true);
                    break;
                }
                if let Ok(file_type) = entry.file_type() {
                    names.push((entry.file_name(), file_type));
                }
            }
            names.sort_by(|a, b| a.0.cmp(&b.0));
            let mut subdirs = Vec::new();
            for (name, file_type) in names {
                let path = dir.join(&name);
                let (target, is_dir) = if file_type.is_symlink() {
                    match resolve(&canonical_dir, Path::new(&name), &mut self.link_steps) {
                        Resolved::Found(target, is_dir) => (target, is_dir),
                        Resolved::Missing => continue,
                        Resolved::OutOfSteps => {
                            (stop, bounded) = (true, true);
                            break;
                        }
                    }
                } else {
                    // An entry that is not a link is its canonical directory's child.
                    (canonical_dir.join(&name), file_type.is_dir())
                };
                if is_dir {
                    if matches!(kind, Kind::Triggered { .. }) {
                        // The harness reads no subdirectory of such a folder.
                    } else if depth + 1 > MAX_RULES_DEPTH {
                        bounded = true;
                    } else if !self.inside(&target) {
                        self.leave_out(path, LeftOutReason::OutsideRoot);
                    } else if self.dirs_seen.insert(target.clone()) {
                        subdirs.push((path, target, depth + 1));
                    }
                } else if Path::new(&name)
                    .extension()
                    .is_some_and(|e| e == RULE_EXTENSION)
                {
                    files.push((path, target));
                }
            }
            if stop {
                break;
            }
            // Popped in byte order.
            pending.extend(subdirs.into_iter().rev());
        }
        // Every path starts with `rules`, so byte order of the paths is that of the relative ones.
        files.sort_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
        if bounded {
            self.leave_out(rules, LeftOutReason::WalkBounds);
        }
        for (file, canonical) in files {
            self.candidate(file, canonical, kind);
        }
    }
}

/// What [`resolve`] found.
enum Resolved {
    /// The canonical path of the target, and whether it is a directory.
    Found(PathBuf, bool),
    /// The target is missing, cannot be looked up, or resolves through too many links.
    Missing,
    /// The steps ran out first.
    OutOfSteps,
}

/// Resolves the relative path `name` in the canonical directory `dir` as `fs::canonicalize`
/// would, but one path component at a time from the descriptor of the directory reached so far,
/// so that each costs the same however deep it lies. A link, and each component its target
/// adds, is taken from `steps`; the components of `name` itself are not.
fn resolve(dir: &Path, name: &Path, steps: &mut usize) -> Resolved {
    // Nothing waits on a FIFO swapped in for a directory.
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut path = dir.to_path_buf();
    let Ok(mut fd) = rustix::fs::open(dir, flags, Mode::empty()) else {
        return Resolved::Missing;
    };
    // The components left to look up, the next one last, each with whether it is charged.
    let mut pending: Vec<(OsString, bool)> = components(name)
        .into_iter()
        .rev()
        .map(|component| (component, false))
        .collect();
    let mut links = 0;
    let mut is_dir = true;
    while let Some((component, charged)) = pending.pop() {
        if charged && !take_step(steps) {
            return Resolved::OutOfSteps;
        }
        // Only a directory has components below it.
        if !is_dir {
            return Resolved::Missing;
        }
        let next = if component == ".." {
            path.pop();
            rustix::fs::openat(&fd, "..", flags, Mode::empty())
        } else {
            let Ok(stat) = rustix::fs::statat(&fd, &component, AtFlags::SYMLINK_NOFOLLOW) else {
                return Resolved::Missing;
            };
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::Symlink => {
                    if !charged && !take_step(steps) {
                        return Resolved::OutOfSteps;
                    }
                    links += 1;
                    let Ok(target) = rustix::fs::readlinkat(&fd, &component, Vec::new()) else {
                        return Resolved::Missing;
                    };
                    if links > MAX_LINKS {
                        return Resolved::Missing;
                    }
                    let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
                    if target.is_absolute() {
                        path = PathBuf::from("/");
                        let Ok(root) = rustix::fs::open("/", flags, Mode::empty()) else {
                            return Resolved::Missing;
                        };
                        fd = root;
                    }
                    pending.extend(
                        components(&target)
                            .into_iter()
                            .rev()
                            .map(|component| (component, true)),
                    );
                    continue;
                }
                FileType::Directory => {
                    path.push(&component);
                    rustix::fs::openat(&fd, &component, flags | OFlags::NOFOLLOW, Mode::empty())
                }
                _ => {
                    path.push(&component);
                    is_dir = false;
                    continue;
                }
            }
        };
        let Ok(next) = next else {
            return Resolved::Missing;
        };
        fd = next;
    }
    Resolved::Found(path, is_dir)
}

/// The components of `path` to look up in turn, `..` included; a root starts none.
fn components(path: &Path) -> Vec<OsString> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
        })
        .collect()
}

/// Takes one lookup from `steps`; `false` when none is left.
fn take_step(steps: &mut usize) -> bool {
    steps.checked_sub(1).map(|left| *steps = left).is_some()
}

/// Reads what `find` found, in order; `text` is `None` when no file has any.
///
/// # Errors
///
/// `configuration_invalid` naming the file when it cannot be read or is not UTF-8.
pub(crate) fn read(found: Found) -> Result<Read, OpError> {
    let Found {
        candidates,
        mut left_out,
        root,
    } = found;
    let bounded = root.is_some();
    let limit = if bounded {
        MAX_REPO_FILE_BYTES + 1
    } else {
        u64::MAX
    };
    let mut total: u64 = 0;
    let mut path_bytes: usize = 0;
    // The bound a file passed, which leaves it and every later file out.
    let mut passed: Option<LeftOutReason> = None;
    let mut parts = Vec::new();
    let mut paths = Vec::new();
    for Candidate {
        path,
        canonical,
        kind,
    } in candidates
    {
        if let Some(reason) = passed {
            left_out.push(LeftOut { path, reason });
            continue;
        }
        // Below the root nothing is followed, so a directory swapped for a link since `find`
        // looked leads nowhere.
        let opened = match &root {
            Some(root) => open_regular_below(root, &canonical),
            None => open_regular(&canonical, OpenMode::Read),
        };
        let file = match opened {
            Ok(Opened::File(file)) => file,
            // Gone since it was found, or not a file the harness reads.
            Ok(Opened::Missing | Opened::NotRegular) => continue,
            Err(error) => return Err(unreadable(&path, &error)),
        };
        // A file that is too large as it is opened is not read; one that grows while it is
        // read stops at the limit.
        let mut bytes = Vec::new();
        let opened_size = file.metadata().map_or(0, |metadata| metadata.len());
        if opened_size < limit {
            file.take(limit)
                .read_to_end(&mut bytes)
                .map_err(|error| unreadable(&path, &error))?;
        }
        let size = u64::try_from(bytes.len())
            .unwrap_or(u64::MAX)
            .max(opened_size);
        if bounded && size > MAX_REPO_FILE_BYTES {
            left_out.push(LeftOut {
                path,
                reason: LeftOutReason::TooLarge,
            });
            continue;
        }
        // A rule for some paths was read too, so it counts.
        if bounded {
            if total + size > MAX_REPO_BYTES {
                passed = Some(LeftOutReason::TotalPassed);
                left_out.push(LeftOut {
                    path,
                    reason: LeftOutReason::TotalPassed,
                });
                continue;
            }
            total += size;
        }
        if let Some(reason) = left_out_quietly(kind, &bytes) {
            left_out.push(LeftOut { path, reason });
            continue;
        }
        match normalize_part(&bytes) {
            Ok(text) => {
                if bounded {
                    path_bytes = path_bytes.saturating_add(json_len(&path));
                    if path_bytes > MAX_REPO_PATH_BYTES {
                        passed = Some(LeftOutReason::PathsPassed);
                        left_out.push(LeftOut {
                            path,
                            reason: LeftOutReason::PathsPassed,
                        });
                        continue;
                    }
                }
                parts.push(text);
                paths.push(path);
            }
            Err(TextError::Empty) => {}
            Err(TextError::NotUtf8) => return Err(not_utf8(&path)),
        }
    }
    Ok(Read {
        text: (!parts.is_empty()).then_some(SourceText { parts, paths }),
        left_out,
    })
}

/// Why a rule of `kind` whose file holds `bytes` is left out for its front matter, quietly: a
/// rule for some paths only, or one the harness does not read in every run; `None` to read it.
fn left_out_quietly(kind: Kind, bytes: &[u8]) -> Option<LeftOutReason> {
    let text = std::str::from_utf8(bytes).ok();
    match kind {
        Kind::Rule if text.is_some_and(|text| front_matter_has_key(text, PATHS_KEY)) => {
            Some(LeftOutReason::PathsRule)
        }
        Kind::Triggered { key, value }
            if text
                .and_then(|text| front_matter_string(text, key))
                .as_deref()
                != Some(value) =>
        {
            Some(LeftOutReason::NotTriggered)
        }
        Kind::File | Kind::Rule | Kind::Triggered { .. } => None,
    }
}

/// The bytes `path` takes as a JSON string in a record, where most control bytes take six.
fn json_len(path: &Path) -> usize {
    serde_json::to_string(&path.to_string_lossy()).map_or(usize::MAX, |json| json.len())
}

/// `configuration_invalid` naming a file that is not UTF-8.
pub(super) fn not_utf8(path: &Path) -> OpError {
    OpError::new(
        ErrorCode::ConfigurationInvalid,
        format!("{}: is not UTF-8", Escaped(path.display())),
    )
}

/// `configuration_invalid` naming a file that cannot be read, and why.
pub(super) fn unreadable(path: &Path, error: &(dyn Error + 'static)) -> OpError {
    OpError::new(
        ErrorCode::ConfigurationInvalid,
        format!(
            "{}: cannot be read: {}",
            Escaped(path.display()),
            error_chain(error)
        ),
    )
}

#[cfg(test)]
mod tests;
