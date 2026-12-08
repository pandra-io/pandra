//! Reading a fixture repository whose filter driver must never run.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::{GitError, Ignored, LocalRepository, PathState, Repositories, tracking_work_tree};
use pandra_test_support::{GitFixture, TempDir, git_env, git_vars};

#[test]
fn reading_runs_no_filter_driver_and_follows_git_status() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".gitattributes", b"* filter=marker\n");
    repo.write(".gitignore", b"/build/\n");
    repo.write("same.md", b"same\n");
    repo.write("changed.md", b"before\n");
    repo.write("mode.sh", b"#!/bin/sh\n");
    repo.write("old name.md", b"renamed\n");
    let head = repo.commit_all("first");
    // A staged rename, whose source and destination both differ from the commit, made before the
    // filter driver is configured.
    repo.git(&["mv", "old name.md", "new name.md"]);
    let marker = root.join("filter-ran");
    let filter = format!("sh -c 'touch {}; cat'", marker.display());
    for key in ["clean", "smudge", "process"] {
        repo.set_config(&format!("filter.marker.{key}"), &filter);
    }
    repo.set_config("filter.marker.required", "true");
    repo.write("changed.md", b"after\n");
    fs::set_permissions(
        repo.path().join("mode.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("make executable");
    repo.write("build/out.bin", b"ignored\n");
    repo.write("new/file.md", b"untracked\n");
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));

    let repository = LocalRepository::discover(&repo.path().join("new"), &env)
        .expect("discover")
        .expect("a repository");

    assert_eq!(repository.work_dir(), repo.path());
    assert_eq!(
        repository
            .head_commit()
            .expect("HEAD")
            .map(|id| id.to_string()),
        Some(head.clone())
    );
    let status = repository.status().expect("status");
    assert_eq!(status.head().map(ToString::to_string), Some(head));
    let paths = [
        "same.md",
        "changed.md",
        "mode.sh",
        "old name.md",
        "new name.md",
        "build/out.bin",
        "new/file.md",
        "../x",
    ]
    .map(|path| repo.path().join(path));
    assert_eq!(
        status.path_states(&paths),
        [
            PathState::Clean,
            PathState::Modified,
            PathState::Modified,
            PathState::Modified,
            PathState::Modified,
            PathState::Untracked,
            PathState::Untracked,
            PathState::Outside,
        ]
    );
    assert!(!marker.exists(), "the filter driver ran");
}

/// The remotes `git status` gives, as discovery read the configuration: the branch's remote, then
/// `origin`, then `upstream`, each once, with the first URL after the last empty one, and none of a
/// branch when `HEAD` is detached, also beside a branch named as `git status` shows a detached
/// `HEAD`.
#[test]
fn status_follows_head_and_the_remotes_configured() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
    let discover = || {
        LocalRepository::discover(repo.path(), &env)
            .expect("discover")
            .expect("a repository")
    };
    let remotes = || {
        let status = discover().status().expect("status");
        status
            .remotes()
            .iter()
            .map(|remote| format!("{}={}", remote.name, remote.url))
            .collect::<Vec<_>>()
    };

    // Before the first commit, and with only a URL that a later empty one clears.
    repo.set_config("remote.fork.url", "first");
    repo.git(&["config", "--add", "remote.fork.url", ""]);
    let unborn = discover();
    assert!(!unborn.has_remote_urls());
    let status = unborn.status().expect("status");
    assert_eq!(status.head(), None);
    assert_eq!(status.remotes(), []);

    let head = repo.commit_all("first");
    repo.git(&["config", "--add", "remote.fork.url", "fork"]);
    repo.set_config("remote.origin.url", "origin");
    repo.set_config("remote.upstream.url", "upstream");
    let found = discover();
    assert!(found.has_remote_urls());
    let status = found.status().expect("status");
    assert_eq!(status.head().map(ToString::to_string), Some(head.clone()));
    assert_eq!(remotes(), ["origin=origin", "upstream=upstream"]);

    repo.set_config("branch.main.remote", "fork");
    assert_eq!(
        remotes(),
        ["fork=fork", "origin=origin", "upstream=upstream"]
    );
    repo.set_config("branch.main.remote", "upstream");
    assert_eq!(remotes(), ["upstream=upstream", "origin=origin"]);

    repo.git(&["checkout", "--quiet", "--detach"]);
    assert_eq!(remotes(), ["origin=origin", "upstream=upstream"]);
    repo.set_config("branch.(detached).remote", "fork");
    assert_eq!(remotes(), ["origin=origin", "upstream=upstream"]);
    repo.git(&["checkout", "--quiet", "-b", "(detached)"]);
    assert_eq!(
        remotes(),
        ["fork=fork", "origin=origin", "upstream=upstream"]
    );
    let status = discover().status().expect("status");
    assert_eq!(status.head().map(ToString::to_string), Some(head));
}

