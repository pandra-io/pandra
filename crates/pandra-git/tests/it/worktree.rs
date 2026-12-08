//! Worktrees of fixture repositories: creation, the work check, and removal, with a required
//! filter driver, a file system monitor, and a hook that must never run.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_git::{LocalRepository, Work, Worktree, WorktreeError};
use pandra_test_support::{GitFixture, TempDir, git_vars};

/// The short session ID of the worktrees here.
const SHORT: &str = "abc12345";

/// Options that keep the test's own `git` runs, which stand for the user and the agent, from
/// running the fixture's filter driver, file system monitor, and hook.
const QUIET: [&str; 12] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "filter.marker.clean=",
    "-c",
    "filter.marker.smudge=",
    "-c",
    "filter.marker.process=",
    "-c",
    "filter.marker.required=false",
];

/// A committed repository with every program a repository can name: a required filter driver on
/// every file, a file system monitor, and a `post-checkout` hook, each leaving a marker when it
/// runs.
struct Fixture {
    dir: TempDir,
    repo: GitFixture,
    markers: [PathBuf; 3],
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        let repo = GitFixture::init(&dir.path().join("repo"));
        repo.write(".gitattributes", b"* filter=marker\n");
        repo.write(".gitignore", b"*.log\n");
        repo.write("README.md", b"first\n");
        repo.commit_all("first");
        repo.set_config("status.showUntrackedFiles", "no");
        repo.set_config("diff.ignoreSubmodules", "all");
        let markers = [
            dir.path().join("filter-ran"),
            dir.path().join("hook-ran"),
            dir.path().join("fsmonitor-ran"),
        ];
        let filter = format!("sh -c 'touch \"{}\"; cat'", markers[0].display());
        for key in ["clean", "smudge", "process"] {
            repo.set_config(&format!("filter.marker.{key}"), &filter);
        }
        repo.set_config("filter.marker.required", "true");
        // Git runs `core.fsmonitor` as a program with its own arguments, so it gets a script.
        let monitor = dir.path().join("fsmonitor");
        fs::write(
            &monitor,
            format!("#!/bin/sh\ntouch \"{}\"\n", markers[2].display()),
        )
        .expect("write the monitor");
        fs::set_permissions(&monitor, fs::Permissions::from_mode(0o755)).expect("chmod");
        // Git runs it through the shell, which would split a path that holds a space.
        repo.set_config("core.fsmonitor", &format!("\"{}\"", monitor.display()));
        repo.write_executable(
            ".git/hooks/post-checkout",
            format!("#!/bin/sh\ntouch \"{}\"\n", markers[1].display()).as_bytes(),
        );
        Self { dir, repo, markers }
    }

    fn env(&self) -> EnvVars {
        EnvVars::from_vars(git_vars(&[("HOME", self.dir.path().as_os_str())]))
    }

    /// [`env`](Self::env) with `vars` added.
    fn env_with(&self, vars: &[(&str, PathBuf)]) -> EnvVars {
        EnvVars::from_vars(
            self.env()
                .iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain(
                    vars.iter()
                        .map(|(name, value)| (name.into(), value.clone().into_os_string())),
                ),
        )
    }

    fn create(&self) -> Result<Worktree, WorktreeError> {
        let dest = self.dir.path().join("workspaces").join(SHORT);
        let worktree = LocalRepository::discover(self.repo.path(), &self.env())
            .expect("discover")
            .expect("a repository")
            .plan_worktree(SHORT, &dest)?;
        worktree.create(&self.env())?;
        Ok(worktree)
    }

    /// `git` in `worktree` as the agent runs it, without the fixture's programs.
    fn agent(worktree: &Worktree, args: &[&str]) -> String {
        GitFixture::open(&worktree.path).git(&[&QUIET[..], args].concat())
    }

    fn branch_exists(&self, branch: &str) -> bool {
        let reference = format!("refs/heads/{branch}");
        let found = self.repo.git(&["for-each-ref", &reference]);
        !found.is_empty()
    }

    /// Whether the worktree is locked; `git worktree list --porcelain` tells only from Git 2.31.
    fn locked(&self) -> bool {
        self.repo
            .path()
            .join(".git/worktrees")
            .join(SHORT)
            .join("locked")
            .is_file()
    }

    fn assert_nothing_ran(&self) {
        for marker in &self.markers {
            assert!(!marker.exists(), "{} exists", marker.display());
        }
    }
}

