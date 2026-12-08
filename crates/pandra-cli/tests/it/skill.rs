//! Black-box tests of `pandra skill`: the bytes it prints and the files `--dir` writes.

use std::fs;
use std::os::unix::fs::symlink;

use crate::common;

use common::{Sandbox, assert_valid, json, text};

/// The repository's skill directory, whose files the binary must print and write unchanged.
const SKILL_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills/pandra");

/// The files of the skill, `SKILL.md` first, as `--dir` reports them.
const FILES: [&str; 6] = [
    "SKILL.md",
    "references/running.md",
    "references/quests.md",
    "references/creating.md",
    "references/configuring.md",
    "references/yourself.md",
];

/// The repository's copy of the skill's file `relative`.
fn repository(relative: &str) -> String {
    fs::read_to_string(format!("{SKILL_DIR}/{relative}")).expect("read the repository's skill")
}

/// `FILES` as `--dir` lists them in a row.
fn all_files() -> String {
    FILES.join(", ")
}

#[test]
fn the_skill_is_printed_unchanged() {
    let expected = repository("SKILL.md");
    for args in [&["skill"][..], &["skill", "--json"]] {
        let sandbox = Sandbox::new();
        let dir = sandbox.project("project");
        let out = sandbox.pandra(&dir, args, &[]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stderr), "", "{args:?}");
        assert_eq!(text(&out.stdout), expected, "{args:?}");
    }
}

#[test]
fn dir_writes_and_replaces() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("project");
    let skill = dir.join("skills/pandra");

    let first = sandbox.pandra(&dir, ["skill", "--dir", "skills"], &[]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    assert_eq!(
        text(&first.stdout),
        format!(
            "Wrote Pandra's skill\n  Directory:  {}\n  Written:    {}\n",
            skill.display(),
            all_files()
        )
    );
    for file in FILES {
        assert_eq!(
            fs::read_to_string(skill.join(file)).expect("read the skill"),
            repository(file),
            "{file}"
        );
    }

    let second = sandbox.pandra(&dir, ["skill", "--dir", "skills"], &[]);
    assert_eq!(second.status.code(), Some(0), "{}", text(&second.stderr));
    assert_eq!(
        text(&second.stdout),
        format!(
            "Pandra's skill is unchanged\n  Directory:  {}\n  Unchanged:  {}\n",
            skill.display(),
            all_files()
        )
    );

    // A stale reference of the same length is replaced; a file of the user's beside it stays.
    let creating = skill.join("references/creating.md");
    let stale = repository("references/creating.md").replacen("Pandra", "Pondra", 1);
    fs::write(&creating, &stale).expect("write a stale reference");
    let other = skill.join("notes.md");
    fs::write(&other, "mine").expect("write another file");
    let human = sandbox.pandra(&dir, ["skill", "--dir", "skills"], &[]);
    assert_eq!(human.status.code(), Some(0), "{}", text(&human.stderr));
    assert_eq!(
        text(&human.stdout),
        format!(
            "Wrote Pandra's skill\n  Directory:  {}\n  Written:    references/creating.md\n  \
             Unchanged:  SKILL.md, references/running.md, references/quests.md, \
             references/configuring.md, references/yourself.md\n",
            skill.display()
        )
    );
    fs::write(&creating, &stale).expect("make the reference stale again");
    let third = sandbox.pandra(&dir, ["skill", "--dir", "skills", "--json"], &[]);
    assert_eq!(third.status.code(), Some(0), "{}", text(&third.stderr));
    let document = json(&third);
    assert_valid("skill.schema.json", &document);
    let reported: Vec<(String, bool)> = document["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|file| {
            (
                file["path"].as_str().expect("a path").to_owned(),
                file["written"].as_bool().expect("written"),
            )
        })
        .collect();
    let expected: Vec<(String, bool)> = FILES
        .iter()
        .zip([false, false, false, true, false, false])
        .map(|(file, written)| (skill.join(file).display().to_string(), written))
        .collect();
    assert_eq!(reported, expected);
    assert_eq!(
        fs::read_to_string(&creating).expect("read the reference"),
        repository("references/creating.md")
    );
    assert_eq!(
        fs::read_to_string(&other).expect("read the other file"),
        "mine"
    );
}

#[test]
fn dir_writes_through_a_linked_skill_directory() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("project");
    // A dotfile manager keeps the skill elsewhere and links its directory into place.
    let kept = sandbox.project("dotfiles");
    fs::create_dir(dir.join("skills")).expect("create the skills directory");
    symlink(&kept, dir.join("skills/pandra")).expect("link the skill directory");

    let out = sandbox.pandra(&dir, ["skill", "--dir", "skills"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    for file in FILES {
        assert_eq!(
            fs::read_to_string(kept.join(file)).expect("read the skill"),
            repository(file),
            "{file}"
        );
    }
    assert!(
        fs::symlink_metadata(dir.join("skills/pandra"))
            .expect("stat the link")
            .file_type()
            .is_symlink()
    );
}

#[test]
fn harness_writes_the_skill_as_dir_does() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("project");
    let skill = sandbox.root.path().join("home/.claude/skills/pandra");

    let out = sandbox.pandra(&dir, ["skill", "--harness", "claude-code"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
    assert_eq!(
        text(&out.stdout),
        format!(
            "Wrote Pandra's skill\n  Directory:  {}\n  Written:    {}\n",
            skill.display(),
            all_files()
        )
    );
    for file in FILES {
        assert_eq!(
            fs::read_to_string(skill.join(file)).expect("read the skill"),
            repository(file),
            "{file}"
        );
    }

    let again = sandbox.pandra(&dir, ["skill", "--harness", "claude-code", "--json"], &[]);
    assert_eq!(again.status.code(), Some(0), "{}", text(&again.stderr));
    let document = json(&again);
    assert_valid("skill.schema.json", &document);
    assert_eq!(document["directory"], skill.display().to_string());
    let written: Vec<bool> = document["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|file| file["written"].as_bool().expect("written"))
        .collect();
    assert_eq!(written, [false; 6]);
}

#[test]
fn harness_with_dir_is_a_usage_error() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("project");

    let out = sandbox.pandra(
        &dir,
        ["skill", "--harness", "claude-code", "--dir", "scratch"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(!sandbox.root.path().join("home/.claude").exists());
    assert!(!dir.join("scratch").exists());
}
