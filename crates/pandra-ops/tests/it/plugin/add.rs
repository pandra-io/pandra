//! Adding a plugin: the table and the lock it writes, adding it again, its previous pin, and what is refused.

use std::fs;

use crate::common::Fixture;
use pandra_ops::{AddRequest, AddSource};
use pandra_package::{FileMode, PackagePath};
use pandra_project::LockMode;
use pandra_protocol::{
    ComponentKind, ErrorCode, IssueCode, LeftOutKind, MarkedEntry, OutsideReference,
};

use pandra_project::GitRef;

use super::{
    SKILL_A, SKILL_A2, SKILL_B, add_plugin, allowed_tools, commit_plugin, define_on_base,
    definition, locked_skills, lockfile, main_branch, plugin_request, remove_sources, tag, tree_of,
    write_files,
};

#[tokio::test]
async fn add_plugin_writes_the_table_and_the_lock() {
    let fixture = Fixture::new();
    let commit = commit_plugin(&fixture);
    fixture.define("");
    let document = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");

    assert_eq!(
        definition(&fixture),
        format!(
            "name = \"agent\"\n\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\n",
            fixture.git_url()
        )
    );
    let lock = lockfile(&fixture);
    let [plugin] = lock.plugins.as_slice() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.version.as_deref(), Some("1.0.0"));
    assert_eq!(plugin.revision.as_deref(), Some(commit.as_str()));
    assert_eq!(locked_skills(&fixture), ["a", "b"]);
    assert_eq!(
        fixture.kept_sources(),
        2,
        "one stored directory for each skill"
    );

    let [report] = document.plugins.as_slice() else {
        panic!("one report")
    };
    assert_eq!(report.name, "demo");
    assert_eq!(report.now.version.as_deref(), Some("1.0.0"));
    assert_eq!(report.now.revision.as_deref(), Some(commit.as_str()));
    assert_eq!(report.now.git_ref.as_deref(), Some("refs/tags/plugin-v1"));
    assert_eq!(plugin.git_ref.as_deref(), Some("refs/tags/plugin-v1"));
    assert_eq!(report.previous, None);
    assert_eq!(report.skills, ["a", "b"]);
    assert_eq!(report.left_out[0].kind, LeftOutKind::Commands);
    assert_eq!(report.left_out[0].paths, ["commands/x.md"]);
    let servers: Vec<(&str, &str)> = report
        .mcp_servers
        .iter()
        .map(|server| (server.name.as_str(), server.runs.as_str()))
        .collect();
    assert_eq!(
        servers,
        [
            ("local", "node ${CLAUDE_PLUGIN_ROOT}/server.js"),
            ("playwright", "npx -y @playwright/mcp@latest")
        ]
    );
    assert_eq!(document.added[0].component, ComponentKind::Plugin);
    assert_eq!(document.added[0].name.as_deref(), Some("demo"));
    let tools: Vec<&str> = document
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(tools, ["demo:a", "demo:b"]);
    assert_eq!(document.skills[0].allowed_tools[0].value, "Bash(git:*)");
    assert!(document.skills[0].allowed_tools[0].new);
}

#[tokio::test]
async fn add_plugin_with_skill_selection() {
    struct Row {
        label: &'static str,
        request: fn(&Fixture) -> AddRequest,
        table_end: &'static str,
        excluded: &'static [&'static str],
        unlisted: &'static [&'static str],
    }
    let rows = [
        Row {
            label: "exclude-skills",
            request: |fixture| plugin_request(fixture, tag("plugin-v1"), &["b"]),
            table_end: "tag = \"plugin-v1\"\nexclude-skills = [\"b\"]\n",
            excluded: &["b"],
            unlisted: &[],
        },
        Row {
            label: "skills",
            request: |fixture| taking(fixture, tag("plugin-v1"), &["a"]),
            table_end: "tag = \"plugin-v1\"\nskills = [\"a\"]\n",
            excluded: &[],
            unlisted: &["b"],
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        commit_plugin(&fixture);
        fixture.define("");
        let document = add_plugin(&fixture, (row.request)(&fixture))
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", row.label));

        let toml = definition(&fixture);
        assert!(toml.ends_with(row.table_end), "{}: {toml}", row.label);
        assert_eq!(locked_skills(&fixture), ["a", "b"], "{}", row.label);
        let [report] = document.plugins.as_slice() else {
            panic!("{}: one report", row.label)
        };
        assert_eq!(report.skills, ["a"], "{}", row.label);
        assert_eq!(report.excluded, row.excluded, "{}", row.label);
        assert_eq!(report.unlisted, row.unlisted, "{}", row.label);
        let tools: Vec<&str> = document
            .skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        assert_eq!(tools, ["demo:a"], "{}", row.label);
    }
}

