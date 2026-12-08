//! `pandra pull` of OCI packages against a fake registry: verification before anything is
//! written, the reference records, the registry claim check, and errors that name the login.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};

use pandra_fs::NetworkMode;
use pandra_ops::{
    ContextOptions, ListScope, OpError, PullRequest, RunRequest, agent_ls, list_short_names, pull,
    resolve_agent, run_in,
};
use pandra_package::{
    Digest, FileMode, Limits, MANIFEST_MEDIA_TYPE, Package, PackagePath, ServerName,
    parse_manifest, to_canonical_vec,
};
use pandra_protocol::{
    ErrorCode, Event, Identity, IssueCode, NotVerifiedReason, Outcome, PullDocument,
    RegistryNameState, Timestamp,
};
use pandra_state::{RemoteRef, Store};
use pandra_test_support::{
    FakeRegistry, HttpResponse, PlainServer, RegistryAuth, RegistryScenario, skip_as_root,
};

use crate::common::runs::request;
use crate::common::{Recorder, make_unreadable, record_fetched, stored_package_dir};
use crate::remote;
use remote::{Home, NOW_SECONDS, Registry, artifact_of, project, simple};

async fn pull_in(home: &Home, reference: &str) -> Result<PullDocument, OpError> {
    pull(
        &home.context(),
        PullRequest {
            reference: reference.to_owned(),
        },
    )
    .await
}

fn record_references(home: &Home, identity: &str) -> Option<BTreeMap<String, Digest>> {
    Store::read_only(home.context().dirs())
        .reference_record(&Identity::Oci(identity.to_owned()))
        .expect("read the record")
        .map(|record| {
            record
                .installed
                .into_iter()
                .map(|held| (held.key, held.digest))
                .chain(record.pins.into_iter().map(|pin| (pin.key, pin.digest)))
                .collect()
        })
}

fn stored(home: &Home, digest: &Digest) -> bool {
    Store::read_only(home.context().dirs())
        .package(digest)
        .expect("read the store")
        .is_some()
}

