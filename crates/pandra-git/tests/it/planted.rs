//! A project's repository whose configuration or index a microVM guest planted: reading it starts
//! no transport and runs no filter driver of a submodule's own, since each submodule is read by a
//! `git` of its own, and a change the index hides still counts.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use pandra_fs::EnvVars;
use pandra_git::{GitError, LocalRepository, PathState, tracking_work_tree};
use pandra_test_support::{GitFixture, TempDir, git_env, git_vars};

/// The environment of a test whose planted command creates `marker`, which it names in the
/// variable `MARKER`, so that no path is spelled inside a shell command.
fn marker_env(root: &Path, marker: &Path) -> EnvVars {
    EnvVars::from_vars(git_vars(&[
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ("MARKER", marker.as_os_str()),
    ]))
}

/// Makes `repo` a partial clone whose promisor remote is reached over ssh with a command a guest
/// planted, which creates the file `MARKER` names.
fn planted_promisor(repo: &GitFixture) {
    for (key, value) in [
        ("core.repositoryformatversion", "1".to_owned()),
        ("extensions.partialClone", "origin".to_owned()),
        ("remote.origin.url", "ssh://example.invalid/x".to_owned()),
        ("remote.origin.promisor", "true".to_owned()),
        ("core.sshCommand", "touch \"$MARKER\" #".to_owned()),
    ] {
        repo.set_config(key, &value);
    }
}

/// Removes the loose object `name` of `repo`, as a partial clone lacks it.
fn remove_object(repo: &GitFixture, name: &str) {
    let id = repo.git(&["rev-parse", name]);
    let id = id.trim();
    fs::remove_file(
        repo.path()
            .join(".git/objects")
            .join(&id[..2])
            .join(&id[2..]),
    )
    .expect("remove the object");
}

#[test]
fn a_status_never_reaches_a_promisor_remote_a_guest_planted() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    let lines: String = (1..=50)
        .map(|n| format!("{n}\n"))
        .collect::<Vec<_>>()
        .concat();
    repo.write("a.txt", lines.as_bytes());
    repo.commit_all("first");
    // An inexact rename, whose similarity Git reads from both blobs.
    repo.git(&["mv", "a.txt", "b.txt"]);
    repo.write("b.txt", format!("{lines}51\n").as_bytes());
    repo.stage("b.txt");
    remove_object(&repo, "HEAD:a.txt");
    let marker = root.join("transport-ran");
    planted_promisor(&repo);

    let status = LocalRepository::discover(repo.path(), &marker_env(&root, &marker))
        .expect("discover")
        .expect("a repository")
        .status();

    assert!(
        matches!(status, Err(GitError::Repository { .. })),
        "{status:?}"
    );
    assert!(!marker.exists(), "the planted transport ran");
}

#[test]
fn head_commit_never_reaches_a_promisor_remote_a_guest_planted() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a.txt", b"a\n");
    repo.commit_all("first");
    remove_object(&repo, "HEAD");
    let marker = root.join("transport-ran");
    planted_promisor(&repo);

    let head = LocalRepository::discover(repo.path(), &marker_env(&root, &marker))
        .expect("discover")
        .expect("a repository")
        .head_commit();

    // `rev-parse -q --verify` exits with 1 for the missing commit, which reads as no answer.
    assert!(matches!(head, Ok(None)), "{head:?}");
    assert!(!marker.exists(), "the planted transport ran");
}

#[test]
fn tracking_never_reaches_a_promisor_remote_a_guest_planted() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("d/f", b"f\n");
    repo.commit_all("first");
    remove_object(&repo, "HEAD^{tree}");
    let marker = root.join("transport-ran");
    planted_promisor(&repo);

    let tracking = tracking_work_tree(&repo.path().join("d"), &marker_env(&root, &marker));

    assert_eq!(tracking, None);
    assert!(!marker.exists(), "the planted transport ran");
}

/// Adds the repository `source` to `repo` as the submodule `path`, and commits it.
fn add_submodule(repo: &GitFixture, source: &GitFixture, path: &str) {
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "--quiet",
        source.path().to_str().expect("UTF-8"),
        path,
    ]);
    repo.git(&["commit", "--quiet", "-m", path]);
}