/// A request that takes `skills` of the plugin, and no others.
fn taking(fixture: &Fixture, git_ref: GitRef, skills: &[&str]) -> AddRequest {
    AddRequest {
        skills: skills.iter().map(|name| (*name).to_owned()).collect(),
        ..plugin_request(fixture, git_ref, &[])
    }
}

/// A request for the local plugin at `./p`, taking `skills` when non-empty.
fn local_plugin_request(skills: &[&str]) -> AddRequest {
    AddRequest {
        source: AddSource::Input {
            text: "./p".to_owned(),
            path: None,
            git_ref: None,
        },
        kind: ComponentKind::Plugin,
        skills: skills.iter().map(|name| (*name).to_owned()).collect(),
        exclude_skills: Vec::new(),
        no_hooks: false,
    }
}

/// `--skill` and `--exclude-skill` each add to the table's list of their kind, and replace a
/// list of the other kind; a name given twice is written once.
#[tokio::test]
async fn named_skills_add_to_the_list_of_their_kind() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    // Each step with the table's end and the skills its report shows as taken; a step that
    // changes only the list at the same pin still reports the table updated, and no change
    // reports nothing.
    let steps: [(AddRequest, &str, Option<&[&str]>); 5] = [
        (
            plugin_request(&fixture, tag("plugin-v1"), &["b", "b"]),
            "exclude-skills = [\"b\"]\n",
            Some(&["a"]),
        ),
        (
            taking(&fixture, tag("plugin-v1"), &["a"]),
            "skills = [\"a\"]\n",
            Some(&["a"]),
        ),
        (
            taking(&fixture, tag("plugin-v1"), &["b"]),
            "skills = [\"a\", \"b\"]\n",
            Some(&["a", "b"]),
        ),
        (
            plugin_request(&fixture, tag("plugin-v1"), &[]),
            "skills = [\"a\", \"b\"]\n",
            None,
        ),
        (
            plugin_request(&fixture, tag("plugin-v1"), &["a", "a"]),
            "exclude-skills = [\"a\"]\n",
            Some(&["b"]),
        ),
    ];
    for (index, (request, table_end, taken)) in steps.into_iter().enumerate() {
        let shown = format!("{request:?}");
        let document = add_plugin(&fixture, request).await.expect("added");
        let toml = definition(&fixture);
        assert!(
            toml.ends_with(&format!("tag = \"plugin-v1\"\n{table_end}")),
            "{shown}: {toml}"
        );
        let reported: Option<Vec<&str>> = (document.plugins.iter())
            .find(|report| report.name == "demo")
            .map(|report| report.skills.iter().map(String::as_str).collect());
        assert_eq!(reported.as_deref(), taken, "{shown}");
        let updated = index > 0 && taken.is_some();
        assert_eq!(document.updated.len(), usize::from(updated), "{shown}");
    }
}

#[tokio::test]
async fn a_new_skill_a_table_does_not_name_is_listed_and_not_taken() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, taking(&fixture, tag("plugin-v1"), &["a"]))
        .await
        .expect("added");
    fixture.repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    fixture.repo.commit_all("plugin v2");
    fixture.repo.git(&["tag", "plugin-v2"]);

    let document = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v2"), &[]))
        .await
        .expect("updated");

    assert!(
        definition(&fixture).ends_with("skills = [\"a\"]\n"),
        "{}",
        definition(&fixture)
    );
    let [report] = document.plugins.as_slice() else {
        panic!("one report")
    };
    assert_eq!(report.skills, ["a"]);
    assert_eq!(report.added, ["c"]);
    assert_eq!(report.unlisted, ["b", "c"]);
    assert_eq!(locked_skills(&fixture), ["a", "b", "c"]);
}

