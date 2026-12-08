//! A base whose tag moved: pinning it again, and the registry states its servers keep.

use std::fs;
use std::sync::Arc;

use crate::common::{Fixture, Recorder};
use pandra_fs::NetworkMode;
use pandra_ops::{AddRequest, AddSource, EventSink, add};
use pandra_protocol::{AddDocument, ComponentKind, InheritedServer, IssueCode, RegistryNameState};

use pandra_project::LockMode;

use super::{
    add_base, git_base, locked_digest, reviewer_in_registry, reviewer_in_repository, warnings,
    write_project,
};

#[tokio::test]
async fn a_base_moved_to_another_tag_is_pinned_again_from_tag_to_tag() {
    let fixture = Fixture::new();
    let (registry, old) = reviewer_in_registry(&fixture).await;
    let reviewer = fixture.root.path().join("reviewer");
    write_project(&reviewer, "reviewer", "", &["triage", "review"]);
    let artifact = crate::remote::artifact_of(&reviewer).await;
    registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &artifact);
    let new = old.replace(":1.2.0", ":1.3.0");
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, &old).await.expect("added");
    let old_digest = locked_digest(&fixture);

    let document = add_base(&fixture, &new).await.expect("moved");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (
            update.old_source.as_str(),
            update.source.as_str(),
            update.old_ref.as_deref(),
            update.new_ref.as_deref()
        ),
        (old.as_str(), new.as_str(), None, None)
    );
    assert_eq!(
        (update.old_digest, update.new_digest),
        (Some(old_digest), Some(locked_digest(&fixture)))
    );
    assert_ne!(update.old_digest, update.new_digest);
}

#[tokio::test]
async fn a_base_moved_to_another_source_is_pinned_again() {
    let fixture = Fixture::new();
    let (_registry, oci) = reviewer_in_registry(&fixture).await;
    let commit = reviewer_in_repository(&fixture);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, &oci).await.expect("added");
    let old_digest = locked_digest(&fixture);
    let git = format!("{}//agents/reviewer", fixture.git_url());

    let document = add_base(&fixture, &git).await.expect("moved");

    assert_eq!(
        (&document.lockfile.added, &document.lockfile.removed),
        (&Vec::new(), &Vec::new())
    );
    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (
            update.old_source.as_str(),
            update.source.as_str(),
            update.old_revision.as_deref(),
            update.new_revision.as_deref(),
            update.old_digest
        ),
        (
            oci.as_str(),
            git.as_str(),
            None,
            Some(commit.as_str()),
            Some(old_digest)
        )
    );
}

#[tokio::test]
async fn a_base_moved_from_a_branch_to_a_tag_of_one_name_is_pinned_again() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    fixture.repo.git(&["branch", "release"]);
    fixture.repo.git(&["tag", "release"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "branch = \"release\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"release\""),
        &[],
    );

    let document = fixture.lock(LockMode::Sync).await.expect("locked again");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (update.old_ref.as_deref(), update.new_ref.as_deref()),
        (Some("refs/heads/release"), Some("refs/tags/release"))
    );
    assert_eq!(update.old_revision, update.new_revision);
}

/// A `rev` is the whole commit in the document, though people read its first 12 characters.
#[tokio::test]
async fn a_base_moved_between_two_revs_carries_both_whole_commits() {
    let fixture = Fixture::new();
    let first = reviewer_in_repository(&fixture);
    fixture
        .repo
        .git(&["commit", "--allow-empty", "--quiet", "-m", "second"]);
    let second = fixture.repo.git(&["rev-parse", "HEAD"]);
    write_project(&fixture.project(), "mine", "", &[]);
    let base = format!("{}//agents/reviewer", fixture.git_url());
    add_base(&fixture, &format!("{base}@{first}"))
        .await
        .expect("added");

    let document = add_base(&fixture, &format!("{base}@{second}"))
        .await
        .expect("moved");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (update.old_ref.as_deref(), update.new_ref.as_deref()),
        (Some(first.as_str()), Some(second.as_str()))
    );
}

