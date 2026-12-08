//! Which entries Git's ignore rules leave out of a skill: in the project's repository, below
//! untracked directories, and in nested repositories.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};

use pandra_fs::{Budget, EnvVars};
use pandra_git::{GitError, Repositories};
use pandra_package::{FileMode, MAX_BYTES, MAX_ENTRIES};
use pandra_project::{BuildError, SourceProblem, collect_local, list_local, read_local_plugin};
use pandra_test_support::GitFixture;

use super::{EXECUTABLE, Fixture, listing, skill_md, skills};

#[test]
fn ignored_entries_are_skipped_before_link_checks() {
    // In a repository, an ignored directory is not entered, so the link in it is never seen.
    let fixture = Fixture::new();
    fixture.define(&skills(&[("a", "skills/a")]));
    GitFixture::init(&fixture.project());
    fixture.write(".gitignore", "node_modules/\n");
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    fixture.link("skills/a/node_modules/dep", "../SKILL.md");
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/a", None),
            ("skills/a/SKILL.md", Some(FileMode::Regular)),
        ]
    );

    // Outside a repository, only `.git` is skipped, wherever it is.
    let fixture = Fixture::new();
    fixture.define(&skills(&[("a", "skills/a")]));
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    fixture.write("skills/a/.hidden", "kept\n");
    fixture.link("skills/a/sub/.git/link", "../../SKILL.md");
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/a", None),
            ("skills/a/.hidden", Some(FileMode::Regular)),
            ("skills/a/SKILL.md", Some(FileMode::Regular)),
            ("skills/a/sub", None),
        ]
    );
}

#[test]
fn an_excluded_directory_fails_and_is_named() {
    // A skill directory the rules name, and one below a directory they name: Git leaves out
    // every untracked entry there, so a build would package nothing of it, or `secret.log`
    // where `*.log` excludes it, were the directory not refused.
    for (case, rules, private_rules) in [
        ("the rules name it", "*.log\n", Some("skill/\n")),
        ("below an excluded directory", "private/\n*.log\n", None),
    ] {
        let fixture = Fixture::new();
        fixture.define(&skills(&[("skill", "private/skill")]));
        GitFixture::init(&fixture.project());
        fixture.write(".gitignore", rules);
        if let Some(private_rules) = private_rules {
            fixture.write("private/.gitignore", private_rules);
        }
        fixture.write("private/skill/SKILL.md", skill_md("skill"));
        fixture.write("private/skill/secret.log", "TOKEN=dummy\n");
        let dir = fixture.path("private/skill");

        let error = fixture.collect().expect_err(case);
        assert!(
            matches!(
                &error,
                BuildError::Source { entry, problem: SourceProblem::Ignored { path }, .. }
                    if entry == "[skills.skill]" && *path == dir
            ),
            "{case}: {error:?}"
        );
        assert!(
            error.to_string().ends_with(&format!(
                "Git's ignore rules exclude {}, so it cannot be packaged",
                dir.display()
            )),
            "{case}: {error}"
        );
        let budget = || Budget::new(MAX_ENTRIES, MAX_BYTES);
        let listed = list_local(&dir, &fixture.env(), &mut budget()).expect_err(case);
        let plugin = read_local_plugin(&dir, &fixture.env(), &mut budget()).expect_err(case);
        for (reader, error) in [("discovery", listed), ("plugin", plugin)] {
            assert!(
                matches!(
                    &error,
                    BuildError::AddedSource { problem: SourceProblem::Ignored { path }, .. }
                        if *path == dir
                ),
                "{case}, {reader}: {error:?}"
            );
            // The source given to `pandra add` is the excluded directory, named once.
            assert_eq!(
                error.to_string(),
                format!(
                    "Git's ignore rules exclude {}, so it cannot be packaged",
                    dir.display()
                ),
                "{case}, {reader}"
            );
        }
    }
}

#[test]
fn tracked_files_in_an_excluded_directory_are_packaged_alone() {
    // Tracked files are not subject to the rules; every untracked entry beside them is left out,
    // also one no pattern names, since a parent directory is excluded.
    let fixture = Fixture::new();
    fixture.define(&skills(&[("skill", "private/skill")]));
    let repo = GitFixture::init(&fixture.project());
    fixture.write(".gitignore", "private/\n*.log\n");
    fixture.write("private/skill/SKILL.md", skill_md("skill"));
    fixture.write("private/skill/secret.log", "TOKEN=dummy\n");
    fixture.write("private/skill/notes.txt", "notes\n");
    repo.git(&["add", "-f", "private/skill/SKILL.md"]);
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/skill", None),
            ("skills/skill/SKILL.md", Some(FileMode::Regular)),
        ]
    );
}