#[tokio::test]
async fn skill_names_that_cannot_be_written_are_usage_errors() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    let before = definition(&fixture);
    let both = AddRequest {
        exclude_skills: vec!["b".to_owned()],
        no_hooks: false,
        ..taking(&fixture, tag("plugin-v1"), &["a"])
    };
    for (request, text) in [
        (both, "cannot be given together"),
        (taking(&fixture, tag("plugin-v1"), &["*"]), "--skill '*'"),
    ] {
        let error = add_plugin(&fixture, request)
            .await
            .expect_err("a usage error");
        assert_eq!(error.code(), ErrorCode::UsageError);
        assert!(error.to_string().contains(text), "{error}");
        assert_eq!(definition(&fixture), before);
    }
}

#[tokio::test]
async fn adding_it_again_at_another_tag_updates_in_place() {
    let fixture = Fixture::new();
    let first = commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &["b"]))
        .await
        .expect("added");
    let repo = &fixture.repo;
    repo.write(
        "plugins/demo/skills/a/SKILL.md",
        b"---\nname: a\ndescription: A.\n---\nA2\n",
    );
    repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    repo.commit_all("plugin v2");
    repo.git(&["tag", "plugin-v2"]);

    let document = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v2"), &[]))
        .await
        .expect("updated");

    let toml = definition(&fixture);
    assert!(toml.contains("tag = \"plugin-v2\"\n"), "{toml}");
    assert!(toml.contains("exclude-skills = [\"b\"]"), "{toml}");
    let [update] = document.updated.as_slice() else {
        panic!("one update: {:?}", document.updated)
    };
    assert_eq!(update.old_ref.as_deref(), Some("refs/tags/plugin-v1"));
    assert_eq!(update.new_ref.as_deref(), Some("refs/tags/plugin-v2"));
    let [report] = document.plugins.as_slice() else {
        panic!("one report")
    };
    assert_eq!(
        report
            .previous
            .as_ref()
            .and_then(|previous| previous.revision.as_deref()),
        Some(first.as_str())
    );
    assert_eq!(report.added, ["c"]);
    assert_eq!(report.changed, ["a"]);
    assert!(report.removed.is_empty(), "{:?}", report.removed);
}

#[tokio::test]
async fn adding_it_again_after_its_branch_moved_pins_the_new_commit() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("added");
    let after_first = definition(&fixture);
    fixture.repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    let second = fixture.repo.commit_all("skill c");

    let document = add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("pinned again");

    assert_eq!(definition(&fixture), after_first);
    assert_eq!(
        lockfile(&fixture).plugins[0].revision.as_deref(),
        Some(second.as_str())
    );
    assert_eq!(locked_skills(&fixture), ["a", "b", "c"]);
    assert!(document.updated.is_empty(), "{:?}", document.updated);
    let [repinned] = document.lockfile.repinned.as_slice() else {
        panic!("one repinned: {:?}", document.lockfile)
    };
    assert_eq!(repinned.component, ComponentKind::Plugin);
    assert_eq!(document.plugins[0].added, ["c"]);

    let third = add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("unchanged");
    assert_eq!(third.unchanged[0].component, ComponentKind::Plugin);
    assert!(third.plugins.is_empty(), "{:?}", third.plugins);
    assert!(!third.lockfile.written);
}

#[tokio::test]
async fn a_tag_at_the_pinned_commit_is_reported_with_its_ref() {
    let fixture = Fixture::new();
    let commit = commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("added");

    let document = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("updated");

    let [report] = document.plugins.as_slice() else {
        panic!("one report: {:?}", document.plugins)
    };
    let previous = report.previous.as_ref().expect("a previous pin");
    assert_eq!(previous.git_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(report.now.git_ref.as_deref(), Some("refs/tags/plugin-v1"));
    assert_eq!(report.now.revision.as_deref(), Some(commit.as_str()));
    assert!(report.added.is_empty() && report.changed.is_empty() && report.removed.is_empty());
    assert_eq!(
        lockfile(&fixture).plugins[0].git_ref.as_deref(),
        Some("refs/tags/plugin-v1")
    );
}

#[tokio::test]
async fn a_previous_pin_is_fetched_again_when_the_store_lacks_it() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("added");
    fixture
        .repo
        .write("plugins/demo/skills/a/SKILL.md", SKILL_A2.as_bytes());
    fixture.repo.commit_all("a changed");
    remove_sources(&fixture);

    let document = add_plugin(&fixture, plugin_request(&fixture, main_branch(), &[]))
        .await
        .expect("pinned again");

    assert_eq!(
        allowed_tools(&document.skills, "demo:a"),
        [MarkedEntry {
            value: "Bash(git:*)".to_owned(),
            new: false
        }]
    );
    assert!(
        document.previous_unavailable.is_empty(),
        "{:?}",
        document.previous_unavailable
    );
}

