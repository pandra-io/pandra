//! Upgrading, locking, and removing a plugin.

use std::fs;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{RemoveComponentsRequest, remove};
use pandra_project::{ComponentSelector, LockMode};
use pandra_protocol::{ComponentKind, ErrorCode, IssueCode};

use super::{
    add_plugin, commit_plugin, definition, locked_skills, lockfile, plugin_request, plugin_table,
    tag, write_files,
};
use pandra_ops::AddSource;

#[tokio::test]
async fn an_upgrade_reports_added_changed_removed() {
    let fixture = Fixture::new();
    let first = commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "branch = \"main\"", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");

    let repo = &fixture.repo;
    repo.write(
        "plugins/demo/skills/a/SKILL.md",
        b"---\nname: a\ndescription: A.\n---\nA2\n",
    );
    fs::remove_dir_all(repo.path().join("plugins/demo/skills/b")).expect("remove the skill");
    repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    let second = repo.commit_all("plugin v2");

    let document = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Plugin(
            "demo".to_owned(),
        ))))
        .await
        .expect("upgraded");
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
    assert_eq!(report.now.revision.as_deref(), Some(second.as_str()));
    assert_eq!(
        (&report.added, &report.changed, &report.removed),
        (
            &vec!["c".to_owned()],
            &vec!["a".to_owned()],
            &vec!["b".to_owned()]
        )
    );
    assert_eq!(locked_skills(&fixture), ["a", "c"]);
    assert_eq!(document.lockfile.repinned.len(), 1);
    assert_eq!(
        document.lockfile.repinned[0].component,
        ComponentKind::Plugin
    );
}

/// An upgrade by the plugin's key reports a skill the plugin adds as not taken by a table that
/// names its skills, and the table goes on taking only those.
#[tokio::test]
async fn an_upgrade_by_key_leaves_a_new_skill_untaken() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(
        &fixture,
        "branch = \"main\"",
        "skills = [\"a\"]\n",
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    fixture.repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    fixture.repo.commit_all("plugin v2");

    let document = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Skill(
            "demo".to_owned(),
        ))))
        .await
        .expect("upgraded");

    let [report] = document.plugins.as_slice() else {
        panic!("one report")
    };
    assert_eq!(report.skills, ["a"]);
    assert_eq!(report.added, ["c"]);
    assert_eq!(report.unlisted, ["b", "c"]);
    assert_eq!(locked_skills(&fixture), ["a", "b", "c"]);
    assert!(
        definition(&fixture).ends_with("skills = [\"a\"]\n"),
        "{}",
        definition(&fixture)
    );
}

#[tokio::test]
async fn lock_pins_a_plugin_added_by_hand() {
    let fixture = Fixture::new();
    let commit = commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "tag = \"plugin-v1\"", ""));

    let document = fixture.lock(LockMode::Sync).await.expect("locked");

    let lock = lockfile(&fixture);
    let [plugin] = lock.plugins.as_slice() else {
        panic!("one plugin")
    };
    assert_eq!(plugin.version.as_deref(), Some("1.0.0"));
    assert_eq!(plugin.revision.as_deref(), Some(commit.as_str()));
    assert_eq!(locked_skills(&fixture), ["a", "b"]);
    assert_eq!(document.plugins[0].name, "demo");
    assert_eq!(document.lockfile.added[0].component, ComponentKind::Plugin);
}

#[tokio::test]
async fn an_upgrade_without_changes_reports_nothing() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "branch = \"main\"", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");

    let document = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("upgraded");

    assert!(document.plugins.is_empty(), "{:?}", document.plugins);
    assert!(!document.lockfile.written);
}

#[tokio::test]
async fn an_upgrade_that_drops_an_excluded_skill_fails() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(
        &fixture,
        "branch = \"main\"",
        "exclude-skills = [\"b\"]\n",
    ));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let before = fixture.lockfile();
    let kept = fixture.kept_sources();
    fs::remove_dir_all(fixture.repo.path().join("plugins/demo/skills/b")).expect("remove b");
    fixture.repo.commit_all("drop b");

    let error = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect_err("refused");

    let object = error.to_error_object();
    let [issue] = object.issues.as_slice() else {
        panic!("one issue: {:?}", object.issues)
    };
    assert_eq!(issue.code, IssueCode::ExcludedNotFound);
    assert_eq!(issue.details.as_ref().expect("details")["name"], "b");
    assert_eq!(fixture.lockfile(), before);
    assert_eq!(fixture.kept_sources(), kept);
}

