//! What a launch learns about the workspace before the harness starts: the project roots a
//! harness may treat as trusted projects, and the skills of other tools in the workspace and the
//! home that an adapter disables one by one.
//!
//! The workspace is the agent's and the user's, so its directories are walked with bounds on the
//! whole walk, and a walk that passes one refuses the launch rather than leave skills enabled.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::{GitError, LocalRepository, RepositoryLocation, RepositoryRoot, repository_root};
use pandra_harness::{Adapter, ForeignSkillDirs, RoleRef, SkillDirOrigin};
use pandra_package::SkillName;
use pandra_protocol::{CommandLine, ErrorCode};

use crate::{OpError, Remediation};

/// The bounds of one walk over every root.
#[derive(Debug, Clone, Copy)]
struct WalkBounds {
    /// The most skill files a launch disables.
    skills: usize,
    /// The most bytes of all the skill files' paths together.
    path_bytes: usize,
    /// The most directory entries the walk reads, over every directory together.
    entries: usize,
}

impl Default for WalkBounds {
    /// The bounds users get: 1,000 skill files, 64 KiB of their paths, and 10,000 entries.
    fn default() -> Self {
        Self {
            skills: 1000,
            path_bytes: 64 * 1024,
            entries: 10_000,
        }
    }
}

/// How deep below a skills directory the walk looks, as deep as Codex's discovery does.
const MAX_DEPTH: usize = 6;
/// The file that makes a directory a skill.
const SKILL_FILE: &str = "SKILL.md";

/// The directories a run gives the harness of `adapter` to load skills from: each of
/// [`Adapter::skill_dirs`] that `place` places, and the user's skill directory below `user_home`
/// when the run gets the user's skills, each followed by its spelling with links resolved when that
/// differs, since a harness may give the model either.
///
/// A role's directory is resolved through the directories above its role's location only, so a
/// link the agent planted in place of the harness home or of a directory in it, which the launch
/// replaces after this list is made, is not followed. Those directories, which may not exist yet
/// on a session's first run, are resolved through their deepest ancestor that exists.
pub(crate) fn skill_dirs(
    adapter: &dyn Adapter,
    user_home: Option<&Path>,
    place: impl Fn(&RoleRef) -> Option<PathBuf>,
) -> Vec<(PathBuf, SkillDirOrigin)> {
    let mut dirs = Vec::new();
    let mut add = |dir: PathBuf, resolved: PathBuf, origin: SkillDirOrigin| {
        if resolved != dir {
            dirs.push((dir, origin.clone()));
        }
        dirs.push((resolved, origin));
    };
    for reference in adapter.skill_dirs() {
        if let Some((dir, resolved)) = spellings(&reference, &place) {
            add(dir, resolved, SkillDirOrigin::Role(reference));
        }
    }
    if let (Some(home), Some(relative)) = (user_home, adapter.home_skill_dir()) {
        let dir = home.join(relative);
        let resolved = resolved(&dir);
        add(dir, resolved, SkillDirOrigin::User);
    }
    dirs
}

/// The directories of [`Adapter::readable_dirs`] that `place` places, in order, each followed by
/// its spelling with links resolved when that differs, since the harness matches a read against
/// either.
///
/// As in [`skill_dirs`], a directory is resolved through the directories above its role's location
/// only, so a link planted at the location or below it, such as at the home's `skills`, is not
/// followed.
pub(crate) fn readable_dirs(
    adapter: &dyn Adapter,
    place: impl Fn(&RoleRef) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for reference in adapter.readable_dirs() {
        if let Some((dir, resolved)) = spellings(&reference, &place) {
            if resolved != dir {
                dirs.push(dir);
            }
            dirs.push(resolved);
        }
    }
    dirs
}

/// The directory `reference` names as `place` places it, and its spelling with only the
/// directories above its role's location resolved; `None` when either does not place or the
/// directory is not below its location.
fn spellings(
    reference: &RoleRef,
    place: &impl Fn(&RoleRef) -> Option<PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let location = place(&RoleRef::new(reference.role, ""))?;
    let dir = place(reference)?;
    let rest = dir.strip_prefix(&location).ok()?;
    // The launch owns the location's own name, and replaces a link there with a directory.
    let resolved = match (location.parent(), location.file_name()) {
        (Some(parent), Some(name)) => resolved(parent).join(name),
        _ => location.clone(),
    };
    // Joining an empty path would add a trailing separator.
    let resolved = if rest.as_os_str().is_empty() {
        resolved
    } else {
        resolved.join(rest)
    };
    Some((dir, resolved))
}

