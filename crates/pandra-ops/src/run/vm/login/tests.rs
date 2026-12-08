use std::path::Path;

use pandra_fs::NetworkMode;
use pandra_harness::{CredentialBinding, HostTokenError};
use pandra_http::NetPolicy;
use pandra_protocol::{HarnessKind, HeaderForm};
use pandra_proxy::ConnectionFailure;
use pandra_test_support::TempDir;

use super::*;
use crate::testing::ContextBuilder;

#[derive(Debug)]
struct NoEvents;

impl pandra_proxy::ProxyEvents for NoEvents {
    fn connection_failed(&self, _failure: ConnectionFailure) {}
}

/// The proxy reports a `401` for each placeholder it replaced; only the login's starts a read, so
/// a token's or an MCP server's rejection never makes Pandra read the host's store.
#[tokio::test]
async fn only_the_logins_placeholder_starts_a_read() {
    let home = TempDir::new();
    let cx = ContextBuilder::new(home.path())
        .var("HOME", home.path())
        .build()
        .expect("a context");
    let adapter = crate::harness::adapter_for(HarnessKind::ClaudeCode).expect("an adapter");
    let origin = "https://api.example.test";
    let login = GuestLogin {
        bindings: vec![CredentialBinding {
            header: "authorization",
            form: HeaderForm::Bearer,
            origin_url: origin.to_owned(),
        }],
        variables: Vec::new(),
        prefix: "",
        home_files: Vec::new(),
        local_endpoints: Vec::new(),
        token: TokenSource::HostFile("absent"),
        parse: |_| Err(HostTokenError { reason: "unused" }),
    };
    let mut plan = ProxyPlan::new();
    let ready = ReadyLogin {
        login,
        token: CurrentToken {
            value: SecretValue::new("token".to_owned()),
            expires: None,
        },
    };
    let bound = bind_login(&mut plan, ready).expect("bound");
    let own = bound.placeholder.clone();
    let other = plan
        .add(Binding {
            origin: Origin::from_url(origin).expect("an origin"),
            header: "x-api-key".to_owned(),
            form: HeaderForm::Whole,
            value: SecretValue::new("other".to_owned()),
        })
        .expect("another binding");
    let policy = NetPolicy::from_env(cx.env_vars(), NetworkMode::Online).expect("a policy");
    let proxy = Arc::new(StreamProxy::try_new(plan, &policy, Arc::new(NoEvents)).expect("a proxy"));
    let keeper = LoginKeeper::start(
        &cx,
        adapter,
        bound,
        Path::new("/bin/false"),
        &proxy,
        Vec::new(),
    );
    let handle = keeper.handle();

    // A read that started either still runs or has ended, since it can end before the lock is
    // taken here.
    let started = || {
        let state = keeper.keeper.lock();
        state.reading || state.last_read.is_some()
    };
    handle.rejected(&other);
    let after_other = started();
    handle.rejected(&own);
    let after_own = started();

    assert_eq!((after_other, after_own), (false, true));
}