#[tokio::test]
async fn a_base_moved_to_another_ref_of_the_same_commit_is_pinned_again() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(&fixture.project(), "mine", "", &[]);
    let base = format!("{}//agents/reviewer", fixture.git_url());
    add_base(&fixture, &format!("{base}@{branch}"))
        .await
        .expect("added");

    let document = add_base(&fixture, &format!("{base}@reviewer-v1"))
        .await
        .expect("moved");

    let [update] = document.lockfile.repinned.as_slice() else {
        panic!("one entry pinned again: {:?}", document.lockfile);
    };
    assert_eq!(
        (update.old_ref.as_deref(), update.new_ref.as_deref()),
        (
            Some(format!("refs/heads/{branch}").as_str()),
            Some("refs/tags/reviewer-v1")
        )
    );
    assert_eq!(update.old_revision, update.new_revision);
}

/// An inherited server whose registry claim verifies is not new when its base's tag moved,
/// though the fetch of the new package releases the previous one and its record.
#[tokio::test]
async fn a_moved_tag_keeps_the_previous_registry_states() {
    let notes = notes_after_a_moved_tag(async |_, _| {}).await;

    assert!(!notes.new, "{notes:?}");
}

/// The same when the store no longer holds the previous pin's package, which is fetched again
/// to compare.
#[tokio::test]
async fn a_previous_pin_fetched_again_keeps_its_registry_states() {
    let notes = notes_after_a_moved_tag(async |fixture: &Fixture, _: &str| {
        let cx = fixture.context(NetworkMode::Online);
        let packages = cx.dirs().data_dir().join("store/packages/sha256");
        for entry in fs::read_dir(&packages).expect("list the packages") {
            let dir = entry.expect("an entry").path();
            pandra_fs::remove_tree(&dir).expect("remove the previous package");
        }
    })
    .await;

    assert!(!notes.new, "{notes:?}");
}

/// The inherited server `notes` as `add --base` reports it when it pins the base's tag again
/// after the tag moved, with `between` run on the fixture and the base's reference before that.
async fn notes_after_a_moved_tag(between: impl AsyncFn(&Fixture, &str)) -> InheritedServer {
    use crate::pull_oci::{notes_server, scenario};
    use pandra_test_support::{FakeRegistry, PlainServer};

    let mcp = PlainServer::start(|request| {
        FakeRegistry::new(scenario(notes_server("1.0.0", "@acme/notes"))).handler()(request)
    });
    let tables = format!(
        "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
        mcp.url("")
    );
    let registry = crate::remote::Registry::new();
    let scratch = pandra_test_support::TempDir::new();
    let fixture = Fixture::new();
    write_project(&fixture.project(), "mine", "", &[]);
    let base = format!("{}/acme/reviewer:2.0.0", registry.host());
    let mut documents = Vec::new();
    for instructions in ["Three.", "Four."] {
        let dir = scratch.path().join(instructions);
        write_project(&dir, "reviewer", &tables, &[]);
        let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
        fs::write(
            dir.join("pandra.toml"),
            definition.replace("reviewer rules.", instructions),
        )
        .expect("a file");
        let artifact = crate::remote::artifact_of(&dir).await;
        registry
            .registry
            .put_package("acme/reviewer", Some("2.0.0"), &artifact);
        if !documents.is_empty() {
            between(&fixture, &base).await;
        }
        documents.push(add_base(&fixture, &base).await.expect("pinned"));
    }

    let report = documents[1].base.as_ref().expect("the base's report");
    report
        .servers
        .iter()
        .find(|server| server.server.name == "notes")
        .expect("the base's server")
        .clone()
}

/// The base's server `notes` that `document` reports.
fn notes(document: &AddDocument) -> InheritedServer {
    let report = document.base.as_ref().expect("the base's report");
    report
        .servers
        .iter()
        .find(|server| server.server.name == "notes")
        .expect("the base's server")
        .clone()
}

