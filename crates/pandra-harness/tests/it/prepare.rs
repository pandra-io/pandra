//! Skill preparation for every harness: `hooks`, `agents/openai.yaml`, and plugin manifest
//! directories are removed and reported, skills with a namespace are placed in a plugin folder,
//! and a skill whose `hooks` cannot be removed safely stops preparation.

use std::collections::BTreeMap;

use pandra_harness::{
    PrepareError, PrepareInput, SkillRemoval, environment_identity, prepare_skill, prepare_skills,
};
use pandra_package::{
    FileMode, Package, PackagePath, SkillError, SkillName, Tree, to_canonical_vec,
};
use serde_json::{Value, json};

/// A package named `reviewer` whose manifest also has `fields`, with `files` besides
/// `agent.json`.
fn package_with(fields: &Value, files: &[(&str, &str, FileMode)]) -> Package {
    let mut manifest = json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "name": "reviewer",
    });
    manifest
        .as_object_mut()
        .expect("object")
        .extend(fields.as_object().expect("object").clone());
    let manifest = to_canonical_vec(&manifest).expect("manifest");
    let mut tree = Tree::new();
    let manifest = ("agent.json", manifest, FileMode::Regular);
    let files = files
        .iter()
        .map(|&(path, contents, mode)| (path, contents.as_bytes().to_vec(), mode));
    for (path, contents, mode) in std::iter::once(manifest).chain(files) {
        tree.insert_file(PackagePath::try_new(path).expect("path"), contents, mode)
            .expect("insert");
    }
    Package::from_tree(tree).expect("package")
}

/// A package named `reviewer` listing `skills`, none of them in a namespace.
fn package(skills: &[&str], files: &[(&str, &str, FileMode)]) -> Package {
    package_with(&json!({"skills": skills}), files)
}

/// The paths of `tree`, directories included, in order.
fn paths(tree: &Tree) -> Vec<&str> {
    tree.iter().map(|(path, _)| path.as_str()).collect()
}

fn skill(name: &str) -> SkillName {
    name.parse().expect("skill name")
}

#[test]
fn hooks_openai_yaml_and_claude_plugin_are_removed() {
    let package = package(
        &["a", "b"],
        &[
            (
                "skills/a/SKILL.md",
                "---\nname: a\ndescription: d\nhooks:\n  PreToolUse:\n    - command: x\n---\nbody\n",
                FileMode::Regular,
            ),
            (
                "skills/a/.Claude-Plugin/plugin.json",
                "{\"name\":\"a\"}",
                FileMode::Regular,
            ),
            (
                "skills/b/SKILL.md",
                "---\nname: b\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/b/agents/openai.yaml",
                "interface: {}\n",
                FileMode::Regular,
            ),
            (
                "skills/b/.claude-plugin/plugin.json",
                "{\"name\":\"b\"}",
                FileMode::Regular,
            ),
            ("skills/b/hooks/hooks.json", "{}", FileMode::Regular),
            (
                "skills/b/scripts/run.sh",
                "#!/bin/sh\n",
                FileMode::Executable,
            ),
        ],
    );

    let prepared = prepare_skills(&package).expect("prepared");

    assert_eq!(
        prepared.removals,
        [
            SkillRemoval::Hooks {
                skill: skill("a"),
                events: vec!["PreToolUse".to_owned()],
            },
            SkillRemoval::PluginManifest { skill: skill("a") },
            SkillRemoval::OpenAiYaml { skill: skill("b") },
            SkillRemoval::PluginManifest { skill: skill("b") },
        ]
    );
    let paths: Vec<&str> = prepared
        .tree
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "skills",
            "skills/a",
            "skills/a/SKILL.md",
            "skills/b",
            "skills/b/SKILL.md",
            "skills/b/agents",
            "skills/b/hooks",
            "skills/b/hooks/hooks.json",
            "skills/b/scripts",
            "skills/b/scripts/run.sh",
        ],
        "only skills, without agents/openai.yaml and .claude-plugin"
    );
    let file = |path| prepared.tree.file(path).expect(path);
    assert_eq!(
        file("skills/a/SKILL.md").contents(),
        b"---\nname: a\ndescription: d\n---\nbody\n"
    );
    assert_eq!(
        file("skills/b/SKILL.md").contents(),
        b"---\nname: b\ndescription: d\n---\n"
    );
    assert_eq!(file("skills/b/scripts/run.sh").mode(), FileMode::Executable);
}

