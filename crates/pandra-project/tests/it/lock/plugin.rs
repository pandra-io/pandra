//! Plugins and the base plugin: matching, planning, selecting, and building them.

use pandra_package::{Component, Dependency, Materialized, SkillName};
use pandra_project::{
    BasePlan, BuildError, Built, ComponentRef, ComponentSelector, Definition, ExternalContent,
    LockChange, LockMode, Lockfile, PluginError, SelectError, apply_plugins, component_labels,
    plan_base, plan_plugins, select_components, staleness,
};

use super::{Fixture, REV_A, REV_B, definition, lockfile, name, skill_dir};
use crate::lockfile::{BASE_LOCK, PLUGIN_LOCK};

/// The `[plugins.superpowers]` table `PLUGIN_LOCK` pins, with `tag` and the lines in `extra`.
fn superpowers(tag: &str, extra: &str) -> Definition {
    definition(&format!(
        "name = \"a\"\n[plugins.superpowers]\ngit = \"https://github.com/obra/superpowers\"\ntag = \"{tag}\"\n{extra}"
    ))
}

fn plugin(text: &str) -> ComponentRef {
    ComponentRef::Plugin {
        name: text.parse().expect("a namespace"),
    }
}

#[test]
fn a_plugin_is_matched_by_name() {
    let locked = lockfile(PLUGIN_LOCK);
    assert_eq!(
        staleness(&superpowers("v7.0.2", ""), Some(&locked)).changes,
        []
    );
    assert_eq!(
        staleness(&superpowers("v7.0.3", ""), Some(&locked)).changes,
        [LockChange::Changed {
            component: plugin("superpowers"),
            field: "tag",
            declared: Some("v7.0.3".to_owned()),
            locked: Some("v7.0.2".to_owned()),
        }]
    );
    let excluding = superpowers("v7.0.2", "exclude-skills = [\"brainstorming\"]\n");
    assert_eq!(staleness(&excluding, Some(&locked)).changes, []);
    assert_eq!(
        staleness(&definition("name = \"a\"\n"), Some(&locked)).changes,
        [LockChange::Unused {
            component: plugin("superpowers")
        }]
    );
    assert_eq!(
        staleness(&superpowers("v7.0.2", ""), None).changes,
        [LockChange::Missing {
            component: plugin("superpowers")
        }]
    );
    let elsewhere = definition(
        "name = \"a\"\n[plugins.superpowers]\ngit = \"https://github.com/other/superpowers\"\ntag = \"v7.0.2\"\n",
    );
    assert_eq!(
        staleness(&elsewhere, Some(&locked)).changes,
        [
            LockChange::Unused {
                component: plugin("superpowers")
            },
            LockChange::Missing {
                component: plugin("superpowers")
            },
        ]
    );
    let plan = plan_plugins(&elsewhere, Some(&locked), &LockMode::Sync);
    assert_eq!(plan.dropped, ["superpowers".parse().expect("a namespace")]);
    let [to_resolve] = plan.resolve.as_slice() else {
        panic!("one plugin to resolve: {plan:?}")
    };
    assert_eq!(to_resolve.previous, None);
}

#[test]
fn plugins_are_planned() {
    let locked = lockfile(PLUGIN_LOCK);
    let definition = superpowers("v7.0.2", "");
    let superpowers_name: pandra_package::Namespace = "superpowers".parse().expect("a namespace");
    let sync = plan_plugins(&definition, Some(&locked), &LockMode::Sync);
    assert_eq!(sync.keep, std::slice::from_ref(&superpowers_name));
    assert_eq!(sync.resolve, []);
    let upgrade = plan_plugins(&definition, Some(&locked), &LockMode::Upgrade(None));
    assert_eq!(upgrade.keep, []);
    let [to_resolve] = upgrade.resolve.as_slice() else {
        panic!("one plugin to resolve: {upgrade:?}")
    };
    assert_eq!(to_resolve.previous.as_ref(), locked.plugins.first());
    let selected = plan_plugins(
        &definition,
        Some(&locked),
        &LockMode::Upgrade(Some(ComponentSelector::Plugin("superpowers".into()))),
    );
    assert_eq!(selected.resolve.len(), 1, "{selected:?}");
    let other = plan_plugins(
        &definition,
        Some(&locked),
        &LockMode::Upgrade(Some(ComponentSelector::Skill("x".into()))),
    );
    assert_eq!(other.keep, [superpowers_name]);
    assert_eq!(other.resolve, []);
}