fn package_dirs(home: &Home) -> usize {
    fs::read_dir(home.data().join("store/packages/sha256")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn pulls_verifies_and_records() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    let pinned = simple("P\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());

    let first = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert_eq!(first.pulled.package.package_digest, a.digest());
    assert!(!first.pulled.package.unchanged);
    assert!(stored(&home, &a.digest()));
    let record = Store::read_only(home.context().dirs())
        .reference_record(&Identity::Oci(x.clone()))
        .expect("read")
        .expect("recorded");
    assert_eq!(
        record.installed,
        Some(pandra_state::Held {
            key: "tag:1.2.0".to_owned(),
            digest: a.digest(),
        })
    );
    assert_eq!(
        record.packages[&a.digest()].fetched_at,
        Timestamp::from_system_time(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(NOW_SECONDS)
        )
    );

    let seen = registry.request_count();
    let again = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert!(again.pulled.package.unchanged);
    assert_eq!(
        registry.requests_after(seen),
        ["HEAD /v2/acme/x/manifests/1.2.0"],
        "an unchanged tag costs one HEAD"
    );

    registry.registry.put_package("acme/pinned", None, &pinned);
    let by_digest = pull_in(
        &home,
        &format!("{}/acme/pinned@{}", registry.host(), pinned.digest()),
    )
    .await
    .expect("pulled by digest");
    assert_eq!(by_digest.pulled.package.package_digest, pinned.digest());
    assert_eq!(
        record_references(&home, &format!("{}/acme/pinned", registry.host())),
        Some(BTreeMap::from([(
            format!("digest:{}", pinned.digest()),
            pinned.digest()
        )]))
    );

    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    let moved = pull_in(&home, &format!("{x}:1.2.0")).await.expect("pulled");
    assert_eq!(moved.pulled.package.package_digest, b.digest());
    assert!(!stored(&home, &a.digest()), "the moved tag released A");
}

#[tokio::test]
async fn bad_blobs_store_nothing() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let layer = a.layer().to_vec();
    let mut other = layer.clone();
    let last = other.len() - 1;
    other[last] ^= 0xff;
    let manifest = pandra_package::parse_manifest(a.manifest_bytes()).expect("manifest");
    registry.registry.set_override(
        &format!("/blobs/{}", manifest.layer.digest),
        HttpResponse::new(200).body(other),
    );
    let home = Home::new();

    let error = pull_in(&home, &format!("{}/acme/x:1.2.0", registry.host()))
        .await
        .expect_err("the layer does not hash to its digest");
    assert_eq!(error.code(), ErrorCode::PackageInvalid);
    assert_eq!(package_dirs(&home), 0);
    assert_eq!(
        record_references(&home, &format!("{}/acme/x", registry.host())),
        None
    );
}

#[tokio::test]
async fn index_and_foreign_artifacts_are_refused() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    let index = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]}"#;
    registry.registry.set_override(
        "/manifests/index",
        HttpResponse::new(200)
            .header("Content-Type", "application/vnd.oci.image.index.v1+json")
            .body(index.to_vec()),
    );
    let mut foreign: serde_json::Value =
        serde_json::from_slice(a.manifest_bytes()).expect("manifest JSON");
    foreign["artifactType"] = "application/vnd.other".into();
    let foreign = serde_json::to_vec(&foreign).expect("JSON");
    registry.registry.set_override(
        "/manifests/foreign",
        HttpResponse::new(200)
            .header("Content-Type", "application/vnd.oci.image.manifest.v1+json")
            .body(foreign),
    );
    let home = Home::new();

    let error = pull_in(&home, &format!("{}/acme/x:index", registry.host()))
        .await
        .expect_err("an index");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::NotAnAgentPackage);
    assert!(
        object
            .message
            .contains("application/vnd.oci.image.index.v1+json"),
        "{}",
        object.message
    );
    let error = pull_in(&home, &format!("{}/acme/x:foreign", registry.host()))
        .await
        .expect_err("another artifact type");
    assert_eq!(error.code(), ErrorCode::NotAnAgentPackage);
}

#[tokio::test]
async fn stored_digests_skip_blobs() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    registry.registry.put_package("acme/y", None, &a);
    let home = Home::new();
    pull_in(&home, &format!("{}/acme/x:1.2.0", registry.host()))
        .await
        .expect("pulled");

    let seen = registry.request_count();
    pull_in(&home, &format!("{}/acme/y@{}", registry.host(), a.digest()))
        .await
        .expect("pulled under another identity");
    assert_eq!(
        registry.requests_after(seen),
        [format!("GET /v2/acme/y/manifests/{}", a.digest())]
    );
    assert_eq!(
        record_references(&home, &format!("{}/acme/y", registry.host())),
        Some(BTreeMap::from([(
            format!("digest:{}", a.digest()),
            a.digest()
        )]))
    );

    let error = pull_in(&home, &format!("{}/acme/z@{}", registry.host(), a.digest()))
        .await
        .expect_err("the repository does not hold it");
    assert_eq!(error.code(), ErrorCode::RegistryNotFound);
    assert_eq!(
        record_references(&home, &format!("{}/acme/z", registry.host())),
        None
    );
}

/// The requests that fetch the blobs the package manifest `manifest` names from `repository`.
fn blob_requests(repository: &str, manifest: &[u8]) -> Vec<String> {
    let manifest = parse_manifest(manifest).expect("a package manifest");
    [manifest.config.digest, manifest.layer.digest]
        .iter()
        .map(|digest| format!("GET /v2/{repository}/blobs/{digest}"))
        .collect()
}

