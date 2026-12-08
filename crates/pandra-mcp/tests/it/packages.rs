//! npm and `PyPI` version lookups against inline handlers.

use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, NetworkMode};
use pandra_http::{HttpClient, NetPolicy, RetryPolicy, TimeoutPolicy};
use pandra_mcp::{PackageError, PackageLookup};
use pandra_test_support::{HttpResponse, PlainServer};
use serde_json::json;

fn http() -> HttpClient {
    let policy =
        NetPolicy::from_env(&EnvVars::from_vars([]), NetworkMode::Online).expect("a policy");
    let retry = RetryPolicy {
        base_delay: Duration::ZERO,
        ..RetryPolicy::default()
    };
    HttpClient::new(&policy, TimeoutPolicy::default(), retry).expect("a client")
}

#[tokio::test]
async fn npm_latest_reads_the_tag() {
    let server = PlainServer::start(|request| match request.path.as_str() {
        "/@modelcontextprotocol%2Fserver-time" => {
            HttpResponse::new(200).body(json!({"dist-tags": {"latest": "1.0.0"}}).to_string())
        }
        "/tagged" => {
            HttpResponse::new(200).body(json!({"dist-tags": {"latest": "next"}}).to_string())
        }
        "/large" => HttpResponse::new(200).body(vec![b' '; 1024 * 1024 + 1]),
        _ => HttpResponse::new(404),
    });
    let (http, cancel) = (http(), CancelToken::new());
    let base = server.url("");
    let lookup = PackageLookup::new(&http, &cancel, &base, &base);
    assert_eq!(
        lookup
            .npm_latest("@modelcontextprotocol/server-time")
            .await
            .expect("a version"),
        "1.0.0"
    );
    assert_eq!(
        server.requests()[0].header("accept"),
        Some("application/vnd.npm.install-v1+json")
    );
    let large = lookup.npm_latest("large").await;
    assert!(
        matches!(&large, Err(PackageError::Body { reason }) if reason.contains("larger")),
        "{large:?}"
    );
    let tag = lookup.npm_latest("tagged").await;
    assert!(
        matches!(tag, Err(PackageError::NoVersion { .. })),
        "{tag:?}"
    );
    let missing = lookup.npm_latest("missing").await;
    assert!(
        matches!(missing, Err(PackageError::NotFound { .. })),
        "{missing:?}"
    );
    let sent = server.requests().len();
    for name in ["", ".", ".."] {
        let invalid = lookup.npm_latest(name).await;
        assert!(
            matches!(invalid, Err(PackageError::InvalidName { .. })),
            "{name:?}: {invalid:?}"
        );
    }
    assert_eq!(
        server.requests().len(),
        sent,
        "no request for an invalid name"
    );
}

#[tokio::test]
async fn pypi_latest_reads_info_version() {
    let server = PlainServer::start(|request| {
        let version = match request.path.as_str() {
            "/pypi/foo-bar-baz/json" => "1.0.0",
            "/pypi/post/json" => "2!1.0.post1",
            "/pypi/rc/json" => "1.1.0rc1",
            "/pypi/dev/json" => "1.0.dev1",
            "/pypi/bare/json" => return HttpResponse::new(200).body(r#"{"info":{}}"#),
            "/pypi/large/json" => {
                return HttpResponse::new(200).body(vec![b' '; 4 * 1024 * 1024 + 1]);
            }
            _ => return HttpResponse::new(404),
        };
        HttpResponse::new(200).body(json!({"info": {"version": version}}).to_string())
    });
    let (http, cancel) = (http(), CancelToken::new());
    let base = server.url("");
    let lookup = PackageLookup::new(&http, &cancel, &base, &base);
    assert_eq!(
        lookup.pypi_latest("Foo_Bar.baz").await.expect("a version"),
        "1.0.0"
    );
    assert_eq!(server.requests()[0].path, "/pypi/foo-bar-baz/json");
    assert_eq!(
        lookup.pypi_latest("post").await.expect("a final release"),
        "2!1.0.post1"
    );
    for project in ["rc", "dev"] {
        let result = lookup.pypi_latest(project).await;
        assert!(
            matches!(result, Err(PackageError::NoVersion { .. })),
            "{project}: {result:?}"
        );
    }
    let no_version = lookup.pypi_latest("bare").await;
    assert!(
        matches!(no_version, Err(PackageError::Body { .. })),
        "{no_version:?}"
    );
    let large = lookup.pypi_latest("large").await;
    assert!(
        matches!(&large, Err(PackageError::Body { reason }) if reason.contains("larger")),
        "{large:?}"
    );
    let missing = lookup.pypi_latest("missing").await;
    assert!(
        matches!(missing, Err(PackageError::NotFound { .. })),
        "{missing:?}"
    );
}