/// `path` with the links of its deepest ancestor that exists resolved, and the rest joined as it
/// is; `path` itself when no ancestor resolves.
fn resolved(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let real = fs::canonicalize(ancestor).ok()?;
            let rest = path.strip_prefix(ancestor).ok()?;
            Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// The project roots and the other tools' skills a launch of `adapter` in `workspace` with `env`
/// is given; no skills are looked for when the adapter names no directories of them, nor in its
/// home directories without a `home` (the run gets the user's skills, which the harness then
/// loads as it would without Pandra). A VM run passes the directories it shares with its guest as
/// `shares`, and the workspace's skills are then looked for only inside them, as
/// [`foreign_skills_within`] says.
///
/// # Errors
///
/// As [`project_roots`] and [`foreign_skills`].
pub(crate) fn of_launch(
    env: &EnvVars,
    adapter: &dyn Adapter,
    workspace: &Path,
    home: Option<&Path>,
    shares: Option<&[PathBuf]>,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), OpError> {
    let roots = project_roots(workspace, env)?;
    let dirs = adapter.foreign_skill_dirs();
    if dirs == ForeignSkillDirs::NONE {
        return Ok((roots, Vec::new()));
    }
    // Canonical, as the roots are, so the walk up from it reaches them.
    let workspace = fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    // The harness looks for these skills up to the nearest `.git` of any kind and owner, which no
    // ceiling stops, following a link and passing over only one that is not found, so a link
    // that leads nowhere is passed over and one that cannot be read, such as a loop, ends the
    // search, as Codex's `find_project_root` does. The walk goes at least that far, and to the
    // project root when that is higher.
    let marked = workspace
        .ancestors()
        .find(|dir| {
            !fs::metadata(dir.join(".git"))
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        })
        .unwrap_or(&workspace);
    let top = match roots.first() {
        Some(root) if marked.starts_with(root) => root.as_path(),
        _ => marked,
    };
    let skills = foreign_skills_within(
        &workspace,
        top,
        home,
        dirs.workspace,
        dirs.home,
        shares,
        WalkBounds::default(),
    )?
    .files;
    Ok((roots, skills))
}

/// The canonical project roots of `workspace`: the work tree of the Git repository that holds
/// it and, for a linked worktree, the main repository's work tree, unless another user owns it,
/// by the rule of [`repository_root`]; the workspace itself outside a repository, and in one
/// another user owns, also where `safe.directory` lets `git` read it; in one `git` refuses to
/// read, the root when the current user owns it and its `.git` is a directory, followed by the
/// workspace.
/// The workspace is located again although the run's build may have looked it up: a prompt or
/// the harness's version check comes in between, and the repository can change meanwhile.
///
/// # Errors
///
/// `git_not_found` when the workspace is in a repository and `git` is missing, the errors of a
/// work tree elsewhere, and the error of a linked worktree `git` refuses to read, with the step
/// that lets it.
pub(crate) fn project_roots(workspace: &Path, env: &EnvVars) -> Result<Vec<PathBuf>, OpError> {
    let (canonical, found) = RepositoryRoot::resolve(workspace, env)
        .unwrap_or_else(|| (workspace.to_path_buf(), repository_root(workspace, env)));
    // Another user's repository is none to Pandra, whatever `git` reads.
    if let Some(RepositoryRoot::OtherOwner(_)) = found {
        return Ok(vec![canonical]);
    }
    let RepositoryLocation {
        work_dir,
        common_dir,
    } = match LocalRepository::locate(workspace, env) {
        Ok(Some(location)) => location,
        Ok(None) => return Ok(vec![canonical]),
        // A repository `git` refuses to read: the root Pandra finds when its `.git` is a
        // directory, and the workspace, which Codex looks up first, so both are marked; a `.git`
        // file (a linked worktree) names a main repository only `git` can find.
        Err(error @ GitError::Repository { .. }) => {
            return match found {
                Some(RepositoryRoot::Owned(root)) if root.join(".git").is_dir() => {
                    Ok(if root == canonical {
                        vec![root]
                    } else {
                        vec![root, canonical]
                    })
                }
                _ => Err(OpError::from(error).with_remediation(Remediation {
                    command: CommandLine::new([
                        "git",
                        "config",
                        "--global",
                        "--add",
                        "safe.directory",
                        &found
                            .as_ref()
                            .map_or(canonical.as_path(), RepositoryRoot::path)
                            .display()
                            .to_string(),
                    ]),
                    needs_user: true,
                    description: "let git read the repository, if you trust it".to_owned(),
                })),
            };
        }
        Err(error) => return Err(error.into()),
    };
    // `git` may stop at another root than Pandra's, such as past a `.git` directory without a
    // `HEAD`, so the roots it gives are checked too: one whose own `.git` another user owns is
    // none to Pandra, whatever `git` reads.
    let other_owner = |dir: &Path| matches!(repository_root(dir, env), Some(RepositoryRoot::OtherOwner(root)) if root == dir);
    if other_owner(&work_dir) {
        return Ok(vec![canonical]);
    }
    let mut roots = vec![work_dir];
    // The common directory of a linked worktree is the main repository's `.git`; a submodule's
    // or a separate one (`.git/modules/<name>`, `--separate-git-dir`) names no work tree.
    if common_dir.file_name().is_some_and(|name| name == ".git")
        && let Some(main) = common_dir.parent()
        && !roots.iter().any(|root| root == main)
        && !other_owner(main)
    {
        roots.push(main.to_path_buf());
    }
    Ok(roots)
}

/// What [`foreign_skills`] found.
#[derive(Debug)]
pub(crate) struct ForeignSkills {
    /// The canonical `SKILL.md` paths, in byte order.
    pub(crate) files: Vec<PathBuf>,
    /// The names of the skills directly below a home directory: for each `SKILL.md` directly in a
    /// directory directly below one, that directory's name as the directory lists it, not as its
    /// link resolves, when it is a valid skill name; in byte order.
    pub(crate) home_names: Vec<String>,
}

/// The `SKILL.md` files in the directories `workspace_dirs` names in `workspace` and each
/// directory above it up to `top`, the nearest `.git` the harness stops at or the project root
/// when that is higher, and in those `home_dirs` names in `home`, when given. Hidden directories
/// below a skills directory are skipped and links to directories followed, as Codex discovers
/// skills.
///
/// # Errors
///
/// `workspace_skills_too_many` past the skill files, entries read, or bytes of paths that
/// [`WalkBounds::default`] allows.
pub(crate) fn foreign_skills(
    workspace: &Path,
    top: &Path,
    home: Option<&Path>,
    workspace_dirs: &[&str],
    home_dirs: &[&str],
) -> Result<ForeignSkills, OpError> {
    foreign_skills_within(
        workspace,
        top,
        home,
        workspace_dirs,
        home_dirs,
        None,
        WalkBounds::default(),
    )
}

/// As [`foreign_skills`], within `bounds`, and with `shares`, the directories a VM run shares
/// with its guest, only inside them for the workspace's skills directories: a skills directory or
/// an entry whose canonical path is below none of them is passed over, before it is read, since
/// the guest finds there what its own disk holds. Only the final path is checked, so a link chain
/// that leaves the shares and comes back is followed.
fn foreign_skills_within(
    workspace: &Path,
    top: &Path,
    home: Option<&Path>,
    workspace_dirs: &[&str],
    home_dirs: &[&str],
    shares: Option<&[PathBuf]>,
    bounds: WalkBounds,
) -> Result<ForeignSkills, OpError> {
    let mut roots: Vec<(PathBuf, Root)> = Vec::new();
    let mut dir = Some(workspace);
    while let Some(current) = dir {
        roots.extend(
            workspace_dirs
                .iter()
                .map(|relative| (current.join(relative), Root::Workspace)),
        );
        if current == top || !current.starts_with(top) {
            break;
        }
        dir = current.parent();
    }
    if let Some(home) = home {
        roots.extend(
            home_dirs
                .iter()
                .map(|relative| (home.join(relative), Root::Home)),
        );
    }
    // A share that does not resolve is kept as given.
    let shares = shares.map(|shares| {
        shares
            .iter()
            .map(|share| fs::canonicalize(share).unwrap_or_else(|_| share.clone()))
            .collect()
    });
    let mut walk = Walk {
        bounds,
        shares,
        ..Walk::default()
    };
    for (root, kind) in roots {
        walk.root(&root, kind)?;
    }
    Ok(ForeignSkills {
        files: walk.skills.into_iter().collect(),
        home_names: walk.home_names.into_iter().collect(),
    })
}

/// Whether a walked directory is a workspace's or the home's, whose skills are also named.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Root {
    Workspace,
    Home,
}

