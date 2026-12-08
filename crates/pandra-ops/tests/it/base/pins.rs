//! How a base's pin follows its ref, and what the store keeps of it.

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use crate::common::Fixture;
use crate::common::Recorder;
use crate::common::sessions::{Unusable, plant_unusable_record};
use pandra_fs::NetworkMode;
use pandra_ops::{
    AddRequest, AddSource, BuildOutput, BuildRequest, ComponentSelector, Context, EventSink,
    LockRequestMode, LockfileMode, OpError, PullRequest, RemoveComponentsRequest, add, agent_ls,
    build, pull, remove,
};
use pandra_package::Digest;
use pandra_project::LockMode;
use pandra_protocol::{ComponentKind, ErrorCode, Event, Identity, IssueCode, SessionId};
use pandra_state::Store;

use super::{add_base, git_base, locked_digest, reviewer_in_repository, write_project};

/// Builds the project at `dir` from its lockfile into `<dir>.pandra`.
async fn build_at(fixture: &Fixture, dir: &Path, network: NetworkMode) -> Result<(), OpError> {
    build(
        &fixture.context_at(network, dir.to_path_buf()),
        BuildRequest {
            project: None,
            output: BuildOutput::File(dir.with_extension("pandra")),
            lockfile: LockfileMode::Frozen,
        },
    )
    .await?;
    Ok(())
}

/// A refused upgrade of the base changes nothing in the store: its ref still names the pinned
/// package, which an offline build finds.
#[tokio::test]
async fn a_refused_base_upgrade_keeps_the_pinned_package() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(
        &fixture.project(),
        "mine",
        &format!(
            "{}exclude-skills = [\"triage\"]\n",
            git_base(
                &fixture,
                "agents/reviewer",
                &format!("branch = \"{branch}\"")
            )
        ),
        &[],
    );
    let cx = fixture.context(NetworkMode::Online);
    fixture
        .lock_in(&cx, LockRequestMode::Run(LockMode::Sync))
        .await
        .expect("locked");
    let pinned = locked_digest(&fixture);
    // The new revision lacks the skill the project excludes, which refuses the upgrade.
    let base = fixture.repo.path().join("agents/reviewer");
    fs::remove_dir_all(base.join("skills/triage")).expect("remove the skill");
    write_project(&base, "reviewer", "", &["review"]);
    fixture.repo.commit_all("no triage");

    let error = fixture
        .lock_in(
            &cx,
            LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base))),
        )
        .await
        .expect_err("refused");

    let codes: Vec<IssueCode> = error
        .to_error_object()
        .issues
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert_eq!(codes, [IssueCode::ExcludedNotFound]);
    assert_eq!(locked_digest(&fixture), pinned);
    let rows: Vec<Digest> = agent_ls(&cx, pandra_ops::ListScope::All)
        .await
        .expect("listed")
        .agents
        .iter()
        .map(|entry| entry.package_digest)
        .collect();
    assert_eq!(rows, [pinned]);
    build_at(&fixture, &fixture.project(), NetworkMode::Offline)
        .await
        .expect("the pinned package offline");
}

#[tokio::test]
async fn a_pin_fetched_only_to_compare_is_not_kept() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(
        &fixture,
        &format!("{}//agents/reviewer@{branch}", fixture.git_url()),
    )
    .await
    .expect("added");
    let second = fixture.root.path().join("second");
    fs::create_dir(&second).expect("a directory");
    fs::copy(
        fixture.project().join("pandra.toml"),
        second.join("pandra.toml"),
    )
    .expect("a copy");
    fs::copy(
        fixture.project().join("pandra.lock"),
        second.join("pandra.lock"),
    )
    .expect("a copy");
    fixture
        .repo
        .write("agents/reviewer/notes.md", b"More notes.\n");
    fixture.repo.commit_all("more");
    let upgrade = || LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base)));
    fixture
        .lock_in(&fixture.context(NetworkMode::Online), upgrade())
        .await
        .expect("the first project upgraded");
    let cx = fixture.context_at(NetworkMode::Online, second.clone());

    // The second project's previous pin is gone from the store: fetched again for the marks.
    let document = fixture
        .lock_in(&cx, upgrade())
        .await
        .expect("the second upgraded");

    assert_eq!(document.previous_unavailable, Vec::<String>::new());
    let rows: Vec<Digest> = agent_ls(&cx, pandra_ops::ListScope::All)
        .await
        .expect("listed")
        .agents
        .iter()
        .map(|entry| entry.package_digest)
        .collect();
    assert_eq!(rows, [locked_digest(&fixture)]);
}