#[test]
fn select_a_plugin() {
    let definition = definition(
        "name = \"a\"\n[plugins.superpowers]\ngit = \"https://github.com/obra/superpowers\"\n[plugins.demo]\npath = \"p\"\n",
    );
    assert_eq!(
        select_components(
            &definition,
            &ComponentSelector::Plugin("superpowers".into())
        ),
        Ok(vec![plugin("superpowers")])
    );
    assert_eq!(
        select_components(&definition, &ComponentSelector::Plugin("demo".into())),
        Ok(vec![plugin("demo")])
    );
    assert_eq!(
        select_components(&definition, &ComponentSelector::Plugin("nope".into())),
        Err(SelectError::NotFound {
            selector: "nope".to_owned(),
            available: vec!["demo".to_owned(), "superpowers".to_owned()],
        })
    );
}

#[test]
fn a_plugin_named_without_its_flag_is_selected() {
    let definition = definition(
        "name = \"a\"\n[skills.review]\npath = \"demo\"\n[plugins.demo]\npath = \"p\"\n",
    );
    // The key comes before the skill's source of the same text, which a path still selects.
    assert_eq!(
        select_components(&definition, &ComponentSelector::Skill("demo".into())),
        Ok(vec![plugin("demo")])
    );
    assert_eq!(
        select_components(&definition, &ComponentSelector::Skill("./demo".into())),
        Ok(vec![ComponentRef::Skill {
            name: name("review")
        }])
    );
}

#[test]
fn a_skill_and_a_plugin_of_one_name_make_it_ambiguous() {
    let definition = definition(
        "name = \"a\"\n[skills.demo]\npath = \"skills/demo\"\n[plugins.demo]\npath = \"p\"\n",
    );
    assert_eq!(
        select_components(&definition, &ComponentSelector::Skill("demo".into())),
        Err(SelectError::Ambiguous {
            selector: "demo".to_owned(),
            candidates: vec!["demo: skills/demo".to_owned(), "plugin demo".to_owned()],
        })
    );
}

#[test]
fn component_labels_list_plugins() {
    let definition = definition(
        "name = \"a\"\n[plugins.superpowers]\ngit = \"https://github.com/obra/superpowers\"\n[plugins.demo]\npath = \"p\"\n",
    );
    let labels = component_labels(&definition);
    assert_eq!(
        labels[labels.len() - 2..],
        [
            (plugin("superpowers"), "plugin superpowers".to_owned()),
            (plugin("demo"), "plugin demo".to_owned()),
        ]
    );
}

#[test]
fn component_labels_list_the_base() {
    for (base, label) in [
        ("path = \"../base\"", "base ../base"),
        (
            "oci = \"ghcr.io/acme/reviewer:1.2.0\"",
            "base ghcr.io/acme/reviewer:1.2.0",
        ),
    ] {
        let definition = definition(&format!(
            "name = \"a\"\n[skills.tdd]\npath = \"s\"\n[plugins.demo]\npath = \"p\"\n[base]\n{base}\n"
        ));
        let labels = component_labels(&definition);
        assert_eq!(
            labels[labels.len() - 2..],
            [
                (plugin("demo"), "plugin demo".to_owned()),
                (ComponentRef::Base, label.to_owned()),
            ],
            "{label}"
        );
    }
}

#[test]
fn a_local_plugin_needs_no_entry() {
    let definition = definition("name = \"a\"\n[plugins.demo]\npath = \"p\"\n");
    assert_eq!(staleness(&definition, None).changes, []);
    for mode in [
        LockMode::Sync,
        LockMode::Upgrade(None),
        LockMode::Upgrade(Some(ComponentSelector::Plugin("demo".into()))),
    ] {
        let plan = plan_plugins(&definition, None, &mode);
        assert_eq!(
            (plan.keep, plan.resolve, plan.dropped),
            (Vec::new(), Vec::new(), Vec::new()),
            "{mode:?}"
        );
    }
}