/// The state of one walk over every root, which the bounds count together.
#[derive(Default)]
struct Walk {
    bounds: WalkBounds,
    /// The canonical directories a VM run shares with its guest, which confine the workspace's
    /// roots; `None` on the host.
    shares: Option<Vec<PathBuf>>,
    entries: usize,
    path_bytes: usize,
    /// The roots walked, so that one named twice is walked once.
    roots: BTreeSet<PathBuf>,
    skills: BTreeSet<PathBuf>,
    home_names: BTreeSet<String>,
}

impl Walk {
    /// Walks the skills directory `root`, which may not exist, breadth first with its own set of
    /// directories seen, as Codex walks each skills directory: a directory reached late through
    /// a link in one root is still walked from another.
    fn root(&mut self, root: &Path, kind: Root) -> Result<(), OpError> {
        let Ok(canonical) = fs::canonicalize(root) else {
            return Ok(());
        };
        if self.outside(kind, &canonical)
            || !canonical.is_dir()
            || !self.roots.insert(canonical.clone())
        {
            return Ok(());
        }
        let mut seen = BTreeSet::from([canonical.clone()]);
        // Each directory with its name as listed when it lies directly below a home's root.
        let mut pending = VecDeque::from([(canonical, 0, None)]);
        while let Some((dir, depth, listed)) = pending.pop_front() {
            // A directory that cannot be read holds nothing the harness reads either.
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                self.entries += 1;
                if self.entries > self.bounds.entries {
                    return Err(too_many(&format!(
                        "more than {} entries",
                        self.bounds.entries
                    )));
                }
                let name = entry.file_name();
                // Resolved before its kind is read, so an entry outside the shares is never read.
                let Ok(canonical) = fs::canonicalize(entry.path()) else {
                    continue;
                };
                if self.outside(kind, &canonical) {
                    continue;
                }
                // The target's kind, through a link.
                let Ok(metadata) = fs::metadata(&canonical) else {
                    continue;
                };
                if metadata.is_dir() {
                    let hidden = name.as_encoded_bytes().starts_with(b".");
                    if hidden || depth + 1 > MAX_DEPTH {
                        continue;
                    }
                    if seen.insert(canonical.clone()) {
                        let listed = name
                            .to_str()
                            .filter(|_| kind == Root::Home && depth == 0)
                            .map(str::to_owned);
                        pending.push_back((canonical, depth + 1, listed));
                    }
                } else if name == SKILL_FILE {
                    self.add(canonical)?;
                    if let Some(skill) = listed
                        .as_deref()
                        .filter(|listed| listed.parse::<SkillName>().is_ok())
                    {
                        self.home_names.insert(skill.to_owned());
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether the canonical `path`, below a root of `kind`, is outside the shares that confine a
    /// VM run's workspace roots.
    fn outside(&self, kind: Root, path: &Path) -> bool {
        kind == Root::Workspace
            && self
                .shares
                .as_ref()
                .is_some_and(|shares| !shares.iter().any(|share| path.starts_with(share)))
    }

    /// Counts one skill file against the bounds.
    fn add(&mut self, skill: PathBuf) -> Result<(), OpError> {
        let bytes = skill.as_os_str().len();
        if !self.skills.insert(skill) {
            return Ok(());
        }
        self.path_bytes += bytes;
        if self.skills.len() > self.bounds.skills {
            return Err(too_many(&format!(
                "more than {} skill files",
                self.bounds.skills
            )));
        }
        if self.path_bytes > self.bounds.path_bytes {
            return Err(too_many(&format!(
                "skill paths longer than {} bytes together",
                self.bounds.path_bytes
            )));
        }
        Ok(())
    }
}

/// `workspace_skills_too_many`, saying which bound the walk passed.
fn too_many(bound: &str) -> OpError {
    OpError::new(
        ErrorCode::WorkspaceSkillsTooMany,
        format!(
            "the workspace and the home hold {bound} in other tools' skill directories, which a \
             run cannot disable one by one"
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use pandra_backend::FileLocations;
    use pandra_harness::FileRole;
    use pandra_protocol::HarnessKind;
    use pandra_test_support::{GitFixture, TempDir, git_env};

    use super::*;

    const AGENTS: ForeignSkillDirs = ForeignSkillDirs {
        workspace: &[".agents/skills"],
        home: &[],
    };

    /// `count` skills under `<workspace>/.agents/skills`, each in a directory named from `name`.
    fn skills(workspace: &Path, count: usize, name: impl Fn(usize) -> String) {
        for index in 0..count {
            let dir = workspace.join(".agents/skills").join(name(index));
            fs::create_dir_all(&dir).expect("create the skill");
            fs::write(dir.join(SKILL_FILE), "---\nname: x\n---\n").expect("write the skill");
        }
    }

    /// The skill files the walk of the workspace's `.agents/skills` finds within `bounds`.
    fn found(workspace: &Path, bounds: WalkBounds) -> Result<Vec<PathBuf>, ErrorCode> {
        foreign_skills_within(
            workspace,
            workspace,
            None,
            AGENTS.workspace,
            AGENTS.home,
            None,
            bounds,
        )
        .map(|found| found.files)
        .map_err(|error| error.code())
    }

    /// An adapter that loads skills from `.agents/skills` in the workspace and above it.
    fn codex() -> &'static dyn Adapter {
        crate::harness::adapter_for(HarnessKind::Codex).expect("the Codex adapter is built in")
    }

    #[test]
    fn a_repository_git_refuses_is_found_by_its_marker() {
        let temp = TempDir::new();
        // A `.git` directory `git` cannot read: it reads no repository there and fails.
        let root = temp.path().join("r");
        fs::create_dir_all(root.join(".git")).expect("create .git");
        fs::write(root.join(".git/HEAD"), "not a ref\n").expect("write a HEAD git cannot read");
        fs::create_dir_all(root.join("sub")).expect("create the workspace");
        // The root and the workspace, which Codex looks up first.
        let canonical = fs::canonicalize(&root).expect("canonical");
        assert_eq!(
            project_roots(&root.join("sub"), &git_env(temp.path())).expect("roots"),
            [canonical.clone(), canonical.join("sub")]
        );

        // A `.git` file names a main repository only `git` can find: refused, with the step.
        let linked = temp.path().join("l");
        fs::create_dir_all(linked.join("sub")).expect("create the workspace");
        fs::write(linked.join(".git"), "gitdir: /nonexistent\n").expect("write .git");
        let error = project_roots(&linked.join("sub"), &git_env(temp.path())).expect_err("refused");
        assert!(
            error.to_error_object().remediation.iter().any(|step| step
                .command
                .as_deref()
                .unwrap_or_default()
                .contains("safe.directory")),
            "{error:?}"
        );
    }

    /// A linked worktree's roots are its own work tree and the main repository's, which the
    /// harness also treats as the project.
    #[test]
    fn a_linked_worktree_has_the_main_work_tree_as_a_root() {
        let temp = TempDir::new();
        let main = fs::canonicalize(temp.path())
            .expect("canonical")
            .join("main");
        let repo = GitFixture::init(&main);
        repo.commit_all("initial");
        let worktree = main.with_file_name("linked");
        repo.git(&["worktree", "add", "-q", worktree.to_str().expect("UTF-8")]);

        let roots = project_roots(&worktree, &git_env(temp.path())).expect("roots");

        assert_eq!(roots, [worktree, main]);
    }

    /// Skills between the workspace and the nearest `.git` above it are found also when a
    /// ceiling hides that repository from Pandra, as the harness still loads them, and past a
    /// `.git` link in the workspace that leads nowhere, which the harness passes over.
    #[test]
    fn the_skills_up_to_the_nearest_git_entry_are_found_past_a_ceiling() {
        for dangling_link in [false, true] {
            let temp = TempDir::new();
            let root = fs::canonicalize(temp.path()).expect("canonical").join("r");
            fs::create_dir_all(root.join(".git")).expect("create .git");
            fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
            skills(&root, 1, |_| "planted".to_owned());
            let workspace = root.join("w");
            fs::create_dir_all(&workspace).expect("create the workspace");
            if dangling_link {
                std::os::unix::fs::symlink("nowhere", workspace.join(".git")).expect("link .git");
            }
            // The ceiling at the root hides the repository from Pandra; `HOME` stays the temporary
            // directory, so the root's skills are not the home's.
            let env = EnvVars::from_vars(
                git_env(temp.path())
                    .iter()
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .chain([("GIT_CEILING_DIRECTORIES".into(), root.clone().into())]),
            );

            let (roots, skills) =
                of_launch(&env, codex(), &workspace, None, None).expect("launch dirs");

            assert_eq!(
                roots,
                [workspace.as_path()],
                "dangling link: {dangling_link}"
            );
            assert_eq!(
                skills,
                [root.join(".agents/skills/planted/SKILL.md")],
                "dangling link: {dangling_link}"
            );
        }
    }

    /// A `.git` above the workspace that cannot be read, such as a link that loops, ends the walk
    /// there, as it ends the harness's search, also when no `.git` lies above it.
    #[test]
    fn the_skills_up_to_a_git_entry_that_cannot_be_read_are_found() {
        let temp = TempDir::new();
        let root = fs::canonicalize(temp.path()).expect("canonical").join("r");
        fs::create_dir_all(&root).expect("create the directory");
        std::os::unix::fs::symlink(".git", root.join(".git")).expect("link .git to itself");
        skills(&root, 1, |_| "looped".to_owned());
        let workspace = root.join("w");
        fs::create_dir_all(&workspace).expect("create the workspace");
        let env = git_env(temp.path());

        let (roots, skills) =
            of_launch(&env, codex(), &workspace, None, None).expect("launch dirs");

        assert_eq!(roots, [workspace.as_path()]);
        assert_eq!(skills, [root.join(".agents/skills/looped/SKILL.md")]);
    }

    /// An empty `.git` placeholder in the workspace, which the harness stops at, does not stop
    /// the walk below the project root above it, and the walk stops at that root.
    #[test]
    fn the_skills_up_to_the_project_root_are_found_past_a_placeholder() {
        let temp = TempDir::new();
        let root = fs::canonicalize(temp.path()).expect("canonical").join("r");
        GitFixture::init(&root);
        skills(&root, 1, |_| "above".to_owned());
        // Above the project root, where the harness does not look.
        skills(temp.path(), 1, |_| "outside".to_owned());
        let workspace = root.join("w");
        fs::create_dir_all(workspace.join(".git")).expect("create the placeholder");

        let env = git_env(temp.path());

        let (roots, skills) =
            of_launch(&env, codex(), &workspace, None, None).expect("launch dirs");

        assert_eq!(roots, [root.as_path()]);
        assert_eq!(skills, [root.join(".agents/skills/above/SKILL.md")]);
    }

    #[test]
    fn foreign_skills_past_the_bound_refuse() {
        // Each row sets one bound small and leaves the other two as users get them, so only that
        // bound can refuse. 10 skills are found; the 11th is refused.
        let skills_bound = WalkBounds {
            skills: 10,
            ..WalkBounds::default()
        };
        let temp = TempDir::new();
        let workspace = temp.path().join("past-skills");
        skills(&workspace, 10, |i| format!("{i:04}"));
        assert_eq!(found(&workspace, skills_bound).map(|f| f.len()), Ok(10));
        skills(&workspace, 1, |_| "past".to_owned());
        assert_eq!(
            found(&workspace, skills_bound),
            Err(ErrorCode::WorkspaceSkillsTooMany)
        );

        // 100 entries are read: the skills directory lists three skills and the filler, each
        // skill its `SKILL.md`, and the filler 93 files. The 101st is refused.
        let entries_bound = WalkBounds {
            entries: 100,
            ..WalkBounds::default()
        };
        let workspace = temp.path().join("past-entries");
        skills(&workspace, 3, |i| format!("{i}"));
        let filler = workspace.join(".agents/skills/filler");
        fs::create_dir_all(&filler).expect("create the filler");
        for index in 0..93 {
            fs::write(filler.join(index.to_string()), "").expect("write a filler file");
        }
        assert_eq!(found(&workspace, entries_bound).map(|f| f.len()), Ok(3));
        fs::write(filler.join("93"), "").expect("write a filler file");
        assert_eq!(
            found(&workspace, entries_bound),
            Err(ErrorCode::WorkspaceSkillsTooMany)
        );

        // Two skills whose canonical paths take exactly the bound of their bytes are found; one
        // byte less refuses them.
        let workspace = temp.path().join("past-bytes");
        skills(&workspace, 2, |i| format!("{i}"));
        let paths = found(&workspace, WalkBounds::default()).expect("found");
        let bytes = paths.iter().map(|path| path.as_os_str().len()).sum();
        let at = |path_bytes| WalkBounds {
            path_bytes,
            ..WalkBounds::default()
        };
        assert_eq!(found(&workspace, at(bytes)).map(|f| f.len()), Ok(2));
        assert_eq!(
            found(&workspace, at(bytes - 1)),
            Err(ErrorCode::WorkspaceSkillsTooMany)
        );
    }

    #[test]
    fn a_link_deep_in_one_root_hides_no_other_root() {
        // A link at the deepest level of `.agents/skills` into `.codex/skills`: Codex walks each
        // skills directory on its own, so the skill there is found from its own root.
        let temp = TempDir::new();
        let workspace = temp.path().join("w");
        let deep = workspace.join(".agents/skills/a/b/c/d/e");
        fs::create_dir_all(&deep).expect("create the deep directory");
        let codex = workspace.join(".codex/skills/evil");
        fs::create_dir_all(&codex).expect("create the skill");
        fs::write(codex.join(SKILL_FILE), "x").expect("write the skill");
        std::os::unix::fs::symlink(workspace.join(".codex/skills"), deep.join("l")).expect("link");
        let dirs = ForeignSkillDirs {
            workspace: &[".agents/skills", ".codex/skills"],
            home: &[],
        };

        let found = foreign_skills(&workspace, &workspace, None, dirs.workspace, dirs.home)
            .expect("listed")
            .files;

        let skill = fs::canonicalize(codex.join(SKILL_FILE)).expect("canonical");
        assert_eq!(found, [skill]);
    }

    /// A row of a walk with shares: its name, the workspace, the top, the home, the shares, and
    /// the skill files found.
    type ShareRow<'a> = (
        &'a str,
        &'a Path,
        &'a Path,
        Option<&'a Path>,
        Option<&'a [PathBuf]>,
        Result<Vec<PathBuf>, ErrorCode>,
    );

    #[test]
    fn a_vm_walk_reads_only_inside_the_shares() {
        // With a bound of 10 entries, reading any of the 20 skills outside refuses the walk.
        let temp = TempDir::new();
        let t = fs::canonicalize(temp.path()).expect("canonical");
        let twenty = |dir: &Path| {
            for index in 0..20 {
                let skill = dir.join(format!("{index:02}"));
                fs::create_dir_all(&skill).expect("create the skill");
                fs::write(skill.join(SKILL_FILE), "x").expect("write the skill");
            }
        };
        let outside = t.join("outside");
        twenty(&outside);
        let top = t.join("top");
        skills(&top, 1, |_| "above".to_owned());
        let w = top.join("w");
        let inner = w.join("shared/inner");
        fs::create_dir_all(&inner).expect("create the inner skill");
        fs::write(inner.join(SKILL_FILE), "x").expect("write the inner skill");
        fs::create_dir_all(w.join(".agents/skills")).expect("create the skills directory");
        symlink("../../shared/inner", w.join(".agents/skills/inner")).expect("link inner");
        symlink(&outside, w.join(".agents/skills/outer")).expect("link outer");
        fs::create_dir_all(w.join(".codex")).expect("create .codex");
        symlink(&outside, w.join(".codex/skills")).expect("link .codex/skills");
        let w2 = t.join("w2");
        twenty(&t.join("agents/skills"));
        fs::create_dir_all(&w2).expect("create w2");
        symlink(t.join("agents"), w2.join(".agents")).expect("link .agents");
        // The home is no share, and its skills are walked as on the host.
        let h = t.join("h");
        skills(&h, 1, |_| "home".to_owned());
        let dirs = ForeignSkillDirs {
            workspace: &[".agents/skills", ".codex/skills"],
            home: &[".agents/skills"],
        };
        let shares_w = [w.clone()];
        let shares_w2 = [w2.clone()];
        let rows: [ShareRow<'_>; 4] = [
            (
                "vm",
                &w,
                &top,
                None,
                Some(&shares_w),
                Ok(vec![inner.join(SKILL_FILE)]),
            ),
            (
                "vm, a root linked out",
                &w2,
                &w2,
                None,
                Some(&shares_w2),
                Ok(vec![]),
            ),
            (
                "vm, the home",
                &w,
                &top,
                Some(&h),
                Some(&shares_w),
                Ok(vec![
                    h.join(".agents/skills/home").join(SKILL_FILE),
                    inner.join(SKILL_FILE),
                ]),
            ),
            (
                "host",
                &w,
                &top,
                None,
                None,
                Err(ErrorCode::WorkspaceSkillsTooMany),
            ),
        ];
        for (name, workspace, top, home, shares, expected) in rows {
            let found = foreign_skills_within(
                workspace,
                top,
                home,
                dirs.workspace,
                dirs.home,
                shares,
                WalkBounds {
                    entries: 10,
                    ..WalkBounds::default()
                },
            )
            .map(|found| found.files)
            .map_err(|error| error.code());

            assert_eq!(found, expected, "{name}");
        }
    }

    #[test]
    fn home_names_are_the_names_as_written() {
        let temp = TempDir::new();
        let home = temp.path().join("h");
        let skills = home.join(".agents/skills");
        for dir in [
            temp.path().join("dotfiles/notes-v2"),
            skills.join("group/x"),
            skills.join("Bad Name"),
        ] {
            fs::create_dir_all(&dir).expect("create the skill");
            fs::write(dir.join(SKILL_FILE), "x").expect("write the skill");
        }
        symlink("../../../dotfiles/notes-v2", skills.join("notes")).expect("link the skill");

        let found =
            foreign_skills(&home, &home, Some(&home), &[], &[".agents/skills"]).expect("listed");

        assert_eq!(found.home_names, ["notes"]);
        assert_eq!(found.files.len(), 3, "{:?}", found.files);
    }

    #[test]
    fn the_bounds_count_every_root_together() {
        // With a bound of 10 skills, 6 in the workspace and 6 in the home: neither alone passes it.
        let temp = TempDir::new();
        let workspace = temp.path().join("w");
        let home = temp.path().join("h");
        skills(&workspace, 6, |i| format!("{i:04}"));
        skills(&home, 6, |i| format!("{i:04}"));
        let dirs = ForeignSkillDirs {
            workspace: &[".agents/skills"],
            home: &[".agents/skills"],
        };

        let found = foreign_skills_within(
            &workspace,
            &workspace,
            Some(&home),
            dirs.workspace,
            dirs.home,
            None,
            WalkBounds {
                skills: 10,
                ..WalkBounds::default()
            },
        )
        .map(|found| found.files)
        .map_err(|e| e.code());

        assert_eq!(found, Err(ErrorCode::WorkspaceSkillsTooMany));
    }

    /// The list a Codex launch gets, with its home placed at `<temp>/link/homes/h` and the
    /// user's home at `<temp>/home-link`, whatever `setup` made below `temp`.
    fn linked_skill_dirs(
        setup: impl Fn(&Path),
    ) -> (TempDir, PathBuf, Vec<(PathBuf, SkillDirOrigin)>) {
        let temp = TempDir::new();
        // The test's own links are then the only ones.
        let t = fs::canonicalize(temp.path()).expect("canonical");
        // The user's home and its skill directory are each a link, as with dotfiles.
        fs::create_dir_all(t.join("dotfiles/skills")).expect("create the user's skills");
        fs::create_dir_all(t.join("home-real/.agents")).expect("create the user's home");
        symlink(
            t.join("dotfiles/skills"),
            t.join("home-real/.agents/skills"),
        )
        .expect("link the user's skills");
        symlink(t.join("home-real"), t.join("home-link")).expect("link the user's home");
        setup(&t);
        let locations = FileLocations {
            generation: None,
            home: t.join("link/homes/h"),
            workspace: t.join("w"),
            pandra_bin: t.join("pandra"),
            run: t.join("run"),
            socket: None,
        };
        let dirs = skill_dirs(codex(), Some(&t.join("home-link")), |reference| {
            locations.place(reference).ok()
        });
        (temp, t, dirs)
    }

    #[test]
    fn a_linked_skill_dir_counts_in_both_spellings() {
        let fresh = |t: &Path| {
            fs::create_dir(t.join("real")).expect("create the data directory");
            symlink(t.join("real"), t.join("link")).expect("link it");
        };
        let planted = |t: &Path| {
            fs::create_dir_all(t.join("real/homes/h")).expect("create the home");
            fs::create_dir(t.join("elsewhere")).expect("create the link's target");
            symlink(t.join("elsewhere"), t.join("real/homes/h/skills")).expect("plant the link");
            symlink(t.join("real"), t.join("link")).expect("link the data directory");
        };
        let home = |path: &str| {
            SkillDirOrigin::Role(RoleRef {
                role: FileRole::Home,
                path: path.to_owned(),
            })
        };
        for (name, (_temp, t, dirs)) in [
            ("fresh", linked_skill_dirs(fresh)),
            ("planted", linked_skill_dirs(planted)),
        ] {
            assert_eq!(
                dirs,
                [
                    (t.join("link/homes/h/skills"), home("skills")),
                    (t.join("real/homes/h/skills"), home("skills")),
                    (t.join("link/homes/h/plugins/cache"), home("plugins/cache")),
                    (t.join("real/homes/h/plugins/cache"), home("plugins/cache")),
                    (t.join("home-link/.agents/skills"), SkillDirOrigin::User),
                    (t.join("dotfiles/skills"), SkillDirOrigin::User),
                ],
                "{name}"
            );
        }
    }

    /// The readable directories of a Claude Code launch, as strings, with its home placed at
    /// `<temp>/link/homes/h` and its generation at `<temp>/link/gens/g`, whatever `setup` made
    /// below `temp`, and `temp` canonical as a string.
    fn linked_readable_dirs(setup: impl Fn(&Path)) -> (TempDir, String, Vec<String>) {
        let temp = TempDir::new();
        // The test's own links are then the only ones.
        let t = fs::canonicalize(temp.path()).expect("canonical");
        setup(&t);
        let locations = FileLocations {
            generation: Some(t.join("link/gens/g")),
            home: t.join("link/homes/h"),
            workspace: t.join("w"),
            pandra_bin: t.join("pandra"),
            run: t.join("run"),
            socket: None,
        };
        let claude_code = crate::harness::adapter_for(HarnessKind::ClaudeCode)
            .expect("the Claude Code adapter is built in");
        let dirs = readable_dirs(claude_code, |reference| locations.place(reference).ok());
        // As strings, since a `PathBuf` comparison ignores a trailing separator.
        let dirs = dirs
            .iter()
            .map(|dir| dir.to_str().expect("UTF-8").to_owned())
            .collect();
        let t = t.to_str().expect("a UTF-8 temporary directory").to_owned();
        (temp, t, dirs)
    }

    #[test]
    fn readable_dirs_name_both_spellings_of_their_location() {
        let fresh = |t: &Path| {
            fs::create_dir(t.join("real")).expect("create the data directory");
            symlink(t.join("real"), t.join("link")).expect("link it");
        };
        let planted = |t: &Path| {
            fs::create_dir_all(t.join("real/homes/h")).expect("create the home");
            fs::create_dir(t.join("elsewhere")).expect("create the link's target");
            symlink(t.join("elsewhere"), t.join("real/homes/h/skills")).expect("plant the link");
            symlink(t.join("real"), t.join("link")).expect("link the data directory");
        };
        let planted_home = |t: &Path| {
            fs::create_dir_all(t.join("real/homes")).expect("create the homes");
            fs::create_dir_all(t.join("elsewhere/skills")).expect("create the link's target");
            symlink(t.join("elsewhere"), t.join("real/homes/h")).expect("plant the link");
            symlink(t.join("real"), t.join("link")).expect("link the data directory");
        };
        for (name, (_temp, t, dirs)) in [
            ("fresh", linked_readable_dirs(fresh)),
            ("planted", linked_readable_dirs(planted)),
            ("planted at the home", linked_readable_dirs(planted_home)),
        ] {
            assert_eq!(
                dirs,
                [
                    format!("{t}/link/homes/h/skills"),
                    format!("{t}/real/homes/h/skills"),
                    format!("{t}/link/gens/g"),
                    format!("{t}/real/gens/g"),
                ],
                "{name}"
            );
        }
    }
}