/// A base added without a ref is recorded under the default branch, as `pull` records it.
#[tokio::test]
async fn a_base_without_a_ref_is_recorded_under_the_default_branch() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(&fixture.project(), "mine", "", &[]);

    add_base(&fixture, &format!("{}//agents/reviewer", fixture.git_url()))
        .await
        .expect("added");

    let cx = fixture.context(NetworkMode::Online);
    let records = Store::open(cx.dirs())
        .expect("store")
        .reference_records()
        .expect("records");
    let keys: Vec<Vec<&str>> = records
        .iter()
        .map(|record| record.pins.iter().map(|pin| pin.key.as_str()).collect())
        .collect();
    assert_eq!(keys, [vec!["default"]]);
}

#[tokio::test]
async fn a_moved_base_keeps_its_package_while_a_record_cannot_be_used() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    let branch = fixture.repo.git(&["symbolic-ref", "--short", "HEAD"]);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(
        &fixture,
        &format!("{}//agents/reviewer@{branch}", fixture.git_url()),
    )
    .await
    .expect("added");
    let old_digest = locked_digest(&fixture);
    let session = SessionId::from_random_bytes([9; 16]);
    plant_unusable_record(
        &fixture.context(NetworkMode::Online),
        session,
        Unusable::OlderForm,
    );
    fixture
        .repo
        .write("agents/reviewer/notes.md", b"More notes.\n");
    fixture.repo.commit_all("more");
    let events = Arc::new(Recorder::default());
    let sink: Arc<dyn EventSink> = Arc::<Recorder>::clone(&events);
    let cx = fixture.context(NetworkMode::Online).with_events(sink);

    fixture
        .lock_in(
            &cx,
            LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base))),
        )
        .await
        .expect("the base's ref moves");

    let store = Store::open(cx.dirs()).expect("store");
    assert!(
        store.package(&old_digest).expect("read").is_some(),
        "the old package stays"
    );
    let kept: Vec<_> = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::PackageKept => Some(issue),
            _ => None,
        })
        .collect();
    let [warning] = kept.as_slice() else {
        panic!("one warning: {kept:?}");
    };
    assert!(
        warning.message.starts_with(&old_digest.to_string()),
        "{}",
        warning.message
    );
    let details = warning.details.as_ref().expect("details");
    assert_eq!(
        details["remediation"][0]["command"].as_str(),
        Some(format!("pandra session remove --force {session}").as_str()),
        "{details}"
    );
}

/// A build that fetches its base by the lockfile's pin finds a package that only a session holds
/// in the store: the pin is recorded without a request, and the identity's installed reference,
/// another version, stays as it was.
#[tokio::test]
async fn a_base_fetch_of_a_session_held_package_keeps_the_installed_reference() {
    let fixture = Fixture::new();
    let (registry, reference) = super::reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, &reference).await.expect("added");
    let held = locked_digest(&fixture);
    let cx = fixture.context(NetworkMode::Online);
    pandra_fs::remove_tree(cx.dirs().data_dir()).expect("empty the data directory");
    let repository = format!("{}/acme/reviewer", registry.host());
    let identity = pandra_protocol::Identity::Oci(repository.clone());
    let pull_tag = |tag: &str| {
        pull(
            &cx,
            PullRequest {
                reference: format!("{repository}:{tag}"),
            },
        )
    };
    pull_tag("1.2.0").await.expect("pulled 1.2.0");
    crate::common::record_session(&cx, &identity, held);
    let newer = crate::remote::simple("Newer.\n").await;
    registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &newer);
    pull_tag("1.3.0").await.expect("pulled 1.3.0");
    let requests = registry.request_count();

    super::built(&fixture, NetworkMode::Online)
        .await
        .expect("built");

    let record = Store::read_only(cx.dirs())
        .reference_record(&identity)
        .expect("read the record")
        .expect("a record");
    assert_eq!(
        record.installed.map(|held| (held.key, held.digest)),
        Some(("tag:1.3.0".to_owned(), newer.digest()))
    );
    assert_eq!(
        record.pins.iter().map(|pin| pin.digest).collect::<Vec<_>>(),
        vec![held]
    );
    assert_eq!(registry.request_count(), requests, "nothing was requested");
}

