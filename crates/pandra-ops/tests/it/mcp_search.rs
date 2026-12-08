//! `pandra search --mcp` against the fake MCP Registry.

use crate::common;

use common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{McpSearchRequest, OpError, search_mcp};
use pandra_protocol::{ErrorCode, IssueCode, McpSearchDocument};
use pandra_test_support::{FakeRegistry, HttpResponse, PlainServer, ScenarioEntry, github_server};
use serde_json::json;

/// The latest entry `name`, whose `server` object is `server` or a bare one.
fn latest(name: &str, server: Option<serde_json::Value>) -> ScenarioEntry {
    ScenarioEntry {
        name: name.to_owned(),
        version: "1.0.0".to_owned(),
        status: "active",
        is_latest: true,
        server: server.unwrap_or_else(|| json!({"name": name, "version": "1.0.0"})),
    }
}

async fn search_in(
    fixture: &Fixture,
    term: &str,
    limit: usize,
) -> Result<McpSearchDocument, OpError> {
    let request = McpSearchRequest {
        term: term.to_owned(),
        limit,
    };
    search_mcp(
        &fixture.default_registry_context(NetworkMode::Online),
        request,
    )
    .await
}

fn names(document: &McpSearchDocument) -> Vec<&str> {
    document
        .servers
        .iter()
        .map(|server| server.name.as_str())
        .collect()
}

#[tokio::test]
async fn short_terms_send_nothing() {
    let fixture = Fixture::new();
    for term in ["ab", "  ab  ", "日本"] {
        let error = search_in(&fixture, term, 10).await.expect_err("too short");
        assert_eq!(error.code(), ErrorCode::UsageError, "{term:?}");
    }
    assert_eq!(fixture.registry.requests().len(), 0);
    let document = search_in(&fixture, "abc", 10).await.expect("long enough");
    assert_eq!(document.term, "abc");
    assert_eq!(fixture.registry.requests().len(), 4);
}

#[tokio::test]
async fn search_document_rows() {
    let fixture = Fixture::new();
    // More matches than the limit.
    fixture.serve_registry(
        (0..12)
            .map(|i| latest(&format!("com.example{i:02}/notes"), None))
            .collect(),
    );
    let document = search_in(&fixture, "notes", 10).await.expect("a search");
    assert_eq!(document.servers.len(), 10);
    assert!(document.truncated);
    assert_eq!(document.registry_url, fixture.registry_url());
    assert_eq!(document.term, "notes");

    // Exactly as many matches as the limit.
    let document = search_in(&fixture, "notes", 12).await.expect("a search");
    assert_eq!(document.servers.len(), 12);
    assert!(!document.truncated);

    // Duplicates across the queries appear once, and one unreadable entry whose name matches two
    // of the queries is one skipped entry.
    fixture.serve_registry(vec![
        latest("io.github.acme/notes", None),
        latest("com.example/notes-x", None),
        latest("x.y/notes!", None),
    ]);
    let document = search_in(&fixture, " notes ", 10).await.expect("a search");
    assert_eq!(
        names(&document),
        ["io.github.acme/notes", "com.example/notes-x"]
    );
    assert!(!document.truncated);
    let skipped: Vec<_> = document
        .warnings
        .iter()
        .filter(|warning| warning.code == IssueCode::McpRegistryEntriesSkipped)
        .collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].details, Some(json!({"count": 1})));

    // A page with a next cursor means more matches than are listed.
    fixture.scenario.lock().expect("not poisoned").page_size = 1;
    let document = search_in(&fixture, "notes", 10).await.expect("a search");
    assert_eq!(names(&document), ["com.example/notes-x"]);
    assert!(document.truncated);
    fixture.scenario.lock().expect("not poisoned").page_size = 0;

    // Each method with whether it can run.
    fixture.serve_registry(vec![latest(
        "io.github.github/github-mcp-server",
        Some(github_server("1.0.0")),
    )]);
    let document = search_in(&fixture, "github", 10).await.expect("a search");
    let methods = &document.servers[0].methods;
    assert_eq!(methods.len(), 2);
    let oci = methods
        .iter()
        .find(|method| method.id.starts_with("oci:"))
        .expect("the OCI method");
    assert!(!oci.supported);
    assert_eq!(oci.reasons.len(), 1);

    // No match.
    let document = search_in(&fixture, "nothing-here", 10)
        .await
        .expect("a search");
    assert_eq!(document.servers.len(), 0);
    assert!(!document.truncated);
}

#[tokio::test]
async fn one_failed_query_fails_the_search() {
    let fixture = Fixture::new();
    let registry = FakeRegistry::new(pandra_test_support::RegistryScenario {
        entries: vec![latest("io.github.acme/notes", None)],
        page_size: 0,
    })
    .handler();
    let failing = PlainServer::start(move |request| {
        // 400, which the client does not retry.
        if request.path.contains("search=%2F") {
            HttpResponse::new(400)
        } else {
            registry(request)
        }
    });
    let cx = fixture.registry_context(NetworkMode::Online, failing.url(""));
    let request = McpSearchRequest {
        term: "notes".to_owned(),
        limit: 10,
    };
    let error = search_mcp(&cx, request).await.expect_err("a failed query");
    assert_eq!(error.code(), ErrorCode::McpRegistryError);
    let message = error.to_error_object().message;
    assert!(
        message.starts_with("MCP Registry search for \"notes\": "),
        "{message}"
    );
}

#[tokio::test]
async fn offline_search_sends_nothing() {
    let fixture = Fixture::new();
    let request = McpSearchRequest {
        term: "notes".to_owned(),
        limit: 10,
    };
    let cx = fixture.default_registry_context(NetworkMode::Offline);
    let error = search_mcp(&cx, request).await.expect_err("offline");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(fixture.registry.requests().len(), 0);
}