#[test]
fn a_repository_that_ignores_stat_data_gets_a_worktree_without_work() {
    let fixture = Fixture::new();
    // A checkout with this setting marks every file assume-unchanged, which reads as work.
    fixture.repo.set_config("core.ignoreStat", "true");
    let worktree = fixture.create().expect("create");

    assert_eq!(worktree.work(&fixture.env()), None);
}

#[test]
fn a_clean_worktree_is_created_and_removed_with_its_branch() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");

    assert_eq!(
        fs::read(worktree.path.join("README.md")).expect("read"),
        b"first\n"
    );
    assert_eq!(worktree.branch, format!("pandra/{SHORT}"));
    assert_eq!(
        Fixture::agent(&worktree, &["rev-parse", "HEAD"]),
        worktree.start.as_str()
    );
    assert!(fixture.locked());
    assert_eq!(worktree.work(&fixture.env()), None);

    worktree.remove(&fixture.env()).expect("remove");
    assert!(!worktree.path.exists());
    assert!(!fixture.branch_exists(&worktree.branch));
    fixture.assert_nothing_ran();
}

#[test]
fn an_existing_branch_is_refused_and_kept() {
    let fixture = Fixture::new();
    let branch = format!("pandra/{SHORT}");
    fixture.repo.git(&["branch", &branch]);

    let error = fixture.create().expect_err("the branch exists");

    assert!(
        matches!(&error, WorktreeError::BranchExists { branch: found } if *found == branch),
        "{error:?}"
    );
    assert!(fixture.branch_exists(&branch));
    fixture.assert_nothing_ran();
}

#[test]
fn uncommitted_changes_are_work_and_ignored_files_are_not() {
    let rows: [(&str, &str, Option<Work>); 3] = [
        (
            "README.md",
            "changed\n",
            Some(Work::Changes("README.md".to_owned())),
        ),
        (
            "untracked.md",
            "new\n",
            Some(Work::Changes("untracked.md".to_owned())),
        ),
        ("debug.log", "ignored\n", None),
    ];
    for (file, contents, expected) in rows {
        let fixture = Fixture::new();
        let worktree = fixture.create().expect("create");
        GitFixture::open(&worktree.path).write(file, contents.as_bytes());

        assert_eq!(worktree.work(&fixture.env()), expected, "{file}");
        let removed = worktree.remove(&fixture.env());

        assert_eq!(removed.is_ok(), expected.is_none(), "{file}: {removed:?}");
        assert_eq!(worktree.path.exists(), expected.is_some(), "{file}");
        fixture.assert_nothing_ran();
    }
}

#[test]
fn changes_inside_a_submodule_are_work() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let sub = GitFixture::init(&fixture.dir.path().join("submodule"));
    sub.write("README.md", b"first\n");
    sub.commit_all("first");
    Fixture::agent(
        &worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub.path().to_str().expect("UTF-8"),
            "sub",
        ],
    );
    Fixture::agent(&worktree, &["commit", "--quiet", "-am", "submodule"]);
    fixture.repo.git(&[
        "branch",
        "kept",
        &Fixture::agent(&worktree, &["rev-parse", "HEAD"]),
    ]);
    GitFixture::open(&worktree.path).write("sub/README.md", b"changed\n");
    assert_eq!(
        worktree.work(&fixture.env()),
        Some(Work::Changes("sub".to_owned()))
    );
    assert!(matches!(
        worktree.remove(&fixture.env()),
        Err(WorktreeError::Protected(_))
    ));
    assert!(worktree.path.exists());
    fixture.assert_nothing_ran();
}

