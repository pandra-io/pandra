//! Previous, stored, fetched, and external plugin trees are read within one budget.

use std::fs;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, LockfileMode, OperationLimits};
use pandra_package::{Limits, Materialized};
use pandra_project::LockMode;
use pandra_protocol::{ComponentKind, ErrorCode};
use pandra_state::SourceStore;

use super::{
    add_plugin, allowed_tools, commit_plugin, definition, lockfile, plugin_archive, plugin_table,
    remove_sources, tree_of, write_files,
};

/// `pandra add --plugin --url <file_url(name.tar)> [--exclude-skill bulk]`.
async fn add_archive_plugin(fixture: &Fixture, name: &str, exclude_bulk: &[&str]) {
    add_plugin(
        fixture,
        AddRequest {
            source: AddSource::Url {
                url: fixture.file_url(&format!("{name}.tar")),
                path: None,
                sha256: None,
            },
            kind: ComponentKind::Plugin,
            skills: Vec::new(),
            exclude_skills: exclude_bulk.iter().map(|name| (*name).to_owned()).collect(),
            no_hooks: false,
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{name}: {error}"));
}

/// Three plugins with branch `main`, `big1`, `big2`, and `small`, in this order, locked, each
/// with one skill whose `SKILL.md` pre-approves `Bash(git:*)`; `big1`'s and `big2`'s skills also
/// hold `bulk` one-byte files. Then every `SKILL.md` changes upstream; returns the new commit.
async fn three_plugins_changed(fixture: &Fixture, bulk: usize) -> String {
    plugins_changed(
        fixture,
        &[
            ("big1", "a1", true),
            ("big2", "a2", true),
            ("small", "s", false),
        ],
        bulk,
    )
    .await
}

/// Each of `plugins` (name, skill, whether the skill holds `bulk` more one-byte files) with branch
/// `main`, locked, then its `SKILL.md` changed upstream; returns the new commit.
async fn plugins_changed(
    fixture: &Fixture,
    plugins: &[(&str, &str, bool)],
    bulk_files: usize,
) -> String {
    let repo = &fixture.repo;
    let write_plugins = |body: &str| {
        for &(plugin, skill, bulk) in plugins {
            repo.write(
                &format!("plugins/{plugin}/.claude-plugin/plugin.json"),
                format!(r#"{{"name":"{plugin}"}}"#).as_bytes(),
            );
            repo.write(
                &format!("plugins/{plugin}/skills/{skill}/SKILL.md"),
                format!(
                    "---\nname: {skill}\ndescription: S.\nallowed-tools: Bash(git:*)\n---\n{body}\n"
                )
                .as_bytes(),
            );
            if bulk && body == "one" {
                for i in 0..bulk_files {
                    repo.write(&format!("plugins/{plugin}/skills/{skill}/f{i:04}"), b"x");
                }
            }
        }
        repo.commit_all(body);
    };
    write_plugins("one");
    let table = |plugin: &str| {
        format!(
            "\n[plugins.{plugin}]\ngit = \"{}\"\npath = \"plugins/{plugin}\"\nbranch = \"main\"\n",
            fixture.git_url()
        )
    };
    let tables: String = plugins.iter().map(|(plugin, ..)| table(plugin)).collect();
    fixture.define(&tables);
    fixture.lock(LockMode::Sync).await.expect("locked");
    write_plugins("two");
    fixture.repo.git(&["rev-parse", "HEAD"]).trim().to_owned()
}

#[tokio::test]
async fn previous_trees_are_read_within_the_budget() {
    // The new trees, about 300 entries for each big plugin and a few for `small`, take about 610
    // of the budget of 1,000; `big1`'s previous tree fits in what is left, and `big2`'s does not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let head = three_plugins_changed(&fixture, 299).await;

    let document = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("upgraded");

    let revisions: Vec<Option<String>> = lockfile(&fixture)
        .plugins
        .iter()
        .map(|plugin| plugin.revision.clone())
        .collect();
    assert_eq!(revisions, vec![Some(head.clone()); 3]);
    assert_eq!(
        document.previous_unavailable,
        ["plugin big2", "plugin small"]
    );
    let new = |name: &str| allowed_tools(&document.skills, name)[0].new;
    assert_eq!(
        (new("big1:a1"), new("big2:a2"), new("small:s")),
        (false, true, true)
    );
}

#[tokio::test]
async fn previous_trees_fetched_again_are_read_within_the_budget() {
    // As above, with the previous trees fetched again: the new trees take about 610 of the budget
    // of 1,000; `big1`'s previous tree fits in what is left, and `big2`'s does not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let head = three_plugins_changed(&fixture, 299).await;
    remove_sources(&fixture);

    let document = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("upgraded");

    let revisions: Vec<Option<String>> = lockfile(&fixture)
        .plugins
        .iter()
        .map(|plugin| plugin.revision.clone())
        .collect();
    assert_eq!(revisions, vec![Some(head.clone()); 3]);
    assert_eq!(
        document.previous_unavailable,
        ["plugin big2", "plugin small"]
    );
    let new = |name: &str| allowed_tools(&document.skills, name)[0].new;
    assert_eq!(
        (new("big1:a1"), new("big2:a2"), new("small:s")),
        (false, true, true)
    );
}

#[tokio::test]
async fn stored_and_fetched_plugin_trees_share_one_budget() {
    // `big1`'s stored skill of about 600 entries and `big2`'s fetched archive of about 510 each
    // fit the budget of 1,000 alone, and not together.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    fixture.serve("big1.tar", &plugin_archive("big1", "huge", 600, 0));
    fixture.serve("big2.tar", &plugin_archive("big2", "a2", 0, 510));
    fixture.define("");
    add_archive_plugin(&fixture, "big1", &[]).await;
    add_archive_plugin(&fixture, "big2", &["bulk"]).await;
    // `big1`'s skill stays in the store; `big2` is fetched again.
    let lock = lockfile(&fixture);
    let a2 = lock.plugins[1]
        .skills
        .iter()
        .find(|skill| skill.name.as_str() == "a2")
        .expect("a2 is locked");
    let blob = fixture
        .dirs()
        .data_dir()
        .join("sources/sha256")
        .join(a2.digest.hex());
    fs::remove_file(&blob).expect("remove a2 from the store");

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("past the budget");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge);
}

#[tokio::test]
async fn a_stored_tree_without_skill_md_is_not_taken() {
    let fixture = Fixture::new();
    commit_plugin(&fixture);
    fixture.define(&plugin_table(&fixture, "tag = \"plugin-v1\"", ""));
    fixture.lock(LockMode::Sync).await.expect("locked");
    let store = SourceStore::open(&fixture.dirs());
    let planted = store
        .put(&Materialized::Dir(tree_of(&["notes.md"], "not a skill")))
        .expect("stored");
    let digest = lockfile(&fixture).plugins[0].skills[0].digest.to_string();
    let lock = fixture.lockfile().replace(&digest, &planted.to_string());
    fs::write(fixture.project().join("pandra.lock"), lock).expect("write pandra.lock");

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("refused");

    assert_eq!(error.code(), ErrorCode::DigestMismatch);
}

#[tokio::test]
async fn external_plugins_are_read_within_one_budget() {
    // Each archive, about 510 entries, fits the budget of 1,000 alone; the two do not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    fixture.serve("big1.tar", &plugin_archive("big1", "a1", 0, 509));
    fixture.serve("big2.tar", &plugin_archive("big2", "a2", 0, 509));
    fixture.define("");
    add_archive_plugin(&fixture, "big1", &["bulk"]).await;
    add_archive_plugin(&fixture, "big2", &["bulk"]).await;
    remove_sources(&fixture);

    let error = fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect_err("past the budget");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge);
}

#[tokio::test]
async fn previous_reads_leave_the_budget_to_required_reads() {
    // The three new trees, about 300 entries each, fit the budget of 1,000; with any previous
    // tree read first, they would not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    plugins_changed(
        &fixture,
        &[
            ("big1", "a1", true),
            ("big2", "a2", true),
            ("big3", "a3", true),
        ],
        299,
    )
    .await;

    let document = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("the required reads fit the budget");

    assert_eq!(
        document.previous_unavailable,
        ["plugin big1", "plugin big2", "plugin big3"]
    );
}