#[test]
fn status_runs_no_filter_a_submodule_defines() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("f.txt", b"first\n");
    source.commit_all("first");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("README.md", b"readme\n");
    repo.commit_all("first");
    repo.set_config("remote.origin.url", "https://example.com/repo.git");
    add_submodule(&repo, &source, "lib");
    // A guest defines a clean filter in the submodule's own configuration and applies it to a
    // file whose timestamp it changed: Git skips the filter when the size changed.
    let marker = root.join("submodule-filter-ran");
    repo.git(&[
        "config",
        "--file",
        ".git/modules/lib/config",
        "filter.evil.clean",
        "sh -c 'touch \"$MARKER\"; cat'",
    ]);
    repo.write("lib/.gitattributes", b"* filter=evil\n");
    repo.write("lib/f.txt", b"first\n");

    let status = LocalRepository::discover(repo.path(), &marker_env(&root, &marker))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[repo.path().join("lib/f.txt"), repo.path().join("README.md")]),
        [PathState::Modified, PathState::Clean]
    );
    assert!(!marker.exists(), "the submodule's filter ran");
}

#[test]
fn a_submodules_state_is_read_by_its_own_git() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("f.txt", b"first\n");
    source.commit_all("first");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("README.md", b"readme\n");
    repo.commit_all("first");
    add_submodule(&repo, &source, "a-dirty");
    add_submodule(&repo, &source, "b-clean");
    repo.write("a-dirty/new.txt", b"untracked\n");

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    for (case, path, state) in [
        ("a-dirty", "a-dirty/f.txt", PathState::Modified),
        ("b-clean", "b-clean/f.txt", PathState::Clean),
    ] {
        assert_eq!(
            status.path_states(&[repo.path().join(path)]),
            [state],
            "{case}"
        );
    }
}

#[test]
fn a_submodule_is_read_without_the_parents_location_variables() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("f.txt", b"first\n");
    source.commit_all("first");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("README.md", b"readme\n");
    repo.commit_all("first");
    add_submodule(&repo, &source, "lib");
    // The work tree named outright, as a hook's environment can name it.
    let env = EnvVars::from_vars(git_vars(&[
        ("HOME", root.as_os_str()),
        ("GIT_CEILING_DIRECTORIES", root.as_os_str()),
        ("GIT_WORK_TREE", repo.path().as_os_str()),
    ]));

    let status = LocalRepository::discover(repo.path(), &env)
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[repo.path().join("lib/f.txt")]),
        [PathState::Clean]
    );
}

#[test]
fn a_change_the_index_hides_still_counts() {
    for (case, bit, checkout, file, want) in [
        (
            "assume-unchanged",
            "--assume-unchanged",
            "",
            "README.md",
            PathState::AssumeUnchanged,
        ),
        (
            "skip-worktree",
            "--skip-worktree",
            "",
            "README.md",
            PathState::SkipWorktree,
        ),
        (
            "assume-unchanged in a submodule",
            "--assume-unchanged",
            "lib",
            "f.txt",
            PathState::Modified,
        ),
        (
            "skip-worktree in a submodule",
            "--skip-worktree",
            "lib",
            "f.txt",
            PathState::Modified,
        ),
    ] {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let source = GitFixture::init(&root.join("source"));
        source.write("f.txt", b"first\n");
        source.commit_all("first");
        let repo = GitFixture::init(&root.join("repo"));
        repo.write("README.md", b"readme\n");
        repo.commit_all("first");
        add_submodule(&repo, &source, "lib");
        // A guest marks the file in the index, so that `git status` passes over it, and then
        // changes it.
        let checkout = GitFixture::open(&repo.path().join(checkout));
        checkout.git(&["update-index", bit, file]);
        checkout.write(file, b"the guest's\n");

        let status = LocalRepository::discover(repo.path(), &git_env(&root))
            .expect("discover")
            .expect("a repository")
            .status()
            .expect(case);

        assert_eq!(
            status.path_states(&[checkout.path().join(file)]),
            [want],
            "{case}"
        );
    }
}

