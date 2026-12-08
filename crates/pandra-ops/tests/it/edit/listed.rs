//! What `add` lists about the skills it adds: the tools they pre-approve and their references to
//! files outside their directories.

use std::fmt::Write as _;
use std::fs;

use pandra_fs::NetworkMode;
use pandra_protocol::{ComponentKind, OutsideReference};

use super::{add_in, add_skill, input, tdd};
use crate::common::Fixture;

#[tokio::test]
async fn adding_a_local_skill_lists_its_tools() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.project().join("skills/review")).expect("directory");
    fs::write(
        fixture.project().join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: Review code.\nallowed-tools: Read Grep\n---\n",
    )
    .expect("write");
    fixture.define("");

    let added = add_in(
        &fixture,
        NetworkMode::Offline,
        input("./skills/review"),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");

    assert_eq!(added.skills.len(), 1);
    assert_eq!(added.skills[0].name, "review");
    let tools: Vec<&str> = added.skills[0]
        .allowed_tools
        .iter()
        .map(|entry| entry.value.as_str())
        .collect();
    assert_eq!(tools, ["Read", "Grep"]);
    assert!(added.skills[0].allowed_tools.iter().all(|entry| entry.new));
}

#[tokio::test]
async fn adding_a_local_skill_lists_its_first_20_links_outside_and_counts_the_rest() {
    let fixture = Fixture::new();
    let skill = fixture.project().join("skills/review");
    fs::create_dir_all(skill.join("references")).expect("directory");
    let mut links = String::new();
    for n in 1..=20 {
        let _ = writeln!(links, "[{n}](../{n}.md)");
    }
    fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: review\ndescription: Review code.\n---\n{links}"),
    )
    .expect("write");
    // Past the first 20, and in a file other than `SKILL.md`.
    fs::write(
        skill.join("references/guide.md"),
        "[guide](../../guide.md)\n",
    )
    .expect("write");
    fixture.define("");

    let added = add_in(
        &fixture,
        NetworkMode::Offline,
        input("./skills/review"),
        ComponentKind::Skill,
        &[],
    )
    .await
    .expect("added");

    let listed = &added.skills[0].refers_outside;
    assert_eq!(listed.len(), 20);
    assert_eq!(
        listed[19],
        OutsideReference {
            file: "SKILL.md".to_owned(),
            line: 24,
            target: "../20.md".to_owned(),
        }
    );
    assert_eq!(added.skills[0].more_outside, 1);
}

#[tokio::test]
async fn adding_a_git_skill_lists_its_links_outside() {
    let fixture = Fixture::new();
    fixture.repo.write(
        "skills/tdd/references/guide.md",
        b"Read `docs/guide.md`, or [the guide](../../../docs/guide.md).\n",
    );
    fixture.repo.commit_all("link");
    fixture.repo.git(&["tag", "v3"]);
    fixture.define("");

    let added = add_skill(&fixture, &tdd(&fixture, "v3"))
        .await
        .expect("added");

    assert_eq!(
        added.skills[0].refers_outside,
        [OutsideReference {
            file: "references/guide.md".to_owned(),
            line: 1,
            target: "../../../docs/guide.md".to_owned(),
        }]
    );
    assert_eq!(added.skills[0].more_outside, 0);
}