#[tokio::test]
async fn a_lost_previous_pin_is_said() {
    struct Row {
        table: &'static str,
        files: &'static [&'static str],
        label: &'static str,
        skill: &'static str,
    }
    let rows = [
        Row {
            table: "\n[skills.a]\nurl = \"{url}\"\n",
            files: &["SKILL.md"],
            label: "a",
            skill: "a",
        },
        Row {
            table: "\n[plugins.x]\nurl = \"{url}\"\n",
            files: &["skills/a/SKILL.md"],
            label: "plugin x",
            skill: "x:a",
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        fixture.serve("x.tar", &tree_of(row.files, SKILL_A).to_archive());
        fixture.define(&row.table.replace("{url}", &fixture.file_url("x.tar")));
        fixture.lock(LockMode::Sync).await.expect("locked");
        fixture.serve("x.tar", &tree_of(row.files, SKILL_A2).to_archive());
        remove_sources(&fixture);

        let document = fixture
            .lock(LockMode::Upgrade(None))
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", row.label));

        assert_eq!(document.previous_unavailable, [row.label], "{}", row.label);
        assert_eq!(
            allowed_tools(&document.skills, row.skill),
            [MarkedEntry {
                value: "Bash(git:*)".to_owned(),
                new: true
            }],
            "{}",
            row.label
        );
    }
}

#[tokio::test]
async fn a_clashing_plugin_writes_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n");
    let before = definition(&fixture);

    let error = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect_err("a clash");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    let object = error.to_error_object();
    let [issue] = object.issues.as_slice() else {
        panic!("one issue: {:?}", object.issues)
    };
    assert_eq!(issue.code, IssueCode::SkillDuplicate);
    let details = issue.details.as_ref().expect("details");
    assert_eq!(details["name"], "a");
    assert_eq!(details["table"], "[skills.a]");
    assert_eq!(
        object.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra add --plugin --git {} --path plugins/demo --tag plugin-v1 --exclude-skill a",
            fixture.git_url()
        )
    );
    assert_eq!(definition(&fixture), before);
    assert!(!fixture.project().join("pandra.lock").exists());
    assert_eq!(fixture.kept_sources(), 0);
}

/// The plugin's table replaces the base's skills in its namespace, so they are no clash.
#[tokio::test]
async fn the_base_skills_of_the_plugins_namespace_are_replaced() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    define_on_base(
        &fixture,
        &[("demo/skills/a/SKILL.md", SKILL_A)],
        "\n[plugins.demo]\npath = \"demo\"\n",
    );

    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");

    assert_eq!(locked_skills(&fixture), ["a", "b"]);
}

/// For a table with `skills`, the command names the other skills to take; a clashing name the
/// table already has is not left out by any `--skill`, so no command is shown.
#[tokio::test]
async fn a_clash_in_a_table_with_skills_shows_the_other_skills() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n");

    // A name the plugin lacks is left out of the command, which would refuse it.
    let error = add_plugin(
        &fixture,
        taking(&fixture, tag("plugin-v1"), &["a", "b", "nope"]),
    )
    .await
    .expect_err("a clash");
    assert_eq!(
        error.to_error_object().remediation[0]
            .command
            .as_deref()
            .unwrap_or_default(),
        format!(
            "pandra add --plugin --git {} --path plugins/demo --tag plugin-v1 --skill b",
            fixture.git_url()
        )
    );

    fixture.define(&format!(
        "\n[skills.a]\npath = \"skills/a\"\n\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\nskills = [\"a\"]\n",
        fixture.git_url()
    ));
    let error = add_plugin(&fixture, taking(&fixture, tag("plugin-v1"), &["b"]))
        .await
        .expect_err("a clash");
    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(error.to_error_object().remediation, []);

    // A name the plugin no longer has stays in the table that `--skill` adds to, and would
    // refuse the command.
    fixture.define(&format!(
        "\n[skills.a]\npath = \"skills/a\"\n\n[plugins.demo]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\nskills = [\"gone\"]\n",
        fixture.git_url()
    ));
    let error = add_plugin(&fixture, taking(&fixture, tag("plugin-v1"), &["a", "b"]))
        .await
        .expect_err("a clash");
    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(error.to_error_object().remediation, []);
}

