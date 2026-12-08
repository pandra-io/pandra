//! A run of a remote reference installs it before the approval, from the store without the
//! network when the store holds its package, and shows the reference it replaced.

use pandra_fs::NetworkMode;
use pandra_ops::ContextOptions;
use pandra_package::{Digest, OciArtifact};
use pandra_protocol::{ErrorCode, Event, Identity, IssueCode};
use pandra_state::{FetchHolder, RemoteRef, Store};
use pandra_test_support::TempDir;

use crate::common::record_held;
use crate::remote::{Home, Registry, artifact_of, project};

use super::{assume_yes, context, error_of, home, pull_in, run};

/// A package of `reviewer` at `version`.
async fn versioned(version: &str) -> OciArtifact {
    let dir = TempDir::new();
    artifact_of(&project(
        dir.path(),
        Some(version),
        "Read",
        &format!("{version}\n"),
        "",
    ))
    .await
}

/// A registry serving `acme/r` at `1.0.0` (A) and `2.0.0` (B), the reference without a tag,
/// and the two packages.
async fn serving() -> (Registry, String, OciArtifact, OciArtifact) {
    let (a, b) = (versioned("1.0.0").await, versioned("2.0.0").await);
    let registry = Registry::new();
    registry.registry.put_package("acme/r", Some("1.0.0"), &a);
    registry.registry.put_package("acme/r", Some("2.0.0"), &b);
    let r = format!("{}/acme/r", registry.host());
    (registry, r, a, b)
}

/// The installed reference of `r`, as its key and digest.
fn installed(home: &Home, r: &str) -> Option<(String, Digest)> {
    Store::read_only(home.context().dirs())
        .reference_record(&Identity::Oci(r.to_owned()))
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| (held.key, held.digest))
}

fn offline_yes() -> ContextOptions {
    ContextOptions {
        network: NetworkMode::Offline,
        ..assume_yes()
    }
}

#[tokio::test]
async fn a_run_installs_before_the_approval() {
    let (_registry, r, _, b) = serving().await;
    let (home, _harness) = home();
    let (cx, events) = context(&home, ContextOptions::default(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}:2.0.0")).await;

    assert_ne!(outcome.exit_code(), 0);
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved),
        "{error:?}"
    );
    assert_eq!(
        installed(&home, &r),
        Some(("tag:2.0.0".to_owned(), b.digest()))
    );
}

#[tokio::test]
async fn a_run_of_the_installed_package_by_digest_keeps_the_installed_reference() {
    let (registry, r, a, _) = serving().await;
    let (home, _harness) = home();
    pull_in(&home, &format!("{r}:1.0.0")).await;
    let seen = registry.request_count();
    let (cx, _) = context(&home, assume_yes(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}@{}", a.digest())).await;

    assert_eq!(outcome.exit_code(), 0);
    assert_eq!(
        installed(&home, &r),
        Some(("tag:1.0.0".to_owned(), a.digest()))
    );
    assert_eq!(registry.request_count(), seen, "nothing was requested");
}

#[tokio::test]
async fn a_run_of_a_pinned_package_installs_it_offline() {
    let (registry, r, a, b) = serving().await;
    let (home, _harness) = home();
    pull_in(&home, &format!("{r}:1.0.0")).await;
    record_held(
        &home.context(),
        (
            &Identity::Oci(r.clone()),
            RemoteRef::Tag("1.0.0".to_owned()),
        ),
        a.digest(),
        None,
        FetchHolder::Pin {
            lockfile: home.path().join("w/pandra-guild.lock"),
        },
    );
    pull_in(&home, &format!("{r}:2.0.0")).await;
    assert_eq!(
        installed(&home, &r),
        Some(("tag:2.0.0".to_owned(), b.digest()))
    );
    let seen = registry.request_count();
    let (cx, events) = context(&home, offline_yes(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}@{}", a.digest())).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", error_of(&events));
    assert_eq!(
        installed(&home, &r).map(|(_, digest)| digest),
        Some(a.digest())
    );
    assert_eq!(registry.request_count(), seen, "nothing was requested");
}

#[tokio::test]
async fn a_tag_not_installed_fails_offline() {
    let (_registry, r, _, _) = serving().await;
    let (home, _harness) = home();
    pull_in(&home, &format!("{r}:1.0.0")).await;
    let (cx, events) = context(&home, offline_yes(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}:2.0.0")).await;

    assert_ne!(outcome.exit_code(), 0);
    assert_eq!(
        error_of(&events).map(|error| error.code),
        Some(ErrorCode::OfflineUnavailable)
    );
}

#[tokio::test]
async fn a_package_only_sessions_hold_installs_offline() {
    let (registry, r, a, _) = serving().await;
    let (home, _harness) = home();
    let (cx, events) = context(&home, assume_yes(), &[], None);
    let first = run(&cx, &home, &format!("{r}:1.0.0")).await;
    assert_eq!(first.exit_code(), 0, "{:?}", error_of(&events));
    pull_in(&home, &format!("{r}:2.0.0")).await;
    let seen = registry.request_count();
    let (cx, events) = context(&home, offline_yes(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}@{}", a.digest())).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", error_of(&events));
    assert_eq!(
        installed(&home, &r).map(|(_, digest)| digest),
        Some(a.digest())
    );
    assert_eq!(registry.request_count(), seen, "nothing was requested");
}

#[tokio::test]
async fn a_run_notice_names_the_replaced_reference() {
    let (_registry, r, _, _) = serving().await;
    let (home, _harness) = home();
    pull_in(&home, &format!("{r}:1.0.0")).await;
    let (cx, events) = context(&home, assume_yes(), &[], None);

    let outcome = run(&cx, &home, &format!("{r}:2.0.0")).await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", error_of(&events));
    let replaced: Vec<Vec<String>> = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice(lines) if lines.iter().any(|line| line.starts_with("Replaced:")) => {
                Some(lines)
            }
            _ => None,
        })
        .collect();
    assert_eq!(replaced, [vec![format!("Replaced: {r}:1.0.0 1.0.0")]]);
}

/// A guild member's run of a reference the store has not installed or pinned fetches nothing
/// and installs nothing.
#[tokio::test]
async fn a_guild_run_of_a_reference_the_store_lacks_installs_nothing() {
    let (registry, r, _, _) = serving().await;
    let (home, _harness) = home();
    let (cx, events) = context(&home, assume_yes(), &[], None);
    let seen = registry.request_count();

    let outcome = pandra_ops::run_in(
        &cx,
        pandra_ops::RunRequest {
            options: pandra_ops::RunOptions {
                guild: Some(crate::common::guild_label()),
                ..pandra_ops::RunOptions::default()
            },
            ..super::request(&format!("{r}:1.0.0"))
        },
        home.path(),
    )
    .await;

    assert_ne!(outcome.exit_code(), 0);
    assert_eq!(
        error_of(&events).map(|error| error.code),
        Some(ErrorCode::AgentNotFound)
    );
    assert_eq!(installed(&home, &r), None);
    assert_eq!(registry.request_count(), seen, "nothing was requested");
}
