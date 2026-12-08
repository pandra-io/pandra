//! The MCP Registry client against the fake registry: request construction, answer checks,
//! statuses, paging, the newest rule, and offline mode.

use std::net::TcpListener;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use pandra_fs::{CancelToken, EnvVars, NetworkMode};
use pandra_http::{HttpClient, NetPolicy, RetryPolicy, TimeoutPolicy};
use pandra_mcp::{
    RegistryClient, RegistryError, VersionStatus, VersionSummary, is_registry_name,
    normalize_registry_url, pick_newest,
};
use pandra_package::{Digest, MAX_JSON_BYTES, to_canonical_vec};
use pandra_test_support::{
    FakeRegistry, HttpResponse, PlainServer, RegistryScenario, ScenarioEntry,
};
use serde_json::json;

fn http(network: NetworkMode) -> HttpClient {
    let policy = NetPolicy::from_env(&EnvVars::from_vars([]), network).expect("a policy");
    let retry = RetryPolicy {
        base_delay: Duration::ZERO,
        max_retry_after: Duration::ZERO,
        ..RetryPolicy::default()
    };
    HttpClient::new(&policy, TimeoutPolicy::default(), retry).expect("a client")
}

fn entry(name: &str, version: &str, status: &'static str) -> ScenarioEntry {
    ScenarioEntry {
        name: name.to_owned(),
        version: version.to_owned(),
        status,
        is_latest: false,
        server: json!({"version": version, "name": name, "description": "notes"}),
    }
}

fn registry(entries: Vec<ScenarioEntry>, page_size: usize) -> PlainServer {
    PlainServer::start(FakeRegistry::new(RegistryScenario { entries, page_size }).handler())
}

fn summary(version: &str, status: VersionStatus) -> VersionSummary {
    VersionSummary {
        version: version.to_owned(),
        status,
        is_latest: false,
    }
}

fn latest(summary: VersionSummary) -> VersionSummary {
    VersionSummary {
        is_latest: true,
        ..summary
    }
}

#[test]
fn normalize_registry_url_rows() {
    for (url, ok) in [
        (
            "https://registry.modelcontextprotocol.io/",
            Some("https://registry.modelcontextprotocol.io"),
        ),
        (
            "https://r.example/prefix//",
            Some("https://r.example/prefix"),
        ),
        ("http://127.0.0.1:8080", Some("http://127.0.0.1:8080")),
        ("http://r.example", None),
        ("https://u@r.example", None),
        ("https://r.example/?x", None),
        ("https://r.example/#f", None),
    ] {
        assert_eq!(normalize_registry_url(url).ok().as_deref(), ok, "{url}");
    }
}

#[test]
fn pick_newest_rows() {
    use VersionStatus::{Active, Deleted, Deprecated};
    let rows: [(&str, Vec<VersionSummary>, Option<&str>); 6] = [
        (
            "prerelease skipped",
            vec![
                summary("1.4.0", Active),
                latest(summary("2.0.0-rc.1", Active)),
            ],
            Some("1.4.0"),
        ),
        (
            "deleted skipped",
            vec![summary("1.4.0", Deleted), summary("1.3.0", Active)],
            Some("1.3.0"),
        ),
        (
            "no semver takes latest",
            vec![
                latest(summary("2024-01-01", Active)),
                summary("nightly", Active),
            ],
            Some("2024-01-01"),
        ),
        (
            "only prereleases",
            vec![latest(summary("1.0.0-beta", Active))],
            None,
        ),
        (
            "numeric order",
            vec![summary("1.9.0", Active), summary("1.10.0", Active)],
            Some("1.10.0"),
        ),
        (
            "deprecated still chosen",
            vec![summary("1.0.0", Deprecated)],
            Some("1.0.0"),
        ),
    ];
    for (label, versions, expected) in rows {
        assert_eq!(
            pick_newest(&versions).map(|pick| pick.version.as_str()),
            expected,
            "{label}"
        );
    }
}