/// A `--path` that starts with a dash is shown joined to its flag, where it reads as a value.
#[tokio::test]
async fn a_dash_led_path_is_shown_joined_to_its_flag() {
    let fixture = Fixture::new();
    let repo = &fixture.repo;
    repo.write("-demo/.claude-plugin/plugin.json", br#"{"name":"demo"}"#);
    repo.write("-demo/skills/a/SKILL.md", SKILL_A.as_bytes());
    repo.write("-demo/skills/b/SKILL.md", SKILL_B.as_bytes());
    repo.commit_all("plugin");
    repo.git(&["tag", "plugin-v1"]);
    fs::create_dir_all(fixture.project().join("skills/a")).expect("create the skill");
    fs::write(fixture.project().join("skills/a/SKILL.md"), SKILL_A).expect("write SKILL.md");
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n");
    let request = AddRequest {
        source: AddSource::Git {
            url: fixture.git_url(),
            path: Some("-demo".to_owned()),
            git_ref: Some(tag("plugin-v1")),
        },
        ..taking(&fixture, tag("plugin-v1"), &["a", "b"])
    };

    let error = add_plugin(&fixture, request).await.expect_err("a clash");

    assert_eq!(
        error.to_error_object().remediation[0]
            .command
            .as_deref()
            .unwrap_or_default(),
        format!(
            "pandra add --plugin --git {} --path=-demo --tag plugin-v1 --skill b",
            fixture.git_url()
        )
    );
}

/// When every skill of the plugin clashes, no command takes the plugin without them.
#[tokio::test]
async fn a_plugin_whose_every_skill_clashes_shows_no_command() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    for (name, text) in [("a", SKILL_A), ("b", SKILL_B)] {
        let dir = fixture.project().join("skills").join(name);
        fs::create_dir_all(&dir).expect("create the skill");
        fs::write(dir.join("SKILL.md"), text).expect("write SKILL.md");
    }
    fixture.define("\n[skills.a]\npath = \"skills/a\"\n\n[skills.b]\npath = \"skills/b\"\n");

    let error = add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect_err("a clash");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    assert_eq!(error.to_error_object().remediation, []);
}

#[tokio::test]
async fn a_local_plugin_is_not_locked() {
    let fixture = Fixture::new();
    write_files(
        &fixture.project().join("p"),
        &[
            (".claude-plugin/plugin.json", r#"{"name":"demo"}"#),
            ("skills/a/SKILL.md", SKILL_A),
        ],
    );
    fixture.define("");

    let document = add_plugin(&fixture, local_plugin_request(&[]))
        .await
        .expect("added");

    let toml = definition(&fixture);
    assert!(toml.ends_with("[plugins.demo]\npath = \"p\"\n"), "{toml}");
    assert!(!fixture.project().join("pandra.lock").exists());
    assert!(!document.lockfile.written);
    assert_eq!(document.plugins[0].now.revision, None);
}

#[tokio::test]
async fn a_plugin_skill_lists_its_references_outside() {
    let fixture = Fixture::new();
    write_files(
        &fixture.project().join("p"),
        &[
            (".claude-plugin/plugin.json", r#"{"name":"demo"}"#),
            ("skills/a/SKILL.md", SKILL_A),
            (
                "skills/b/SKILL.md",
                "---\nname: b\ndescription: B.\n---\nRun ${CLAUDE_PLUGIN_ROOT}/x.sh\n",
            ),
        ],
    );
    fixture.define("");

    let document = add_plugin(&fixture, local_plugin_request(&[]))
        .await
        .expect("added");

    let listed: Vec<(&str, &[OutsideReference])> = document
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.refers_outside.as_slice()))
        .collect();
    let reference = OutsideReference {
        file: "SKILL.md".to_owned(),
        line: 5,
        target: "${CLAUDE_PLUGIN_ROOT}/x.sh".to_owned(),
    };
    assert_eq!(listed, [("demo:a", &[][..]), ("demo:b", &[reference][..])]);
    assert_eq!(document.plugins[0].refers_outside, ["b"]);
}

