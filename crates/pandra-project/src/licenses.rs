//! The license and notice files at the top of a project and its `LICENSES/` directory of license
//! texts: kept when the package format allows them, and otherwise left out with a warning.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_fs::{Budget, SpecialKind, WalkError, read_file_no_follow};
use pandra_package::{FileMode, PackagePath, Tree, is_license_file_name, is_license_text_name};

use crate::content::{LocalContent, source_failure};
use crate::error::{BuildError, BuildWarning, SkipReason, SourceProblem};
use crate::ignore_rules::IgnoreRules;
use crate::project::Confinement;

/// The beginnings of the names of license and notice files. Any spelling of them without regard
/// to case makes an entry a candidate, so that one the format does not allow, such as
/// `license.md`, is reported rather than silently left out.
const LICENSE_PREFIXES: [&[u8]; 4] = [b"LICENSE", b"LICENCE", b"COPYING", b"NOTICE"];

/// The directory of license texts, each named by its license identifier.
pub(crate) const LICENSES_DIR: &str = "LICENSES";

/// Any of the owner, group, and other execute permissions, which make a file executable as the
/// walk of a skill reads it.
const ANY_EXECUTE: u32 = 0o111;

/// Puts the license and notice files of the canonical `project_dir` into `content`'s tree and
/// `packaged`, and a warning for each candidate the package format does not allow into its
/// `warnings`, both in byte-wise path order.
///
/// What `rules` ignore is left out before any other check, as in a skill directory. In a project
/// of a fetched repository, a candidate that `confinement` says was not written out is skipped.
/// Every other candidate counts as one entry against `budget`, and only one the package keeps is
/// read.
pub(crate) fn collect_licenses(
    project_dir: &Path,
    rules: &IgnoreRules<'_>,
    confinement: Option<&Confinement>,
    budget: &mut Budget,
    content: &mut LocalContent,
) -> Result<(), BuildError> {
    let mut collector = Collector {
        rules,
        budget,
        tree: &mut content.tree,
        kept: Vec::new(),
        skipped: Vec::new(),
    };
    // Entries are handled as they are listed rather than collected first, so only candidates
    // are held, and each counts against the budget; the results are sorted at the end.
    for listed in fs::read_dir(project_dir).map_err(io_error(project_dir))? {
        let listed = listed.map_err(io_error(project_dir))?;
        let name = listed.file_name();
        if !has_license_prefix(&name) {
            continue;
        }
        let path = listed.path();
        let file_type = listed.file_type().map_err(io_error(&path))?;
        if collector.rules.ignores(Path::new(&name)) {
            continue;
        }
        if name == LICENSES_DIR && file_type.is_dir() {
            collector.collect_texts(&path)?;
        } else {
            collector.collect(path, &name, Place::TopLevel)?;
        }
    }
    // An entry of a fetched repository that was not written out is warned about as one the format
    // does not allow, where a project in that repository would have it.
    if let Some(confinement) = confinement {
        for left in confinement.unheld_licenses(project_dir) {
            let path = confinement.boundary.join(&left.path);
            let relative = path.strip_prefix(project_dir).unwrap_or(&path);
            if !collector.rules.ignores(relative) {
                collector
                    .skipped
                    .push((path, SkipReason::Unheld(left.kind)));
            }
        }
    }
    collector.rules.check()?;

    let Collector {
        mut kept,
        mut skipped,
        ..
    } = collector;
    kept.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    skipped.sort_unstable_by(|(a, _), (b, _)| a.as_os_str().cmp(b.as_os_str()));
    content.packaged.extend(kept);
    content.warnings.extend(
        skipped
            .into_iter()
            // Named by its path in the project: a fetched project's checkout is gone by
            // the time the warning is read.
            .map(|(path, reason)| BuildWarning::LicenseFileSkipped {
                path: path
                    .strip_prefix(project_dir)
                    .map_or_else(|_| path.clone(), Path::to_path_buf),
                reason,
            }),
    );
    Ok(())
}

/// Where a candidate is, which decides the rule its name follows.
#[derive(Debug, Clone, Copy)]
enum Place {
    /// At the top of the project, named `LICENSE*`, `LICENCE*`, `COPYING*`, or `NOTICE*`.
    TopLevel,
    /// In `LICENSES/`, named by a license identifier.
    LicensesDir,
}