#[test]
fn unremovable_hooks_fail_naming_the_skill() {
    let package = package(
        &["a", "b"],
        &[
            (
                "skills/a/SKILL.md",
                "---\nname: a\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/b/SKILL.md",
                "---\n{name: b, description: d, hooks: {}}\n---\n",
                FileMode::Regular,
            ),
        ],
    );

    let error = prepare_skills(&package).expect_err("a flow mapping cannot be edited safely");

    assert!(
        matches!(
            &error,
            PrepareError::Skill { skill: name, source: SkillError::HooksNotRemovable { .. } }
                if *name == skill("b")
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "skill b cannot be prepared for the harness"
    );
}

#[test]
fn openai_yaml_is_removed_in_any_case() {
    let package = package(
        &["b"],
        &[
            (
                "skills/b/SKILL.md",
                "---\nname: b\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/b/Agents/OpenAI.YAML",
                "dependencies: {}\n",
                FileMode::Regular,
            ),
            ("skills/b/Agents/notes.md", "kept\n", FileMode::Regular),
        ],
    );

    let prepared = prepare_skills(&package).expect("prepared");

    assert_eq!(
        prepared.removals,
        [SkillRemoval::OpenAiYaml { skill: skill("b") }]
    );
    let paths: Vec<&str> = prepared
        .tree
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "skills",
            "skills/b",
            "skills/b/Agents",
            "skills/b/Agents/notes.md",
            "skills/b/SKILL.md",
        ]
    );
}