#[test]
fn outside_a_repository_nothing_is_found() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let project = root.join("project");
    fs::create_dir(&project).expect("create the project");
    // A repository above `GIT_CEILING_DIRECTORIES`, such as dotfiles in a home directory, does
    // not hold the project, as for `git` itself.
    GitFixture::init(&root);
    let ceiling = git_env(&root);
    let elsewhere = TempDir::new();
    let no_git = EnvVars::from_vars([
        (OsString::from("PATH"), elsewhere.path().into()),
        (
            OsString::from("GIT_CEILING_DIRECTORIES"),
            elsewhere.path().parent().expect("a parent").into(),
        ),
    ]);

    for (start, env, case) in [
        (&project, &ceiling, "below a ceiling"),
        (&elsewhere.path().to_owned(), &no_git, "without git"),
    ] {
        let found = LocalRepository::discover(start, env).expect(case);
        assert!(found.is_none(), "{case}");
    }
}

/// An empty `.git` directory, the read-only placeholder a sandbox mounts, is no repository, as no
/// `.git` is; a `.git` file or a non-empty `.git` that `git` cannot read stays an error.
#[test]
fn an_empty_git_directory_is_no_repository() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = git_env(&root);
    let placeholder = root.join("placeholder");
    fs::create_dir_all(placeholder.join(".git")).expect("create the empty .git");
    let file = root.join("file");
    fs::create_dir(&file).expect("create the project");
    fs::write(file.join(".git"), "gitdir: /nowhere\n").expect("write the .git file");
    let broken = root.join("broken");
    fs::create_dir_all(broken.join(".git")).expect("create the .git");
    fs::write(broken.join(".git/HEAD"), "not a ref\n").expect("write a HEAD git cannot read");

    let found = LocalRepository::discover(&placeholder, &env).expect("no repository");
    assert!(found.is_none());
    for (start, case) in [(&file, "a .git file"), (&broken, "a .git git cannot read")] {
        assert!(
            LocalRepository::discover(start, &env).is_err(),
            "{case} is an error"
        );
    }
}

/// A `git` that fails while it answers a yes-or-no question is an error, not a no: a `HEAD` broken
/// after discovery is not a branch before its first commit.
#[test]
fn a_head_git_cannot_read_is_an_error_not_an_unborn_branch() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("file.md", b"file\n");
    repo.commit_all("first");
    let env = EnvVars::from_vars(git_vars(&[("GIT_CEILING_DIRECTORIES", root.as_os_str())]));
    let repository = LocalRepository::discover(repo.path(), &env)
        .expect("discover")
        .expect("a repository");
    fs::write(repo.path().join(".git/HEAD"), "not a ref\n").expect("break HEAD");

    let head = repository.head_commit();

    assert!(
        matches!(&head, Err(GitError::Repository { message, .. }) if message.starts_with("fatal:")),
        "git's own failure, not an empty answer read as a commit: {head:?}"
    );
}

