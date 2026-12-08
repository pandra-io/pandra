//! Reading a commit of a local repository without checking it out: one folder, one path, or one
//! file, as the commit holds them, never fetched.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use pandra_git::{CommitError, CommitId, FetchedCommit, LocalRepository};
use pandra_package::{ListedEntry, ListedKind};
use pandra_test_support::{GitFixture, TempDir, git_command, git_env};

/// A repository whose commit holds `.agents/rules/x.md`, `.agents/rules/nested/c.md`, the link
/// `.agents/link` to `rules/x.md`, the Git LFS pointer `lfs.md`, and `gone.md`, which the working
/// tree has since lost, beside
/// `new.md`, which only the working tree has; and the commit read through the repository.
fn committed(root: &Path) -> (GitFixture, FetchedCommit) {
    let repo = GitFixture::init(&root.join("repo"));
    repo.write(".agents/rules/x.md", b"rule x\n");
    repo.write(".agents/rules/nested/c.md", b"rule c\n");
    repo.write("gone.md", b"committed bytes\n");
    repo.write("lfs.md", b"version https://git-lfs.github.com/spec/v1\n");
    symlink("rules/x.md", repo.path().join(".agents/link")).expect("link");
    let head = repo.commit_all("first");
    fs::remove_file(repo.path().join("gone.md")).expect("remove");
    repo.write("new.md", b"uncommitted\n");
    let repository = LocalRepository::discover(repo.path(), &git_env(root))
        .expect("discover")
        .expect("a repository");
    let commit = repository.commit(&CommitId::try_new(&head).expect("commit id"));
    (repo, commit)
}

#[test]
fn children_lists_one_level_of_a_committed_folder() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let (_repo, commit) = committed(&root);

    let mut left = 1024;
    let listing = commit
        .children(".agents/rules", &mut left)
        .expect("children");
    let bytes = 1024 - left;

    assert_eq!(
        listing.entries,
        [
            ListedEntry {
                path: "nested".to_owned(),
                kind: ListedKind::Dir
            },
            ListedEntry {
                path: "x.md".to_owned(),
                kind: ListedKind::File
            },
        ]
    );
    assert!(bytes > 0, "the listing's bytes are charged");
    assert!(matches!(
        commit.children("gone.md", &mut 1024),
        Err(CommitError::PathNotFound { .. })
    ));
    assert!(matches!(
        commit.children(".agents/rules", &mut (bytes - 1)),
        Err(CommitError::TooLarge)
    ));
}

#[test]
fn read_file_reads_the_commit_not_the_working_tree() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let (_repo, commit) = committed(&root);

    let blob = commit
        .read_file("gone.md", 1024, &mut 4096)
        .expect("committed");
    assert_eq!(blob, b"committed bytes\n");
    assert!(matches!(
        commit.read_file("new.md", 1024, &mut 4096),
        Err(CommitError::PathNotFound { .. })
    ));
    assert!(matches!(
        commit.read_file(".agents/rules", 1024, &mut 4096),
        Err(CommitError::PathNotFound { .. })
    ));
    // "committed bytes\n" is 16 bytes.
    assert!(matches!(
        commit.read_file("gone.md", 15, &mut 4096),
        Err(CommitError::TooLarge)
    ));
    let target = commit
        .read_file(".agents/link", 1024, &mut 4096)
        .expect("link");
    assert_eq!(target, b"rules/x.md");
}

#[test]
fn entry_tells_the_kind_of_one_committed_path() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let (_repo, commit) = committed(&root);

    for (path, kind) in [
        (".agents/rules", Some(ListedKind::Dir)),
        (".agents/rules/x.md", Some(ListedKind::File)),
        (".agents/link", Some(ListedKind::Link)),
        ("new.md", None),
        // A pathspec's magic is not read, which `ls-tree` would refuse: no file has this name.
        (":(exclude).agents", None),
    ] {
        assert_eq!(commit.entry(path, &mut 4096).expect(path), kind, "{path}");
    }
}

#[test]
fn lookups_take_what_git_wrote_from_one_budget() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let (_repo, commit) = committed(&root);
    let mut left = 250;

    // One `ls-tree -z -l` record: the mode (6), the type (4), a SHA-1 (40), the size padded to 7,
    // and the path (7), with a space, a space, a space, a tab, and a NUL between and after them.
    commit.entry("gone.md", &mut left).expect("entry");
    assert_eq!(left, 181, "the lookup's record");
    // The record, the 16 bytes of "committed bytes\n", and their framing: the SHA-1, " blob ",
    // the size (2), and two newlines.
    commit.read_file("gone.md", 1024, &mut left).expect("file");
    assert_eq!(left, 46, "the lookup and the blob");
    // A lookup that passes what is left takes all of it.
    let over = commit.entry("gone.md", &mut left);
    assert!(matches!(over, Err(CommitError::TooLarge)), "{over:?}");
    assert_eq!(left, 0, "a lookup past the budget");

    // A folder's lookup, a record of 75 bytes, comes before its listing, of 68 and 66.
    let mut left = 1024;
    commit
        .children(".agents/rules", &mut left)
        .expect("children");
    assert_eq!(left, 815, "a folder's lookup and listing");
    // A blob over its own bound is not read, and only its lookup is taken.
    let mut left = 100;
    let over = commit.read_file("gone.md", 15, &mut left);
    assert!(matches!(over, Err(CommitError::TooLarge)), "{over:?}");
    assert_eq!(left, 31, "a blob over its bound");
    // A blob whose framing passes what is left after its lookup takes all of it.
    let mut left = 134;
    let over = commit.read_file("gone.md", 1024, &mut left);
    assert!(matches!(over, Err(CommitError::TooLarge)), "{over:?}");
    assert_eq!(left, 0, "a blob past the budget");
    // A read that fails once the blob is read still takes it: a record of 68 bytes, 43, and 50.
    let mut left = 1024;
    let pointer = commit.read_file("lfs.md", 1024, &mut left);
    assert!(
        matches!(pointer, Err(CommitError::Lfs { .. })),
        "{pointer:?}"
    );
    assert_eq!(left, 863, "a failed read");
}

#[test]
fn a_committed_object_a_partial_clone_lacks_is_not_fetched() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let source = GitFixture::init(&root.join("source"));
    source.write("lazy.md", b"only in the source\n");
    let head = source.commit_all("first");
    source.set_config("uploadpack.allowFilter", "true");
    let clone = root.join("clone");
    let status = git_command()
        .args(["clone", "--quiet", "--no-checkout", "--filter=blob:none"])
        .arg(format!("file://{}", source.path().display()))
        .arg(&clone)
        .status()
        .expect("git clone");
    assert!(status.success(), "the partial clone");
    let repository = LocalRepository::discover(&clone, &git_env(&root))
        .expect("discover")
        .expect("a repository");

    let read = repository
        .commit(&CommitId::try_new(&head).expect("commit id"))
        .read_file("lazy.md", 1024, &mut 4096);

    assert!(matches!(read, Err(CommitError::Object { .. })), "{read:?}");
}