/// A Git base whose locked package only a session holds is taken from the store and charged to
/// the build's read budget like a checkout, before anything records it: past the budget, the
/// build is refused and records no pin.
#[tokio::test]
async fn a_session_held_git_base_is_charged() {
    let fixture = Fixture::new();
    let reviewer = fixture.repo.path().join("agents/reviewer");
    write_project(&reviewer, "reviewer", "", &["huge"]);
    fs::write(
        reviewer.join("skills/huge/large.txt"),
        vec![b'x'; 130 << 10],
    )
    .expect("the large skill file");
    fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v1"]);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    let held = locked_digest(&fixture);
    let cx = fixture.context(NetworkMode::Online);
    pandra_fs::remove_tree(cx.dirs().data_dir()).expect("empty the data directory");
    let source = format!("{}//agents/reviewer", fixture.git_url());
    let pull_at = |tag: &str| {
        pull(
            &cx,
            PullRequest {
                reference: format!("{source}@{tag}"),
            },
        )
    };
    pull_at("reviewer-v1").await.expect("pulled v1");
    let identity = match pandra_protocol::Reference::parse(&source) {
        Ok(pandra_protocol::Reference::Git(git)) => pandra_protocol::Identity::of_git(&git),
        other => panic!("a Git reference: {other:?}"),
    };
    crate::common::record_session(&cx, &identity, held);
    fs::write(reviewer.join("skills/huge/large.txt"), b"small").expect("a smaller file");
    fixture.repo.commit_all("reviewer v2");
    fixture.repo.git(&["tag", "reviewer-v2"]);
    pull_at("reviewer-v2").await.expect("pulled v2");
    let small = fixture.with_limits(pandra_ops::OperationLimits {
        read: pandra_package::Limits {
            max_bytes: 64 << 10,
            ..pandra_package::Limits::default()
        },
        ..pandra_ops::OperationLimits::default()
    });

    let error = super::built(&small, NetworkMode::Online)
        .await
        .expect_err("the base is past the budget");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let record = Store::read_only(cx.dirs())
        .reference_record(&identity)
        .expect("read the record")
        .expect("a record");
    assert_eq!(record.pins, Vec::new());
    assert_eq!(
        record.installed.map(|installed| installed.key),
        Some("ref:reviewer-v2".to_owned())
    );
}

/// A pull of a Git agent builds it in a checkout that it removes after, so the base that build
/// fetches by the agent's own lockfile is pinned by no lockfile.
#[tokio::test]
async fn a_pulled_git_agent_pins_no_base() {
    let fixture = Fixture::new();
    write_project(
        &fixture.repo.path().join("agents/reviewer"),
        "reviewer",
        "",
        &["review"],
    );
    fixture.repo.commit_all("reviewer");
    fixture.repo.git(&["tag", "reviewer-v1"]);
    write_project(
        &fixture.project(),
        "top",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    let top = fixture.repo.path().join("agents/top");
    fs::create_dir_all(&top).expect("the agent's directory");
    for file in ["pandra.toml", "pandra.lock"] {
        fs::copy(fixture.project().join(file), top.join(file)).expect("the agent's files");
    }
    fixture.repo.commit_all("top");
    let cx = fixture.context(NetworkMode::Online);
    pandra_fs::remove_tree(cx.dirs().data_dir()).expect("empty the data directory");

    pull(
        &cx,
        PullRequest {
            reference: format!("{}//agents/top", fixture.git_url()),
        },
    )
    .await
    .expect("pulled");

    let pins = Store::read_only(cx.dirs())
        .lockfile_pins()
        .expect("read the pins");
    assert_eq!(pins.into_keys().collect::<Vec<_>>(), Vec::<PathBuf>::new());
}

/// The lockfile of the project in `dir`, as a pin records it.
fn lockfile_of(dir: &Path) -> PathBuf {
    fs::canonicalize(dir)
        .expect("a canonical directory")
        .join("pandra.lock")
}

/// The digests the store's pins of `lockfile` hold, sorted.
fn pinned_by(cx: &Context, lockfile: &Path) -> Vec<Digest> {
    let mut digests: Vec<Digest> = Store::read_only(cx.dirs())
        .lockfile_pins()
        .expect("read the pins")
        .remove(lockfile)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, pin)| pin.digest)
        .collect();
    digests.sort();
    digests
}