#[test]
fn plugin_layout_groups_skills_by_namespace() {
    let skill_md = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n");
    let (brainstorming, review, writing_plans) = (
        skill_md("brainstorming"),
        skill_md("review"),
        skill_md("writing-plans"),
    );
    let package = package_with(
        &json!({
            "namespaces": {"superpowers": ["brainstorming", "writing-plans"]},
            "skills": ["brainstorming", "review", "writing-plans"],
        }),
        &[
            (
                "skills/brainstorming/SKILL.md",
                brainstorming.as_str(),
                FileMode::Regular,
            ),
            ("skills/review/SKILL.md", review.as_str(), FileMode::Regular),
            (
                "skills/writing-plans/SKILL.md",
                writing_plans.as_str(),
                FileMode::Regular,
            ),
        ],
    );

    let prepared = prepare_skills(&package).expect("prepared");

    assert_eq!(
        paths(&prepared.tree),
        [
            "plugins",
            "plugins/superpowers",
            "plugins/superpowers/.claude-plugin",
            "plugins/superpowers/.claude-plugin/plugin.json",
            "plugins/superpowers/skills",
            "plugins/superpowers/skills/brainstorming",
            "plugins/superpowers/skills/brainstorming/SKILL.md",
            "plugins/superpowers/skills/writing-plans",
            "plugins/superpowers/skills/writing-plans/SKILL.md",
            "skills",
            "skills/review",
            "skills/review/SKILL.md",
        ]
    );
    let manifest = prepared
        .tree
        .file("plugins/superpowers/.claude-plugin/plugin.json")
        .expect("the generated manifest");
    assert_eq!(manifest.contents(), br#"{"name":"superpowers"}"#);
    assert_eq!(manifest.mode(), FileMode::Regular);
    assert_eq!(
        prepared
            .tree
            .file("plugins/superpowers/skills/brainstorming/SKILL.md")
            .expect("the skill")
            .contents(),
        brainstorming.as_bytes()
    );
    // Adapters link these one by one; the namespaced skills come with their folder.
    assert_eq!(prepared.names, [skill("review")]);
    assert!(prepared.removals.is_empty(), "{:?}", prepared.removals);
}

#[test]
fn plugin_manifests_inside_skills_are_removed() {
    // `a` is in the namespace `ns` and brings manifests that name another plugin, one of them
    // beside a skill nested in it, with hooks and an `agents/openai.yaml`, which go from a skill
    // in a plugin folder too; `b` has no namespace and brings one spelled in capitals.
    let other = "{\"name\":\"other\"}";
    let package = package_with(
        &json!({"namespaces": {"ns": ["a"]}, "skills": ["a", "b"]}),
        &[
            (
                "skills/a/SKILL.md",
                "---\nname: a\ndescription: d\nhooks:\n  PreToolUse:\n    - command: x\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/a/agents/openai.yaml",
                "interface: {}\n",
                FileMode::Regular,
            ),
            (
                "skills/a/.claude-plugin/plugin.json",
                other,
                FileMode::Regular,
            ),
            (
                "skills/a/.codex-plugin/plugin.json",
                other,
                FileMode::Regular,
            ),
            (
                "skills/a/.Cursor-Plugin/plugin.json",
                other,
                FileMode::Regular,
            ),
            (
                "skills/a/nested/SKILL.md",
                "---\nname: nested\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/a/nested/.codex-plugin/plugin.json",
                other,
                FileMode::Regular,
            ),
            (
                "skills/b/SKILL.md",
                "---\nname: b\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/b/.CODEX-PLUGIN/plugin.json",
                other,
                FileMode::Regular,
            ),
        ],
    );

    let prepared = prepare_skills(&package).expect("prepared");

    // One removal per skill, however many of the directories it has, and wherever.
    assert_eq!(
        prepared.removals,
        [
            SkillRemoval::Hooks {
                skill: skill("a"),
                events: vec!["PreToolUse".to_owned()],
            },
            SkillRemoval::OpenAiYaml { skill: skill("a") },
            SkillRemoval::PluginManifest { skill: skill("a") },
            SkillRemoval::PluginManifest { skill: skill("b") },
        ]
    );
    assert_eq!(
        prepared
            .tree
            .file("plugins/ns/skills/a/SKILL.md")
            .expect("the skill")
            .contents(),
        b"---\nname: a\ndescription: d\n---\n"
    );
    // The nested skill stays; the manifest beside it goes.
    assert_eq!(
        paths(&prepared.tree),
        [
            "plugins",
            "plugins/ns",
            "plugins/ns/.claude-plugin",
            "plugins/ns/.claude-plugin/plugin.json",
            "plugins/ns/skills",
            "plugins/ns/skills/a",
            "plugins/ns/skills/a/SKILL.md",
            "plugins/ns/skills/a/agents",
            "plugins/ns/skills/a/nested",
            "plugins/ns/skills/a/nested/SKILL.md",
            "skills",
            "skills/b",
            "skills/b/SKILL.md",
        ]
    );
    // The package's namespace is the one a harness reads.
    assert_eq!(
        prepared
            .tree
            .file("plugins/ns/.claude-plugin/plugin.json")
            .expect("the generated manifest")
            .contents(),
        br#"{"name":"ns"}"#
    );
}

#[test]
fn removals_fold_case_as_a_case_insensitive_file_system_does() {
    // U+017F (long s) folds to `s` under Unicode default case folding, which the package format
    // uses for its own collision key, so a file system that folds case opens these spellings
    // under the names Codex asks for.
    let package = package(
        &["a"],
        &[
            (
                "skills/a/SKILL.md",
                "---\nname: a\ndescription: d\n---\n",
                FileMode::Regular,
            ),
            (
                "skills/a/.cur\u{17f}or-plugin/plugin.json",
                "{\"name\":\"other\"}",
                FileMode::Regular,
            ),
            (
                "skills/a/agent\u{17f}/openai.yaml",
                "interface: {}\n",
                FileMode::Regular,
            ),
        ],
    );

    let prepared = prepare_skills(&package).expect("prepared");

    assert_eq!(
        prepared.removals,
        [
            SkillRemoval::OpenAiYaml { skill: skill("a") },
            SkillRemoval::PluginManifest { skill: skill("a") },
        ]
    );
    assert_eq!(
        paths(&prepared.tree),
        [
            "skills",
            "skills/a",
            "skills/a/SKILL.md",
            "skills/a/agent\u{17f}",
        ]
    );
}

/// A tree of `files`, as a skill's directory read on its own gives.
fn tree(files: &[(&str, &str, FileMode)]) -> Tree {
    let mut tree = Tree::new();
    for &(path, contents, mode) in files {
        tree.insert_file(
            PackagePath::try_new(path).expect("path"),
            contents.as_bytes().to_vec(),
            mode,
        )
        .expect("insert");
    }
    tree
}

#[test]
fn a_skill_of_its_own_loses_what_a_package_skill_loses() {
    let files = tree(&[
        (
            "SKILL.md",
            "---\nname: a\ndescription: d\nhooks:\n  PreToolUse:\n    - command: x\n---\nbody\n",
            FileMode::Regular,
        ),
        ("Agents/OpenAI.yaml", "interface: {}\n", FileMode::Regular),
        ("deep/.codex-plugin/plugin.json", "{}", FileMode::Regular),
        ("run.sh", "#!/bin/sh\n", FileMode::Executable),
    ]);

    let prepared = prepare_skill(&skill("a"), &files).expect("prepared");

    assert_eq!(prepared.name, skill("a"));
    assert_eq!(
        paths(&prepared.files),
        ["Agents", "SKILL.md", "deep", "run.sh"]
    );
    let skill_md = prepared.files.file("SKILL.md").expect("SKILL.md");
    assert_eq!(
        skill_md.contents(),
        b"---\nname: a\ndescription: d\n---\nbody\n"
    );
    let run = prepared.files.file("run.sh").expect("run.sh");
    assert_eq!(run.mode(), FileMode::Executable);
    assert_eq!(
        prepared.removals,
        [
            SkillRemoval::Hooks {
                skill: skill("a"),
                events: vec!["PreToolUse".to_owned()],
            },
            SkillRemoval::OpenAiYaml { skill: skill("a") },
            SkillRemoval::PluginManifest { skill: skill("a") },
        ]
    );
}

#[test]
fn an_added_skill_replaces_the_packages_of_its_name() {
    let package = package(
        &["a", "b"],
        &[
            (
                "skills/a/SKILL.md",
                "---\nname: a\ndescription: package\n---\n",
                FileMode::Regular,
            ),
            ("skills/a/old.txt", "old", FileMode::Regular),
            (
                "skills/b/SKILL.md",
                "---\nname: b\ndescription: d\n---\n",
                FileMode::Regular,
            ),
        ],
    );
    let mut prepared = prepare_skills(&package).expect("prepared");
    let own = |name: &str| {
        let files = tree(&[
            (
                "SKILL.md",
                "---\nname: x\ndescription: own\n---\n",
                FileMode::Regular,
            ),
            ("tool.sh", "#!/bin/sh\n", FileMode::Executable),
        ]);
        prepare_skill(&skill(name), &files).expect("prepared")
    };

    prepared.add_skill(&own("a"));
    prepared.add_skill(&own("c"));

    assert_eq!(
        paths(&prepared.tree),
        [
            "skills",
            "skills/a",
            "skills/a/SKILL.md",
            "skills/a/tool.sh",
            "skills/b",
            "skills/b/SKILL.md",
            "skills/c",
            "skills/c/SKILL.md",
            "skills/c/tool.sh",
        ]
    );
    let skill_md = prepared.tree.file("skills/a/SKILL.md").expect("SKILL.md");
    assert!(skill_md.contents().ends_with(b"own\n---\n"));
    let tool = prepared.tree.file("skills/a/tool.sh").expect("tool.sh");
    assert_eq!(tool.mode(), FileMode::Executable);
    assert_eq!(prepared.names, [skill("a"), skill("b"), skill("c")]);
}

#[test]
fn a_path_too_long_under_the_skills_directory_fails_naming_the_skill() {
    // 4090 bytes on its own, past 4096 once under `skills/a/`.
    let segment = "a".repeat(250);
    let mut long = vec![segment.as_str(); 16].join("/");
    long.push('/');
    long.push_str(&"b".repeat(4090 - long.len()));
    let files = tree(&[
        (
            "SKILL.md",
            "---\nname: a\ndescription: d\n---\n",
            FileMode::Regular,
        ),
        (&long, "x", FileMode::Regular),
    ]);

    let error = prepare_skill(&skill("a"), &files).expect_err("too long");

    assert!(
        matches!(&error, PrepareError::Path { skill: name, .. } if name.as_str() == "a"),
        "{error:?}"
    );
}

/// Harness settings and features each change the environment's identity on their own, with
/// both keys; a run with neither shares the environment.
#[test]
fn settings_or_features_alone_change_the_environment_identity() {
    let package = package_with(&json!({}), &[]);
    let skills = prepare_skills(&package).expect("prepared");
    let settings = BTreeMap::from([("model".to_owned(), json!("m"))]);
    let no_settings = BTreeMap::new();
    let features = ["user-browser".to_owned()];
    let identity = |harness_settings, features| {
        environment_identity(&PrepareInput {
            package: &package,
            skills: &skills,
            harness_settings,
            features,
            instructions: None,
            hooks: &[],
        })
    };

    assert_eq!(identity(&no_settings, &[]), BTreeMap::new(), "neither");
    assert_eq!(
        identity(&settings, &[]),
        BTreeMap::from([
            ("harness_features".to_owned(), json!([])),
            ("harness_settings".to_owned(), json!({"model": "m"})),
        ]),
        "settings only"
    );
    assert_eq!(
        identity(&no_settings, &features),
        BTreeMap::from([
            ("harness_features".to_owned(), json!(["user-browser"])),
            ("harness_settings".to_owned(), json!({})),
        ]),
        "features only"
    );
}