/// A command's lookups run `git rev-parse` once for each work tree and read its configuration
/// once, a directory first looked up after another of the same tree being placed in it, and its
/// provenance then runs `git status` alone. Locating a repository, as a launch does, is one
/// `git rev-parse` that reads no configuration.
#[test]
fn repositories_look_each_directory_up_once() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a/file.md", b"a\n");
    repo.write("b/file.md", b"b\n");
    let head = repo.commit_all("first");
    let outside = root.join("outside");
    fs::create_dir(&outside).expect("create the directory outside");
    let (search, log) = logging_git(&root);
    let env = EnvVars::from_vars(git_vars(&[
        ("PATH", search.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));

    let found = Repositories::new(&env);
    for (start, case) in [("a", "first"), ("a", "again"), ("b", "beside")] {
        let repository = found
            .discover(&repo.path().join(start))
            .expect(case)
            .expect(case);
        assert_eq!(repository.work_dir(), repo.path(), "{case}");
        assert_eq!(
            repository
                .head_commit()
                .expect(case)
                .map(|id| id.to_string()),
            Some(head.clone()),
            "{case}"
        );
    }
    for case in ["outside", "outside again"] {
        assert!(found.discover(&outside).expect(case).is_none(), "{case}");
    }
    let logged = fs::read_to_string(&log).expect("read the log");
    let count = |part: &str| logged.lines().filter(|line| line.contains(part)).count();
    // `b` beside `a` is placed in the work tree `a` found, without `git`.
    assert_eq!(count("rev-parse --show-toplevel"), 2, "{logged}");
    assert_eq!(count("--get-regexp ^filter"), 1, "{logged}");

    fs::remove_file(&log).expect("clear the log");
    // What provenance reads: `HEAD`, the remotes, and the changes, in one status.
    let status = found
        .discover(&repo.path().join("a"))
        .expect("again")
        .expect("a repository")
        .status()
        .expect("status");
    assert_eq!(status.head().map(ToString::to_string), Some(head));

    // The index listing finds the submodules, of which there are none.
    let logged = fs::read_to_string(&log).expect("read the log");
    assert_eq!(logged.lines().count(), 2, "{logged}");
    assert!(logged.contains("status --porcelain=v2"), "{logged}");
    assert!(logged.contains("ls-files --stage -v -z"), "{logged}");

    fs::remove_file(&log).expect("clear the log");
    let located = LocalRepository::locate(&repo.path().join("a"), &env)
        .expect("locate a")
        .expect("a repository");
    assert_eq!(located.work_dir, repo.path());
    assert_eq!(located.common_dir, repo.path().join(".git"));
    assert!(
        LocalRepository::locate(&outside, &env)
            .expect("locate outside")
            .is_none()
    );
    let logged = fs::read_to_string(&log).expect("read the log");
    assert_eq!(logged.lines().count(), 2, "{logged}");
    assert!(
        logged
            .lines()
            .all(|line| line.contains(" rev-parse --show-toplevel ")),
        "{logged}"
    );
}

/// Git's semantics below a directory the rules exclude: its untracked entries are all ignored,
/// its tracked files are not, and `git ls-files`, whose answer for such a directory differs
/// between Git versions, is not asked about the directory itself.
#[test]
fn an_excluded_directory_ignores_all_its_untracked_entries() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
    let entries =
        |names: &[&str]| Ignored::Entries(names.iter().map(PathBuf::from).collect::<BTreeSet<_>>());
    // (case, the root's rules, the rules in `private/`, whether `SKILL.md` is tracked, expected)
    let cases = [
        (
            "the rules name it",
            "*.log\n",
            Some("skill/\n"),
            false,
            Ignored::Whole,
        ),
        (
            "below an excluded directory",
            "private/\n*.log\n",
            None,
            false,
            Ignored::Whole,
        ),
        (
            "with a tracked file",
            "private/\n*.log\n",
            None,
            true,
            entries(&["notes.txt", "secret.log", "sub"]),
        ),
        (
            "not excluded",
            "*.log\n",
            None,
            false,
            entries(&["secret.log"]),
        ),
    ];
    for (case, rules, private_rules, tracked, expected) in cases {
        let repo = GitFixture::init(&root.join(case.replace(' ', "-")));
        repo.write(".gitignore", rules.as_bytes());
        if let Some(private_rules) = private_rules {
            repo.write("private/.gitignore", private_rules.as_bytes());
        }
        repo.write("private/skill/SKILL.md", b"skill\n");
        repo.write("private/skill/secret.log", b"TOKEN=dummy\n");
        repo.write("private/skill/notes.txt", b"notes\n");
        repo.write("private/skill/sub/more.txt", b"more\n");
        if tracked {
            repo.git(&["add", "-f", "private/skill/SKILL.md"]);
        }
        let skill = repo.path().join("private/skill");
        let repository = LocalRepository::discover(&skill, &env)
            .expect("discover")
            .expect("a repository");
        assert_eq!(repository.ignored(&skill).expect(case), expected, "{case}");
    }
}

