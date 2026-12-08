//! A skill name and a namespace are used once in an agent.

use pandra_package::{Namespace, SkillName, Tree};
use pandra_project::{
    BaseReport, BaseSkill, BuildError, Definition, Fate, InheritedBase, LeftOut, Lockfile,
    OtherTable, OutsideReferences, Plugin, PluginSkill, SkillOrigin, check_names, skill_origins,
    table_excluding,
};
use pandra_protocol::ReservedEnv;

fn definition(text: &str) -> Definition {
    Definition::parse(text, &ReservedEnv::pandra()).expect("a definition")
}

fn namespace(text: &str) -> Namespace {
    text.parse().expect("a namespace")
}

/// A local plugin `name` with one empty skill directory for each of `skills`.
fn plugin(name: &str, skills: &[&str]) -> Plugin {
    let skills = skills
        .iter()
        .map(|skill| PluginSkill {
            name: skill.parse().expect("a skill name"),
            path: format!("skills/{skill}"),
            tree: Tree::new(),
            digest: Tree::new().digest(),
            refers_outside: OutsideReferences::default(),
        })
        .collect();
    Plugin {
        name: namespace(name),
        version: None,
        skills,
        left_out: LeftOut::default(),
        has_hooks: false,
        hooks_key: None,
        whole_digest: None,
        whole: None,
    }
}

const TWO_PLUGINS: &str = "name = \"agent\"\n\n[plugins.commit-commands]\npath = \"cc\"\n\n[plugins.git-helpers]\ngit = \"https://github.com/acme/plugins\"\npath = \"git-helpers\"\nexclude-skills = [\"push\"]\n";

#[test]
fn two_plugins_with_one_skill_name() {
    let definition = definition(TWO_PLUGINS);
    let lockfile = Lockfile::parse(&format!(
        "version = 1\n\n[[plugin]]\nname = \"git-helpers\"\ngit = \"https://github.com/acme/plugins\"\npath = \"git-helpers\"\nrevision = \"{}\"\nskills = [\n  {{ name = \"commit\", digest = \"{d}\" }},\n  {{ name = \"push\", digest = \"{d}\" }},\n]\n",
        "1".repeat(40),
        d = Tree::new().digest(),
    ))
    .expect("a lockfile");
    let local = [plugin("commit-commands", &["commit"])];
    let origins = skill_origins(&definition, &lockfile.plugins, &local, None);
    let error = check_names(&definition, &origins, None).expect_err("a duplicate");
    let BuildError::SkillDuplicate {
        name,
        first,
        second,
        fix,
    } = error
    else {
        panic!("{error:?}")
    };
    assert_eq!(name.as_str(), "commit");
    assert_eq!(first.qualified(&name), "commit-commands:commit");
    assert_eq!(first.shown(&name), "[plugins.commit-commands]");
    assert_eq!(first.line(), Some(3));
    assert_eq!(second.qualified(&name), "git-helpers:commit");
    assert_eq!(second.line(), Some(6));
    let fix = fix.expect("a fix");
    assert_eq!(fix.owner, "git-helpers");
    assert_eq!(
        fix.table,
        "[plugins.git-helpers]\ngit = \"https://github.com/acme/plugins\"\npath = \"git-helpers\"\nexclude-skills = [\"push\", \"commit\"]"
    );
    let other = fix.other.expect("the other plugin");
    assert_eq!(other.owner, "commit-commands");
    assert_eq!(other.header, "[plugins.commit-commands]");
}

const OWN_AND_PLUGIN: &str = "name = \"agent\"\n\n[skills.commit]\npath = \"skills/commit\"\n\n[plugins.demo]\npath = \"p\"\n";

#[test]
fn an_own_skill_and_a_plugin_skill() {
    let definition = definition(OWN_AND_PLUGIN);
    let origins = skill_origins(&definition, &[], &[plugin("demo", &["commit"])], None);
    let error = check_names(&definition, &origins, None).expect_err("a duplicate");
    let BuildError::SkillDuplicate {
        name,
        first,
        second,
        fix,
    } = error
    else {
        panic!("{error:?}")
    };
    assert!(matches!(first, SkillOrigin::Own { .. }), "{first:?}");
    assert_eq!(first.qualified(&name), "commit");
    assert_eq!(first.shown(&name), "[skills.commit]");
    assert_eq!(first.line(), Some(3));
    assert!(matches!(second, SkillOrigin::Plugin { .. }), "{second:?}");
    let fix = fix.expect("a fix");
    assert_eq!(fix.owner, "demo");
    assert_eq!(
        fix.table,
        "[plugins.demo]\npath = \"p\"\nexclude-skills = [\"commit\"]"
    );
    assert_eq!(fix.other, None);
}

