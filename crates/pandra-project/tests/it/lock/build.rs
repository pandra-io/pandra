//! Builds that take the content of external sources: dependencies, spellings, part order, keys,
//! and the content budget.

use pandra_package::{
    Component, Dependency, Digest, FileMode, Limits, Materialized, PackagePath, Tree,
};
use pandra_project::{
    BuildError, ComponentRef, ExternalContent, LockMode, Pin, Project, apply_lock, plan_lock,
};
use pandra_protocol::ReservedEnv;

use super::{DIGEST_A, Fixture, REV_A, definition, file, instructions, name, skill, skill_dir};

/// A project with external instructions, an external prompt, and a skill from Git at `git`, with
/// its lockfile and the content of each; returns the digests of the skill, the instructions, and
/// the prompt.
fn external_project(git: &str) -> (Fixture, ExternalContent, [Digest; 3]) {
    let skill = skill_dir("x");
    let part = file("Base.\n");
    let prompt = file("Start.\n");
    let digests = [skill.digest(), part.digest(), prompt.digest()];
    let [skill_digest, part_digest, prompt_digest] = &digests;
    let definition = format!(
        "name = \"a\"\n[[instructions]]\nurl = \"https://example.com/base.md\"\n[prompt]\nurl = \"https://example.com/start.md\"\n[skills.x]\ngit = \"{git}\"\npath = \"skills/x\"\ntag = \"v1\"\n"
    );
    let lockfile = format!(
        "version = 1\n\
         [[skill]]\nname = \"x\"\ngit = \"{git}\"\npath = \"skills/x\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{skill_digest}\"\n\
         [[instructions]]\nindex = 0\nurl = \"https://example.com/base.md\"\ndigest = \"{part_digest}\"\n\
         [prompt]\nurl = \"https://example.com/start.md\"\ndigest = \"{prompt_digest}\"\n"
    );
    let fixture = Fixture::new(&definition, &lockfile, &[]);
    let project = Project::open(fixture.dir.path(), &ReservedEnv::pandra()).expect("opens");
    let mut external = ExternalContent::none();
    external
        .insert(
            ComponentRef::Skill {
                name: project.definition().skills()[0].name.clone(),
            },
            skill,
        )
        .expect("within the limits");
    external
        .insert(ComponentRef::Instructions { index: 0 }, part)
        .expect("within the limits");
    external
        .insert(ComponentRef::Prompt, prompt)
        .expect("within the limits");
    (fixture, external, digests)
}

#[test]
fn build_records_dependencies() {
    let (fixture, external, [skill_digest, part_digest, prompt_digest]) =
        external_project("https://github.com/o/r");

    let built = fixture.build(&external).expect("built");

    let dependencies = &built
        .package
        .manifest()
        .provenance
        .as_ref()
        .expect("provenance")
        .dependencies;
    assert_eq!(
        dependencies,
        &[
            Dependency {
                component: Component::Instructions,
                name: None,
                index: Some(0),
                plugin: None,
                uri: "https://example.com/base.md".to_owned(),
                revision: None,
                path: None,
                digest: part_digest,
            },
            Dependency {
                component: Component::Prompt,
                name: None,
                index: None,
                plugin: None,
                uri: "https://example.com/start.md".to_owned(),
                revision: None,
                path: None,
                digest: prompt_digest,
            },
            Dependency {
                component: Component::Skill,
                name: Some(name("x")),
                index: None,
                plugin: None,
                uri: "git+https://github.com/o/r".to_owned(),
                revision: Some(REV_A.to_owned()),
                path: Some("skills/x".to_owned()),
                digest: skill_digest,
            },
        ]
    );
    assert!(built.package.tree().file("skills/x/SKILL.md").is_some());
    assert_eq!(instructions(&built), "Base.\n");
    assert_eq!(
        built.package.prompt(),
        Some(b"Start.\n".as_slice()),
        "the prompt's file"
    );
}