/// A `git` first on the returned search path that appends its arguments to the returned log, then
/// runs the real one.
fn logging_git(root: &Path) -> (OsString, PathBuf) {
    let path = std::env::var_os("PATH").expect("PATH is set");
    let bin = root.join("bin");
    fs::create_dir(&bin).expect("create bin");
    let log = root.join("git.log");
    fs::write(
        bin.join("git"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nPATH='{}' exec git \"$@\"\n",
            log.display(),
            path.to_str().expect("a UTF-8 PATH"),
        ),
    )
    .expect("write the logging git");
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755))
        .expect("make it executable");
    let mut search = OsString::from(&bin);
    search.push(":");
    search.push(&path);
    (search, log)
}

/// The lines of `log` from `git` run in `dir`, which Pandra names with `-C`.
fn runs_in(log: &Path, dir: &Path) -> Vec<String> {
    let option = format!("-C {} ", dir.display());
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with(&option))
        .map(str::to_owned)
        .collect()
}

/// Variables beyond a fixture's.
type Vars<'v> = &'v [(&'v str, &'v OsStr)];

/// Where a lookup found a repository, or its error's message.
fn outcome(
    found: Result<Option<LocalRepository>, GitError>,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    found
        .map(|found| {
            found.map(|repository| {
                (
                    repository.work_dir().to_owned(),
                    repository.common_dir().to_owned(),
                )
            })
        })
        .map_err(|error| error.to_string())
}

/// A directory that `git` run there may find in another repository than the work tree around it,
/// or in none, is looked up with `git`, and gets what `git` finds there: a nested clone, a linked
/// worktree, a bare repository, the Git directory, a link to a directory on another file system,
/// and a variable that moves the search.
#[test]
fn a_directory_git_may_find_elsewhere_is_looked_up_with_git() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a/child/file.md", b"a\n");
    repo.write("b/file.md", b"b\n");
    repo.commit_all("first");
    let nested = GitFixture::init(&repo.path().join("b/nested"));
    nested.write("file.md", b"nested\n");
    nested.commit_all("nested");
    repo.git(&["worktree", "add", "-q", "b/wt"]);
    repo.git(&["init", "-q", "--bare", "b/bare.git"]);
    // A Git directory whose objects and refs are the ones its `commondir` names.
    fs::create_dir_all(repo.path().join("b/split.git")).expect("the Git directory");
    fs::write(
        repo.path().join("b/split.git/HEAD"),
        "ref: refs/heads/main\n",
    )
    .expect("HEAD");
    fs::write(repo.path().join("b/split.git/commondir"), "../../.git\n").expect("commondir");
    // Git run below the link starts in `/dev`, where no repository is, on a file system of its
    // own on Linux and macOS.
    symlink("/dev", repo.path().join("dev")).expect("the link");
    let other = GitFixture::init(&root.join("other"));
    other.write("file.md", b"other\n");
    other.commit_all("other");
    let other_git_dir = other.path().join(".git");
    let (search, log) = logging_git(&root);
    let env = |extra: &[(&str, &OsStr)]| {
        let mut vars = vec![
            ("PATH", search.as_os_str()),
            ("HOME", root.as_os_str()),
            ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ];
        vars.extend_from_slice(extra);
        EnvVars::from_vars(git_vars(&vars))
    };

    // (case, environment beyond the fixture's, first lookup, second lookup)
    let rows: [(&str, Vars<'_>, &str, &str); 8] = [
        ("a nested clone", &[], "a", "b/nested"),
        ("a link to another file system", &[], "a", "dev"),
        ("a linked worktree", &[], "a", "b/wt"),
        ("a bare repository", &[], "a", "b/bare.git/info"),
        ("a split Git directory", &[], "a", "b/split.git"),
        ("below .git", &[], "a", ".git/hooks"),
        (
            "GIT_DIR",
            &[("GIT_DIR", other_git_dir.as_os_str())],
            "",
            "b",
        ),
        (
            "GIT_WORK_TREE",
            &[("GIT_WORK_TREE", OsStr::new(".."))],
            "a",
            "a/child",
        ),
    ];
    for (case, extra, first, second) in rows {
        let env = env(extra);
        let found = Repositories::new(&env);
        let first = repo.path().join(first);
        let second = repo.path().join(second);
        found.discover(&first).expect(case).expect(case);
        let _ = fs::remove_file(&log);

        let looked_up = outcome(found.discover(&second));

        let runs = runs_in(&log, &second);
        assert_eq!(
            runs.iter()
                .filter(|run| run.contains("rev-parse --show-toplevel"))
                .count(),
            1,
            "{case}: {runs:?}"
        );
        assert_eq!(
            looked_up,
            outcome(LocalRepository::discover(&second, &env)),
            "{case}"
        );
    }
}