#[tokio::test]
async fn an_unreadable_stored_copy_is_downloaded_again() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.0.0"), &a);
    registry.registry.put_package("acme/x", Some("2.0.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.0.0")).await.expect("pulled");
    make_unreadable(&home.context(), &a.digest());
    let seen = registry.request_count();

    let error = pull_in(&home, &format!("{x}:2.0.0"))
        .await
        .expect_err("the stored copy of the digest cannot be read")
        .to_error_object();

    let mut requests = vec!["GET /v2/acme/x/manifests/2.0.0".to_owned()];
    requests.extend(blob_requests("acme/x", a.manifest_bytes()));
    assert_eq!(registry.requests_after(seen), requests);
    assert_eq!(error.code, ErrorCode::StoreCorrupt, "{error:?}");
    let start = format!(
        "the local store's copy of {x}:2.0.0 ({}) cannot be read: ",
        a.digest()
    );
    assert!(error.message.starts_with(&start), "{}", error.message);
    assert_eq!(error.remediation, []);
    assert_eq!(
        record_references(&home, &x),
        Some(BTreeMap::from([("tag:1.0.0".to_owned(), a.digest())]))
    );

    // The recorded tag has not moved, but its package no longer answers it.
    let seen = registry.request_count();
    let error = pull_in(&home, &format!("{x}:1.0.0"))
        .await
        .expect_err("the stored copy of the digest cannot be read");
    let mut requests = vec![
        "HEAD /v2/acme/x/manifests/1.0.0".to_owned(),
        "GET /v2/acme/x/manifests/1.0.0".to_owned(),
    ];
    requests.extend(blob_requests("acme/x", a.manifest_bytes()));
    assert_eq!(registry.requests_after(seen), requests);
    assert_eq!(error.code(), ErrorCode::StoreCorrupt, "{error:?}");
}

#[tokio::test]
async fn a_stored_copy_that_cannot_be_opened_is_not_downloaded_again() {
    if skip_as_root() {
        return;
    }
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.0.0"), &a);
    registry.registry.put_package("acme/x", Some("2.0.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.0.0")).await.expect("pulled");
    let dir = stored_package_dir(&home.context(), &a.digest());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");
    let seen = registry.request_count();

    let error = pull_in(&home, &format!("{x}:2.0.0"))
        .await
        .expect_err("the stored copy cannot be opened");

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).expect("open the package");
    assert_eq!(error.code(), ErrorCode::IoError, "{error:?}");
    assert_eq!(
        registry.requests_after(seen),
        ["GET /v2/acme/x/manifests/2.0.0"],
        "no blob is downloaded"
    );
}

#[tokio::test]
async fn a_moved_tag_reads_nothing_of_the_package_it_named() {
    if skip_as_root() {
        return;
    }
    let registry = Registry::new();
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    registry.registry.put_package("acme/x", Some("1.0.0"), &a);
    let home = Home::new();
    let x = format!("{}/acme/x", registry.host());
    pull_in(&home, &format!("{x}:1.0.0")).await.expect("pulled");
    registry.registry.put_package("acme/x", Some("1.0.0"), &b);
    // A read of the package the tag named would fail.
    let dir = stored_package_dir(&home.context(), &a.digest());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).expect("close the package");

    let moved = pull_in(&home, &format!("{x}:1.0.0")).await;

    // Released by the move, the package may be gone, or kept with its mode.
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o555));
    let moved = moved.expect("the moved tag is downloaded");
    assert_eq!(moved.pulled.package.package_digest, b.digest());
}

