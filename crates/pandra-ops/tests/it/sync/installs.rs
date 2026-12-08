//! `pandra sync` of an agent the store has not installed.

use pandra_ops::{
    AgentRemoveRequest, Context, Force, PullRequest, SyncRequest, agent_rm, pull, sync,
};
use pandra_protocol::{ErrorCode, Identity};
use pandra_state::{FetchHolder, RemoteRef, Store};

use super::{SyncFixture, failure, on_claude_code};

/// `sync` neither fetches nor installs: a tag that is not installed is refused with the installed
/// one, and a package a guild pins is prepared as it is.
#[tokio::test]
async fn sync_installs_nothing() {
    let a = crate::remote::simple("A\n").await;
    let b = crate::remote::simple("B\n").await;
    let registry = crate::remote::Registry::new();
    registry
        .registry
        .put_package("acme/reviewer", Some("1.0.0"), &a);
    registry
        .registry
        .put_package("acme/reviewer", Some("2.0.0"), &b);
    let agent = format!("{}/acme/reviewer", registry.host());
    let identity = Identity::Oci(agent.clone());
    let installed = |cx: &Context| {
        Store::open(cx.dirs())
            .expect("store")
            .reference_record(&identity)
            .expect("read")
            .and_then(|record| record.installed)
            .map(|held| held.key)
    };
    let pulled = |cx: Context, tag: &str| {
        let reference = format!("{agent}:{tag}");
        async move {
            pull(&cx, PullRequest { reference }).await.expect("pull");
        }
    };

    // A tag that is not installed.
    let fixture = SyncFixture::plain();
    pulled(fixture.online(), "2.0.0").await;
    let requests = registry.request_count();
    let error = failure(
        sync(
            &fixture.online(),
            SyncRequest {
                reference: Some(format!("{agent}:1.0.0")),
                ..on_claude_code()
            },
        )
        .await,
    );
    assert_eq!(error.code, ErrorCode::AgentNotFound);
    assert!(
        error.message.contains(&format!("{agent}:2.0.0")),
        "{}",
        error.message
    );
    assert_eq!(installed(&fixture.online()).as_deref(), Some("tag:2.0.0"));
    assert_eq!(registry.request_count(), requests, "nothing fetched");

    // A package only a guild's pin holds.
    let fixture = SyncFixture::plain();
    pulled(fixture.online(), "1.0.0").await;
    crate::common::record_held(
        &fixture.online(),
        (&identity, RemoteRef::Tag("1.0.0".to_owned())),
        a.digest(),
        None,
        FetchHolder::Pin {
            lockfile: fixture.sources.root.path().join("pandra-guild.lock"),
        },
    );
    agent_rm(
        &fixture.online(),
        AgentRemoveRequest {
            references: vec![format!("{agent}:1.0.0")],
            force: Force::No,
        },
    )
    .await
    .expect("remove the installed reference");
    pandra_ops::agent_trust(
        &fixture.online(),
        pandra_ops::TrustRequest {
            reference: format!("{agent}@{}", a.digest()),
        },
    )
    .await
    .expect("approve the pinned package");
    let document = sync(
        &fixture.online(),
        SyncRequest {
            reference: Some(format!("{agent}@{}", a.digest())),
            ..on_claude_code()
        },
    )
    .await
    .expect("the pinned package syncs");
    assert_eq!(document.package_digest, Some(a.digest()));
    assert_eq!(installed(&fixture.online()), None);
}