#[test]
fn an_excluded_skill_does_not_clash() {
    let definition = definition(&format!("{OWN_AND_PLUGIN}exclude-skills = [\"commit\"]\n"));
    let origins = skill_origins(&definition, &[], &[plugin("demo", &["commit"])], None);
    assert!(matches!(check_names(&definition, &origins, None), Ok(())));
}

#[test]
fn the_first_duplicate_in_name_order_is_reported() {
    let definition = definition(
        "name = \"agent\"\n\n[plugins.one]\npath = \"one\"\n\n[plugins.two]\npath = \"two\"\n",
    );
    let local = [plugin("one", &["b", "a"]), plugin("two", &["a", "b"])];
    let origins = skill_origins(&definition, &[], &local, None);
    let error = check_names(&definition, &origins, None).expect_err("a duplicate");
    assert!(
        matches!(&error, BuildError::SkillDuplicate { name, .. } if name.as_str() == "a"),
        "{error:?}"
    );
}

#[test]
fn an_added_source_has_no_fix() {
    let definition = definition("name = \"agent\"\n\n[skills.x]\npath = \"skills/x\"\n");
    let n: SkillName = "x".parse().expect("a skill name");
    let location = definition.skills()[0].location;
    let origins = [
        (n.clone(), SkillOrigin::Own { location }),
        (
            n.clone(),
            SkillOrigin::Added {
                source: "./skills/x".to_owned(),
            },
        ),
    ];
    let error = check_names(&definition, &origins, None).expect_err("a duplicate");
    let BuildError::SkillDuplicate { second, fix, .. } = error else {
        panic!("{error:?}")
    };
    assert_eq!(fix, None);
    assert_eq!(second.shown(&n), "./skills/x");
}

#[test]
fn a_quoted_table_name() {
    let definition = definition("name = \"agent\"\n\n[plugins.\"a.b\"]\npath = \"p\"\n");
    let n: SkillName = "x".parse().expect("a skill name");
    assert_eq!(
        table_excluding(&definition.plugins()[0], &n),
        "[plugins.\"a.b\"]\npath = \"p\"\nexclude-skills = [\"x\"]"
    );
}

#[test]
fn a_table_with_skills_leaves_the_name_out_of_them() {
    let definition =
        definition("name = \"agent\"\n\n[plugins.demo]\npath = \"p\"\nskills = [\"x\", \"y\"]\n");
    let n: SkillName = "x".parse().expect("a skill name");
    assert_eq!(
        table_excluding(&definition.plugins()[0], &n),
        "[plugins.demo]\npath = \"p\"\nskills = [\"y\"]"
    );
    let local = [plugin("demo", &["x", "y", "z"])];
    let names: Vec<String> = skill_origins(&definition, &[], &local, None)
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(names, ["x", "y"]);
}

#[test]
fn skill_origins_reads_no_content() {
    assert_eq!(skill_origins(&definition(TWO_PLUGINS), &[], &[], None), []);
}

#[test]
fn plugin_names_that_differ_only_in_case() {
    let definition = definition(
        "name = \"agent\"\n\n[plugins.Demo]\npath = \"a\"\n\n[plugins.demo]\npath = \"b\"\n",
    );
    let local = [plugin("Demo", &["x"]), plugin("demo", &["y"])];
    let origins = skill_origins(&definition, &[], &local, None);
    let error = check_names(&definition, &origins, None).expect_err("one namespace");
    let BuildError::NamespaceDuplicate { first, second } = error else {
        panic!("{error:?}")
    };
    assert_eq!(first.namespace.as_str(), "Demo");
    assert_eq!(first.table, "[plugins.Demo]");
    assert_eq!(first.location.line, 3);
    assert_eq!(second.namespace.as_str(), "demo");
    assert_eq!(second.table, "[plugins.demo]");
    assert_eq!(second.location.line, 6);
}