/// One listing at a work tree's root answers for every directory below it as a run there does,
/// or leaves the answer to that run when it shows the directory, or one above it, as one entry;
/// the root's own answer comes from `check-ignore`, since the rules can exclude the root while
/// a directory below is not excluded.
#[test]
fn a_listing_answers_for_the_directories_below() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let plain = EnvVars::from_vars(git_vars(&[
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));
    let (search, log) = logging_git(&root);
    let env = EnvVars::from_vars(git_vars(&[
        ("PATH", search.as_os_str()),
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(
        ".gitignore",
        b"*.log\nnode_modules/\nprivate/\n/build\n!keep.log\n",
    );
    repo.write("skills/a/SKILL.md", b"a\n");
    repo.write("skills/a/debug.log", b"x\n");
    repo.write("skills/a/keep.log", b"x\n");
    repo.write("skills/a/node_modules/dep/index.js", b"x\n");
    repo.write("skills/a/sub/.gitignore", b"*.txt\n");
    repo.write("skills/a/sub/notes.txt", b"x\n");
    repo.write("skills/a/sub/more/deep.txt", b"x\n");
    repo.write("skills/a/untracked/trace.log", b"x\n");
    repo.write("skills/a-b/SKILL.md", b"x\n");
    repo.write("skills/a-b/debug.log", b"x\n");
    repo.write("skills/all/only.log", b"x\n");
    repo.write("skills/new/keep.md", b"untracked\n");
    repo.write("skills/new/trace.log", b"x\n");
    repo.write("x/only.log", b"x\n");
    repo.write("private/skill/SKILL.md", b"x\n");
    repo.write("private/tracked/SKILL.md", b"x\n");
    repo.write("private/tracked/secret.log", b"x\n");
    repo.write("private/tracked/notes.md", b"x\n");
    repo.write("build/out/SKILL.md", b"x\n");
    repo.git(&[
        "add",
        "-f",
        ".gitignore",
        "skills/a/SKILL.md",
        "skills/a-b/SKILL.md",
    ]);
    repo.git(&[
        "add",
        "-f",
        "skills/a/sub/.gitignore",
        "private/tracked/SKILL.md",
    ]);
    let top = repo.path().to_owned();
    let reference = LocalRepository::discover(&top, &plain)
        .expect("discover")
        .expect("a repository");
    let found = Repositories::new(&env);

    // (directory, whether the listing leaves it to a run there)
    let rows = [
        ("", false),
        ("skills", false),
        ("skills/a", false),
        ("skills/a/sub", false),
        // Not excluded, but every entry is, which the listing also shows as one entry.
        ("skills/a/sub/more", true),
        ("skills/a/node_modules", true),
        ("skills/a/node_modules/dep", true),
        ("skills/a-b", false),
        ("skills/all", true),
        // Untracked, which Git before 2.32 lists nothing below from the top.
        ("skills/new", false),
        ("skills/a/untracked", true),
        ("x", true),
        ("private/skill", true),
        ("private/tracked", false),
        ("build/out", true),
    ];
    for (relative, _) in rows {
        let dir = top.join(relative);
        assert_eq!(
            found.ignored(&dir).expect(relative),
            reference.ignored(&dir).expect(relative),
            "{relative}"
        );
    }

    let listings = runs_in(&log, &top)
        .into_iter()
        .filter(|run| run.contains("ls-files -z --others --ignored"))
        .count();
    assert_eq!(listings, 1, "the root's listing");
    for (relative, left) in rows
        .into_iter()
        .filter(|(relative, _)| !relative.is_empty())
    {
        let runs = runs_in(&log, &top.join(relative));
        assert_eq!(!runs.is_empty(), left, "{relative}: {runs:?}");
    }

    let tree = GitFixture::init(&root.join("T"));
    tree.write(".gitignore", b"*\n!sub\n!sub/**\n");
    tree.write("sub/keep.md", b"keep\n");
    let reference = LocalRepository::discover(tree.path(), &plain)
        .expect("discover T")
        .expect("a repository");
    let sub = tree.path().join("sub");
    let below = found.ignored(&sub).expect("T/sub");
    assert!(!below.contains(Path::new("keep.md")), "{below:?}");
    assert_eq!(below, reference.ignored(&sub).expect("T/sub"));
}

/// Git never excludes a work tree's root, the project's or a nested repository's, though
/// `git check-ignore .` there matches `*`: with `*` and `!keep.md`, `git status` lists `keep.md`,
/// so neither lookup leaves it out.
#[test]
fn a_work_tree_s_root_is_never_excluded() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));
    let outer = GitFixture::init(&root.join("outer"));
    outer.write("skills/SKILL.md", b"outer\n");
    // (case, the work tree)
    let rows = [
        ("the project's root", root.join("project")),
        ("a nested repository's root", outer.path().join("vendor")),
    ];
    let expected = Ignored::Entries(BTreeSet::from([
        PathBuf::from(".gitignore"),
        PathBuf::from("drop.md"),
    ]));
    for (case, work_dir) in rows {
        let repo = GitFixture::init(&work_dir);
        repo.write(".gitignore", b"*\n!keep.md\n");
        repo.write("keep.md", b"keep\n");
        repo.write("drop.md", b"drop\n");
        let found = Repositories::new(&env);
        assert_eq!(found.ignored(&work_dir).expect(case), expected, "{case}");
        let repository = LocalRepository::discover(&work_dir, &env)
            .expect(case)
            .expect("a repository");
        assert_eq!(
            repository.ignored(&work_dir).expect(case),
            expected,
            "{case}"
        );
    }
}

