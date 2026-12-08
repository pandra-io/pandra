//! An ACP endpoint installs the remote agent it serves, as `run` does, unless `guild run --acp`
//! serves a guild's pin.

use pandra_ops::{ContextOptions, PullRequest, pull, resolve_endpoint_in};
use pandra_package::OciArtifact;
use pandra_protocol::Identity;
use pandra_state::{FetchHolder, RemoteRef, Store};
use pandra_test_support::TempDir;

use super::endpoint_request;
use crate::common::guild_label;
use crate::common::record_held;
use crate::remote::{Home, Registry, artifact_of, project};

/// A registry serving `acme/r` at `1.0.0` (A) and `1.3.0`, and the reference without a tag.
async fn serving() -> (Registry, String, OciArtifact) {
    let mut artifacts = Vec::new();
    for version in ["1.0.0", "1.3.0"] {
        let dir = TempDir::new();
        let project = project(dir.path(), Some(version), "Read", "A\n", "");
        artifacts.push(artifact_of(&project).await);
    }
    let registry = Registry::new();
    registry
        .registry
        .put_package("acme/r", Some("1.0.0"), &artifacts[0]);
    registry
        .registry
        .put_package("acme/r", Some("1.3.0"), &artifacts[1]);
    let r = format!("{}/acme/r", registry.host());
    let a = artifacts.swap_remove(0);
    (registry, r, a)
}

/// The key of the installed reference of `r`.
fn installed_key(home: &Home, r: &str) -> Option<String> {
    Store::read_only(home.context().dirs())
        .reference_record(&Identity::Oci(r.to_owned()))
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| held.key)
}

#[tokio::test]
async fn an_acp_session_installs_its_agent() {
    let (_registry, r, _) = serving().await;
    let home = Home::new();
    let cx = home.context_with(ContextOptions::default(), &[]);
    let mut request = endpoint_request();
    request.reference = format!("{r}:1.3.0");

    // Not approved, so the endpoint refuses; the install comes before the approval.
    let _refused = resolve_endpoint_in(&cx, request, home.path()).await;

    assert_eq!(installed_key(&home, &r).as_deref(), Some("tag:1.3.0"));
}

#[tokio::test]
async fn a_guild_acp_endpoint_installs_nothing() {
    let (_registry, r, a) = serving().await;
    let home = Home::new();
    let cx = home.context();
    pull(
        &cx,
        PullRequest {
            reference: format!("{r}:1.0.0"),
        },
    )
    .await
    .expect("pulled 1.0.0");
    record_held(
        &cx,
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
    pull(
        &cx,
        PullRequest {
            reference: format!("{r}:1.3.0"),
        },
    )
    .await
    .expect("pulled 1.3.0");
    let mut request = endpoint_request();
    request.reference = format!("{r}@{}", a.digest());
    request.options.guild = Some(guild_label());

    let _refused = resolve_endpoint_in(&cx, request, home.path()).await;

    assert_eq!(installed_key(&home, &r).as_deref(), Some("tag:1.3.0"));
}