#[test]
fn an_excluded_skill_md_is_named() {
    let fixture = Fixture::new();
    fixture.define(&skills(&[("a", "skills/a")]));
    GitFixture::init(&fixture.project());
    fixture.write(".gitignore", "SKILL.md\n");
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    let error = fixture.collect().expect_err("SKILL.md is excluded");
    assert!(
        matches!(
            &error,
            BuildError::Source { problem: SourceProblem::Ignored { path }, .. }
                if *path == fixture.path("skills/a/SKILL.md")
        ),
        "{error:?}"
    );
    // Discovery for `pandra add` names it too, rather than finding no skill in the directory.
    let dir = fixture.path("skills/a");
    let listed = list_local(
        &dir,
        &fixture.env(),
        &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
    )
    .expect_err("SKILL.md is excluded");
    assert!(
        matches!(
            &listed,
            BuildError::AddedSource { problem: SourceProblem::Ignored { path }, .. }
                if *path == dir.join("SKILL.md")
        ),
        "{listed:?}"
    );
    assert_eq!(
        listed.to_string(),
        format!(
            "{}: Git's ignore rules exclude {}, so it cannot be packaged",
            dir.display(),
            dir.join("SKILL.md").display()
        )
    );
}

#[test]
fn a_skill_in_a_nested_repository_follows_its_rules() {
    // The skill directory is inside a repository nested in the project's: that repository's
    // rules apply to it, as `git` run in the skill directory finds them, never the project's.
    let fixture = Fixture::new();
    fixture.define(&skills(&[("a", "vendor/skills/a")]));
    let outer = GitFixture::init(&fixture.project());
    outer.write(".gitignore", b"notes.txt\n");
    let inner = GitFixture::init(&fixture.project().join("vendor"));
    inner.write(".gitignore", b"*.log\n");
    inner.write("skills/a/SKILL.md", skill_md("a").as_bytes());
    inner.write("skills/a/notes.txt", b"kept\n");
    inner.write("skills/a/debug.log", b"ignored\n");
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/a", None),
            ("skills/a/SKILL.md", Some(FileMode::Regular)),
            ("skills/a/notes.txt", Some(FileMode::Regular)),
        ]
    );
}

#[test]
fn many_skills_read_the_rules_once() {
    // A build runs `git` as often for ten local skills as for one: the work tree's listing at
    // its root answers for each skill directory in it, inside the project directory or not.
    let runs = |count: usize, dir: &str| {
        let fixture = Fixture::new();
        let names: Vec<(String, String)> = (0..count)
            .map(|index| {
                (
                    format!("s{index}"),
                    dir.replace("{index}", &index.to_string()),
                )
            })
            .collect();
        let tables: Vec<(&str, &str)> = names
            .iter()
            .map(|(name, path)| (name.as_str(), path.as_str()))
            .collect();
        fixture.define(&skills(&tables));
        // The work tree's root is above the project directory.
        let repo = GitFixture::init(&fixture.root);
        repo.write(".gitignore", b"*.log\n");
        for (name, path) in &names {
            fixture.write(&format!("{path}/SKILL.md"), skill_md(name));
            fixture.write(&format!("{path}/debug.log"), "ignored\n");
        }
        repo.commit_all("skills");
        let real = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
            .map(|dir| dir.join("git"))
            .find(|path| path.is_file())
            .expect("git on PATH");
        let log = fixture.root.join("git.log");
        let wrapper = fixture.root.join("bin/git");
        fs::create_dir_all(wrapper.parent().expect("a parent")).expect("create bin");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\necho run >> '{}'\nexec '{}' \"$@\"\n",
                log.display(),
                real.display()
            ),
        )
        .expect("write the wrapper");
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(EXECUTABLE))
            .expect("make executable");
        let env = EnvVars::from_vars(
            fixture
                .env()
                .iter()
                .filter(|(name, _)| *name != "PATH")
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain([(
                    OsString::from("PATH"),
                    fixture.root.join("bin").into_os_string(),
                )]),
        );
        let content = collect_local(
            &fixture.open(),
            &Repositories::new(&env),
            &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
        )
        .expect("collect");
        assert_eq!(content.skills.len(), count);
        assert!(
            content
                .packaged
                .iter()
                .all(|path| path.extension() != Some("log".as_ref())),
            "{:?}",
            content.packaged
        );
        fs::read_to_string(&log).map_or(0, |log| log.lines().count())
    };
    for (case, dir) in [
        ("inside the project", "skills/s{index}"),
        ("outside the project", "../shared/s{index}"),
    ] {
        assert_eq!(runs(10, dir), runs(1, dir), "{case}");
    }
}

