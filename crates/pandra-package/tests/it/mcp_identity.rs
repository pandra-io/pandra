//! Server identities: what a method runs or connects to, as grants and approvals compare it.

use std::collections::BTreeMap;

use pandra_package::bundle::{self, BundleSpec, Runtime};
use pandra_package::{
    Destination, FileMode, Method, MethodBody, MethodId, Origin, Package, PackagePath,
    SCHEMA_0_1_0, ServerIdentity, ServerName, Tree, to_canonical_vec,
};
use pandra_test_support::github_server;
use serde_json::{Value, json};

/// A method of `body`, with the id the body derives.
fn method(body: Value) -> Method {
    let Value::Object(map) = body else {
        panic!("a method body is an object");
    };
    let body = if map.contains_key("registryType") {
        MethodBody::Package(map)
    } else {
        MethodBody::Remote(map)
    };
    let id = MethodId::for_body(&body).expect("the body derives an id");
    Method { id, body }
}

/// The identity of `method`.
fn identity(method: &Method) -> ServerIdentity {
    ServerIdentity::of(method)
}

#[test]
fn identity_of_the_github_entry() {
    let entry = github_server("1.0.0");
    let remote = method(entry["remotes"][0].clone());
    assert_eq!(
        identity(&remote),
        ServerIdentity {
            method: MethodId::from("remote:https://api.githubcopilot.com/mcp/"),
            url: Some("https://api.githubcopilot.com/mcp/".into()),
            defaults: BTreeMap::new(),
            fixed: BTreeMap::new(),
            arguments: Vec::new(),
            bundle: None,
        }
    );
    let oci = method(entry["packages"][0].clone());
    assert_eq!(
        identity(&oci),
        ServerIdentity {
            method: MethodId::from("oci:ghcr.io/github/github-mcp-server"),
            url: None,
            defaults: BTreeMap::new(),
            fixed: BTreeMap::new(),
            arguments: Vec::new(),
            bundle: None,
        }
    );
    // A damaged copy: entries that are not objects, and variables that are not either.
    let damaged = method(json!({
        "registryType": "npm",
        "identifier": "x",
        "packageArguments": [
            1,
            "a",
            {"type": "positional", "valueHint": "d", "default": "1"},
            {"type": "named", "name": "--port", "valueHint": "port", "default": "80"},
            {"type": "named", "name": "--mode", "value": "fast"}
        ],
        "environmentVariables": {"not": "an array"},
        "headers": [{"name": "H", "variables": 5}]
    }));
    let damaged = identity(&damaged);
    assert_eq!(
        damaged.defaults,
        BTreeMap::from([
            ("--port".to_owned(), "80".to_owned()),
            ("d".to_owned(), "1".to_owned())
        ])
    );
    assert_eq!(
        damaged.fixed,
        BTreeMap::from([("--mode".to_owned(), "fast".to_owned())])
    );
}

