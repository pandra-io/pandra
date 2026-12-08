//! A build or a dry run takes plugin skills from the store as the lock says, and a refused one keeps nothing.

use std::fs;

use crate::common::{Fixture, first_step, run_in_project};
use crate::dry_run::claude_code_request;
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, LockfileMode, OpError, dry_run};
use pandra_package::{Digest, Limits, Package, read_package_file};
use pandra_project::LockMode;
use pandra_protocol::{ComponentKind, ErrorCode, IssueCode};
use pandra_state::SourceStore;

use super::{
    SKILL_A, SKILL_A2, add_plugin, commit_plugin, definition, lockfile, main_branch,
    plugin_request, plugin_table, remove_sources, tag, tools_archive, tools_table,
};

/// The package `Fixture::build_in` wrote.
fn built_package(fixture: &Fixture) -> Package {
    let bytes = fs::read(fixture.root.path().join("agent.pandra")).expect("read the package file");
    read_package_file(&bytes, &Limits::default())
        .expect("a valid package file")
        .package
}

/// The issue codes of `error`.
fn issue_codes(error: &OpError) -> Vec<IssueCode> {
    error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect()
}

#[tokio::test]
async fn a_build_takes_plugin_skills_from_the_store() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    // Without the Git cache, only the source store can supply the skills offline.
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the cache");

    fixture
        .build_in(&fixture.context(NetworkMode::Offline), LockfileMode::Frozen)
        .await
        .expect("built offline");

    let namespaces = built_package(&fixture).manifest().namespaces.clone();
    let listed: Vec<(String, Vec<String>)> = namespaces
        .iter()
        .map(|(namespace, skills)| {
            (
                namespace.to_string(),
                skills.iter().map(ToString::to_string).collect(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [("demo".to_owned(), vec!["a".to_owned(), "b".to_owned()])]
    );
}

/// The skills of the package a fresh build of `fixture` in `network` writes, by namespace.
async fn built_skills(fixture: &Fixture, network: NetworkMode) -> Vec<(String, Vec<String>)> {
    fixture
        .build_in(&fixture.context(network), LockfileMode::Frozen)
        .await
        .expect("built");
    let namespaces = built_package(fixture).manifest().namespaces.clone();
    namespaces
        .iter()
        .map(|(namespace, skills)| {
            (
                namespace.to_string(),
                skills.iter().map(ToString::to_string).collect(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_build_takes_only_the_skills_a_table_names() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(
        &fixture,
        "tag = \"plugin-v1\"",
        "skills = [\"a\"]\n",
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let locked: Vec<String> = lockfile(&fixture).plugins[0]
        .skills
        .iter()
        .map(|skill| skill.name.to_string())
        .collect();
    assert_eq!(locked, ["a", "b"]);
    let taken = [("demo".to_owned(), vec!["a".to_owned()])];

    // From the source store alone, offline without the Git cache, then fetched again at the
    // pin without the store: the two apply the list apart.
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the cache");
    assert_eq!(built_skills(&fixture, NetworkMode::Offline).await, taken);
    remove_sources(&fixture);
    assert_eq!(built_skills(&fixture, NetworkMode::Online).await, taken);
}

#[tokio::test]
async fn a_skill_that_a_plugin_has_is_refused_before_it_is_kept() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    fixture.repo.write(
        "skills/a/SKILL.md",
        b"---\nname: a\ndescription: A.\nallowed-tools: Bash(git:*)\n---\nAnother\n",
    );
    fixture.repo.commit_all("an own a");
    let before = definition(&fixture);
    let kept = fixture.kept_sources();

    let error = add_plugin(
        &fixture,
        AddRequest {
            source: AddSource::Git {
                url: fixture.git_url(),
                path: Some("skills/a".to_owned()),
                git_ref: Some(main_branch()),
            },
            kind: ComponentKind::Skill,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
    .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::SourceInvalid);
    let object = error.to_error_object();
    let issue = object
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::SkillDuplicate)
        .expect("a skill_duplicate issue");
    assert_eq!(
        issue.details.as_ref().expect("details")["table"],
        "[plugins.demo]"
    );
    assert_eq!(
        object.details.as_ref().expect("details")["exclude"]["owner"],
        "demo"
    );
    assert_eq!(definition(&fixture), before);
    assert_eq!(fixture.kept_sources(), kept);
}

#[tokio::test]
async fn fetched_content_must_match_the_lock() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "tag = \"plugin-v1\"", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    remove_sources(&fixture);
    let digest = lockfile(&fixture).plugins[0].skills[0].digest.to_string();
    let lock = fixture
        .lockfile()
        .replace(&digest, &format!("sha256:{}", "0".repeat(64)));
    fs::write(fixture.project().join("pandra.lock"), lock).expect("write pandra.lock");

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
}

#[tokio::test]
async fn excluding_a_skill_the_plugin_lacks_fails() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");

    let error = add_plugin(
        &fixture,
        plugin_request(&fixture, tag("plugin-v1"), &["zzz"]),
    )
    .await
    .expect_err("refused");

    assert_eq!(issue_codes(&error), [IssueCode::ExcludedNotFound]);
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
    assert!(!fixture.project().join("pandra.lock").exists());
    assert_eq!(fixture.kept_sources(), 0);
}

#[tokio::test]
async fn a_refused_lock_keeps_nothing() {
    struct Row {
        label: &'static str,
        files: &'static [(&'static str, &'static str)],
        tables: &'static str,
        code: IssueCode,
    }
    let rows = [
        Row {
            label: "two plugins share a skill name",
            files: &[
                (
                    "plugins/other/.claude-plugin/plugin.json",
                    r#"{"name":"other"}"#,
                ),
                ("plugins/other/skills/a/SKILL.md", SKILL_A),
            ],
            tables: "\n[plugins.demo]\ngit = \"{git}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\n\n[plugins.other]\ngit = \"{git}\"\npath = \"plugins/other\"\ntag = \"plugin-v1\"\n",
            code: IssueCode::SkillDuplicate,
        },
        Row {
            label: "two namespaces differ in case",
            files: &[
                (
                    "plugins/upper/.claude-plugin/plugin.json",
                    r#"{"name":"Demo"}"#,
                ),
                (
                    "plugins/upper/skills/c/SKILL.md",
                    "---\nname: c\ndescription: C.\n---\nC\n",
                ),
            ],
            tables: "\n[plugins.demo]\ngit = \"{git}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\n\n[plugins.Demo]\ngit = \"{git}\"\npath = \"plugins/upper\"\ntag = \"plugin-v1\"\n",
            code: IssueCode::NamespaceDuplicate,
        },
        Row {
            label: "an own Git skill shares a name",
            files: &[],
            tables: "\n[skills.a]\ngit = \"{git}\"\npath = \"plugins/demo/skills/a\"\ntag = \"plugin-v1\"\n\n[plugins.demo]\ngit = \"{git}\"\npath = \"plugins/demo\"\ntag = \"plugin-v1\"\n",
            code: IssueCode::SkillDuplicate,
        },
    ];
    for row in rows {
        let fixture = Fixture::new();
        for (path, contents) in row.files {
            fixture.repo.write(path, contents.as_bytes());
        }
        commit_plugin(&fixture);
        fixture.define(&row.tables.replace("{git}", &fixture.git_url()));
        let before = definition(&fixture);

        let error = fixture.lock(LockMode::Sync).await.expect_err(row.label);

        assert_eq!(issue_codes(&error)[0], row.code, "{}", row.label);
        assert_eq!(definition(&fixture), before, "{}", row.label);
        assert!(
            !fixture.project().join("pandra.lock").exists(),
            "{}",
            row.label
        );
        assert_eq!(fixture.kept_sources(), 0, "{}", row.label);
    }
}

#[tokio::test]
async fn a_declared_checksum_is_checked_before_stored_skills() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&format!(
        "\n[skills.a]\ngit = \"{}\"\npath = \"plugins/demo/skills/a\"\ntag = \"plugin-v1\"\n",
        fixture.git_url()
    ));
    fixture
        .lock(LockMode::Sync)
        .await
        .expect("locked the skill");
    let stored = lockfile(&fixture).skills[0].digest.to_string();
    let archive = tools_archive();
    fixture.serve("tools.tar", &archive);
    fixture.define(&tools_table(&fixture, &archive));
    fixture
        .lock(LockMode::Sync)
        .await
        .expect("locked the plugin");
    let declared = lockfile(&fixture).plugins[0].skills[0].digest.to_string();
    let lock = fixture.lockfile().replace(&declared, &stored);
    fs::write(fixture.project().join("pandra.lock"), lock).expect("write pandra.lock");

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
}

#[tokio::test]
async fn a_dry_run_fetches_and_keeps_a_plugin() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "tag = \"plugin-v1\"", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    remove_sources(&fixture);
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the Git cache");

    let error = dry_run(
        &fixture.context(NetworkMode::Offline),
        claude_code_request(),
    )
    .await
    .expect_err("needs fetching");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(fixture.kept_sources(), 0);

    dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect("a dry run fetches the plugin");

    let store = SourceStore::open(&fixture.dirs());
    for skill in &lockfile(&fixture).plugins[0].skills {
        assert!(store.contains(&skill.digest), "{} is kept", skill.name);
    }
}

#[tokio::test]
async fn a_dry_run_keeps_a_declared_download() {
    let fixture = Fixture::new();
    let archive = tools_archive();
    fixture.serve("tools.tar", &archive);
    fixture.define(&tools_table(&fixture, &archive));
    fixture.lock(LockMode::Sync).await.expect("locked");
    remove_sources(&fixture);
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the download cache");

    let error = dry_run(
        &fixture.context(NetworkMode::Offline),
        claude_code_request(),
    )
    .await
    .expect_err("needs fetching");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(fixture.kept_sources(), 0);

    dry_run(&fixture.context(NetworkMode::Online), claude_code_request())
        .await
        .expect("a dry run downloads the archive");

    let store = SourceStore::open(&fixture.dirs());
    assert!(
        store.contains(&Digest::sha256(&archive)),
        "the declared download is kept"
    );
    for skill in &lockfile(&fixture).plugins[0].skills {
        assert!(store.contains(&skill.digest), "{} is kept", skill.name);
    }
}

#[tokio::test]
async fn a_skill_that_an_unlocked_plugin_has_keeps_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.repo.write("skills/a/SKILL.md", SKILL_A2.as_bytes());
    fixture.repo.commit_all("an own a");
    // The table is not in pandra.lock yet: the update that `add` runs resolves it.
    fixture.define(&plugin_table(&fixture, "tag = \"plugin-v1\"", ""));

    let error = add_plugin(
        &fixture,
        AddRequest {
            source: AddSource::Git {
                url: fixture.git_url(),
                path: Some("skills/a".to_owned()),
                git_ref: Some(main_branch()),
            },
            kind: ComponentKind::Skill,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
    .expect_err("refused");

    assert_eq!(issue_codes(&error)[0], IssueCode::SkillDuplicate);
    assert_eq!(fixture.kept_sources(), 0);
}

#[tokio::test]
async fn a_gone_plugin_pin_of_a_path_runs_in_its_directory() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    let repo = &fixture.repo;
    repo.write("plugins/demo/skills/a/SKILL.md", SKILL_A2.as_bytes());
    repo.git(&["commit", "-q", "-a", "--amend", "-m", "plugin v1 again"]);
    repo.git(&["tag", "-f", "plugin-v1"]);
    repo.git(&["reflog", "expire", "--expire=now", "--all"]);
    repo.git(&["gc", "-q", "--prune=now"]);
    fs::remove_dir_all(fixture.dirs().cache_dir()).expect("remove the cache");
    remove_sources(&fixture);
    let above = fixture.context_at(NetworkMode::Online, fixture.root.path().to_path_buf());

    let error = fixture
        .build_path_in(&above, LockfileMode::Frozen)
        .await
        .expect_err("the pin is gone");
    assert_eq!(
        (error.code(), first_step(&error)),
        (
            ErrorCode::RevisionNotFound,
            (
                "pandra lock --upgrade --plugin demo".to_owned(),
                run_in_project(&fixture, "pin the source again to what its ref names now")
            )
        )
    );
}