#[test]
fn untracked_directories_leave_out_what_the_rules_exclude() {
    // Below an untracked directory, in a tracked skill, an untracked one, one in a nested
    // repository, and one below an excluded directory, what the rules exclude is left out with
    // every Git: before 2.32, `git ls-files` lists nothing there unless it starts there. A
    // directory whose entries are all left out is left out too.
    let fixture = Fixture::new();
    fixture.define(&skills(&[
        ("s", "skills/s"),
        ("u", "skills/u"),
        ("r", "vendor/skills/r"),
        ("p", "private/p"),
    ]));
    let repo = GitFixture::init(&fixture.project());
    fixture.write(".gitignore", "*.log\nprivate/\n");
    fixture.write("skills/s/SKILL.md", skill_md("s"));
    fixture.write("private/p/SKILL.md", skill_md("p"));
    repo.git(&["add", "pandra.toml", ".gitignore", "skills/s/SKILL.md"]);
    repo.git(&["add", "-f", "private/p/SKILL.md"]);
    fixture.write("skills/s/config/secret.log", "TOKEN=dummy\n");
    fixture.write("skills/s/config/keep.md", "kept\n");
    fixture.write("skills/s/other/deep/secret.log", "TOKEN=dummy\n");
    fixture.write("skills/u/SKILL.md", skill_md("u"));
    fixture.write("skills/u/cfg/secret.log", "TOKEN=dummy\n");
    fixture.write("private/p/cfg/notes.md", "notes\n");
    let inner = GitFixture::init(&fixture.project().join("vendor"));
    inner.write(".gitignore", b"*.log\n");
    inner.write("skills/r/SKILL.md", skill_md("r").as_bytes());
    inner.commit_all("inner");
    inner.write("skills/r/cfg/secret.log", b"TOKEN=dummy\n");
    inner.write("skills/r/cfg/notes.md", b"kept\n");
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/p", None),
            ("skills/p/SKILL.md", Some(FileMode::Regular)),
            ("skills/r", None),
            ("skills/r/SKILL.md", Some(FileMode::Regular)),
            ("skills/r/cfg", None),
            ("skills/r/cfg/notes.md", Some(FileMode::Regular)),
            ("skills/s", None),
            ("skills/s/SKILL.md", Some(FileMode::Regular)),
            ("skills/s/config", None),
            ("skills/s/config/keep.md", Some(FileMode::Regular)),
            ("skills/u", None),
            ("skills/u/SKILL.md", Some(FileMode::Regular)),
        ]
    );
}

#[test]
fn nested_repositories_apply_their_own_ignore_rules() {
    // A repository inside a skill directory, tracked by the outer one as a submodule's gitlink
    // or left untracked, ignores what its own rules exclude, as `git` there would; so does a
    // submodule whose `.git` is a file naming its Git directory inside the outer one's, and a
    // repository on an unborn branch whose `HEAD` is a link to a ref that does not exist yet.
    for (tracked, git_file, linked_head) in [
        (true, false, false),
        (false, false, false),
        (true, true, false),
        (false, false, true),
    ] {
        let fixture = Fixture::new();
        fixture.define(&skills(&[("a", "skills/a")]));
        let outer = GitFixture::init(&fixture.project());
        fixture.write("skills/a/SKILL.md", skill_md("a"));
        let inner = GitFixture::init(&fixture.project().join("skills/a/vendor"));
        inner.write(".gitignore", b".env\n");
        inner.write("lib.md", b"kept\n");
        inner.commit_all("inner");
        inner.write(".env", b"SECRET=1\n");
        if git_file {
            let modules = fixture.project().join(".git/modules");
            fs::create_dir_all(&modules).expect("create the modules directory");
            fs::rename(inner.path().join(".git"), modules.join("vendor")).expect("move .git");
            fs::write(
                inner.path().join(".git"),
                "gitdir: ../../../.git/modules/vendor\n",
            )
            .expect("write the .git file");
        }
        if linked_head {
            let head = inner.path().join(".git/HEAD");
            fs::remove_file(&head).expect("remove HEAD");
            symlink("refs/heads/unborn", &head).expect("link HEAD");
        }
        if tracked {
            outer.git(&["add", "skills/a/vendor"]);
        }
        let content = fixture.collect().expect("collect");
        assert_eq!(
            listing(&content.tree),
            [
                ("skills", None),
                ("skills/a", None),
                ("skills/a/SKILL.md", Some(FileMode::Regular)),
                ("skills/a/vendor", None),
                ("skills/a/vendor/.gitignore", Some(FileMode::Regular)),
                ("skills/a/vendor/lib.md", Some(FileMode::Regular)),
            ],
            "tracked: {tracked}, .git file: {git_file}, linked HEAD: {linked_head}"
        );
    }
}