#[tokio::test]
async fn a_key_that_differs_is_refused() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&format!(
        "\n[plugins.other]\ngit = \"{}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\n",
        fixture.git_url()
    ));

    let error = fixture.lock(LockMode::Sync).await.expect_err("refused");

    let object = error.to_error_object();
    let [issue] = object.issues.as_slice() else {
        panic!("one issue: {:?}", object.issues)
    };
    assert_eq!(issue.code, IssueCode::PluginNameMismatch);
    assert_eq!(
        issue.details.as_ref().expect("details")["rename_to"],
        "[plugins.demo]"
    );
    assert!(!fixture.project().join("pandra.lock").exists());
}

#[tokio::test]
async fn a_plugin_from_another_source_has_no_previous_pin() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    // Another author's plugin of the same name, whose skill `a` pre-approves the same tool.
    let mut tree = tree_of(&["skills/a/SKILL.md"], SKILL_A2);
    tree.insert_file(
        PackagePath::try_new(".claude-plugin/plugin.json").expect("a package path"),
        br#"{"name":"demo"}"#.to_vec(),
        FileMode::Regular,
    )
    .expect("a free path");
    fixture.serve("other.tar", &tree.to_archive());

    let document = add_plugin(
        &fixture,
        AddRequest {
            source: AddSource::Url {
                url: fixture.file_url("other.tar"),
                path: None,
                sha256: None,
            },
            kind: ComponentKind::Plugin,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
    .expect("moved");

    assert_eq!(document.plugins[0].previous, None);
    assert_eq!(
        allowed_tools(&document.skills, "demo:a"),
        [MarkedEntry {
            value: "Bash(git:*)".to_owned(),
            new: true
        }]
    );
}

#[tokio::test]
async fn a_plugin_from_another_repository_keeps_its_old_pin_in_the_update() {
    let fixture = Fixture::new();
    let first = commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    fixture.repo.write(
        "plugins/other/.claude-plugin/plugin.json",
        br#"{"name":"demo","version":"2.0.0"}"#,
    );
    fixture
        .repo
        .write("plugins/other/skills/a/SKILL.md", SKILL_A2.as_bytes());
    let second = fixture.repo.commit_all("another demo");

    let document = add_plugin(
        &fixture,
        AddRequest {
            source: AddSource::Git {
                url: fixture.git_url(),
                path: Some("plugins/other".to_owned()),
                git_ref: Some(main_branch()),
            },
            kind: ComponentKind::Plugin,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
    .expect("moved");

    let [update] = document.updated.as_slice() else {
        panic!("one update: {:?}", document.updated)
    };
    assert_eq!(
        (
            update.old_source.clone(),
            update.source.clone(),
            update.old_revision.as_deref(),
            update.new_revision.as_deref(),
            update.old_version.as_deref(),
            update.new_version.as_deref()
        ),
        (
            format!("{}//plugins/demo", fixture.git_url()),
            format!("{}//plugins/other", fixture.git_url()),
            Some(first.as_str()),
            Some(second.as_str()),
            Some("1.0.0"),
            Some("2.0.0")
        )
    );
}

#[tokio::test]
async fn a_local_plugin_s_skill_change_carries_no_version() {
    let fixture = Fixture::new();
    write_files(
        &fixture.project().join("p"),
        &[
            (
                ".claude-plugin/plugin.json",
                r#"{"name":"demo","version":"1.0.0"}"#,
            ),
            ("skills/a/SKILL.md", SKILL_A),
            ("skills/b/SKILL.md", SKILL_B),
        ],
    );
    fixture.define("");
    add_plugin(&fixture, local_plugin_request(&["a"]))
        .await
        .expect("added");

    let document = add_plugin(&fixture, local_plugin_request(&["b"]))
        .await
        .expect("updated");

    let [update] = document.updated.as_slice() else {
        panic!("one update: {:?}", document.updated)
    };
    assert_eq!(
        (
            update.old_version.as_deref(),
            update.new_version.as_deref(),
            update.old_revision.as_deref(),
            update.new_revision.as_deref()
        ),
        (None, None, None, None)
    );
}