/// `git status` and `HEAD` are read once for each work tree, whichever directory found it, and
/// each work tree gets its own.
#[test]
fn a_work_tree_s_status_is_read_once() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a/file.md", b"a\n");
    repo.write("b/file.md", b"b\n");
    let head = repo.commit_all("first");
    repo.set_config("remote.origin.url", "https://example.com/team/repo.git");
    let (search, log) = logging_git(&root);
    let env = EnvVars::from_vars(git_vars(&[
        ("PATH", search.as_os_str()),
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));
    let other = GitFixture::init(&root.join("other"));
    other.write("file.md", b"other\n");
    let other_head = other.commit_all("other");
    other.set_config("remote.origin.url", "https://example.com/team/other.git");
    let found = Repositories::new(&env);

    let from_a = found
        .discover(&repo.path().join("a"))
        .expect("a")
        .expect("a");
    let from_b = found
        .discover(&repo.path().join("b"))
        .expect("b")
        .expect("b");
    let (first, second) = (
        found.status(&from_a).expect("status from a"),
        found.status(&from_b).expect("status from b"),
    );
    let heads = [
        found.head_commit(&from_a).expect("HEAD from a"),
        found.head_commit(&from_b).expect("HEAD from b"),
    ];
    let in_other = found.discover(other.path()).expect("other").expect("other");
    let other_status = found.status(&in_other).expect("the other's status");
    let other_commit = found.head_commit(&in_other).expect("the other's HEAD");

    assert_eq!(first.head().map(ToString::to_string), Some(head.clone()));
    assert_eq!(first.head(), second.head());
    assert_eq!(first.remotes(), second.remotes());
    assert_eq!(first.remotes().len(), 1, "{:?}", first.remotes());
    for found in heads {
        assert_eq!(found.map(|id| id.to_string()), Some(head.clone()));
    }
    assert_eq!(
        other_status.head().map(ToString::to_string),
        Some(other_head.clone())
    );
    assert_eq!(
        other_status.remotes()[0].url,
        "https://example.com/team/other.git"
    );
    assert_eq!(other_commit.map(|id| id.to_string()), Some(other_head));
    let logged = fs::read_to_string(&log).expect("read the log");
    let count = |part: &str| logged.lines().filter(|line| line.contains(part)).count();
    // One of each for each work tree.
    assert_eq!(count("status --porcelain=v2"), 2, "{logged}");
    assert_eq!(count("rev-parse -q --verify"), 2, "{logged}");
}