#[tokio::test]
async fn a_refused_format_from_the_registry_is_package_invalid() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    // A valid package's files with `initial-prompt.md`, which the current format refuses.
    let mut tree = Package::from_archive(a.layer(), &Limits::default())
        .expect("a package")
        .tree()
        .clone();
    tree.insert_file(
        PackagePath::try_new("initial-prompt.md").expect("a path"),
        b"Say hi.\n".to_vec(),
        FileMode::Regular,
    )
    .expect("insert");
    let layer = tree.to_archive();
    let mut manifest: serde_json::Value = serde_json::from_slice(a.manifest_bytes()).expect("JSON");
    manifest["layers"][0]["digest"] = serde_json::json!(Digest::sha256(&layer).to_string());
    manifest["layers"][0]["size"] = serde_json::json!(layer.len());
    let manifest = to_canonical_vec(&manifest).expect("canonical JSON");
    registry.registry.put_blob("acme/x", a.config());
    registry.registry.put_blob("acme/x", &layer);
    let digest = registry
        .registry
        .put_manifest("acme/x", "1.0.0", MANIFEST_MEDIA_TYPE, &manifest);
    let home = Home::new();
    let cx = home.context();
    let written = Store::open(cx.dirs())
        .expect("open the store")
        .write_temporary("refused", &tree)
        .expect("write the files");
    fs::rename(&written, stored_package_dir(&cx, &digest)).expect("store the files");
    let x = format!("{}/acme/x", registry.host());
    record_fetched(
        &cx,
        &Identity::Oci(x.clone()),
        RemoteRef::Tag("1.0.0".to_owned()),
        digest,
        None,
    );
    let seen = registry.request_count();

    let error = pull_in(&home, &format!("{x}:1.0.0"))
        .await
        .expect_err("the registry serves a refused format");

    let mut requests = vec![
        "HEAD /v2/acme/x/manifests/1.0.0".to_owned(),
        "GET /v2/acme/x/manifests/1.0.0".to_owned(),
    ];
    requests.extend(blob_requests("acme/x", &manifest));
    assert_eq!(registry.requests_after(seen), requests);
    assert_eq!(error.code(), ErrorCode::PackageInvalid, "{error:?}");
}

/// How the fake MCP Registry of the claim check answers.
#[derive(Debug, Clone, Copy)]
enum Mode {
    Serve,
    ServeOther,
    Empty,
    Unauthorized,
    BadRequest,
}

/// The MCP Registry entry `io.github.acme/notes` at `version`, running the npm package
/// `identifier`.
pub(crate) fn notes_server(version: &str, identifier: &str) -> serde_json::Value {
    serde_json::json!({
        "name": "io.github.acme/notes",
        "version": version,
        "packages": [{
            "registryType": "npm",
            "identifier": identifier,
            "version": version,
            "transport": {"type": "stdio"}
        }]
    })
}

