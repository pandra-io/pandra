//! The main worktree a linked worktree stands for, and the `.git` files that do not make one.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use pandra_fs::EnvVars;
use pandra_git::main_worktree_path;
use pandra_test_support::{GitFixture, TempDir};

/// A repository at `<root>/main` with one commit and a linked worktree at `<root>/wt`.
fn repository_with_worktree(root: &Path) -> GitFixture {
    let repo = GitFixture::init(&root.join("main"));
    repo.write("agents/reviewer/pandra.toml", b"");
    repo.commit_all("first");
    let worktree = root.join("wt");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "fix",
        worktree.to_str().expect("UTF-8"),
    ]);
    repo
}

fn canonical_root(dir: &TempDir) -> PathBuf {
    fs::canonicalize(dir.path()).expect("canonicalize")
}

#[test]
fn a_path_in_a_linked_worktree_maps_to_the_main_worktree() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    fs::create_dir_all(root.join("wt/only-here")).expect("mkdir");

    for (path, expected) in [
        ("wt", "main"),
        ("wt/agents/reviewer", "main/agents/reviewer"),
        ("wt/only-here", "main/only-here"),
    ] {
        // As text: paths compare equal with and without a trailing slash.
        assert_eq!(
            main_worktree_path(&root.join(path), &EnvVars::default()).map(PathBuf::into_os_string),
            Some(root.join(expected).into_os_string()),
            "{path}"
        );
    }
}

#[test]
fn a_path_outside_a_linked_worktree_keeps_its_own() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    fs::create_dir_all(root.join("plain")).expect("mkdir");

    for path in ["main/agents/reviewer", "plain"] {
        assert_eq!(
            main_worktree_path(&root.join(path), &EnvVars::default()),
            None,
            "{path}"
        );
    }
}

#[test]
fn a_planted_git_file_does_not_make_a_worktree() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    // A downloaded directory whose `.git` file names the repository's real worktree entry.
    let planted = root.join("download");
    fs::create_dir_all(planted.join("agents/reviewer")).expect("mkdir");
    fs::write(
        planted.join(".git"),
        format!(
            "gitdir: {}\n",
            root.join("main/.git/worktrees/wt").display()
        ),
    )
    .expect("write");

    assert_eq!(
        main_worktree_path(&planted.join("agents/reviewer"), &EnvVars::default()),
        None
    );
}

#[test]
fn a_worktree_of_a_bare_repository_keeps_its_own_path() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    let repo = repository_with_worktree(&root);
    let bare = root.join("bare.git");
    repo.git(&["clone", "-q", "--bare", ".", bare.to_str().expect("UTF-8")]);
    let worktree = root.join("bare-wt");
    GitFixture::open(&bare).git(&["worktree", "add", "-q", worktree.to_str().expect("UTF-8")]);

    assert_eq!(
        main_worktree_path(&worktree.join("agents/reviewer"), &EnvVars::default()),
        None
    );
}

#[test]
fn a_path_that_is_a_link_in_the_main_worktree_keeps_its_own() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    fs::create_dir_all(root.join("elsewhere")).expect("mkdir");
    fs::create_dir_all(root.join("wt/linked")).expect("mkdir");
    symlink(root.join("elsewhere"), root.join("main/linked")).expect("symlink");

    assert_eq!(
        main_worktree_path(&root.join("wt/linked"), &EnvVars::default()),
        None
    );
}

#[test]
fn a_planted_worktree_entry_does_not_name_another_repository() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    // A download that brings its own entry, which names it back and claims the repository's
    // `.git` as its common directory.
    let planted = root.join("download");
    let entry = planted.join("fake/worktrees/e");
    fs::create_dir_all(&entry).expect("mkdir");
    fs::write(planted.join(".git"), "gitdir: fake/worktrees/e\n").expect("write");
    fs::write(
        entry.join("gitdir"),
        format!("{}\n", planted.join(".git").display()),
    )
    .expect("write");
    fs::write(
        entry.join("commondir"),
        format!("{}\n", root.join("main/.git").display()),
    )
    .expect("write");

    assert_eq!(main_worktree_path(&planted, &EnvVars::default()), None);
}

#[test]
fn a_git_file_is_read_up_to_64_kib() {
    for (size, expected) in [
        (64 * 1024, Some("main/agents/reviewer")),
        (64 * 1024 + 1, None),
    ] {
        let dir = TempDir::new();
        let root = canonical_root(&dir);
        repository_with_worktree(&root);
        let dot_git = root.join("wt/.git");
        let mut text = fs::read_to_string(&dot_git).expect("read");
        // Still the same pointer once trimmed.
        text.push_str(&" ".repeat(size - text.len()));
        fs::write(&dot_git, text).expect("write");

        assert_eq!(
            main_worktree_path(&root.join("wt/agents/reviewer"), &EnvVars::default()),
            expected.map(|path| root.join(path)),
            "{size} bytes"
        );
    }
}

#[test]
fn a_submodule_in_a_linked_worktree_keeps_its_own_path() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    let library = GitFixture::init(&root.join("library"));
    library.write("agents/helper/pandra.toml", b"");
    library.commit_all("first");
    let repo = GitFixture::init(&root.join("main"));
    let file_protocol = ["-c", "protocol.file.allow=always"];
    let source = root.join("library");
    repo.git(
        &[
            &file_protocol[..],
            &[
                "submodule",
                "add",
                "-q",
                source.to_str().expect("UTF-8"),
                "lib",
            ],
        ]
        .concat(),
    );
    repo.commit_all("first");
    let worktree = root.join("wt");
    repo.git(&["worktree", "add", "-q", worktree.to_str().expect("UTF-8")]);
    GitFixture::open(&worktree)
        .git(&[&file_protocol[..], &["submodule", "update", "-q", "--init"]].concat());

    assert_eq!(
        main_worktree_path(&worktree.join("lib/agents/helper"), &EnvVars::default()),
        None
    );
}

/// A package file at a worktree's root is in the worktree, also when `GIT_CEILING_DIRECTORIES`
/// names that root: the search starts from the file's directory, which a ceiling there does not
/// stop, as Git run there finds the worktree.
#[test]
fn a_package_file_maps_with_a_ceiling_at_its_directory() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    let file = root.join("wt/reviewer.pandra");
    fs::write(&file, "").expect("write the package file");
    let env = EnvVars::from_vars([(
        OsString::from("GIT_CEILING_DIRECTORIES"),
        root.join("wt").into_os_string(),
    )]);

    assert_eq!(
        main_worktree_path(&file, &env),
        Some(root.join("main/reviewer.pandra"))
    );
}

#[test]
fn a_git_file_that_is_a_fifo_is_not_waited_on() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    // The worktree's `.git` file stays, so the worktree is found and its entry's files are read.
    let gitdir = root.join("main/.git/worktrees/wt/gitdir");
    fs::remove_file(&gitdir).expect("remove");
    let status = Command::new("mkfifo")
        .arg(&gitdir)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed");

    assert_eq!(
        main_worktree_path(&root.join("wt/agents/reviewer"), &EnvVars::default()),
        None
    );
}

#[test]
fn a_git_file_that_is_a_link_is_not_followed() {
    let dir = TempDir::new();
    let root = canonical_root(&dir);
    repository_with_worktree(&root);
    // The same pointer, which the entry names back, reached through a link.
    let dot_git = root.join("wt/.git");
    fs::rename(&dot_git, root.join("pointer")).expect("move");
    symlink(root.join("pointer"), &dot_git).expect("link");

    assert_eq!(
        main_worktree_path(&root.join("wt/agents/reviewer"), &EnvVars::default()),
        None
    );
}