#[tokio::test]
async fn entry_requests_are_encoded_and_unauthenticated() {
    let server = registry(
        vec![
            entry("io.github.acme/notes", "1.4.0", "active"),
            entry("io.github.acme/notes", "1.0?x=1", "active"),
        ],
        0,
    );
    let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
    let client = RegistryClient::new(&http, &cancel);
    let base = server.url("");
    let found = client
        .server_entry(&base, "io.github.acme/notes", "1.4.0")
        .await
        .expect("an entry");
    let expected =
        json!({"version": "1.4.0", "name": "io.github.acme/notes", "description": "notes"});
    let canonical = to_canonical_vec(&expected).expect("canonical server");
    assert_eq!(found.canonical, canonical);
    assert_eq!(found.digest, Digest::sha256(&canonical));
    assert_eq!(found.status, VersionStatus::Active);
    let sent = &server.requests()[0];
    assert_eq!(
        sent.path,
        "/v0.1/servers/io.github.acme%2Fnotes/versions/1.4.0"
    );
    assert_eq!(sent.header("accept"), Some("application/json"));
    assert_eq!(sent.header("authorization"), None);

    client
        .server_entry(&base, "io.github.acme/notes", "1.0?x=1")
        .await
        .expect("an encoded version");
    assert!(
        server.requests()[1].path.ends_with("/versions/1.0%3Fx%3D1"),
        "{:?}",
        server.requests()[1]
    );

    for version in ["", ".", "..", "1.0\n", "1\u{7f}"] {
        let result = client
            .server_entry(&base, "io.github.acme/notes", version)
            .await;
        assert!(
            matches!(result, Err(RegistryError::InvalidVersion { .. })),
            "{version:?}: {result:?}"
        );
    }
    for name in ["", ".", ".."] {
        let result = client.server_entry(&base, name, "1.4.0").await;
        assert!(
            matches!(result, Err(RegistryError::InvalidName { .. })),
            "{name:?}: {result:?}"
        );
    }
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn answers_naming_another_server_are_refused() {
    let evil = PlainServer::start(|_| {
        HttpResponse::new(200).body(
            json!({"server": {"name": "io.github.evil/notes", "version": "1.4.0"}}).to_string(),
        )
    });
    let older = PlainServer::start(|_| {
        HttpResponse::new(200).body(
            json!({"server": {"name": "io.github.acme/notes", "version": "1.3.0"}}).to_string(),
        )
    });
    let large = PlainServer::start(|_| HttpResponse::new(200).body(vec![b' '; MAX_JSON_BYTES + 1]));
    let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
    let client = RegistryClient::new(&http, &cancel);
    for server in [&evil, &older] {
        let result = client
            .server_entry(&server.url(""), "io.github.acme/notes", "1.4.0")
            .await;
        assert!(
            matches!(&result, Err(RegistryError::Body { reason }) if reason.contains("names")),
            "{result:?}"
        );
    }
    let result = client
        .server_entry(&large.url(""), "io.github.acme/notes", "1.4.0")
        .await;
    assert!(
        matches!(&result, Err(RegistryError::Body { reason }) if reason.contains("larger")),
        "{result:?}"
    );
}

#[tokio::test]
async fn statuses_map_to_errors() {
    let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
    let client = RegistryClient::new(&http, &cancel);
    let name = "io.github.acme/notes";
    let fake = registry(vec![entry(name, "1.0.0", "deleted")], 0);
    let result = client.server_entry(&fake.url(""), name, "9.9.9").await;
    assert!(
        matches!(result, Err(RegistryError::NotFound { .. })),
        "404: {result:?}"
    );
    let result = client.server_entry(&fake.url(""), name, "1.0.0").await;
    assert!(
        matches!(result, Err(RegistryError::NotFound { .. })),
        "deleted: {result:?}"
    );
    let unknown = registry(vec![entry(name, "1.0.0", "yanked")], 0);
    let result = client.server_entry(&unknown.url(""), name, "1.0.0").await;
    assert!(
        matches!(result, Err(RegistryError::Body { .. })),
        "unknown status: {result:?}"
    );
    let unauthorized = PlainServer::start(|_| HttpResponse::new(401));
    let result = client
        .server_entry(&unauthorized.url(""), name, "1.0.0")
        .await;
    assert!(
        matches!(result, Err(RegistryError::Authentication { status: 401 })),
        "{result:?}"
    );
    let forbidden = PlainServer::start(|_| HttpResponse::new(403));
    let result = client.server_entry(&forbidden.url(""), name, "1.0.0").await;
    assert!(
        matches!(result, Err(RegistryError::Authentication { status: 403 })),
        "{result:?}"
    );
    let redirect =
        PlainServer::start(|_| HttpResponse::new(302).header("Location", "https://r.example/"));
    let result = client.server_entry(&redirect.url(""), name, "1.0.0").await;
    assert!(
        matches!(result, Err(RegistryError::Status { status: 302 })),
        "{result:?}"
    );
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("an address").port()
    };
    let result = client
        .server_entry(&format!("http://127.0.0.1:{closed}"), name, "1.0.0")
        .await;
    assert!(
        matches!(result, Err(RegistryError::Connection(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn versions_page_and_newest_fetches_the_pick() {
    let name = "io.github.acme/notes";
    let server = registry(
        vec![
            entry(name, "1.0.0", "active"),
            entry(name, "1.2.0", "active"),
            entry(name, "1.4.0", "active"),
            entry(name, "1.3.0", "deprecated"),
            entry(name, "2.0.0-rc.1", "active"),
        ],
        2,
    );
    let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
    let client = RegistryClient::new(&http, &cancel);
    let versions = client
        .versions(&server.url(""), name)
        .await
        .expect("a listing");
    let listed: Vec<&str> = versions.iter().map(|v| v.version.as_str()).collect();
    assert_eq!(listed, ["1.0.0", "1.2.0", "1.4.0", "1.3.0", "2.0.0-rc.1"]);
    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/v0.1/servers/io.github.acme%2Fnotes/versions",
            "/v0.1/servers/io.github.acme%2Fnotes/versions?cursor=1",
            "/v0.1/servers/io.github.acme%2Fnotes/versions?cursor=2",
        ]
    );
    let newest = client
        .newest(&server.url(""), name)
        .await
        .expect("the newest entry");
    assert_eq!(newest.version, "1.4.0");
    let last = server.requests().pop().expect("requests");
    assert_eq!(
        last.path,
        "/v0.1/servers/io.github.acme%2Fnotes/versions/1.4.0"
    );

    // A registry that hands back a cursor it gave before ends the listing there.
    let looping = PlainServer::start(|_| {
        HttpResponse::new(200).body(
            json!({"servers": [{"server": {"version": "1.0.0"}}], "metadata": {"nextCursor": "1"}})
                .to_string(),
        )
    });
    let listed = client
        .versions(&looping.url(""), name)
        .await
        .expect("a listing that repeats its cursor");
    assert_eq!(listed.len(), 2);
    assert_eq!(looping.requests().len(), 2);
}

/// A registry whose version listing has a page for each of `sizes`, each listing one version and
/// padded with spaces to its size, every page but the last giving the next page's cursor. When
/// `cut` is not 0, the first answer sends that many bytes and closes the connection short of its
/// length.
fn paged_listing(sizes: Vec<usize>, cut: usize) -> PlainServer {
    let cut = Mutex::new((cut > 0).then(|| (vec![b' '; cut], mpsc::channel().1)));
    PlainServer::start(move |request| {
        if let Some((bytes, release)) = cut.lock().expect("lock").take() {
            return HttpResponse::stalled(bytes, release);
        }
        let page: usize = request
            .path
            .split_once("?cursor=")
            .map_or(0, |(_, cursor)| {
                cursor.parse().expect("a cursor this server gave")
            });
        let mut body = if page + 1 < sizes.len() {
            json!({"servers": [{"server": {"version": "1.0.0"}}], "metadata": {"nextCursor": (page + 1).to_string()}})
        } else {
            json!({"servers": [{"server": {"version": "1.0.0"}}]})
        }
        .to_string()
        .into_bytes();
        body.resize(body.len().max(sizes[page]), b' ');
        HttpResponse::new(200).body(body)
    })
}

#[tokio::test]
async fn version_listings_are_bounded() {
    const MIB: usize = 1024 * 1024;
    for (row, sizes, cut, listed, requests) in [
        ("100 pages", vec![0; 100], 0, Some(100), 100),
        ("101 pages", vec![0; 101], 0, None, 100),
        (
            "4 MiB in all",
            vec![3 * MIB, MAX_JSON_BYTES - 3 * MIB],
            0,
            Some(2),
            2,
        ),
        (
            "one byte over 4 MiB in all",
            vec![3 * MIB, MAX_JSON_BYTES - 3 * MIB + 1],
            0,
            None,
            2,
        ),
        (
            "a first page cut short at 3 MiB, then retried",
            vec![2 * MIB],
            3 * MIB,
            None,
            2,
        ),
    ] {
        let server = paged_listing(sizes, cut);
        let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
        let result = RegistryClient::new(&http, &cancel)
            .versions(&server.url(""), "io.github.acme/notes")
            .await;
        match listed {
            Some(count) => assert_eq!(result.expect(row).len(), count, "{row}"),
            None => assert!(
                matches!(result, Err(RegistryError::Body { .. })),
                "{row}: {result:?}"
            ),
        }
        assert_eq!(server.requests().len(), requests, "{row}");
    }
}

#[tokio::test]
async fn offline_sends_nothing() {
    let server = registry(vec![entry("io.github.acme/notes", "1.0.0", "active")], 0);
    let (http, cancel) = (http(NetworkMode::Offline), CancelToken::new());
    let result = RegistryClient::new(&http, &cancel)
        .server_entry(&server.url(""), "io.github.acme/notes", "1.0.0")
        .await;
    assert!(matches!(result, Err(RegistryError::Offline)), "{result:?}");
    assert_eq!(server.requests(), Vec::new());
}

fn latest_entry(name: &str, version: &str, status: &'static str) -> ScenarioEntry {
    ScenarioEntry {
        is_latest: true,
        ..entry(name, version, status)
    }
}

#[tokio::test]
async fn search_page_rows() {
    let (http, cancel) = (http(NetworkMode::Online), CancelToken::new());
    let client = RegistryClient::new(&http, &cancel);

    let fake = registry(
        vec![
            entry("com.stripe/mcp", "0.2.3", "active"),
            latest_entry("com.stripe/mcp", "0.2.4", "active"),
            latest_entry("eu.nordicmcp/stripe", "1.0.0", "deprecated"),
            latest_entry("io.github.x/stripe-gone", "1.0.0", "deleted"),
            latest_entry("io.github.acme/notes", "1.0.0", "active"),
        ],
        0,
    );
    let page = client
        .search(&fake.url(""), "stripe")
        .await
        .expect("a page");
    let listed: Vec<_> = page
        .servers
        .iter()
        .map(|server| (server.name.as_str(), server.version.as_str(), server.status))
        .collect();
    assert_eq!(
        listed,
        [
            ("com.stripe/mcp", "0.2.4", VersionStatus::Active),
            ("eu.nordicmcp/stripe", "1.0.0", VersionStatus::Deprecated),
        ]
    );
    assert_eq!(page.servers[0].server["description"], "notes");
    assert_eq!(page.dropped, Vec::<String>::new());
    assert!(!page.more);

    let hostile = PlainServer::start(|_| {
        HttpResponse::new(200).body(
            json!({"servers": [
                {"server": {"name": "io.github.x/\u{1b}[2Jevil", "version": "1.0.0"}},
                {"server": {"name": "io.github.x/dots", "version": ".."}},
                {"_meta": {}},
                {"server": {"name": "io.github.x/weird", "version": "1.0.0"},
                 "_meta": {"io.modelcontextprotocol.registry/official": {"status": "weird"}}},
            ]})
            .to_string(),
        )
    });
    let page = client.search(&hostile.url(""), "x").await.expect("a page");
    assert_eq!(page.servers, []);
    assert_eq!(page.dropped.len(), 4, "{:?}", page.dropped);
    assert_eq!(page.dropped[0], "io.github.x/\u{1b}[2Jevil");

    for (body, reason) in [
        (json!({"servers": 1}).to_string().into_bytes(), "servers"),
        (b"not json".to_vec(), "not JSON"),
        (vec![b' '; MAX_JSON_BYTES + 1], "larger"),
    ] {
        let broken = PlainServer::start(move |_| HttpResponse::new(200).body(body.clone()));
        let result = client.search(&broken.url(""), "notes").await;
        assert!(
            matches!(&result, Err(RegistryError::Body { reason: r }) if r.contains(reason)),
            "{result:?}"
        );
    }
    let missing = PlainServer::start(|_| HttpResponse::new(404));
    let result = client.search(&missing.url(""), "notes").await;
    assert!(
        matches!(result, Err(RegistryError::Status { status: 404 })),
        "{result:?}"
    );

    let paged = PlainServer::start(|_| {
        HttpResponse::new(200)
            .body(json!({"servers": [], "metadata": {"nextCursor": "x"}}).to_string())
    });
    let page = client
        .search(&paged.url(""), "a b&c")
        .await
        .expect("a page");
    assert!(page.more);
    let sent = paged.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].path,
        "/v0.1/servers?search=a%20b%26c&version=latest&limit=100"
    );

    let ended = PlainServer::start(|_| {
        HttpResponse::new(200)
            .body(json!({"servers": [], "metadata": {"nextCursor": ""}}).to_string())
    });
    let page = client
        .search(&ended.url(""), "notes")
        .await
        .expect("a page");
    assert!(!page.more);
}

#[test]
fn registry_name_rows() {
    for name in ["io.github.acme/notes", "a-b.c/d_e.f"] {
        assert!(is_registry_name(name), "{name}");
    }
    for name in [
        "a/b/c", "a b/c", "/c", "a/", "a_b/c", "no-slash", "a/\u{1b}", "\u{e9}/x",
    ] {
        assert!(!is_registry_name(name), "{name:?}");
    }
}