/// `pandra add --base TEXT` in the project at `dir`.
async fn add_base_at(fixture: &Fixture, dir: &Path, text: &str) -> Result<(), OpError> {
    add(
        &fixture.context_at(NetworkMode::Online, dir.to_path_buf()),
        AddRequest {
            source: AddSource::Input {
                text: text.to_owned(),
                path: None,
                git_ref: None,
            },
            kind: ComponentKind::Base,
            skills: Vec::new(),
            exclude_skills: Vec::new(),
            no_hooks: false,
        },
    )
    .await?;
    Ok(())
}

/// `pandra lock --upgrade --base` in the project at `dir`.
async fn upgrade_base_at(fixture: &Fixture, dir: &Path) -> Result<(), OpError> {
    fixture
        .lock_in(
            &fixture.context_at(NetworkMode::Online, dir.to_path_buf()),
            LockRequestMode::Run(LockMode::Upgrade(Some(ComponentSelector::Base))),
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_base_is_pinned_by_its_lockfile() {
    let fixture = Fixture::new();
    let (registry, reference) = super::reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);

    add_base(&fixture, &reference).await.expect("added");

    let cx = fixture.context(NetworkMode::Online);
    assert_eq!(
        pinned_by(&cx, &lockfile_of(&fixture.project())),
        vec![locked_digest(&fixture)]
    );
    let record = Store::read_only(cx.dirs())
        .reference_record(&Identity::Oci(format!("{}/acme/reviewer", registry.host())))
        .expect("read the record")
        .expect("a record");
    assert_eq!(record.installed, None);
}

#[tokio::test]
async fn two_projects_keep_their_own_base() {
    let fixture = Fixture::new();
    let registry = crate::remote::Registry::new();
    let [one, two, three] = [
        crate::remote::simple("One.\n").await,
        crate::remote::simple("Two.\n").await,
        crate::remote::simple("Three.\n").await,
    ];
    registry
        .registry
        .put_package("acme/reviewer", Some("stable"), &one);
    registry
        .registry
        .put_package("acme/reviewer", Some("2.0.0"), &two);
    let repository = format!("{}/acme/reviewer", registry.host());
    let first = fixture.project();
    let second = fixture.root.path().join("second");
    write_project(&first, "first", "", &[]);
    write_project(&second, "second", "", &[]);
    add_base_at(&fixture, &first, &format!("{repository}:stable"))
        .await
        .expect("the first added");
    add_base_at(&fixture, &second, &format!("{repository}:2.0.0"))
        .await
        .expect("the second added");
    registry
        .registry
        .put_package("acme/reviewer", Some("stable"), &three);

    upgrade_base_at(&fixture, &first).await.expect("upgraded");

    let cx = fixture.context(NetworkMode::Online);
    assert_eq!(pinned_by(&cx, &lockfile_of(&first)), vec![three.digest()]);
    assert_eq!(pinned_by(&cx, &lockfile_of(&second)), vec![two.digest()]);
    let store = Store::read_only(cx.dirs());
    let stored = [one, two, three].map(|package| {
        store
            .package(&package.digest())
            .expect("read the store")
            .is_some()
    });
    assert_eq!(stored, [false, true, true]);
}

#[tokio::test]
async fn remove_base_drops_the_pin() {
    let fixture = Fixture::new();
    let (_registry, reference) = super::reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, &reference).await.expect("added");
    let held = locked_digest(&fixture);
    let cx = fixture.context(NetworkMode::Online);

    remove(
        &cx,
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Base),
        },
    )
    .await
    .expect("removed");

    assert_eq!(
        pinned_by(&cx, &lockfile_of(&fixture.project())),
        Vec::<Digest>::new()
    );
    assert!(
        Store::read_only(cx.dirs())
            .package(&held)
            .expect("read the store")
            .is_none()
    );
}

