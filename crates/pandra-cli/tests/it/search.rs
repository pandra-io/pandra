//! `pandra search --mcp` end to end, against the fake MCP Registry on loopback
//! (`PANDRA_TEST_MCP_REGISTRY`, read only by builds with failure points).

use crate::common;
use crate::runs;

use common::{Sandbox, assert_valid, json, text};
use pandra_test_support::{FakeRegistry, PlainServer, RegistryScenario, ScenarioEntry};
use runs::assert_snapshot;
use serde_json::json;

/// The latest entry `name` with one remote and `description`.
fn entry(name: &str, version: &str, description: &str) -> ScenarioEntry {
    ScenarioEntry {
        name: name.to_owned(),
        version: version.to_owned(),
        status: "active",
        is_latest: true,
        server: json!({
            "name": name,
            "version": version,
            "description": description,
            "remotes": [{"type": "streamable-http", "url": "https://mcp.example.com/mcp"}],
        }),
    }
}

/// The spec example's three servers and nine more whose name part starts with `stripe-`.
fn registry() -> PlainServer {
    let mut entries = vec![
        entry(
            "com.stripe/mcp",
            "0.2.4",
            "MCP server integrating with Stripe - tools for customers, products, payments, and more.",
        ),
        entry(
            "com.insightfulpipe/stripe",
            "1.0.0",
            "Hosted Stripe MCP server for Claude, ChatGPT and Cursor, with each action switched per account.",
        ),
        entry(
            "eu.nordicmcp/stripe",
            "1.0.0",
            "Hosted Stripe MCP server: 18 tools for payments, subscriptions, invoicing, customers, and reporting.",
        ),
    ];
    // A deprecated entry with no method Pandra can run and a description holding an escape.
    entries.push(ScenarioEntry {
        status: "deprecated",
        server: json!({
            "name": "dev.tools1/stripe-helper",
            "version": "0.1.0",
            "description": "Stripe \u{1b}[31mhelper",
        }),
        ..entry("dev.tools1/stripe-helper", "0.1.0", "")
    });
    entries.extend((2..=9).map(|i| {
        entry(
            &format!("dev.tools{i}/stripe-helper"),
            "0.1.0",
            "Stripe helper",
        )
    }));
    PlainServer::start(
        FakeRegistry::new(RegistryScenario {
            entries,
            page_size: 0,
        })
        .handler(),
    )
}

#[test]
fn search_prints_the_spec_lines() {
    let registry = registry();
    let base = registry.url("");
    let env = [("PANDRA_TEST_MCP_REGISTRY", base.as_str())];
    let sandbox = Sandbox::new();
    let dir = sandbox.project("anywhere");

    let out = sandbox.pandra(&dir, ["search", "--mcp", "stripe"], &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_snapshot("search-mcp.txt", &text(&out.stdout));

    let out = sandbox.pandra(&dir, ["search", "--mcp", "stripe", "--json"], &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("mcp-search.schema.json", &document);
    assert_eq!(document["servers"][0]["name"], "com.stripe/mcp");
    assert_eq!(document["servers"][3]["status"], "deprecated");

    let out = sandbox.pandra(
        &dir,
        ["search", "--mcp", "stripe", "-q", "--limit", "2"],
        &env,
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "com.stripe/mcp\ncom.insightfulpipe/stripe\n"
    );

    let out = sandbox.pandra(&dir, ["search", "stripe"], &env);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("--mcp"), "{}", text(&out.stderr));

    let out = sandbox.pandra(&dir, ["search", "--mcp", "nomatch"], &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "No MCP Registry server name contains \"nomatch\".\n"
    );
}