#[tokio::test]
async fn remove_plugin_drops_the_table_and_the_entry() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define("");
    add_plugin(&fixture, plugin_request(&fixture, tag("plugin-v1"), &[]))
        .await
        .expect("added");
    let request = || RemoveComponentsRequest {
        selector: Some(ComponentSelector::Plugin("demo".to_owned())),
    };

    let document = remove(&fixture.context(NetworkMode::Offline), request())
        .await
        .expect("removed");

    assert_eq!(definition(&fixture), "name = \"agent\"\n");
    assert_eq!(fixture.lockfile(), "version = 1\n");
    assert_eq!(document.removed[0].component, ComponentKind::Plugin);
    assert_eq!(document.removed[0].name.as_deref(), Some("demo"));
    assert_eq!(
        document.lockfile.removed[0].component,
        ComponentKind::Plugin
    );
    let again = remove(&fixture.context(NetworkMode::Offline), request())
        .await
        .expect_err("nothing to remove");
    assert_eq!(again.code(), ErrorCode::ComponentNotFound);

    write_local_plugin(&fixture);
    fixture.define("\n[plugins.local]\npath = \"p\"\n");
    remove(
        &fixture.context(NetworkMode::Offline),
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Plugin("local".to_owned())),
        },
    )
    .await
    .expect("removed the local plugin");
    assert_eq!(definition(&fixture), "name = \"agent\"\n");
}

/// Writes a Claude Code plugin named `local` at `p` in the project.
fn write_local_plugin(fixture: &Fixture) {
    write_files(
        &fixture.project().join("p"),
        &[
            (".claude-plugin/plugin.json", r#"{"name":"local"}"#),
            (
                "skills/l/SKILL.md",
                "---\nname: l\ndescription: L.\n---\nL\n",
            ),
        ],
    );
}

#[tokio::test]
async fn upgrading_a_local_plugin_changes_nothing() {
    let fixture = Fixture::new();
    write_local_plugin(&fixture);
    fixture.define("\n[plugins.local]\npath = \"p\"\n");

    let document = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Plugin(
            "local".to_owned(),
        ))))
        .await
        .expect("nothing to upgrade");

    assert!(!document.lockfile.written);
}

#[tokio::test]
async fn a_default_branch_pin_records_the_branch_head_names() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    // Not `main`, so the name comes from the remote's `HEAD`, not from a guess.
    fixture.repo.git(&["branch", "-m", "trunk"]);
    fixture.define("");
    let mut request = plugin_request(&fixture, tag("plugin-v1"), &[]);
    if let AddSource::Git { git_ref, .. } = &mut request.source {
        *git_ref = None;
    }
    let added = add_plugin(&fixture, request).await.expect("added");
    let ref_of = |fixture: &Fixture| lockfile(fixture).plugins[0].git_ref.clone();
    assert_eq!(ref_of(&fixture).as_deref(), Some("refs/heads/trunk"));
    assert_eq!(
        added.plugins[0].now.git_ref.as_deref(),
        Some("refs/heads/trunk")
    );

    fixture.repo.write(
        "plugins/demo/skills/c/SKILL.md",
        b"---\nname: c\ndescription: C.\n---\nC\n",
    );
    fixture.repo.commit_all("plugin v2");
    let document = fixture
        .lock(LockMode::Upgrade(Some(ComponentSelector::Plugin(
            "demo".to_owned(),
        ))))
        .await
        .expect("upgraded");
    let [report] = document.plugins.as_slice() else {
        panic!("one report")
    };
    assert_eq!(report.now.git_ref.as_deref(), Some("refs/heads/trunk"));
    assert_eq!(ref_of(&fixture).as_deref(), Some("refs/heads/trunk"));
}