impl Place {
    /// Returns the package path of the entry `name`, or why the format does not allow it here.
    fn package_path(self, name: &OsStr) -> Result<PackagePath, SkipReason> {
        let name = name.to_str().ok_or(SkipReason::InvalidName)?;
        let path = match self {
            Self::TopLevel if is_license_file_name(name) => name.to_owned(),
            Self::TopLevel => return Err(SkipReason::CaseMismatch),
            Self::LicensesDir if is_license_text_name(name) => format!("{LICENSES_DIR}/{name}"),
            Self::LicensesDir => return Err(SkipReason::NotLicenseText),
        };
        PackagePath::try_new(&path).map_err(|_| SkipReason::InvalidName)
    }
}

/// The license files kept and skipped so far.
struct Collector<'c> {
    rules: &'c IgnoreRules<'c>,
    budget: &'c mut Budget,
    tree: &'c mut Tree,
    kept: Vec<PathBuf>,
    skipped: Vec<(PathBuf, SkipReason)>,
}

impl Collector<'_> {
    /// Collects every entry of the `LICENSES` directory at `dir`.
    fn collect_texts(&mut self, dir: &Path) -> Result<(), BuildError> {
        for listed in fs::read_dir(dir).map_err(io_error(dir))? {
            let listed = listed.map_err(io_error(dir))?;
            let name = listed.file_name();
            let path = listed.path();
            let relative = Path::new(LICENSES_DIR).join(&name);
            if self.rules.ignores(&relative) {
                continue;
            }
            self.collect(path, &name, Place::LicensesDir)?;
        }
        Ok(())
    }

    /// Checks the candidate at `path`, named `name` at `place`, and reads it when the package
    /// can hold it, or records why not; either way it counts as one entry.
    fn collect(&mut self, path: PathBuf, name: &OsStr, place: Place) -> Result<(), BuildError> {
        let checked = match check(&path, name, place)? {
            Ok(package_path) => read_file_no_follow(&path, self.budget)
                .map(|file| Ok((package_path, file.contents))),
            Err(reason) => self.budget.take_entry().map(|()| Err(reason)),
        };
        let kept = match checked {
            Ok(kept) => kept,
            Err(error) => Err(skip_reason(&path, error)?),
        };
        match kept {
            Ok((package_path, contents)) => {
                match self
                    .tree
                    .insert_file(package_path, contents, FileMode::Regular)
                {
                    Ok(()) => self.kept.push(path),
                    Err(_) => self.skipped.push((path, SkipReason::Collision)),
                }
            }
            Err(reason) => self.skipped.push((path, reason)),
        }
        Ok(())
    }
}

/// Checks the candidate at `path`, named `name` at `place`, from its metadata without reading
/// it: its type, then its name, then its execute permissions. Returns its package path, or why
/// the package cannot hold it.
fn check(
    path: &Path,
    name: &OsStr,
    place: Place,
) -> Result<Result<PackagePath, SkipReason>, BuildError> {
    let metadata = fs::symlink_metadata(path).map_err(io_error(path))?;
    let file_type = metadata.file_type();
    let reason = if file_type.is_symlink() {
        SkipReason::Link {
            target: fs::read_link(path).map_err(io_error(path))?,
        }
    } else if file_type.is_dir() {
        SkipReason::Directory
    } else if !file_type.is_file() {
        SkipReason::Unsupported(SpecialKind::of(file_type))
    } else {
        let package_path = place.package_path(name);
        if package_path.is_ok() && metadata.permissions().mode() & ANY_EXECUTE != 0 {
            SkipReason::Executable
        } else {
            return Ok(package_path);
        }
    };
    Ok(Err(reason))
}

/// Sorts a failure to count or read a checked candidate: the budget and the file system stop the
/// build, and an entry that is no longer the regular file it was checked as is skipped.
fn skip_reason(path: &Path, error: WalkError) -> Result<SkipReason, BuildError> {
    Ok(match source_failure(path, error)? {
        SourceProblem::Link { target, .. } => SkipReason::Link { target },
        SourceProblem::Unsupported { kind, .. } => SkipReason::Unsupported(kind),
        // A file read reports no other problem than a directory, and counting reports none.
        _ => SkipReason::Directory,
    })
}

/// Whether `name` starts with one of [`LICENSE_PREFIXES`] without regard to ASCII case.
pub(crate) fn has_license_prefix(name: &OsStr) -> bool {
    let name = name.as_bytes();
    LICENSE_PREFIXES.iter().any(|prefix| {
        name.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    })
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> BuildError {
    let path = path.to_owned();
    move |source| BuildError::Io { path, source }
}