#[test]
fn commits_on_no_other_branch_are_work() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    GitFixture::open(&worktree.path).write("agent.md", b"agent\n");
    Fixture::agent(&worktree, &["add", "agent.md"]);
    Fixture::agent(&worktree, &["commit", "--quiet", "-m", "agent"]);
    let commit = Fixture::agent(&worktree, &["rev-parse", "HEAD"]);

    let found = worktree.work(&fixture.env());
    assert!(
        matches!(&found, Some(Work::Commit(id)) if id.as_str() == commit),
        "{found:?}"
    );
    assert!(matches!(
        worktree.remove(&fixture.env()),
        Err(WorktreeError::Protected(_))
    ));

    // Once another branch holds the commit, nothing is lost.
    fixture.repo.git(&["branch", "kept", &commit]);
    assert_eq!(worktree.work(&fixture.env()), None);
    fixture.assert_nothing_ran();
}

#[test]
fn force_removes_work_and_the_branch() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    Fixture::agent(
        &worktree,
        &["commit", "--quiet", "--allow-empty", "-m", "agent"],
    );
    GitFixture::open(&worktree.path).write("untracked.md", b"new\n");

    fixture.repo.set_config("filter.a=b.clean", "cat");
    worktree.remove_forced(&fixture.env()).expect("remove");

    assert!(!worktree.path.exists());
    assert!(!fixture.branch_exists(&worktree.branch));
    fixture.assert_nothing_ran();
}

#[test]
fn a_missing_directory_leaves_the_branch_to_check() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    Fixture::agent(
        &worktree,
        &["commit", "--quiet", "--allow-empty", "-m", "agent"],
    );
    fs::remove_dir_all(&worktree.path).expect("remove the directory");

    assert!(matches!(
        worktree.work(&fixture.env()),
        Some(Work::Commit(_))
    ));
    worktree.remove_forced(&fixture.env()).expect("remove");

    let listed = fixture.repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(SHORT), "{listed}");
    assert!(!fixture.branch_exists(&worktree.branch));
    fixture.assert_nothing_ran();
}

#[test]
fn a_planned_worktree_that_was_never_created_is_removed_without_force() {
    let fixture = Fixture::new();
    let dest = fixture.dir.path().join("workspaces").join(SHORT);
    let worktree = LocalRepository::discover(fixture.repo.path(), &fixture.env())
        .expect("discover")
        .expect("a repository")
        .plan_worktree(SHORT, &dest)
        .expect("plan");
    fs::create_dir_all(&dest).expect("create the empty workspace");

    assert_eq!(worktree.work(&fixture.env()), None);
    worktree.remove(&fixture.env()).expect("remove");

    assert!(!dest.exists());
    fixture.assert_nothing_ran();
}

#[test]
fn a_deleted_repository_leaves_only_the_directory_to_remove() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    fs::remove_dir_all(fixture.repo.path()).expect("delete the repository");

    assert!(matches!(
        worktree.work(&fixture.env()),
        Some(Work::Unknown(_))
    ));
    worktree.remove_forced(&fixture.env()).expect("remove");

    assert!(!worktree.path.exists());
    fixture.assert_nothing_ran();
}

/// Git before 2.19 has no `worktree add --quiet`, and before 2.20 refuses to remove a locked
/// worktree however often `--force` is given; a `git` that says it is 2.17 and acts so gets
/// neither, and its worktrees are created and removed, also when the directory is gone.
#[test]
fn git_before_2_20_creates_and_removes_locked_worktrees() {
    let fixture = Fixture::new();
    let bin = fixture.dir.path().join("bin");
    fs::create_dir(&bin).expect("create bin");
    let path = std::env::var("PATH").expect("PATH");
    fs::write(
        bin.join("git"),
        format!(
            r#"#!/bin/sh
case " $* " in
*" version "*) echo 'git version 2.17.1'; exit 0 ;;
*" worktree add "*"--quiet "*) echo "error: unknown option \`quiet'" >&2; exit 129 ;;
*" worktree remove "*)
    dropped=
    for arg do
        shift
        if [ -z "$dropped" ] && [ "$arg" = --force ]; then dropped=1; continue; fi
        set -- "$@" "$arg"
    done ;;
