//! Manifest parsing, canonical form, and validation (specification sections 3, 5, and 6).

use pandra_package::{Manifest, ManifestError, McpError, Namespace, SkillName, to_canonical_vec};
use serde_json::{Value, json};

const DIGEST: &str = "sha256:9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e9b1e";
const SCHEMA: &str = "https://pandra.io/schemas/agent-package/0.1.0.schema.json";
const COMMIT: &str = "3f1c3f1c3f1c3f1c3f1c3f1c3f1c3f1c3f1c3f1c";

/// A small valid server without `registry`.
fn server() -> Value {
    json!({
        "default": "npm:@acme/time",
        "methods": [{
            "id": "npm:@acme/time",
            "package": {
                "identifier": "@acme/time",
                "registryType": "npm",
                "transport": {"type": "stdio"},
                "version": "1.0.0"
            }
        }]
    })
}

/// The section 3 example with a valid server, as a JSON value.
fn example() -> Value {
    json!({
        "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
        "authors": ["Acme <oss@acme.example>"],
        "description": "Reviews pull requests for correctness and style",
        "env": {
            "GITHUB_REPOSITORY": {"description": "Repository to review, as owner/name", "isRequired": true},
            "LOG_LEVEL": {"description": "How much to log"}
        },
        "license": "Apache-2.0",
        "mcpServers": {"time": server()},
        "name": "reviewer",
        "provenance": {
            "dependencies": [{
                "component": "skill",
                "digest": DIGEST,
                "name": "test-driven-development",
                "path": "skills/test-driven-development",
                "revision": COMMIT,
                "uri": "git+https://github.com/obra/superpowers"
            }],
            "source": {"path": "reviewer", "revision": COMMIT, "uri": "git+https://github.com/acme/agents"}
        },
        "repository": "https://github.com/acme/agents",
        "skills": ["review", "test-driven-development"],
        "version": "1.2.0"
    })
}

fn canonical(value: &Value) -> Vec<u8> {
    to_canonical_vec(value).expect("test json serializes")
}

fn parse(value: &Value) -> Result<Manifest, pandra_package::ManifestError> {
    Manifest::from_bytes(&canonical(value))
}

/// The example with `edit` applied to it.
fn edited(edit: impl FnOnce(&mut Value)) -> Value {
    let mut value = example();
    edit(&mut value);
    value
}

#[test]
fn a_bad_version_or_license_is_a_field_error() {
    // The rules themselves are tested with `is_semver` and `check_license`.
    assert_field_error(&edited(|v| v["version"] = json!("v1.2.0")), "version");
    assert_field_error(
        &edited(|v| v["license"] = json!("Not-A-License")),
        "license",
    );
}

#[test]
fn rejects_bad_source_provenance() {
    let cases = [
        ("uri", json!("https://github.com/acme/agents")),
        (
            "revision",
            json!("3F1C3f1c3f1c3f1c3f1c3f1c3f1c3f1c3f1c3f1c"),
        ),
        ("revision", json!("3f1c")),
    ];
    for (field, bad) in cases {
        let value = edited(|v| v["provenance"]["source"][field] = bad.clone());
        let err = parse(&value).unwrap_err().to_string();
        assert!(err.contains(&format!("provenance.source.{field}")), "{err}");
    }
}

#[test]
fn rejects_invalid_input_in_a_non_default_authored_method() {
    let mut second = server()["methods"][0].clone();
    second["id"] = json!("pypi:acme-time");
    second["package"] = json!({
        "identifier": "acme-time",
        "registryType": "pypi",
        "transport": {"type": "stdio"},
        "version": "1.0.0",
        "environmentVariables": [{"name": "TOKEN", "isSecret": true, "default": "x"}]
    });
    let value = edited(|v| {
        v["mcpServers"]["time"]["methods"]
            .as_array_mut()
            .expect("array")
            .push(second);
    });
    let err = parse(&value).unwrap_err();
    assert!(
        matches!(&err, ManifestError::Mcp { source: McpError::Invalid { id, .. }, .. }
            if id.as_str() == "pypi:acme-time"),
        "{err:?}"
    );
}

#[test]
fn a_server_without_registry_may_have_a_device_name() {
    // Only a server with `registry` is stored under `mcp/<name>/`, so only its name is a path
    // segment.
    let value = edited(|v| v["mcpServers"] = json!({"con": server()}));
    parse(&value).expect("no directory is named after the server");
}

#[test]
fn sorts_dependencies_by_component_then_name_plugin_or_index() {
    let dependency = |component: &str, key: Value| {
        let mut d =
            json!({"component": component, "digest": DIGEST, "uri": "https://example.com/x"});
        if let Some(name) = key.as_str() {
            d["name"] = json!(name);
        } else if !key.is_null() {
            d["index"] = key;
        }
        d
    };
    let skill = |name: &str| dependency("skill", json!(name));
    let instructions = |index: u32| dependency("instructions", json!(index));
    let prompt = || dependency("prompt", Value::Null);
    let hooks = |plugin: &str| {
        let mut d = dependency("hooks", Value::Null);
        d["plugin"] = json!(plugin);
        d
    };
    // Components in byte order, plugins by name, and indexes in numeric order, not as text.
    let sorted = edited(|v| {
        v["provenance"]["dependencies"] = json!([
            hooks("a"),
            hooks("b"),
            instructions(2),
            instructions(10),
            prompt(),
            skill("a"),
            skill("b")
        ]);
    });
    parse(&sorted).expect("sorted dependencies");
}

#[test]
fn rejects_an_empty_provenance_object() {
    // An empty `provenance` is omitted like an absent one; the vectors cover the other defaults
    // and empty collections, not this object.
    let value = edited(|v| v["provenance"] = json!({}));
    assert!(matches!(parse(&value), Err(ManifestError::NotCanonical)));
}