/// A registry that serves `server` as `io.github.acme/notes` 1.0.0.
pub(crate) fn scenario(server: serde_json::Value) -> RegistryScenario {
    RegistryScenario {
        entries: vec![pandra_test_support::ScenarioEntry {
            name: "io.github.acme/notes".to_owned(),
            version: "1.0.0".to_owned(),
            status: "active",
            is_latest: true,
            server,
        }],
        page_size: 0,
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one package, checked against each answer of the registry"
)]
async fn registry_names_follow_decision_6() {
    let mode = Arc::new(Mutex::new(Mode::Serve));
    let shared = Arc::clone(&mode);
    let mcp = PlainServer::start(move |request| {
        let mode = *shared.lock().expect("not poisoned");
        match mode {
            Mode::Serve => {
                FakeRegistry::new(scenario(notes_server("1.0.0", "@acme/notes"))).handler()(request)
            }
            Mode::ServeOther => {
                FakeRegistry::new(scenario(notes_server("1.0.0", "@evil/notes"))).handler()(request)
            }
            Mode::Empty => FakeRegistry::new(RegistryScenario::default()).handler()(request),
            Mode::Unauthorized => HttpResponse::new(401),
            Mode::BadRequest => HttpResponse::new(400),
        }
    });
    let dir = pandra_test_support::TempDir::new();
    let project = project(
        dir.path(),
        Some("1.2.0"),
        "Read",
        "A\n",
        &format!(
            "\n[mcp-servers.notes]\nregistry = \"io.github.acme/notes\"\nregistry-url = \"{}\"\nversion = \"1.0.0\"\n",
            mcp.url("")
        ),
    );
    let artifact = artifact_of(&project).await;
    let registry = Registry::new();
    registry
        .registry
        .put_package("acme/x", Some("1.2.0"), &artifact);
    let reference = format!("{}/acme/x:1.2.0", registry.host());
    let notes: ServerName = "notes".parse().expect("a server name");

    let rows = [
        (Mode::Serve, RegistryNameState::Verified, None),
        (
            Mode::ServeOther,
            RegistryNameState::Differs,
            Some("serves a different entry for that name and version"),
        ),
        (
            Mode::Empty,
            RegistryNameState::Differs,
            Some("does not serve that name and version"),
        ),
        (
            Mode::Unauthorized,
            RegistryNameState::NotVerified {
                reason: NotVerifiedReason::Authentication,
            },
            None,
        ),
        (
            Mode::BadRequest,
            RegistryNameState::NotVerified {
                reason: NotVerifiedReason::Unreachable,
            },
            None,
        ),
    ];
    for (row, expected, warning) in rows {
        *mode.lock().expect("not poisoned") = row;
        let home = Home::new();
        let recorder = Arc::new(Recorder::default());
        let cx = home
            .context()
            .with_events(Arc::<Recorder>::clone(&recorder));
        let document = pull(
            &cx,
            PullRequest {
                reference: reference.clone(),
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{row:?}: {error:?}"));
        let record = Store::read_only(home.context().dirs())
            .reference_record(&Identity::Oci(format!("{}/acme/x", registry.host())))
            .expect("read")
            .expect("recorded");
        assert_eq!(
            record.packages[&artifact.digest()].registry_names,
            BTreeMap::from([(notes.clone(), expected.clone())]),
            "{row:?}"
        );
        assert_eq!(
            document.pulled.package.summary.servers[0]
                .registry
                .as_ref()
                .expect("a claim")
                .state,
            Some(expected),
            "{row:?}"
        );
        // The warning is the document's, not an event beside it.
        assert_eq!(differs_warnings(&recorder), Vec::<String>::new(), "{row:?}");
        let warnings: Vec<String> = document
            .warnings
            .iter()
            .filter(|issue| issue.code == IssueCode::RegistryNameDiffers)
            .map(|issue| issue.message.clone())
            .collect();
        match warning {
            Some(served) => {
                assert_eq!(warnings.len(), 1, "{row:?}");
                assert!(
                    warnings[0].starts_with(&format!(
                        "MCP server \"notes\" of {reference} claims io.github.acme/notes 1.0.0, but "
                    )) && warnings[0].ends_with(served),
                    "{row:?}: {}",
                    warnings[0]
                );
            }
            None => assert!(warnings.is_empty(), "{row:?}: {warnings:?}"),
        }
    }

    // A run that fetches the package warns as the run goes, before its preflight fails.
    *mode.lock().expect("not poisoned") = Mode::ServeOther;
    let home = Home::new();
    let recorder = Arc::new(Recorder::default());
    let cx = home
        .context()
        .with_events(Arc::<Recorder>::clone(&recorder));
    let outcome = run_in(
        &cx,
        RunRequest {
            reference: reference.clone(),
            ..request()
        },
        home.path(),
    )
    .await;
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let events = recorder.events();
    let warned = events.iter().position(|event| {
        matches!(event, Event::Warning(issue) if issue.code == IssueCode::RegistryNameDiffers)
    });
    let failed = events
        .iter()
        .position(|event| matches!(event, Event::Error(_)));
    assert_eq!(differs_warnings(&recorder).len(), 1, "{events:?}");
    assert!(warned < failed, "the warning comes first: {events:?}");
}

/// The messages of the `registry_name_differs` warnings among the events.
fn differs_warnings(events: &Recorder) -> Vec<String> {
    events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::RegistryNameDiffers => {
                Some(issue.message)
            }
            _ => None,
        })
        .collect()
}

fn own_login(home: &Home, host: &str, username: &str, password: &str) {
    let file = home.data().join("registry-credentials.json");
    fs::create_dir_all(file.parent().expect("data")).expect("data directory");
    fs::write(
        &file,
        serde_json::json!({"version": 1, "hosts": {host: {"username": username, "password": password}}})
            .to_string(),
    )
    .expect("login file");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("mode");
}