/// A directory below a work tree belongs to it only when the work tree's `HEAD` commit has it as
/// a directory: an untracked or ignored directory, a submodule's directory without its own
/// `.git`, and one in a repository without commits are their own, so that a directory nothing
/// tracks, such as a download under a home kept in Git, never reads above itself.
#[test]
fn a_work_tree_holds_the_directories_its_head_tracks() {
    let dir = TempDir::new();
    let top = fs::canonicalize(dir.path()).expect("canonicalize");
    let outer = GitFixture::init(&top.join("R"));
    outer.write(".gitignore", b"/ignored/\n");
    outer.write("tracked/deep/f", b"f\n");
    outer.write("was-file", b"f\n");
    let sub = GitFixture::init(&top.join("R/sub"));
    sub.write("f", b"f\n");
    sub.commit_all("sub");
    outer.git(&["add", "sub"]);
    outer.commit_all("outer");
    fs::remove_dir_all(top.join("R/sub/.git")).expect("remove the submodule's .git");
    outer.write("untracked/f", b"f\n");
    outer.write("ignored/f", b"f\n");
    fs::remove_file(top.join("R/was-file")).expect("remove the file");
    outer.write("was-file/f", b"f\n");
    GitFixture::init(&top.join("R/nested")).write("f", b"f\n");
    GitFixture::init(&top.join("E")).write("a/f", b"f\n");
    let env = git_env(&top);
    // (case, start, expected root)
    let rows = [
        ("the work tree itself", "R", Some("R")),
        ("a tracked directory", "R/tracked", Some("R")),
        (
            "a tracked directory deeper down",
            "R/tracked/deep",
            Some("R"),
        ),
        ("an untracked directory", "R/untracked", None),
        ("an ignored directory", "R/ignored", None),
        ("a directory where HEAD has a file", "R/was-file", None),
        ("a submodule's directory without its .git", "R/sub", None),
        ("a nested repository", "R/nested", Some("R/nested")),
        ("a repository without commits", "E/a", None),
    ];
    for (case, start, expected) in rows {
        assert_eq!(
            tracking_work_tree(&top.join(start), &env),
            expected.map(|found| top.join(found)),
            "{case}"
        );
    }
    // A repository that tracks `untracked`, which `GIT_DIR` names in vain.
    let other = GitFixture::init(&top.join("O"));
    other.write("untracked/f", b"f\n");
    other.commit_all("other");
    let with_var = |name: &str, value: &OsStr| {
        EnvVars::from_vars(
            env.iter()
                .filter(|(key, _)| *key != OsStr::new(name))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .chain([(OsString::from(name), value.to_owned())]),
        )
    };
    let other_git = top.join("O/.git");
    assert_eq!(
        tracking_work_tree(
            &top.join("R/untracked"),
            &with_var("GIT_DIR", other_git.as_os_str())
        ),
        None,
        "a GIT_DIR naming another repository"
    );
    let empty = top.join("no-programs");
    fs::create_dir(&empty).expect("create the empty PATH");
    assert_eq!(
        tracking_work_tree(&top.join("R/tracked"), &with_var("PATH", empty.as_os_str())),
        None,
        "git missing"
    );
}

/// A directory whose name the file system keeps in NFD, which Git with `core.precomposeunicode`
/// lists in NFC, gets what `git` run there finds: its ignored `.env` stays out.
#[test]
fn a_directory_spelled_in_nfd_gets_what_git_finds_there() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
    ]));
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".gitignore", b"*.env\n");
    repo.commit_all("rules");
    let skill = repo.path().join("skills/re\u{301}sume\u{301}");
    fs::create_dir_all(&skill).expect("the skill");
    fs::write(skill.join("SKILL.md"), "skill\n").expect("SKILL.md");
    fs::write(skill.join(".env"), "TOKEN=dummy\n").expect(".env");
    let skill = fs::canonicalize(&skill).expect("canonical");
    let found = Repositories::new(&env);
    found
        .discover(repo.path())
        .expect("the root")
        .expect("a repository");

    let ignored = found.ignored(&skill).expect("the skill's rules");

    let reference = LocalRepository::discover(&skill, &env)
        .expect("discover")
        .expect("a repository")
        .ignored(&skill)
        .expect("git run in the skill");
    assert!(ignored.contains(Path::new(".env")), "{ignored:?}");
    assert_eq!(ignored, reference);
}