#[test]
fn apply_keeps_and_replaces() {
    let locked = lockfile(PLUGIN_LOCK);
    let respelled = definition(
        "name = \"a\"\n[plugins.superpowers]\ngit = \"https://github.com/obra/superpowers.git\"\ntag = \"v7.0.2\"\n",
    );
    let plan = plan_plugins(&respelled, Some(&locked), &LockMode::Sync);
    let kept = apply_plugins(&respelled, Some(&locked), &plan, Vec::new());
    let [entry] = kept.as_slice() else {
        panic!("one entry: {kept:?}")
    };
    assert_eq!(entry.source, respelled.plugins()[0].source);
    assert_eq!(entry.skills, locked.plugins[0].skills);

    let upgrade = plan_plugins(&respelled, Some(&locked), &LockMode::Upgrade(None));
    let mut resolved = locked.plugins[0].clone();
    resolved.revision = Some(REV_B.to_owned());
    let replaced = apply_plugins(&respelled, Some(&locked), &upgrade, vec![resolved.clone()]);
    assert_eq!(replaced, [resolved]);

    let without = definition("name = \"a\"\n");
    let dropped = plan_plugins(&without, Some(&locked), &LockMode::Sync);
    assert_eq!(
        apply_plugins(&without, Some(&locked), &dropped, Vec::new()),
        []
    );
}

const SKILL_A: &str = "---\nname: a\ndescription: A.\n---\nA\n";
const SKILL_B: &str = "---\nname: b\ndescription: B.\n---\nB\n";
const REVIEW: &str = "---\nname: review\ndescription: R.\n---\nR\n";