/// Grows the store's only reference record to 200 bytes under the 4 MiB its reader accepts, with
/// pins of long lockfile paths of the package `digest`.
fn fill_record(cx: &Context, digest: Digest) {
    const MAX_RECORD_BYTES: usize = 4 * 1024 * 1024;
    let target = MAX_RECORD_BYTES - 200;
    let path = fs::read_dir(cx.dirs().data_dir().join("store/references"))
        .expect("list the records")
        .next()
        .expect("one record")
        .expect("an entry")
        .path();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).expect("read the record")).expect("JSON");
    let size =
        |record: &serde_json::Value| serde_json::to_vec_pretty(record).expect("JSON").len() + 1;
    let pin = |lockfile: String| {
        serde_json::json!({
            "lockfile": lockfile,
            "key": format!("digest:{digest}"),
            "digest": digest.to_string(),
        })
    };
    let long = |n: usize| pin(format!("/x{n:06}/{}", "p".repeat(4000)));
    let push = |record: &mut serde_json::Value, pin: serde_json::Value| {
        record["pins"].as_array_mut().expect("pins").push(pin);
    };
    // Every long pin adds the same number of bytes, measured once.
    let before = size(&record);
    push(&mut record, long(0));
    let each = size(&record) - before;
    for n in 1..(target - 5000 - before) / each {
        push(&mut record, long(n));
    }
    push(&mut record, pin("/y".to_owned()));
    let fill = target - size(&record);
    let last = record["pins"].as_array().expect("pins").len() - 1;
    record["pins"][last]["lockfile"] = format!("/y{}", "q".repeat(fill)).into();
    let mut bytes = serde_json::to_vec_pretty(&record).expect("JSON");
    bytes.push(b'\n');
    assert_eq!(bytes.len(), target, "the planted record's size");
    fs::write(&path, &bytes).expect("plant the record");
}

/// The entries under the store's `packages` directory.
fn package_entries(cx: &Context) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    let mut dirs = vec![cx.dirs().data_dir().join("store/packages")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("list") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path.clone());
            }
            entries.push(path);
        }
    }
    entries.sort();
    entries
}

#[tokio::test]
async fn a_base_past_the_record_limit_changes_nothing() {
    for row in ["lock_upgrade", "add_base"] {
        let fixture = Fixture::new();
        let registry = crate::remote::Registry::new();
        let [old, new] = [
            crate::remote::simple("Old.\n").await,
            crate::remote::simple("New.\n").await,
        ];
        registry
            .registry
            .put_package("acme/reviewer", Some("stable"), &old);
        let repository = format!("{}/acme/reviewer", registry.host());
        write_project(&fixture.project(), "mine", "", &[]);
        add_base(&fixture, &format!("{repository}:stable"))
            .await
            .expect("added");
        registry
            .registry
            .put_package("acme/reviewer", Some("2.0.0"), &new);
        registry
            .registry
            .put_package("acme/reviewer", Some("stable"), &new);
        let cx = fixture.context(NetworkMode::Online);
        fill_record(&cx, old.digest());
        let files = || {
            [
                fs::read(fixture.project().join("pandra.toml")).expect("pandra.toml"),
                fs::read(fixture.project().join("pandra.lock")).expect("pandra.lock"),
            ]
        };
        let (before, packages) = (files(), package_entries(&cx));

        let error = match row {
            "lock_upgrade" => upgrade_base_at(&fixture, &fixture.project()).await,
            _ => add_base(&fixture, &format!("{repository}:2.0.0"))
                .await
                .map(drop),
        }
        .expect_err("the record would be too large");

        assert_eq!(error.code(), ErrorCode::RecordTooLarge, "{row}: {error:?}");
        assert!(files() == before, "{row}: a file changed");
        assert_eq!(package_entries(&cx), packages, "{row}");
    }
}

/// A record that cannot be read refuses `remove --base` before it changes `pandra.toml` or
/// `pandra.lock`, since dropping the base's pin reads the records.
#[tokio::test]
async fn an_unreadable_record_refuses_a_base_removal_before_the_files() {
    let fixture = Fixture::new();
    let (_registry, reference) = super::reviewer_in_registry(&fixture).await;
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(&fixture, &reference).await.expect("added");
    let cx = fixture.context(NetworkMode::Online);
    let files = || {
        ["pandra.toml", "pandra.lock"]
            .map(|file| fs::read_to_string(fixture.project().join(file)).expect("a project file"))
    };
    let before = files();
    crate::common::damage_reference_records(&cx);

    let error = remove(
        &cx,
        RemoveComponentsRequest {
            selector: Some(ComponentSelector::Base),
        },
    )
    .await
    .expect_err("a record cannot be read");

    assert_eq!(error.code(), ErrorCode::RecordInvalid, "{error:?}");
    assert_eq!(files(), before);
}