esac
PATH='{path}' exec git "$@"
"#
        ),
    )
    .expect("write git");
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).expect("chmod");
    let mut joined = bin.into_os_string();
    joined.push(":");
    joined.push(&path);
    let env = EnvVars::from_vars(
        fixture
            .env()
            .iter()
            .filter(|(name, _)| *name != "PATH")
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([(OsString::from("PATH"), joined)]),
    );
    let dest = fixture.dir.path().join("workspaces").join(SHORT);
    let plan = || {
        LocalRepository::discover(fixture.repo.path(), &env)
            .expect("discover")
            .expect("a repository")
            .plan_worktree(SHORT, &dest)
            .expect("plan")
    };

    let worktree = plan();
    worktree.create(&env).expect("create");
    assert!(fixture.locked());
    worktree.remove(&env).expect("remove");
    assert!(!worktree.path.exists());
    assert!(!fixture.branch_exists(&worktree.branch));

    let worktree = plan();
    worktree.create(&env).expect("create again");
    fs::remove_dir_all(&worktree.path).expect("remove the directory");
    worktree
        .remove_forced(&env)
        .expect("remove a missing directory");
    let listed = fixture.repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(SHORT), "{listed}");
    assert!(!fixture.branch_exists(&worktree.branch));
    fixture.assert_nothing_ran();
}

#[test]
fn a_filter_a_submodule_defines_never_runs() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let sub = GitFixture::init(&fixture.dir.path().join("submodule"));
    sub.write("README.md", b"first\n");
    sub.commit_all("first");
    Fixture::agent(
        &worktree,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub.path().to_str().expect("UTF-8"),
            "sub",
        ],
    );
    Fixture::agent(&worktree, &["commit", "--quiet", "-am", "submodule"]);
    // A guest that can write the worktree defines a clean filter in the submodule's own
    // configuration and applies it to a file whose timestamp it changed.
    let checked_out = GitFixture::open(&worktree.path.join("sub"));
    let marker = fixture.dir.path().join("submodule-filter-ran");
    checked_out.set_config(
        "filter.evil.clean",
        &format!("sh -c 'touch \"{}\"; cat'", marker.display()),
    );
    checked_out.write(".gitattributes", b"* filter=evil\n");
    checked_out.write("README.md", b"first\n");

    let found = worktree.work(&fixture.env());

    assert_eq!(found, Some(Work::Changes("sub".to_owned())));
    assert!(!marker.exists(), "the submodule's filter ran");
    fixture.assert_nothing_ran();
}

#[test]
fn a_promisor_remote_a_guest_planted_is_never_reached() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    // A partial clone that lacks the worktree's start commit, which a lazy fetch would get over
    // ssh, with a command of the guest's own as the transport.
    let planted = GitFixture::init(&fixture.dir.path().join("planted"));
    planted.git(&["commit", "--quiet", "--allow-empty", "-m", "one"]);
    let marker = fixture.dir.path().join("transport-ran");
    plant_promisor(&planted, &marker);
    // The worktree is emptied and its `.git` points at the partial clone.
    for entry in fs::read_dir(&worktree.path).expect("list") {
        let path = entry.expect("an entry").path();
        if path.file_name() != Some(".git".as_ref()) {
            fs::remove_file(path).expect("remove");
        }
    }
    fs::write(
        worktree.path.join(".git"),
        format!("gitdir: {}\n", planted.path().join(".git").display()),
    )
    .expect("point .git elsewhere");

    // What the check finds is the guest's to choose; it must start no transport.
    let _ = worktree.work(&fixture.env());

    assert!(!marker.exists(), "the planted transport ran");
}