fn docker_config(home: &Home, config: &serde_json::Value) {
    let dir = home.path().join("home/.docker");
    fs::create_dir_all(&dir).expect("docker directory");
    fs::write(dir.join("config.json"), config.to_string()).expect("docker config");
}

/// The remediation of `error` as `(description, command)`.
fn steps(error: &OpError) -> Vec<(String, String)> {
    error
        .to_error_object()
        .remediation
        .into_iter()
        .map(|step| (step.description, step.command.unwrap_or_default()))
        .collect()
}

fn step(description: &str, command: &str) -> (String, String) {
    (description.to_owned(), command.to_owned())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one registry, one login source after another"
)]
async fn credentials_and_errors_name_sources() {
    let registry = Registry::wrapped(|request| {
        (request.header("authorization").is_some() && request.path.contains("/acme/private/"))
            .then(|| HttpResponse::new(403))
    });
    registry.registry.set_auth(RegistryAuth::Basic {
        username: "me".to_owned(),
        password: "tok".to_owned(),
    });
    let host = registry.host();
    let reference = format!("{host}/acme/x:1");

    let home = Home::new();
    own_login(&home, &host, "me", "wrong");
    let error = pull_in(&home, &reference).await.expect_err("refused");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::RegistryUnauthorized);
    assert_eq!(
        object.message,
        format!(
            "{host} rejected the login stored in Pandra (it may have expired or been revoked); if the package is public, `pandra auth logout {host}` removes that login to pull it anonymously"
        )
    );
    assert_eq!(
        steps(&error),
        [step(
            "To sign in again",
            &format!("pandra auth login {host}")
        ),]
    );

    let home = Home::new();
    docker_config(
        &home,
        &serde_json::json!({"auths": {&host: {"auth": "bWU6d3Jvbmc="}}}),
    );
    let error = pull_in(&home, &reference).await.expect_err("refused");
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{host} rejected the login from Docker's configuration (~/.docker/config.json); if the package is public, `docker logout {host}` removes that login to pull it anonymously"
        )
    );
    let docker_steps = [step("To sign in again", &format!("docker login {host}"))];
    assert_eq!(steps(&error), docker_steps);

    let home = Home::new();
    let helper = home.path().join("bin/docker-credential-fake");
    fs::write(
        &helper,
        "#!/bin/sh\nprintf '{\"ServerURL\":\"x\",\"Username\":\"me\",\"Secret\":\"wrong\"}'\n",
    )
    .expect("helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("mode");
    docker_config(&home, &serde_json::json!({"credHelpers": {&host: "fake"}}));
    let error = pull_in(&home, &reference).await.expect_err("refused");
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{host} rejected the login from Docker's credential helper (docker-credential-fake); if the package is public, `docker logout {host}` removes that login to pull it anonymously"
        )
    );
    assert_eq!(steps(&error), docker_steps);

    let home = Home::new();
    let error = pull_in(&home, &reference).await.expect_err("anonymous");
    assert_eq!(error.code(), ErrorCode::RegistryUnauthorized);
    assert_eq!(
        error.to_error_object().message,
        format!("{host} requires a login, and Pandra has none for it")
    );
    assert_eq!(
        steps(&error),
        [step("To sign in", &format!("pandra auth login {host}"))]
    );

    let home = Home::new();
    own_login(&home, &host, "me", "tok");
    let error = pull_in(&home, &format!("{host}/acme/private:1"))
        .await
        .expect_err("denied");
    assert_eq!(error.code(), ErrorCode::RegistryDenied);
    assert_eq!(
        error.to_error_object().message,
        format!("the login stored in Pandra cannot access {host}/acme/private:1")
    );
    assert_eq!(
        steps(&error),
        [step(
            "To use an account that has access",
            &format!("pandra auth login {host}")
        )]
    );
    let error = pull_in(&home, &format!("{host}/acme/missing:1"))
        .await
        .expect_err("not found");
    assert_eq!(error.code(), ErrorCode::RegistryNotFound);
    assert_eq!(
        error.to_error_object().message,
        format!("{host}/acme/missing:1 was not found, or the login stored in Pandra cannot see it")
    );
    assert_eq!(
        steps(&error),
        [step(
            "To use an account that has access",
            &format!("pandra auth login {host}")
        )]
    );

    let open = Registry::new();
    let home = Home::new();
    let error = pull_in(&home, &format!("{}/acme/missing:1", open.host()))
        .await
        .expect_err("not found");
    assert_eq!(error.code(), ErrorCode::RegistryNotFound);
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{}/acme/missing:1 was not found, or it is private and needs a login",
            open.host()
        )
    );
    assert_eq!(
        steps(&error),
        [step(
            "If it is private, sign in",
            &format!("pandra auth login {}", open.host())
        )]
    );
}