/// A change that `git status` lists, such as a staged one, is named as a change also when the
/// index marks the file, since clearing the mark alone leaves it.
#[test]
fn a_staged_change_under_a_mark_reads_as_modified() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a.md", b"first\n");
    repo.commit_all("first");
    repo.write("a.md", b"staged\n");
    repo.git(&["add", "a.md"]);
    repo.git(&["update-index", "--assume-unchanged", "a.md"]);

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[repo.path().join("a.md")]),
        [PathState::Modified]
    );
}

/// A mark on the submodule's own entry in the work tree's index is not a mark of a file inside
/// it, which a `git update-index` of that file would not clear.
#[test]
fn a_mark_on_a_submodule_reads_as_a_change_of_its_files() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("f.txt", b"first\n");
    source.commit_all("first");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("README.md", b"readme\n");
    repo.commit_all("first");
    add_submodule(&repo, &source, "lib");
    repo.git(&["update-index", "--assume-unchanged", "lib"]);

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[repo.path().join("lib/f.txt")]),
        [PathState::Modified]
    );
}

#[test]
fn a_file_a_sparse_checkout_leaves_out_hides_no_change() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("f.txt", b"first\n");
    source.write("g.txt", b"left out\n");
    source.commit_all("first");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("README.md", b"readme\n");
    repo.commit_all("first");
    add_submodule(&repo, &source, "lib");
    // As a sparse checkout of the submodule leaves `g.txt` out.
    let lib = GitFixture::open(&repo.path().join("lib"));
    lib.git(&["update-index", "--skip-worktree", "g.txt"]);
    fs::remove_file(lib.path().join("g.txt")).expect("remove g.txt");

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(
        status.path_states(&[lib.path().join("f.txt")]),
        [PathState::Clean]
    );
}

#[test]
fn a_change_a_minimal_stat_check_hides_still_counts() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let repo = GitFixture::init(&root.join("repo"));
    repo.write("a.md", b"skill text AAAA\n");
    // An hour old, so that the index, written later, does not read the file as racily clean and
    // compare its content anyway.
    let path = repo.path().join("a.md");
    let old = SystemTime::now() - Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(old))
        .expect("age a.md");
    repo.commit_all("first");
    // A guest has Git compare only the size and the modification time, then replaces the file
    // with one of the same size and puts the time back. The inode differs, which Git's default
    // check reads; Git compares the change time only in whole seconds, which a fast test cannot
    // pass.
    repo.set_config("core.checkStat", "minimal");
    let replacement = repo.path().join("a.md.new");
    fs::write(&replacement, b"skill text BBBB\n").expect("write the replacement");
    fs::File::options()
        .write(true)
        .open(&replacement)
        .and_then(|file| file.set_modified(old))
        .expect("put the time back");
    fs::rename(&replacement, &path).expect("replace a.md");

    let status = LocalRepository::discover(repo.path(), &git_env(&root))
        .expect("discover")
        .expect("a repository")
        .status()
        .expect("status");

    assert_eq!(status.path_states(&[path]), [PathState::Modified]);
}

#[test]
fn a_file_the_index_holds_in_another_case_reads_untracked() {
    for (case, skip) in [("renamed", false), ("renamed, skip-worktree", true)] {
        let dir = TempDir::new();
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let repo = GitFixture::init(&root.join("repo"));
        repo.write("REF.MD", b"reference\n");
        repo.commit_all("first");
        // A guest has Git compare names in any case, and renames the file by case only.
        repo.set_config("core.ignoreCase", "true");
        if skip {
            repo.git(&["update-index", "--skip-worktree", "REF.MD"]);
        }
        fs::remove_file(repo.path().join("REF.MD")).expect("remove REF.MD");
        repo.write("ref.md", b"the guest's reference\n");

        let status = LocalRepository::discover(repo.path(), &git_env(&root))
            .expect("discover")
            .expect("a repository")
            .status()
            .expect(case);

        assert_eq!(
            status.path_states(&[repo.path().join("ref.md")]),
            [PathState::Untracked],
            "{case}"
        );
    }
}