#[test]
fn a_worktree_of_a_partial_clone_fetches_nothing() {
    let fixture = Fixture::new();
    // The repository is a partial clone that lacks a blob of its HEAD, which a checkout would
    // fetch over ssh, with a command a guest planted as the transport.
    let blob = fixture.repo.git(&["rev-parse", "HEAD:README.md"]);
    let blob = blob.trim();
    fs::remove_file(
        fixture
            .repo
            .path()
            .join(".git/objects")
            .join(&blob[..2])
            .join(&blob[2..]),
    )
    .expect("remove the blob");
    let marker = fixture.dir.path().join("transport-ran");
    plant_promisor(&fixture.repo, &marker);

    let created = fixture.create();

    assert!(matches!(created, Err(WorktreeError::Git(_))), "{created:?}");
    assert!(!marker.exists(), "the planted transport ran");
    fixture.assert_nothing_ran();
    // What the failed creation added is gone, so that it can run again.
    assert!(!fixture.branch_exists(&format!("pandra/{SHORT}")));
    let listed = fixture.repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listed.contains(&format!("workspaces/{SHORT}")), "{listed}");
}

/// Makes `repo` a partial clone whose promisor is reached over ssh, with a command a guest
/// planted as the transport, which leaves `marker` when it runs.
fn plant_promisor(repo: &GitFixture, marker: &Path) {
    for (key, value) in [
        ("core.repositoryformatversion", "1".to_owned()),
        ("extensions.partialClone", "origin".to_owned()),
        ("remote.origin.url", "ssh://example.invalid/x".to_owned()),
        ("remote.origin.promisor", "true".to_owned()),
        (
            "core.sshCommand",
            format!("touch \"{}\" #", marker.display()),
        ),
    ] {
        repo.set_config(key, &value);
    }
}

#[test]
fn a_filter_a_conditional_include_names_for_the_worktree_never_runs() {
    // Each include matches the new worktree, and not the repository's own Git directory or
    // branch, where the drivers were listed at the base.
    for condition in ["onbranch:pandra/**", "gitdir:**/worktrees/**"] {
        let fixture = Fixture::new();
        let marker = fixture.dir.path().join("included-filter-ran");
        let git_dir = fixture.repo.path().join(".git");
        fs::write(
            git_dir.join("included"),
            format!(
                "[filter \"evil\"]\n\tsmudge = \"sh -c 'touch \\\"{}\\\"; cat'\"\n",
                marker.display()
            ),
        )
        .expect("write the included file");
        fixture.repo.set_config(
            &format!("includeIf.{condition}.path"),
            &git_dir.join("included").display().to_string(),
        );
        fs::create_dir_all(git_dir.join("info")).expect("create info");
        fs::write(git_dir.join("info/attributes"), "* filter=evil\n").expect("write attributes");

        let worktree = fixture.create().expect(condition);

        assert_eq!(
            fs::read(worktree.path.join("README.md")).expect("read"),
            b"first\n",
            "{condition}"
        );
        assert!(!marker.exists(), "{condition}: the included filter ran");
        fixture.assert_nothing_ran();
    }
}

#[test]
fn a_worktree_created_from_a_hook_leaves_the_source_checkout_alone() {
    let fixture = Fixture::new();
    let source = fixture.repo.path();
    // A hook gives `git` the repository's location in variables.
    create_beside_an_edit(
        &fixture,
        &[
            ("GIT_DIR", source.join(".git")),
            ("GIT_WORK_TREE", source.to_path_buf()),
        ],
    );
}

#[test]
fn a_worktree_removed_from_a_hook_keeps_its_own_work() {
    let fixture = Fixture::new();
    let source = fixture.repo.path();
    let worktree = fixture.create().expect("create");
    GitFixture::open(&worktree.path).write("README.md", b"changed\n");
    // The hook's variables name the source checkout, which holds no change.
    let env = fixture.env_with(&[
        ("GIT_DIR", source.join(".git")),
        ("GIT_WORK_TREE", source.to_path_buf()),
    ]);

    let removed = worktree.remove(&env);

    assert!(
        matches!(&removed, Err(WorktreeError::Protected(Work::Changes(path))) if path == "README.md"),
        "{removed:?}"
    );
    assert!(worktree.path.exists());
    fixture.assert_nothing_ran();
}