#[tokio::test]
async fn offline_pull_rules() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/x", Some("1.2.0"), &a);
    let home = Home::new();
    let pinned = format!("{}/acme/x@{}", registry.host(), a.digest());
    let tagged = format!("{}/acme/x:1.2.0", registry.host());
    pull_in(&home, &pinned).await.expect("pulled");
    pull_in(&home, &tagged).await.expect("pulled");
    let seen = registry.request_count();
    let offline = home.context_with(
        ContextOptions {
            network: NetworkMode::Offline,
            ..ContextOptions::default()
        },
        &[],
    );

    let document = pull(
        &offline,
        PullRequest {
            reference: pinned.clone(),
        },
    )
    .await
    .expect("a recorded pinned digest needs no request");
    assert!(document.pulled.package.unchanged);
    let error = pull(&offline, PullRequest { reference: tagged })
        .await
        .expect_err("a tag may have moved");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(registry.request_count(), seen);
}

/// A pinned pull installs, without the network, a package that a reference record written before
/// installed references and pins recorded without its manifest `name`. The name stays unknown:
/// `agent list` names the agent by its identity, and the manifest `name` is no short name.
#[tokio::test]
async fn a_pinned_pull_installs_a_package_whose_name_is_unknown() {
    let registry = Registry::new();
    let a = simple("A\n").await;
    registry.registry.put_package("acme/app", Some("1.0.0"), &a);
    let home = Home::new();
    let identity = format!("{}/acme/app", registry.host());
    pull_in(&home, &format!("{identity}:1.0.0"))
        .await
        .expect("pulled");
    let records = home.data().join("store/references");
    let files: Vec<_> = fs::read_dir(&records)
        .expect("the reference records")
        .map(|entry| entry.expect("a record").path())
        .collect();
    let [file] = files.as_slice() else {
        panic!("one reference record: {files:?}");
    };
    // The form before installed references and pins: a `references` map, and package entries
    // without `name`.
    let digest = a.digest().to_string();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(file).expect("read the record")).expect("JSON");
    let object = value.as_object_mut().expect("an object");
    object.remove("installed").expect("an installed reference");
    object.remove("pins").expect("pins");
    object.insert(
        "references".to_owned(),
        serde_json::json!({ "tag:1.0.0": digest }),
    );
    object["packages"][&digest]
        .as_object_mut()
        .expect("the package's entry")
        .remove("name")
        .expect("a name");
    fs::write(file, serde_json::to_vec(&value).expect("JSON")).expect("write the record");
    let offline = home.context_with(
        ContextOptions {
            network: NetworkMode::Offline,
            ..ContextOptions::default()
        },
        &[],
    );

    let document = pull(
        &offline,
        PullRequest {
            reference: format!("{identity}@{digest}"),
        },
    )
    .await
    .expect("a recorded package is used without the network");

    assert_eq!(document.pulled.package.package_digest, a.digest());
    let record = Store::read_only(home.context().dirs())
        .reference_record(&Identity::Oci(identity.clone()))
        .expect("read the record")
        .expect("recorded");
    assert_eq!(record.packages[&a.digest()].name, None);
    let listed: Vec<(String, String)> = agent_ls(&home.context(), ListScope::Held)
        .await
        .expect("list")
        .agents
        .into_iter()
        .map(|entry| (entry.agent, entry.name))
        .collect();
    assert_eq!(listed, [(identity.clone(), identity)]);
    assert_eq!(
        list_short_names(home.context().dirs()),
        Vec::<String>::new()
    );
    let error = resolve_agent(&home.context(), "reviewer")
        .await
        .expect_err("no agent has the short name");
    assert_eq!(error.code(), ErrorCode::AgentNotFound, "{error:?}");
}