#[test]
fn declared_spellings_are_kept() {
    let declared = "https://GitHub.com/Obra/Superpowers.git";
    let definition = definition(&format!(
        "name = \"a\"\n[skills.x]\ngit = \"{declared}\"\npath = \"skills/x\"\ntag = \"v1\"\n"
    ));
    let plan = plan_lock(&definition, None, &LockMode::Sync).expect("planned");
    let pin = Pin {
        revision: Some(REV_A.parse().expect("commit")),
        digest: DIGEST_A.parse().expect("digest"),
        registry: None,
    };
    let written = apply_lock(&definition, None, &plan, &[(skill("x"), pin)]);
    assert!(
        written
            .to_text()
            .contains(&format!("git = \"{declared}\"\n")),
        "{}",
        written.to_text()
    );

    let (fixture, external, ..) = external_project(declared);
    let built = fixture.build(&external).expect("built");
    let provenance = built
        .package
        .manifest()
        .provenance
        .as_ref()
        .expect("provenance");
    assert_eq!(
        provenance.dependencies[2].uri,
        format!("git+{declared}"),
        "provenance keeps the declared spelling"
    );
}

#[test]
fn mixed_parts_keep_their_order() {
    let part = file("B\n");
    let definition = "name = \"a\"\n\
        [[instructions]]\npath = \"a.md\"\n\
        [[instructions]]\nurl = \"https://example.com/b.md\"\n\
        [[instructions]]\npath = \"c.md\"\n";
    let lockfile = format!(
        "version = 1\n[[instructions]]\nindex = 1\nurl = \"https://example.com/b.md\"\ndigest = \"{}\"\n",
        part.digest()
    );
    let fixture = Fixture::new(definition, &lockfile, &[("a.md", "A\n"), ("c.md", "C\n")]);
    let mut external = ExternalContent::none();
    external
        .insert(ComponentRef::Instructions { index: 1 }, part)
        .expect("within the limits");

    let built = fixture.build(&external).expect("built");

    assert_eq!(instructions(&built), "A\n\nB\n\nC\n");
}

#[test]
fn an_external_key_must_be_the_skill_name() {
    let git = "https://github.com/o/r";
    let content = skill_dir("x");
    let digest = content.digest();
    let definition = format!(
        "name = \"a\"\n[skills.x-renamed]\ngit = \"{git}\"\npath = \"skills/x\"\ntag = \"v1\"\n"
    );
    let lockfile = format!(
        "version = 1\n[[skill]]\nname = \"x-renamed\"\ngit = \"{git}\"\npath = \"skills/x\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\ndigest = \"{digest}\"\n"
    );
    let fixture = Fixture::new(&definition, &lockfile, &[]);
    let mut external = ExternalContent::none();
    external
        .insert(skill("x-renamed"), content)
        .expect("within the limits");

    let error = fixture
        .build(&external)
        .expect_err("the key is not the name");

    assert!(
        matches!(
            &error,
            BuildError::SkillKeyMismatch { key, name: found, .. }
                if *key == name("x-renamed") && *found == name("x")
        ),
        "{error:?}"
    );
}

#[test]
fn external_content_counts_against_one_budget() {
    // A large source repeated at many places fails before a copy is held for each.
    let mut external = ExternalContent::within(Limits {
        max_entries: 10,
        max_bytes: 100,
    });
    let part = || Materialized::File(vec![b'a'; 40]);
    for index in 0..2 {
        external
            .insert(ComponentRef::Instructions { index }, part())
            .expect("within the limits");
    }
    assert!(matches!(
        external.insert(ComponentRef::Instructions { index: 2 }, part()),
        Err(BuildError::Limits { .. })
    ));
}

#[test]
fn plugin_content_counts_against_one_budget() {
    // Plugins that each fit fail together, before a copy of the last one is held.
    let mut external = ExternalContent::within(Limits {
        max_entries: 10,
        max_bytes: 100,
    });
    let skill = |name: &str| {
        let mut tree = Tree::new();
        tree.insert_file(
            PackagePath::try_new("SKILL.md").expect("path"),
            vec![b'a'; 40],
            FileMode::Regular,
        )
        .expect("insert");
        vec![(self::name(name), tree)]
    };
    for plugin in ["one", "two"] {
        external
            .insert_plugin(plugin.parse().expect("a namespace"), skill("a"), None)
            .expect("within the limits");
    }
    assert!(matches!(
        external.insert_plugin("three".parse().expect("a namespace"), skill("a"), None),
        Err(BuildError::Limits { .. })
    ));
}