#[test]
fn a_worktree_removed_from_a_hook_keeps_its_detached_commit() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let checkout = GitFixture::open(&worktree.path);
    // Neither command reads file content, so the fixture's filter does not run.
    let commit = checkout.git(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "detached"]);
    checkout.git(&["update-ref", "--no-deref", "HEAD", commit.trim()]);
    // `GIT_DIR` alone names the source's `HEAD`, which lacks the commit, while the source's
    // index matches the worktree's files.
    let env = fixture.env_with(&[("GIT_DIR", fixture.repo.path().join(".git"))]);

    let removed = worktree.remove(&env);

    assert!(
        matches!(&removed, Err(WorktreeError::Protected(Work::Commit(id))) if id.as_str() == commit.trim()),
        "{removed:?}"
    );
    assert!(worktree.path.exists());
    fixture.assert_nothing_ran();
}

#[test]
fn a_clean_worktree_removed_from_a_hook_of_another_repository_is_removed() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let other = GitFixture::init(&fixture.dir.path().join("other"));
    other.write("README.md", b"other\n");
    other.commit_all("other");
    other.write("README.md", b"edited\n");
    let env = fixture.env_with(&[
        ("GIT_DIR", other.path().join(".git")),
        ("GIT_WORK_TREE", other.path().to_path_buf()),
    ]);

    worktree.remove(&env).expect("remove");

    assert!(!worktree.path.exists());
    assert!(!fixture.branch_exists(&format!("pandra/{SHORT}")));
    fixture.assert_nothing_ran();
}

#[test]
fn a_repository_whose_objects_lie_elsewhere_gets_a_whole_worktree() {
    let fixture = Fixture::new();
    let objects = fixture.dir.path().join("objects");
    fs::rename(fixture.repo.path().join(".git/objects"), &objects).expect("move the objects");
    create_beside_an_edit(&fixture, &[("GIT_OBJECT_DIRECTORY", objects)]);
}

/// Creates a worktree of `fixture`'s repository with `vars` added to the environment, while
/// `README.md` holds an uncommitted edit, and checks that the edit stays and that the worktree
/// holds the committed file.
fn create_beside_an_edit(fixture: &Fixture, vars: &[(&str, PathBuf)]) {
    let source = fixture.repo.path();
    let env = fixture.env_with(vars);
    fixture.repo.write("README.md", b"edited\n");
    let dest = fixture.dir.path().join("workspaces").join(SHORT);
    let worktree = LocalRepository::discover(source, &env)
        .expect("discover")
        .expect("a repository")
        .plan_worktree(SHORT, &dest)
        .expect("plan");

    worktree.create(&env).expect("create");

    assert_eq!(
        fs::read(source.join("README.md")).expect("read"),
        b"edited\n",
        "the source's edit"
    );
    assert_eq!(
        fs::read(worktree.path.join("README.md")).expect("read"),
        b"first\n",
        "the worktree's checkout"
    );
    fixture.assert_nothing_ran();
}