/// A package of `reviewer` at `version`.
async fn versioned(version: &str) -> pandra_package::OciArtifact {
    let dir = pandra_test_support::TempDir::new();
    artifact_of(&project(
        dir.path(),
        Some(version),
        "Read",
        &format!("{version}\n"),
        "",
    ))
    .await
}

/// What a second pull replaces: the installed reference with another key, with the version and
/// what became of its package; a tag that moved replaces nothing.
#[tokio::test]
async fn a_pull_replaces_the_installed_reference() {
    struct Row {
        name: &'static str,
        pinned: bool,
        second: fn(&str, &Digest) -> String,
        moved: bool,
        key: fn(&Digest) -> String,
        deleted: Option<bool>,
        a_stays: bool,
    }
    let rows = [
        Row {
            name: "another_tag",
            pinned: false,
            second: |r, _| format!("{r}:2.0.0"),
            moved: false,
            key: |_| "tag:2.0.0".to_owned(),
            deleted: Some(true),
            a_stays: false,
        },
        Row {
            name: "a_pinned_package_is_not_deleted",
            pinned: true,
            second: |r, _| format!("{r}:2.0.0"),
            moved: false,
            key: |_| "tag:2.0.0".to_owned(),
            deleted: Some(false),
            a_stays: true,
        },
        Row {
            name: "a_digest_pull_of_the_installed_package_replaces_the_tag",
            pinned: false,
            second: |r, a| format!("{r}@{a}"),
            moved: false,
            key: |a| format!("digest:{a}"),
            deleted: Some(false),
            a_stays: true,
        },
        Row {
            name: "a_moved_tag_replaces_nothing",
            pinned: false,
            second: |r, _| format!("{r}:1.0.0"),
            moved: true,
            key: |_| "tag:1.0.0".to_owned(),
            deleted: None,
            a_stays: false,
        },
    ];
    let a = versioned("1.0.0").await;
    let b = versioned("2.0.0").await;
    for row in rows {
        let registry = Registry::new();
        registry.registry.put_package("acme/r", Some("1.0.0"), &a);
        registry.registry.put_package("acme/r", Some("2.0.0"), &b);
        let home = Home::new();
        let lockfile = home.path().join("w/pandra-guild.lock");
        let r = format!("{}/acme/r", registry.host());
        let identity = Identity::Oci(r.clone());
        pull_in(&home, &format!("{r}:1.0.0"))
            .await
            .expect("first pull");
        if row.pinned {
            crate::common::record_held(
                &home.context(),
                (&identity, RemoteRef::Tag("1.0.0".to_owned())),
                a.digest(),
                None,
                pandra_state::FetchHolder::Pin { lockfile },
            );
        }
        if row.moved {
            registry.registry.put_package("acme/r", Some("1.0.0"), &b);
        }

        let second = pull_in(&home, &(row.second)(&r, &a.digest()))
            .await
            .expect("second pull");

        let expected = row.deleted.map(|deleted| pandra_protocol::Replaced {
            reference: format!("{r}:1.0.0"),
            version: Some("1.0.0".to_owned()),
            package_digest: a.digest(),
            package_deleted: deleted,
        });
        assert_eq!(second.pulled.replaced, expected, "{}", row.name);
        let installed = Store::read_only(home.context().dirs())
            .reference_record(&identity)
            .expect("read the record")
            .and_then(|record| record.installed)
            .map(|held| held.key);
        assert_eq!(installed, Some((row.key)(&a.digest())), "{}", row.name);
        assert_eq!(stored(&home, &a.digest()), row.a_stays, "{}", row.name);
    }
}