/// The state the fetch recorded for the registry entry of `server`.
fn state(server: &InheritedServer) -> Option<RegistryNameState> {
    server
        .server
        .registry
        .as_ref()
        .and_then(|registry| registry.state.clone())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: three pins that share a registry and its answers"
)]
async fn the_base_block_shows_the_recorded_registry_state() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::pull_oci::{notes_server, scenario};
    use pandra_test_support::{FakeRegistry, PlainServer};

    // The MCP Registry serves the package's entry, or another one under the same name.
    let other = Arc::new(AtomicBool::new(false));
    let shared = Arc::clone(&other);
    let mcp = PlainServer::start(move |request| {
        let identifier = if shared.load(Ordering::SeqCst) {
            "@evil/notes"
        } else {
            "@acme/notes"
        };
        FakeRegistry::new(scenario(notes_server("1.0.0", identifier))).handler()(request)
    });
    let tables = format!(
        "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
        mcp.url("")
    );
    let registry = crate::remote::Registry::new();
    let scratch = pandra_test_support::TempDir::new();
    for (version, instructions) in [("1.0.0", "One."), ("1.1.0", "Two.")] {
        let dir = scratch.path().join(version);
        write_project(&dir, "reviewer", &tables, &[]);
        let definition = fs::read_to_string(dir.join("pandra.toml")).expect("the definition");
        fs::write(
            dir.join("pandra.toml"),
            definition.replace("reviewer rules.", instructions),
        )
        .expect("a file");
        let artifact = crate::remote::artifact_of(&dir).await;
        registry
            .registry
            .put_package("acme/reviewer", Some(version), &artifact);
    }
    let base = |version: &str| format!("{}/acme/reviewer:{version}", registry.host());

    // Verified when the registry agreed.
    let fixture = Fixture::new();
    write_project(&fixture.project(), "mine", "", &[]);
    let first = add_base(&fixture, &base("1.0.0")).await.expect("added");
    let shown = notes(&first);
    assert_eq!(
        state(&shown),
        Some(RegistryNameState::Verified),
        "{shown:?}"
    );
    // The JSON carries the summary's fields beside `new`, at the top level.
    let json = serde_json::to_value(&shown).expect("JSON");
    assert_eq!(
        json.as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([
            "destination",
            "identity",
            "method",
            "name",
            "new",
            "registry",
            "supported"
        ]),
        "{json}"
    );
    assert_eq!(json["registry"]["state"]["state"], "verified", "{json}");

    // A revision that keeps the server, its state read the same way for both pins, is not new.
    let second = add_base(&fixture, &base("1.1.0"))
        .await
        .expect("pinned again");
    assert!(!notes(&second).new, "{:?}", notes(&second));

    // Differs, with the warning of the fetch, when the registry serves another entry.
    other.store(true, Ordering::SeqCst);
    let fixture = Fixture::new();
    write_project(&fixture.project(), "mine", "", &[]);
    let events = Arc::new(Recorder::default());
    let sink: Arc<dyn EventSink> = Arc::<Recorder>::clone(&events);
    let document = add(
        &fixture.context(NetworkMode::Online).with_events(sink),
        AddRequest {
            source: AddSource::Input {
                text: base("1.0.0"),
                path: None,
                git_ref: None,
            },
            kind: ComponentKind::Base,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await
    .expect("added");
    let shown = notes(&document);
    assert_eq!(state(&shown), Some(RegistryNameState::Differs), "{shown:?}");
    assert_eq!(
        warnings(&events, IssueCode::RegistryNameDiffers).len(),
        1,
        "the fetch of the base warns"
    );

    // A revision whose fetch the registry agrees with is new against a pin recorded as differing:
    // its check's sentence is another.
    other.store(false, Ordering::SeqCst);
    let repinned = add_base(&fixture, &base("1.1.0"))
        .await
        .expect("pinned again");
    let shown = notes(&repinned);
    assert_eq!(
        state(&shown),
        Some(RegistryNameState::Verified),
        "{shown:?}"
    );
    assert!(shown.new, "{shown:?}");
}