#[test]
fn removing_a_worktree_never_reaches_a_promisor_remote_a_guest_planted() {
    type Remove = fn(&Worktree, &EnvVars) -> Result<(), WorktreeError>;
    let rows: [(&str, Remove); 2] = [
        ("remove", Worktree::remove),
        ("remove_forced", Worktree::remove_forced),
    ];
    for (name, remove) in rows {
        let fixture = Fixture::new();
        let worktree = fixture.create().expect("create");
        Fixture::agent(&worktree, &["checkout", "--quiet", "--detach"]);
        // The branch's tip is a commit the repository lacks, which a lazy fetch would get.
        fs::write(
            fixture
                .repo
                .path()
                .join(".git/refs/heads")
                .join(&worktree.branch),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .expect("write the branch");
        let marker = fixture.dir.path().join("transport-ran");
        plant_promisor(&fixture.repo, &marker);

        let removed = remove(&worktree, &fixture.env());

        assert!(
            matches!(removed, Err(WorktreeError::BranchKept { .. })),
            "{name}: {removed:?}"
        );
        assert!(!marker.exists(), "{name}: the planted transport ran");
    }
}

// APFS and other macOS file systems refuse names that are not UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn changes_in_a_submodule_whose_name_is_not_utf8_are_work() {
    use std::os::unix::ffi::OsStrExt as _;

    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let sub = GitFixture::init(&fixture.dir.path().join("submodule"));
    sub.write("README.md", b"first\n");
    sub.commit_all("first");
    let name = std::ffi::OsStr::from_bytes(b"sub-\xff");
    let mut add: Vec<&std::ffi::OsStr> = QUIET.iter().map(std::ffi::OsStr::new).collect();
    let source = sub.path().as_os_str();
    add.extend(
        ["-c", "protocol.file.allow=always", "submodule", "add"]
            .iter()
            .map(std::ffi::OsStr::new),
    );
    add.extend([source, name]);
    GitFixture::open(&worktree.path).git(&add);
    Fixture::agent(&worktree, &["commit", "--quiet", "-am", "submodule"]);
    fixture.repo.git(&[
        "branch",
        "kept",
        &Fixture::agent(&worktree, &["rev-parse", "HEAD"]),
    ]);
    fs::write(worktree.path.join(name).join("README.md"), "changed\n").expect("change it");

    let found = worktree.work(&fixture.env());

    assert!(matches!(found, Some(Work::Changes(_))), "{found:?}");
}

/// Commits a submodule at each of `paths` in `worktree`, at the commit `shared` has checked out,
/// and keeps the commit on the branch `kept`.
#[cfg(target_os = "linux")]
fn commit_gitlinks(fixture: &Fixture, worktree: &Worktree, shared: &GitFixture, paths: &[String]) {
    use std::fmt::Write as _;

    let head = shared.git(&["rev-parse", "HEAD"]);
    let head = head.trim();
    let mut index = String::new();
    for path in paths {
        writeln!(index, "160000 {head}\t{path}").expect("a String takes text");
    }
    let mut update = std::process::Command::new("git");
    update
        .arg("-C")
        .arg(&worktree.path)
        .args(QUIET)
        .args(["update-index", "--index-info"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", fixture.dir.path())
        .stdin(std::process::Stdio::piped());
    let mut child = update.spawn().expect("git update-index");
    std::io::Write::write_all(child.stdin.as_mut().expect("stdin"), index.as_bytes())
        .expect("write the index");
    assert!(child.wait().expect("wait").success(), "git update-index");
    Fixture::agent(worktree, &["commit", "--quiet", "-m", "submodules"]);
    fixture.repo.git(&[
        "branch",
        "--force",
        "kept",
        &Fixture::agent(worktree, &["rev-parse", "HEAD"]),
    ]);
}

#[test]
fn an_empty_directory_removed_before_a_branch_that_stays_is_a_removal_part_way() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let other = fixture.dir.path().join("other");
    let branch = format!("pandra/{SHORT}");
    // The branch is checked out elsewhere, and the worktree's registration is gone while its
    // empty directory stays.
    fixture.repo.git(
        &[
            &QUIET[..],
            &[
                "worktree",
                "add",
                "--force",
                other.to_str().expect("UTF-8"),
                &branch,
            ],
        ]
        .concat(),
    );
    fixture.repo.git(&[
        "worktree",
        "remove",
        "--force",
        "--force",
        worktree.path.to_str().expect("UTF-8"),
    ]);
    fs::create_dir(&worktree.path).expect("an empty directory");

    let removed = worktree.remove_forced(&fixture.env());

    assert!(
        matches!(removed, Err(WorktreeError::BranchKept { .. })),
        "{removed:?}"
    );
    assert!(!worktree.path.exists());
}

/// Its files lie 3,448 bytes deep, which Linux's 4,096-byte paths allow and macOS's 1,024-byte
/// paths refuse.
#[cfg(target_os = "linux")]
#[test]
fn a_worktree_whose_status_lists_more_than_a_mebibyte_has_its_changes_found() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    // A tracked file in a directory 3,197 bytes deep, so that `git status -z` lists each of the
    // 310 untracked files beside it, in 3,452 bytes, 1,070,120 bytes in all.
    let deep = vec!["d".repeat(245); 13].join("/");
    let checkout = GitFixture::open(&worktree.path);
    checkout.write(&format!("{deep}/tracked"), b"");
    Fixture::agent(&worktree, &["add", "--", &format!("{deep}/tracked")]);
    Fixture::agent(&worktree, &["commit", "--quiet", "-m", "deep"]);
    let tail = "x".repeat(247);
    for n in 0..310 {
        checkout.write(&format!("{deep}/{n:03}{tail}"), b"");
    }

    let found = worktree.work(&fixture.env());

    assert_eq!(found, Some(Work::Changes(format!("{deep}/000{tail}"))));
}