#[test]
fn excluded_answers_for_paths_that_do_not_exist() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".gitignore", b"dist/\n*.log\n");
    let repository = LocalRepository::discover(repo.path(), &env)
        .expect("discover")
        .expect("a repository");
    let paths = [
        "servers/notes/dist/index.js",
        "servers/notes/a.log",
        "servers/notes/main.js",
    ]
    .map(PathBuf::from);

    let excluded = repository
        .excluded(&paths, pandra_git::MAX_EXCLUDED_BYTES)
        .expect("excluded")
        .expect("within the limit");

    assert!(!repo.path().join("servers").exists());
    assert_eq!(
        excluded,
        BTreeSet::from(["servers/notes/a.log", "servers/notes/dist/index.js"].map(PathBuf::from))
    );
}

#[test]
fn excluded_stops_at_its_limit() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".gitignore", b"*.log\n");
    let repository = LocalRepository::discover(repo.path(), &env)
        .expect("discover")
        .expect("a repository");
    let paths = ["a.log", "b.log"].map(PathBuf::from);
    // What `git check-ignore -z -v` prints for the two: source, line, pattern, and path.
    let reply = ".gitignore\x001\x00*.log\x00./a.log\x00.gitignore\x001\x00*.log\x00./b.log\x00";
    // (case, limit, expected)
    let cases = [
        (
            "the reply's length",
            reply.len(),
            Some(BTreeSet::from(["a.log", "b.log"].map(PathBuf::from))),
        ),
        ("one byte less", reply.len() - 1, None),
    ];
    for (case, limit, expected) in cases {
        assert_eq!(
            repository.excluded(&paths, limit).expect(case),
            expected,
            "{case}"
        );
    }
}

#[test]
fn excluded_reports_a_failing_git() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let env = EnvVars::from_vars(git_vars(&[("HOME", root.as_os_str())]));
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".gitignore", b"*.log\n");
    let repository = LocalRepository::discover(repo.path(), &env)
        .expect("discover")
        .expect("a repository");
    // A path outside the work tree makes `git check-ignore` fail with 128, not answer none.
    let paths = [PathBuf::from("../outside.log")];

    let result = repository.excluded(&paths, pandra_git::MAX_EXCLUDED_BYTES);

    assert!(
        matches!(result, Err(GitError::Repository { .. })),
        "{result:?}"
    );
}

/// A file the index holds in NFC, as Git with `core.precomposeunicode` stores it on macOS, asked
/// about in NFD, as a macOS file system can spell it, reads as the status has it.
#[test]
fn a_name_spelled_in_nfd_reads_as_the_index_holds_it_in_nfc() {
    for (case, content, state) in [
        ("clean", "skill\n", PathState::Clean),
        ("changed", "changed\n", PathState::Modified),
    ] {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let repo = GitFixture::init(&root.join("repo"));
        repo.write("r\u{e9}sum\u{e9}.md", b"skill\n");
        repo.commit_all("first");
        repo.write("r\u{e9}sum\u{e9}.md", content.as_bytes());

        let status = LocalRepository::discover(repo.path(), &git_env(&root))
            .expect("discover")
            .expect("a repository")
            .status()
            .expect(case);

        assert_eq!(
            status.path_states(&[repo.path().join("re\u{301}sume\u{301}.md")]),
            [state],
            "{case}"
        );
    }
}

/// Where the file system keeps both spellings as separate names and the index holds both, the
/// name asked about reads as its own entry, not as the other spelling's. A macOS volume keeps
/// one name for both spellings.
#[cfg(target_os = "linux")]
#[test]
fn a_name_tracked_in_both_spellings_reads_as_its_own() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("r\u{e9}sum\u{e9}.md", b"composed\n");
    repo.write("re\u{301}sume\u{301}.md", b"decomposed\n");
    repo.commit_all("first");
    repo.write("r\u{e9}sum\u{e9}.md", b"changed\n");

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[
            repo.path().join("re\u{301}sume\u{301}.md"),
            repo.path().join("r\u{e9}sum\u{e9}.md"),
        ]),
        [PathState::Clean, PathState::Modified]
    );
}