/// A project with the own skill `review` and the local Claude Code plugin `demo` (skills `a`
/// and `b`, one command) at `p`, declared by `plugin_table`.
fn local_plugin_project(plugin_table: &str) -> Fixture {
    Fixture::new(
        &format!("name = \"agent\"\n\n[skills.review]\npath = \"skills/review\"\n\n{plugin_table}"),
        "version = 1\n",
        &[
            ("skills/review/SKILL.md", REVIEW),
            ("p/.claude-plugin/plugin.json", r#"{"name":"demo"}"#),
            ("p/skills/a/SKILL.md", SKILL_A),
            ("p/skills/a/notes.md", "n"),
            ("p/skills/b/SKILL.md", SKILL_B),
            ("p/commands/x.md", "x"),
        ],
    )
}

/// The manifest's namespaces, as strings.
fn namespaces_of(built: &Built) -> Vec<(String, Vec<String>)> {
    built
        .package
        .manifest()
        .namespaces
        .iter()
        .map(|(namespace, skills)| {
            (
                namespace.to_string(),
                skills.iter().map(ToString::to_string).collect(),
            )
        })
        .collect()
}

#[test]
fn a_local_plugin_brings_its_skills_under_its_namespace() {
    let fixture = local_plugin_project("[plugins.demo]\npath = \"p\"\nexclude-skills = [\"b\"]\n");
    let built = fixture.build(&ExternalContent::none()).expect("a package");
    let manifest = built.package.manifest();
    let names: Vec<&str> = manifest.skills.iter().map(SkillName::as_str).collect();
    assert_eq!(names, ["a", "review"]);
    assert_eq!(
        namespaces_of(&built),
        [("demo".to_owned(), vec!["a".to_owned()])]
    );
    let tree = built.package.tree();
    assert!(tree.file("skills/a/SKILL.md").is_some());
    assert!(tree.file("skills/a/notes.md").is_some());
    assert!(tree.get("skills/b").is_none());
    assert!(tree.get("commands").is_none());
    assert!(
        manifest
            .provenance
            .as_ref()
            .is_none_or(|provenance| provenance.dependencies.is_empty())
    );
}

#[test]
fn a_local_plugin_with_skills_takes_only_those() {
    let fixture = local_plugin_project("[plugins.demo]\npath = \"p\"\nskills = [\"b\"]\n");
    let built = fixture.build(&ExternalContent::none()).expect("a package");
    assert_eq!(
        namespaces_of(&built),
        [("demo".to_owned(), vec!["b".to_owned()])]
    );
    let tree = built.package.tree();
    assert!(tree.file("skills/b/SKILL.md").is_some());
    assert!(tree.get("skills/a").is_none());

    let fixture = local_plugin_project("[plugins.demo]\npath = \"p\"\nskills = []\n");
    let built = fixture.build(&ExternalContent::none()).expect("a package");
    assert_eq!(namespaces_of(&built), []);
}

#[test]
fn an_external_plugin_is_placed_with_provenance() {
    let (Materialized::Dir(tree_a), Materialized::Dir(tree_b)) = (skill_dir("a"), skill_dir("b"))
    else {
        panic!("skill directories")
    };
    let (digest_a, digest_b) = (tree_a.digest(), tree_b.digest());
    let fixture = Fixture::new(
        "name = \"agent\"\n[plugins.demo]\ngit = \"https://github.com/acme/plugins\"\npath = \"demo\"\ntag = \"v1\"\n",
        &format!(
            "version = 1\n\n[[plugin]]\nname = \"demo\"\ngit = \"https://github.com/acme/plugins\"\npath = \"demo\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\nskills = [\n  {{ name = \"a\", digest = \"{digest_a}\" }},\n  {{ name = \"b\", digest = \"{digest_b}\" }},\n]\n"
        ),
        &[],
    );
    let mut external = ExternalContent::none();
    external
        .insert_plugin(
            "demo".parse().expect("a namespace"),
            vec![(name("a"), tree_a), (name("b"), tree_b)],
            None,
        )
        .expect("within the limits");
    let built = fixture.build(&external).expect("a package");
    let tree = built.package.tree();
    assert!(tree.file("skills/a/SKILL.md").is_some());
    assert!(tree.file("skills/b/SKILL.md").is_some());
    assert_eq!(
        namespaces_of(&built),
        [("demo".to_owned(), vec!["a".to_owned(), "b".to_owned()])]
    );
    let dependencies = &built
        .package
        .manifest()
        .provenance
        .as_ref()
        .expect("provenance")
        .dependencies;
    assert_eq!(dependencies.len(), 2, "{dependencies:?}");
    assert_eq!(
        dependencies[0],
        Dependency {
            component: Component::Skill,
            name: Some(name("a")),
            index: None,
            plugin: None,
            uri: "git+https://github.com/acme/plugins".to_owned(),
            revision: Some(REV_A.to_owned()),
            path: Some("demo".to_owned()),
            digest: digest_a,
        }
    );
}

#[test]
fn a_plugin_missing_from_the_content_fails() {
    let fixture = Fixture::new(
        "name = \"agent\"\n[plugins.demo]\ngit = \"https://github.com/acme/plugins\"\npath = \"demo\"\ntag = \"v1\"\n",
        &format!(
            "version = 1\n\n[[plugin]]\nname = \"demo\"\ngit = \"https://github.com/acme/plugins\"\npath = \"demo\"\ntag = \"v1\"\nrevision = \"{REV_A}\"\nskills = []\n"
        ),
        &[],
    );
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("no content");
    assert!(
        matches!(&error, BuildError::Plugin { table, source: PluginError::NotAPlugin, .. } if table.as_str() == "demo"),
        "{error:?}"
    );
}

#[test]
fn a_plugin_key_must_be_its_name() {
    let fixture = local_plugin_project("[plugins.other]\npath = \"p\"\n");
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("another name");
    assert!(
        matches!(&error, BuildError::PluginKeyMismatch { key, name, location }
            if key.as_str() == "other" && name.as_str() == "demo" && location.line == 6),
        "{error:?}"
    );
}

#[test]
fn an_excluded_skill_must_exist() {
    let fixture =
        local_plugin_project("[plugins.demo]\npath = \"p\"\nexclude-skills = [\"zzz\"]\n");
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("a missing name");
    assert!(
        matches!(&error, BuildError::ExcludedMissing { table, key: "exclude-skills", name, available, location }
            if table == "[plugins.demo]" && name == "zzz" && *available == ["a", "b"] && location.line == 8),
        "{error:?}"
    );
}

#[test]
fn a_skill_to_take_must_exist() {
    let fixture = local_plugin_project("[plugins.demo]\npath = \"p\"\nskills = [\"a\", \"zzz\"]\n");
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("a missing name");
    assert!(
        matches!(&error, BuildError::ExcludedMissing { table, key: "skills", name, location, .. }
            if table == "[plugins.demo]" && name == "zzz" && location.line == 8),
        "{error:?}"
    );
}

#[test]
fn a_directory_that_is_no_plugin_fails() {
    let fixture = Fixture::new(
        "name = \"agent\"\n[plugins.p]\npath = \"p\"\n",
        "version = 1\n",
        &[("p/README.md", "hi")],
    );
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("no plugin");
    assert!(
        matches!(
            &error,
            BuildError::Plugin {
                source: PluginError::NotAPlugin,
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_local_plugin_without_a_name_takes_its_directory_name() {
    let fixture = Fixture::new(
        "name = \"agent\"\n[plugins.p]\npath = \"p\"\n",
        "version = 1\n",
        &[("p/skills/a/SKILL.md", SKILL_A)],
    );
    let built = fixture.build(&ExternalContent::none()).expect("a package");
    assert_eq!(
        namespaces_of(&built),
        [("p".to_owned(), vec!["a".to_owned()])]
    );
}

#[test]
fn a_duplicate_name_fails_the_build() {
    let fixture = Fixture::new(
        "name = \"agent\"\n\n[skills.a]\npath = \"skills/a\"\n\n[plugins.demo]\npath = \"p\"\n",
        "version = 1\n",
        &[
            ("skills/a/SKILL.md", SKILL_A),
            ("p/.claude-plugin/plugin.json", r#"{"name":"demo"}"#),
            ("p/skills/a/SKILL.md", SKILL_A),
        ],
    );
    let error = fixture
        .build(&ExternalContent::none())
        .expect_err("a duplicate");
    assert!(
        matches!(&error, BuildError::SkillDuplicate { name, .. } if name.as_str() == "a"),
        "{error:?}"
    );
}

/// A second `[[plugin]]` entry of a name the definition uses is unused, as a second `[[skill]]`
/// entry is, so nothing in the lockfile escapes the comparison with `pandra.toml`.
#[test]
fn a_second_plugin_entry_of_one_name_is_unused() {
    let second = PLUGIN_LOCK
        .trim_start_matches("version = 1\n")
        .replace("obra/superpowers", "other/superpowers");
    let locked = lockfile(&format!("{PLUGIN_LOCK}{second}"));
    assert_eq!(locked.plugins.len(), 2);
    assert_eq!(
        staleness(&superpowers("v7.0.2", ""), Some(&locked)).changes,
        [LockChange::Unused {
            component: plugin("superpowers")
        }]
    );
}

/// The plugin of `BASE_LOCK`, as a definition declares it.
const TOOLS: &str = "[plugins.tools]\ngit = \"https://github.com/acme/tools\"\n";

/// The Git base of `BASE_LOCK` with `extra` keys, beside `TOOLS`.
fn git_base(tag: &str, extra: &str) -> Definition {
    definition(&format!(
        "name = \"a\"\n[base]\ngit = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"{tag}\"\n{extra}{TOOLS}"
    ))
}

#[test]
fn a_base_is_matched() {
    let locked = lockfile(BASE_LOCK);
    let changes = |definition: &Definition, lockfile: Option<&Lockfile>| {
        staleness(definition, lockfile).changes
    };
    assert_eq!(changes(&git_base("v1.2.0", ""), Some(&locked)), []);
    assert_eq!(
        changes(&git_base("v1.3.0", ""), Some(&locked)),
        [LockChange::Changed {
            component: ComponentRef::Base,
            field: "tag",
            declared: Some("v1.3.0".to_owned()),
            locked: Some("v1.2.0".to_owned()),
        }]
    );
    assert_eq!(
        changes(
            &git_base("v1.2.0", "exclude-skills = [\"legacy\"]\n"),
            Some(&locked)
        ),
        [],
        "the exclude- keys are applied at build time"
    );
    let without = definition(&format!("name = \"a\"\n{TOOLS}"));
    assert_eq!(
        changes(&without, Some(&locked)),
        [LockChange::Unused {
            component: ComponentRef::Base
        }]
    );
    let other = definition(&format!(
        "name = \"a\"\n[base]\ngit = \"https://github.com/acme/other\"\npath = \"reviewer\"\ntag = \"v1.2.0\"\n{TOOLS}"
    ));
    assert_eq!(
        changes(&other, Some(&locked)),
        [
            LockChange::Unused {
                component: ComponentRef::Base
            },
            LockChange::Missing {
                component: ComponentRef::Base
            }
        ],
        "an entry for another base"
    );
    let only_base = definition(
        "name = \"a\"\n[base]\ngit = \"https://github.com/acme/agents\"\npath = \"reviewer\"\ntag = \"v1.2.0\"\n",
    );
    assert_eq!(
        changes(&only_base, None),
        [LockChange::Missing {
            component: ComponentRef::Base
        }]
    );
    let local = definition("name = \"a\"\n[base]\npath = \"../base\"\n");
    assert_eq!(changes(&local, None), []);
}

/// An `oci` base is matched by its registry and repository, and its tag or digest is its pin.
#[test]
fn an_oci_base_is_matched() {
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let locked = lockfile(&format!(
        "version = 1\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\ndigest = \"{digest}\"\n"
    ));
    let changes = |reference: &str| {
        let definition = definition(&format!("name = \"a\"\n[base]\noci = \"{reference}\"\n"));
        staleness(&definition, Some(&locked)).changes
    };
    assert_eq!(changes("ghcr.io/acme/reviewer:1.2.0"), []);
    assert_eq!(
        changes("ghcr.io/acme/reviewer:1.3.0"),
        [LockChange::Changed {
            component: ComponentRef::Base,
            field: "oci",
            declared: Some("ghcr.io/acme/reviewer:1.3.0".to_owned()),
            locked: Some("ghcr.io/acme/reviewer:1.2.0".to_owned()),
        }]
    );
    assert_eq!(
        changes("ghcr.io/acme/other:1.2.0"),
        [
            LockChange::Unused {
                component: ComponentRef::Base
            },
            LockChange::Missing {
                component: ComponentRef::Base
            }
        ],
        "another repository on the same registry"
    );
}

#[test]
fn the_base_is_planned() {
    let locked = lockfile(BASE_LOCK);
    let git = git_base("v1.2.0", "");
    let plan = |definition: &Definition, lockfile: Option<&Lockfile>, mode: LockMode| {
        plan_base(definition, lockfile, &mode)
    };
    assert_eq!(plan(&git, Some(&locked), LockMode::Sync), BasePlan::Keep);
    assert_eq!(
        plan(&git, Some(&locked), LockMode::Upgrade(None)),
        BasePlan::Resolve
    );
    assert_eq!(
        plan(
            &git,
            Some(&locked),
            LockMode::Upgrade(Some(ComponentSelector::Base))
        ),
        BasePlan::Resolve
    );
    assert_eq!(
        plan(
            &git,
            Some(&locked),
            LockMode::Upgrade(Some(ComponentSelector::Plugin("tools".into())))
        ),
        BasePlan::Keep
    );
    assert_eq!(
        plan(&git_base("v1.3.0", ""), Some(&locked), LockMode::Sync),
        BasePlan::Resolve,
        "a changed tag"
    );
    assert_eq!(
        plan(&git, None, LockMode::Sync),
        BasePlan::Resolve,
        "no entry"
    );
    let none = definition("name = \"a\"\n");
    assert_eq!(
        plan(&none, Some(&locked), LockMode::Upgrade(None)),
        BasePlan::Absent
    );
    let local = definition("name = \"a\"\n[base]\npath = \"../base\"\n");
    assert_eq!(
        plan(
            &local,
            None,
            LockMode::Upgrade(Some(ComponentSelector::Base))
        ),
        BasePlan::Absent
    );
    let digest = "sha256:0000000000000000000000000000000000000000000000000000000000000001";
    let tagged = definition("name = \"a\"\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\n");
    let tagged_lock = lockfile(&format!(
        "version = 1\n\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\ndigest = \"{digest}\"\n"
    ));
    assert_eq!(
        plan(&tagged, Some(&tagged_lock), LockMode::Upgrade(None)),
        BasePlan::Resolve
    );
    for reference in [
        format!("ghcr.io/acme/reviewer@{digest}"),
        format!("ghcr.io/acme/reviewer:1.2.0@{digest}"),
    ] {
        let pinned = definition(&format!("name = \"a\"\n[base]\noci = \"{reference}\"\n"));
        let pinned_lock = lockfile(&format!(
            "version = 1\n\n[base]\noci = \"{reference}\"\ndigest = \"{digest}\"\n"
        ));
        for mode in [
            LockMode::Upgrade(None),
            LockMode::Upgrade(Some(ComponentSelector::Base)),
        ] {
            assert_eq!(
                plan(&pinned, Some(&pinned_lock), mode.clone()),
                BasePlan::Keep,
                "{reference} with {mode:?} never moves"
            );
        }
    }
}

#[test]
fn select_the_base() {
    for text in [
        "name = \"a\"\n[base]\noci = \"ghcr.io/acme/reviewer:1.2.0\"\n",
        "name = \"a\"\n[base]\npath = \"../base\"\n",
    ] {
        assert_eq!(
            select_components(&definition(text), &ComponentSelector::Base),
            Ok(vec![ComponentRef::Base]),
            "{text}"
        );
    }
    assert_eq!(
        select_components(&definition("name = \"a\"\n"), &ComponentSelector::Base),
        Err(SelectError::NoBase)
    );
}