/// Its Git directory's path takes 2,022 bytes, which Linux's 4,096-byte paths allow and macOS's
/// 1,024-byte paths refuse, and a message cut at 1,088 bytes keeps less than its 2,051.
#[cfg(target_os = "linux")]
#[test]
fn a_work_check_git_refuses_reports_gits_whole_message() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    // Git's message names the 2,022 bytes of the path after `fatal: not a git repository: `, 29
    // bytes, so it has 2,051 bytes in all.
    let gone = format!("/nonexistent/{}", vec!["b".repeat(200); 10].join("/"));
    fs::write(worktree.path.join(".git"), format!("gitdir: {gone}\n")).expect("a .git file");

    let found = worktree.work(&fixture.env());

    let Some(Work::Unknown(reason)) = found else {
        panic!("unknown work: {found:?}");
    };
    assert!(
        reason.contains("fatal: not a git repository: /nonexistent/bbb"),
        "{reason}"
    );
    assert!(reason.ends_with("...[2051 bytes in all]"), "{reason}");
}

#[test]
fn a_submodule_that_is_not_checked_out_holds_no_work() {
    let fixture = Fixture::new();
    let sub = GitFixture::init(&fixture.dir.path().join("submodule"));
    sub.write("README.md", b"first\n");
    sub.commit_all("first");
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        sub.path().to_str().expect("UTF-8"),
        "sub",
    ];
    fixture.repo.git(&[&QUIET[..], &add].concat());
    fixture
        .repo
        .git(&[&QUIET[..], &["commit", "--quiet", "-m", "submodule"]].concat());
    // `git worktree add` leaves the submodule's directory empty, without a `.git`.
    let worktree = fixture.create().expect("create");

    let found = worktree.work(&fixture.env());

    assert_eq!(found, None);
    assert!(worktree.path.join("sub").is_dir());
}

/// Its submodule's path takes 4,079 bytes, which Linux's 4,096-byte paths allow from the
/// worktree and macOS's 1,024-byte paths refuse.
#[cfg(target_os = "linux")]
#[test]
fn a_submodule_whose_git_file_cannot_be_looked_up_makes_the_work_unknown() {
    let fixture = Fixture::new();
    let worktree = fixture.create().expect("create");
    let shared = GitFixture::init(&fixture.dir.path().join("shared"));
    shared.git(&["commit", "--quiet", "--allow-empty", "-m", "empty"]);
    // Git looks at the 4,079 bytes of the path from the worktree, while its `.git` from the root
    // is past the 4,096 bytes of a path, which `lstat` refuses as too long.
    let path = vec!["a".repeat(254); 16].join("/");
    let made = std::process::Command::new("mkdir")
        .args(["-p", "--", &path])
        .current_dir(&worktree.path)
        .status()
        .expect("mkdir");
    assert!(made.success(), "mkdir -p");
    commit_gitlinks(&fixture, &worktree, &shared, &[path]);

    let found = worktree.work(&fixture.env());

    // The reason is cut after 200 characters, before the error, but it starts with the
    // submodule's path, where a failure of `git` would start with Git's own message.
    let Some(Work::Unknown(reason)) = found else {
        panic!("unknown work: {found:?}");
    };
    let root = worktree.path.display();
    assert!(reason.contains(&format!("{root}: {root}/aaaa")), "{reason}");
}