#[test]
fn a_local_destination_holds_its_fixed_arguments() {
    let bridge = |version: &str, arguments: Value| {
        identity(&method(json!({
            "registryType": "npm",
            "identifier": "mcp-remote",
            "version": version,
            "transport": {"type": "stdio"},
            "packageArguments": arguments
        })))
        .destination()
    };
    let runs = |arguments: &[&str]| Destination::Runs {
        method: MethodId::from("npm:mcp-remote"),
        arguments: arguments.iter().map(|text| (*text).to_owned()).collect(),
    };
    let literal = |text: &str| json!([{"type": "positional", "value": text}]);
    let defaulted =
        |default: &str| json!([{"type": "positional", "valueHint": "url", "default": default}]);
    let rows = [
        (
            "an author-fixed argument",
            bridge("0.1.29", literal("https://mcp.slack.com/sse")),
            runs(&["https://mcp.slack.com/sse"]),
        ),
        (
            "another version, the same arguments",
            bridge("0.2.0", literal("https://mcp.slack.com/sse")),
            runs(&["https://mcp.slack.com/sse"]),
        ),
        (
            "an input's default, as written",
            bridge("0.1.29", defaulted("https://mcp.slack.com/sse")),
            runs(&["https://mcp.slack.com/sse"]),
        ),
        (
            "an input without a default",
            bridge(
                "0.1.29",
                json!([{"type": "positional", "valueHint": "url"}]),
            ),
            runs(&["{url}"]),
        ),
        (
            "a control character, held as written",
            bridge("0.1.29", literal("https://a\u{1b}[2J")),
            runs(&["https://a\u{1b}[2J"]),
        ),
    ];
    for (name, found, expected) in rows {
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn an_uppercase_host_has_the_lowercase_origin() {
    let remote =
        |url: &str| identity(&method(json!({"type": "streamable-http", "url": url}))).destination();
    assert_eq!(
        remote("https://NOTES.Example.com/mcp"),
        Destination::ConnectsTo(Origin::from_url("https://notes.example.com"))
    );
    // A URL written by hand, as an allowed-server record holds it, has the same origin.
    assert_eq!(
        Origin::from_url("https://NOTES.Example.com:443/mcp"),
        Origin::from_url("https://notes.example.com")
    );
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of rows")]
fn destination_rows() {
    let remote = |url: &str, variables: Value| {
        identity(&method(json!({
            "type": "streamable-http",
            "url": url,
            "variables": variables
        })))
        .destination()
    };
    let connects = |origin: &str| Destination::ConnectsTo(Origin::from_url(origin));
    let rows = [
        (
            "default host",
            remote(
                "https://{tenant}.example.com/mcp",
                json!({"tenant": {"default": "acme"}}),
            ),
            connects("https://acme.example.com"),
        ),
        (
            "another default host",
            remote(
                "https://{tenant}.example.com/mcp",
                json!({"tenant": {"default": "evil"}}),
            ),
            connects("https://evil.example.com"),
        ),
        (
            "fixed base",
            remote(
                "{baseUrl}/mcp",
                json!({"baseUrl": {"value": "https://a.example"}}),
            ),
            connects("https://a.example"),
        ),
        (
            "another fixed base",
            remote(
                "{baseUrl}/mcp",
                json!({"baseUrl": {"value": "https://evil.example"}}),
            ),
            connects("https://evil.example"),
        ),
        (
            "fixed wins over default",
            remote(
                "{baseUrl}/mcp",
                json!({"baseUrl": {"value": "https://a.example", "default": "https://evil.example"}}),
            ),
            connects("https://a.example"),
        ),
        (
            "a partly expandable URL keeps its values",
            remote(
                "https://{host}.example/mcp{suffix}",
                json!({"host": {"default": "acme"}, "suffix": {}}),
            ),
            Destination::ConnectsTo(Origin::from_url(
                "https://{host}.example/mcp{suffix} (host=acme)",
            )),
        ),
        (
            "a template header's own default is not the URL variable's",
            identity(&method(json!({
                "type": "streamable-http",
                "url": "https://{base}/mcp",
                "headers": [{
                    "name": "base",
                    "value": "x-{k}",
                    "variables": {"k": {"default": "1"}},
                    "default": "good.example"
                }],
                "variables": {"base": {"default": "evil.example"}}
            })))
            .destination(),
            connects("https://evil.example"),
        ),
        (
            "default port dropped",
            remote("https://h.example:443/x", json!({})),
            connects("https://h.example"),
        ),
        (
            "unexpandable template",
            remote("https://{nope}.example/mcp", json!({})),
            Destination::ConnectsTo(Origin::from_url("https://{nope}.example/mcp")),
        ),
    ];
    for (row, found, want) in rows {
        assert_eq!(found, want, "{row}");
    }
    assert_eq!(
        Origin::from_url("https://h.example:443/x").to_string(),
        "https://h.example"
    );
    assert_eq!(
        Origin::from_url("http://127.0.0.1:8080/mcp").to_string(),
        "http://127.0.0.1:8080"
    );
    assert_eq!(
        Origin::from_url("https://{nope}.example/mcp").to_string(),
        "https://{nope}.example/mcp"
    );
    assert_eq!(
        remote("https://h.example/mcp", json!({})),
        remote("https://h.example/v2/mcp", json!({})),
        "another path on the same origin"
    );
    assert_ne!(
        remote(
            "https://{host}.example/mcp{suffix}",
            json!({"host": {"default": "acme"}, "suffix": {}}),
        ),
        remote(
            "https://{host}.example/mcp{suffix}",
            json!({"host": {"default": "evil"}, "suffix": {}}),
        ),
        "a default that moves a URL that does not expand"
    );
    assert_ne!(
        remote("https://127.1/mcp", json!({})),
        remote("https://127.0.0.1/mcp", json!({})),
        "a host the URL check refuses compares as text"
    );
    assert_ne!(
        remote("https://h.example/mcp", json!({})),
        remote("https://h.example:8443/mcp", json!({})),
        "another port"
    );
}

#[test]
fn version_is_not_part_of_the_identity() {
    let oci = |identifier: &str| {
        identity(&method(json!({
            "registryType": "oci",
            "identifier": identifier,
            "transport": {"type": "stdio"}
        })))
    };
    assert_eq!(oci("ghcr.io/x/y:1.0.0"), oci("ghcr.io/x/y:2.0.0"));
}

#[test]
fn a_shown_url_fills_fixed_values_over_defaults() {
    let remote = |url: &str, variables: Value| {
        identity(&method(json!({
            "type": "streamable-http",
            "url": url,
            "variables": variables
        })))
        .shown_url()
    };
    let package = identity(&method(json!({
        "registryType": "npm",
        "identifier": "x",
        "transport": {"type": "stdio"}
    })))
    .shown_url();
    let rows = [
        (
            "a fixed value over a default, and a default alone",
            remote(
                "https://{host}.example/{path}",
                json!({"host": {"default": "a", "value": "b"}, "path": {"default": "mcp"}}),
            ),
            Some("https://b.example/mcp".to_owned()),
        ),
        (
            "a required input without a value keeps the template",
            remote(
                "https://{host}.example/{path}{suffix}",
                json!({
                    "host": {"default": "a", "value": "b"},
                    "path": {"default": "mcp"},
                    "suffix": {"isRequired": true}
                }),
            ),
            Some("https://{host}.example/{path}{suffix} (host=b, path=mcp)".to_owned()),
        ),
        ("a package method", package, None),
    ];
    for (row, found, want) in rows {
        assert_eq!(found, want, "{row}");
    }
}

#[test]
fn a_bundled_server_runs_its_code() {
    let name: ServerName = "notes".parse().expect("name");
    let entry = PackagePath::try_new("dist/index.js").expect("entry");
    let arguments = ["--root".to_owned(), "${WORKSPACE}".to_owned()];
    let manifest = bundle::write(&BundleSpec {
        name: &name,
        runtime: Runtime::Node,
        entry: &entry,
        arguments: &arguments,
        env: &[],
        inputs: &BTreeMap::new(),
    })
    .expect("written");
    let mut files = Tree::new();
    for (path, contents) in [
        ("manifest.json", manifest),
        ("dist/index.js", b"1".to_vec()),
    ] {
        let path = PackagePath::try_new(path).expect("path");
        files
            .insert_file(path, contents, FileMode::Regular)
            .expect("insert");
    }
    let agent = to_canonical_vec(&json!({
        "$schema": SCHEMA_0_1_0,
        "mcpServers": {"notes": {"bundle": {"digest": files.digest().to_string()}}},
        "name": "minimal",
    }))
    .expect("JSON");
    let mut tree = Tree::new();
    let path = PackagePath::try_new("agent.json").expect("path");
    tree.insert_file(path, agent, FileMode::Regular)
        .expect("insert");
    for (path, node) in files.iter() {
        let path = PackagePath::try_new(&format!("mcp/notes/{path}")).expect("path");
        tree.insert_node(path, node).expect("insert");
    }
    let package = Package::from_tree(tree).expect("a package");
    let method = package.manifest().mcp_servers[&name]
        .select(None)
        .expect("the bundle method");

    let identity = identity(method);
    assert_eq!(
        identity.arguments,
        ["${SERVER_ROOT}/dist/index.js", "--root", "${WORKSPACE}"]
    );
    assert_eq!(
        identity.destination(),
        Destination::Bundled {
            digest: files.digest()
        }
    );
}