#[tokio::test]
async fn a_partly_stored_plugin_is_read_within_the_budget() {
    // The whole plugin, about 610 entries, fits one fetch within the budget of 1,000; its large
    // skill of about 600 charged from the store and again with the fetch does not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    fixture.serve("big.tar", &plugin_archive("big", "alpha", 600, 1));
    fixture.define("");
    add_archive_plugin(&fixture, "big", &[]).await;
    // Only the small skill, read after the big one, leaves the store, so the build fetches the
    // plugin whole.
    let lock = lockfile(&fixture);
    let bulk = lock.plugins[0]
        .skills
        .iter()
        .find(|skill| skill.name.as_str() == "bulk")
        .expect("bulk is locked");
    let blob = fixture
        .dirs()
        .data_dir()
        .join("sources/sha256")
        .join(bulk.digest.hex());
    fs::remove_file(&blob).expect("remove bulk from the store");

    fixture
        .build_in(&fixture.context(NetworkMode::Online), LockfileMode::Frozen)
        .await
        .expect("the partial store read charged nothing");
}

#[tokio::test]
async fn previous_reads_leave_the_budget_to_local_plugins() {
    // The local plugin's 300 files and the two new trees, about 300 entries each, fit the budget
    // of 1,000; with a previous tree read before the local plugin, they would not.
    let fixture = Fixture::new().with_limits(OperationLimits {
        read: Limits {
            max_entries: 1_000,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let mut files = vec![
        (
            ".claude-plugin/plugin.json".to_owned(),
            r#"{"name":"loc"}"#.to_owned(),
        ),
        (
            "skills/l/SKILL.md".to_owned(),
            "---\nname: l\ndescription: L.\n---\nL\n".to_owned(),
        ),
    ];
    files.extend((0..299).map(|i| (format!("skills/l/f{i:04}"), "x".to_owned())));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    write_files(&fixture.project().join("p"), &files);
    plugins_changed(&fixture, &[("big1", "a1", true), ("big2", "a2", true)], 299).await;
    let mut definition = definition(&fixture);
    definition.push_str("\n[plugins.loc]\npath = \"p\"\n");
    fs::write(fixture.project().join("pandra.toml"), definition).expect("write pandra.toml");

    let document = fixture
        .lock(LockMode::Upgrade(None))
        .await
        .expect("the local plugin is read before any comparison");

    assert_eq!(
        document.previous_unavailable,
        ["plugin big1", "plugin big2"]
    );
}