/// A report of a base named `core` whose skills are `skills`, each a name, a namespace, and a
/// fate.
fn base_report(skills: &[(&str, Option<&str>, Fate)]) -> BaseReport {
    BaseReport {
        name: "core".parse().expect("an agent name"),
        instructions: None,
        own_instructions: 0,
        prompt: None,
        skills: skills
            .iter()
            .map(|(name, namespace, fate)| BaseSkill {
                name: name.parse().expect("a skill name"),
                namespace: namespace.map(namespace_of),
                fate: fate.clone(),
            })
            .collect(),
        mcp_servers: Vec::new(),
        env: Vec::new(),
        hooks: Vec::new(),
    }
}

fn namespace_of(text: &str) -> Namespace {
    namespace(text)
}

/// Checks the names of `definition`, whose base `report` describes, beside its local plugins.
fn check_with_base(
    definition: &Definition,
    report: &BaseReport,
    local: &[Plugin],
) -> Result<(), BuildError> {
    let base = InheritedBase {
        report,
        location: definition.base().expect("a base").location,
    };
    let origins = skill_origins(definition, &[], local, Some(base));
    check_names(definition, &origins, Some(base))
}

const BASE_AND_PLUGIN: &str =
    "name = \"agent\"\n\n[base]\npath = \"../core\"\n\n[plugins.git-helpers]\npath = \"gh\"\n";

#[test]
fn a_base_skill_against_a_plugin_skill() {
    let definition = definition(BASE_AND_PLUGIN);
    let report = base_report(&[("commit", None, Fate::Inherited)]);
    let error = check_with_base(&definition, &report, &[plugin("git-helpers", &["commit"])])
        .expect_err("a duplicate");
    let BuildError::SkillDuplicate {
        name,
        first,
        second,
        fix,
    } = error
    else {
        panic!("{error:?}")
    };
    assert!(matches!(first, SkillOrigin::Base { .. }), "{first:?}");
    assert_eq!(first.shown(&name), "[base]");
    assert_eq!(first.qualified(&name), "commit");
    assert_eq!(first.line(), Some(3));
    assert!(matches!(second, SkillOrigin::Plugin { .. }), "{second:?}");
    let fix = fix.expect("a fix");
    assert_eq!(fix.owner, "git-helpers");
    assert_eq!(
        fix.other,
        Some(OtherTable {
            owner: "the base".to_owned(),
            header: "[base]".to_owned(),
        })
    );
}

#[test]
fn a_replaced_base_skill_does_not_clash() {
    let definition = definition(BASE_AND_PLUGIN);
    let replaced = Fate::Replaced {
        table: "[plugins.git-helpers]".to_owned(),
        location: definition.plugins()[0].location,
    };
    let report = base_report(&[("review", None, replaced)]);
    assert!(matches!(
        check_with_base(&definition, &report, &[plugin("git-helpers", &["review"])]),
        Ok(())
    ));
}

#[test]
fn a_base_namespace_in_another_case() {
    let definition = definition(
        "name = \"agent\"\n\n[base]\npath = \"../core\"\n\n[plugins.superpowers]\npath = \"sp\"\n",
    );
    let local = [plugin("superpowers", &["writing-plans"])];
    let report = base_report(&[("brainstorming", Some("Superpowers"), Fate::Inherited)]);
    let error = check_with_base(&definition, &report, &local).expect_err("one namespace");
    let BuildError::NamespaceDuplicate { first, second } = error else {
        panic!("{error:?}")
    };
    assert_eq!(first.table, "[plugins.superpowers]");
    assert_eq!(first.namespace.as_str(), "superpowers");
    assert_eq!(second.table, "[base]");
    assert_eq!(second.namespace.as_str(), "Superpowers");
    assert_eq!(second.location.line, 3);

    let replaced = Fate::Replaced {
        table: "[plugins.superpowers]".to_owned(),
        location: definition.plugins()[0].location,
    };
    let report = base_report(&[("brainstorming", Some("superpowers"), replaced)]);
    assert!(matches!(
        check_with_base(&definition, &report, &local),
        Ok(())
    ));
}
