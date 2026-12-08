//! Skill discovery over source listings: which directories are skills, how mirrors collapse, and
//! what selectors choose.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;

use pandra_fs::{Budget, EnvVars};
use pandra_package::{Digest, ListedEntry, ListedKind, Listing, MAX_BYTES, MAX_ENTRIES, SkillName};
use pandra_project::{
    FoundSkill, SelectError, SkillCandidate, collapse_candidates, find_candidates, list_local,
    select_skills,
};
use pandra_test_support::{GitFixture, TempDir};

fn listed(entries: &[(&str, ListedKind)]) -> Listing {
    let mut entries: Vec<ListedEntry> = entries
        .iter()
        .map(|(path, kind)| ListedEntry {
            path: (*path).to_owned(),
            kind: *kind,
        })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Listing { entries }
}

fn valid(path: &str, name: &str, contents: &[u8]) -> SkillCandidate {
    SkillCandidate {
        path: path.to_owned(),
        found: Ok(FoundSkill {
            name: SkillName::try_from(name.to_owned()).expect("skill name"),
            digest: Digest::sha256(contents),
        }),
    }
}

fn invalid(path: &str) -> SkillCandidate {
    SkillCandidate {
        path: path.to_owned(),
        found: Err("SKILL.md has no name".to_owned()),
    }
}

fn selectors(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn paths(selected: &[&SkillCandidate]) -> Vec<String> {
    selected
        .iter()
        .map(|candidate| candidate.path.clone())
        .collect()
}

#[test]
fn finds_skills_without_looking_inside_them() {
    let listing = listed(&[
        ("skills", ListedKind::Dir),
        ("skills/a", ListedKind::Dir),
        ("skills/a/SKILL.md", ListedKind::File),
        ("skills/a/examples/b", ListedKind::Dir),
        ("skills/a/examples/b/SKILL.md", ListedKind::File),
        ("skills/a-c/SKILL.md", ListedKind::File),
    ]);
    assert_eq!(find_candidates(&listing), ["skills/a", "skills/a-c"]);

    let skill_itself = listed(&[
        ("SKILL.md", ListedKind::File),
        ("examples/b/SKILL.md", ListedKind::File),
    ]);
    assert_eq!(
        find_candidates(&skill_itself),
        [""],
        "a source that is a skill"
    );
}

#[test]
fn searches_hidden_directories() {
    let listing = listed(&[(".claude/skills/x/SKILL.md", ListedKind::File)]);
    assert_eq!(find_candidates(&listing), [".claude/skills/x"]);
}

#[test]
fn links_and_gitlinks_do_not_stop_discovery() {
    let listing = listed(&[
        (".github/skills", ListedKind::Link),
        ("vendor/tool", ListedKind::Gitlink),
        ("other/SKILL.md", ListedKind::Link),
        ("README.md", ListedKind::File),
        ("skills/x/SKILL.md", ListedKind::File),
    ]);
    assert_eq!(find_candidates(&listing), ["skills/x"]);
}

#[test]
fn identical_mirrors_count_once() {
    let collapsed = collapse_candidates(vec![
        valid(".github/skills/x", "x", b"same"),
        valid("skills/x", "x", b"same"),
    ]);
    assert_eq!(collapsed, [valid("skills/x", "x", b"same")]);
}

#[test]
fn different_contents_list_both() {
    let candidates = collapse_candidates(vec![
        valid("skills/x", "x", b"one"),
        valid("vendor/x", "x", b"two"),
    ]);
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        select_skills(&candidates, &selectors(&["x"])),
        Err(SelectError::Ambiguous {
            selector: "x".to_owned(),
            candidates: selectors(&["skills/x", "vendor/x"]),
        })
    );
    let by_path = select_skills(&candidates, &selectors(&["vendor/x"])).expect("selected");
    assert_eq!(paths(&by_path), ["vendor/x"]);
}

#[test]
fn invalid_candidates_are_listed_not_selectable() {
    let candidates = vec![valid("skills/a", "a", b"a"), invalid("skills/broken")];
    assert_eq!(
        select_skills(&candidates, &selectors(&["skills/broken"])),
        Err(SelectError::NotFound {
            selector: "skills/broken".to_owned(),
            available: selectors(&[
                "a (skills/a)",
                "skills/broken (not a valid skill: SKILL.md has no name)"
            ]),
        })
    );
}

#[test]
fn a_selector_that_matches_nothing_is_quoted_in_its_message() {
    let error = SelectError::NotFound {
        selector: "nothing".to_owned(),
        available: Vec::new(),
    };
    assert_eq!(
        error.to_string(),
        "nothing matches `nothing`; available: none"
    );
}

#[test]
fn star_selects_every_valid_skill() {
    let candidates = vec![
        valid("skills/a", "a", b"a"),
        invalid("skills/broken"),
        valid("skills/b", "b", b"b"),
    ];
    let selected = select_skills(&candidates, &selectors(&["*", "a"])).expect("selected");
    assert_eq!(paths(&selected), ["skills/a", "skills/b"]);
}

#[test]
fn local_sources_skip_ignored_and_linked_entries() {
    let dir = TempDir::new();
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let home = root.join("home");
    fs::create_dir(&home).expect("home");
    let repo = GitFixture::init(&root.join("source"));
    repo.write(".gitignore", b"ignored/\n");
    repo.write("ignored/skill/SKILL.md", b"---\nname: ignored\n---\n");
    repo.write("skills/real/SKILL.md", b"---\nname: real\n---\n");
    let outside = root.join("outside/target");
    fs::create_dir_all(&outside).expect("outside");
    fs::write(outside.join("SKILL.md"), b"---\nname: target\n---\n").expect("write");
    symlink(root.join("outside"), repo.path().join("linked")).expect("symlink");
    let env = EnvVars::from_vars(
        [
            (OsString::from("HOME"), home.into_os_string()),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ]
        .into_iter()
        .chain(std::env::var_os("PATH").map(|path| (OsString::from("PATH"), path))),
    );

    let listing =
        list_local(repo.path(), &env, &mut Budget::new(MAX_ENTRIES, MAX_BYTES)).expect("listed");

    assert_eq!(find_candidates(&listing), ["skills/real"]);
    assert!(
        listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("ignored") && entry.path != "linked"),
        "{listing:?}"
    );
}

#[test]
fn a_missing_source_is_named_once() {
    let temp = TempDir::new();
    let root = temp.path();

    let error = list_local(
        &root.join("./nosuch"),
        &EnvVars::from_vars(std::iter::empty()),
        &mut Budget::new(MAX_ENTRIES, MAX_BYTES),
    )
    .expect_err("missing");

    assert_eq!(
        error.to_string(),
        format!("{} does not exist", root.join("nosuch").display())
    );
}