#[test]
fn a_nested_repository_whose_work_tree_is_above_it_follows_its_rules() {
    // A repository inside a skill directory whose `core.worktree` names the project directory:
    // `git` run there decides below it, with the rules of that work tree and its own index.
    type Setup = fn(&GitFixture);
    type Listing<'a> = &'a [(&'a str, Option<FileMode>)];
    let rows: [(&str, Setup, Setup, Listing<'_>); 3] = [
        (
            "the work tree's `*.log` leaves out `debug.log`",
            |_| {},
            |_| {},
            &[
                ("skills", None),
                ("skills/a", None),
                ("skills/a/SKILL.md", Some(FileMode::Regular)),
                ("skills/a/vendor", None),
                ("skills/a/vendor/lib.md", Some(FileMode::Regular)),
            ],
        ),
        (
            "its own exclude file names its directory",
            |_| {},
            |inner| inner.write(".git/info/exclude", b"/skills/a/vendor/\n"),
            &[
                ("skills", None),
                ("skills/a", None),
                ("skills/a/SKILL.md", Some(FileMode::Regular)),
            ],
        ),
        (
            // The project's index holds `lib.md`, staged before `vendor` is a repository, so
            // the project's listing goes below `vendor` and names `debug.log`, which the nested
            // repository tracks.
            "it tracks a file the project's rules exclude",
            |outer| outer.stage("skills/a/vendor/lib.md"),
            |inner| {
                inner.git(&["add", "-f", "debug.log"]);
            },
            &[
                ("skills", None),
                ("skills/a", None),
                ("skills/a/SKILL.md", Some(FileMode::Regular)),
                ("skills/a/vendor", None),
                ("skills/a/vendor/debug.log", Some(FileMode::Regular)),
                ("skills/a/vendor/lib.md", Some(FileMode::Regular)),
            ],
        ),
    ];
    for (case, outer_setup, inner_setup, expected) in rows {
        let fixture = Fixture::new();
        fixture.define(&skills(&[("a", "skills/a")]));
        let outer = GitFixture::init(&fixture.project());
        outer.write(".gitignore", b"*.log\n");
        fixture.write("skills/a/SKILL.md", skill_md("a"));
        fixture.write("skills/a/vendor/debug.log", "ignored\n");
        fixture.write("skills/a/vendor/lib.md", "kept\n");
        outer_setup(&outer);
        let inner = GitFixture::init(&fixture.project().join("skills/a/vendor"));
        inner.set_config(
            "core.worktree",
            fixture.project().to_str().expect("a UTF-8 path"),
        );
        inner_setup(&inner);
        let content = fixture.collect().expect("collect");
        assert_eq!(listing(&content.tree), expected, "{case}");
    }
}

#[test]
fn a_nested_repository_git_cannot_read_fails_the_build() {
    // A repository inside a skill directory whose work tree is neither its directory nor above
    // it, and one whose `.git` sets `core.bare`: `git` there reads no rules for its files, which
    // may hold secrets, so the build fails rather than package them.
    let elsewhere: fn(&BuildError) -> bool =
        |error| matches!(error, BuildError::Git(GitError::WorkTreeElsewhere { .. }));
    let unreadable: fn(&BuildError) -> bool =
        |error| matches!(error, BuildError::Git(GitError::Repository { .. }));
    let rows = [
        // Relative to the inner `.git`, as Git reads it: the project's `elsewhere`.
        (
            "its work tree is elsewhere",
            "core.worktree",
            "../../../../elsewhere",
            elsewhere,
        ),
        ("it is bare", "core.bare", "true", unreadable),
    ];
    for (case, key, value, expected) in rows {
        let fixture = Fixture::new();
        fixture.define(&skills(&[("a", "skills/a")]));
        GitFixture::init(&fixture.project());
        fixture.write("skills/a/SKILL.md", skill_md("a"));
        fixture.write("elsewhere/kept.md", "kept\n");
        let inner = GitFixture::init(&fixture.project().join("skills/a/vendor"));
        inner.set_config(key, value);
        fixture.write("skills/a/vendor/.env", "SECRET=1\n");
        let error = fixture.collect().expect_err(case);
        assert!(expected(&error), "{case}: {error:?}");
    }
}

#[test]
fn a_nested_work_tree_whose_rules_exclude_everything_keeps_its_directory() {
    // A clone inside a skill directory whose `.gitignore` is `*`: Git leaves out every entry
    // below the clone but never the root of a work tree, though `git check-ignore .` there
    // matches `*`.
    let fixture = Fixture::new();
    fixture.define(&skills(&[("a", "skills/a")]));
    GitFixture::init(&fixture.project());
    fixture.write("skills/a/SKILL.md", skill_md("a"));
    let inner = GitFixture::init(&fixture.project().join("skills/a/vendor"));
    inner.write(".gitignore", b"*\n");
    inner.write("lib.md", b"ignored\n");
    let content = fixture.collect().expect("collect");
    assert_eq!(
        listing(&content.tree),
        [
            ("skills", None),
            ("skills/a", None),
            ("skills/a/SKILL.md", Some(FileMode::Regular)),
            ("skills/a/vendor", None),
        ]
    );
}