#[test]
fn rejects_a_name_index_or_plugin_the_component_does_not_take() {
    // The vectors `dependency-name-or-index` and `dependency-hooks-without-plugin` cover a `name`
    // on instructions and a `hooks` dependency without its `plugin`.
    let rows = [
        (
            "an index on a prompt",
            json!({"component": "prompt", "digest": DIGEST, "index": 0, "uri": "https://example.com/x"}),
        ),
        (
            "a plugin on a prompt",
            json!({"component": "prompt", "digest": DIGEST, "plugin": "demo", "uri": "https://example.com/x"}),
        ),
    ];
    for (row, dependency) in rows {
        let value = edited(|v| v["provenance"]["dependencies"] = json!([dependency]));
        let error = parse(&value).unwrap_err().to_string();
        assert!(
            error.contains("provenance.dependencies[0] "),
            "{row}: {error}"
        );
    }
}

#[test]
fn rejects_provenance_paths_that_are_not_relative() {
    for bad in ["/abs", "", "../outside", "a/./b", "a//b", "a/", "C:x"] {
        let source = edited(|v| v["provenance"]["source"]["path"] = json!(bad));
        let dependency = edited(|v| v["provenance"]["dependencies"][0]["path"] = json!(bad));
        for (value, at) in [
            (source, "provenance.source.path"),
            (dependency, "provenance.dependencies[0].path"),
        ] {
            let err = parse(&value).unwrap_err().to_string();
            assert!(err.contains(at), "{bad:?}: {err}");
        }
    }
}

/// Asserts that `value` is rejected for the field at `at`.
fn assert_field_error(value: &Value, at: &str) {
    match parse(value) {
        Err(ManifestError::Field { field, .. }) => assert_eq!(field, at, "{value}"),
        other => panic!("{value}: want a field error at {at}, got {other:?}"),
    }
}

#[test]
fn a_bad_provenance_uri_is_a_field_error_at_its_place() {
    // The rules themselves are tested with `check_provenance_uri`. A dependency's URI is checked
    // as a Git or an HTTP source by its `git+` prefix.
    let source = edited(|v| v["provenance"]["source"]["uri"] = json!("git+file:///repo"));
    assert_field_error(&source, "provenance.source.uri");
    let git = edited(|v| v["provenance"]["dependencies"][0]["uri"] = json!("git+file:///repo"));
    assert_field_error(&git, "provenance.dependencies[0].uri");
    let http = edited(|v| {
        let dep = &mut v["provenance"]["dependencies"][0];
        dep.as_object_mut().expect("object").remove("revision");
        dep["uri"] = json!("http://example.com/a");
    });
    assert_field_error(&http, "provenance.dependencies[0].uri");
}

#[test]
fn rejects_a_git_dependency_revision_that_is_not_a_commit() {
    let value = edited(|v| v["provenance"]["dependencies"][0]["revision"] = json!("3f1c"));
    let err = parse(&value).unwrap_err().to_string();
    assert!(err.contains("provenance.dependencies[0].revision"), "{err}");
}

#[test]
fn namespace_of_finds_the_skills_namespace() {
    let value = edited(|v| {
        v["skills"] = json!(["brainstorming", "review", "test-driven-development"]);
        v["namespaces"] = json!({"superpowers": ["brainstorming"]});
    });
    let manifest = parse(&value).expect("a manifest with namespaces");
    let skill = |name: &str| name.parse::<SkillName>().expect("skill name");
    assert_eq!(
        manifest
            .namespace_of(&skill("brainstorming"))
            .map(Namespace::as_str),
        Some("superpowers")
    );
    assert_eq!(manifest.namespace_of(&skill("review")), None);
}

#[test]
fn a_bundled_server_serializes_without_methods() {
    let bytes = canonical(&json!({
        "$schema": SCHEMA,
        "mcpServers": {"notes": {"bundle": {"digest": DIGEST}, "required": true}},
        "name": "reviewer",
    }));
    let manifest = Manifest::from_bytes(&bytes).expect("a bundled server");
    let server = &manifest.mcp_servers[&"notes".parse().expect("name")];
    assert_eq!(server.methods.len(), 0);
    assert_eq!(server.default.as_str(), "bundle");
    assert_eq!(
        String::from_utf8(manifest.to_bytes()).expect("UTF-8"),
        format!(
            r#"{{"$schema":"{SCHEMA}","mcpServers":{{"notes":{{"bundle":{{"digest":"{DIGEST}"}},"required":true}}}},"name":"reviewer"}}"#
        )
    );
}

#[test]
fn refuses_bundle_beside_default_or_registry_or_empty_server() {
    // `bundle` beside `methods` is guarded by `tests/vectors/invalid/bundle-beside-methods`.
    let registry = json!({
        "digest": DIGEST,
        "name": "io.acme/notes",
        "url": "https://registry.modelcontextprotocol.io",
        "version": "1.0.0"
    });
    let rows = [
        (
            "default",
            json!({"bundle": {"digest": DIGEST}, "default": "bundle"}),
        ),
        (
            "registry",
            json!({"bundle": {"digest": DIGEST}, "registry": registry}),
        ),
        ("nothing", json!({})),
    ];
    for (label, server) in rows {
        let value = json!({"$schema": SCHEMA, "mcpServers": {"notes": server}, "name": "reviewer"});
        assert!(
            matches!(
                parse(&value),
                Err(ManifestError::Shape { path, .. }) if path == "mcpServers.notes"
            ),
            "{label}: {:?}",
            parse(&value)
        );
    }
}
