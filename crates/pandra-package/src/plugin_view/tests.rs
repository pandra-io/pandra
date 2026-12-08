use super::*;

/// A manifest with the given top-level fields set.
fn manifest(changes: &Value) -> Manifest {
    let mut value = json!({"$schema": crate::SCHEMA_0_1_0, "name": "demo"});
    value
        .as_object_mut()
        .expect("object")
        .extend(changes.as_object().expect("object").clone());
    serde_json::from_value(value).expect("test manifest")
}

/// A manifest with one server `s` whose only method is `body`, wrapped as `kind`.
fn with_method(id: &str, kind: &str, body: &Value) -> Manifest {
    manifest(&json!({
        "mcpServers": {"s": {"default": id, "methods": [{"id": id, kind: body}]}}
    }))
}

fn npm(changes: &Value) -> Manifest {
    let mut body = json!({
        "registryType": "npm",
        "identifier": "pkg",
        "version": "1.0.0",
        "transport": {"type": "stdio"}
    });
    body.as_object_mut()
        .expect("object")
        .extend(changes.as_object().expect("object").clone());
    with_method("npm:pkg", "package", &body)
}

fn server_of(manifest: &Manifest) -> Option<Value> {
    let bytes = mcp_json(manifest)?;
    let document: Value = serde_json::from_slice(&bytes).expect("json");
    document["mcpServers"].get("s").cloned()
}

#[test]
fn plugin_json_copies_manifest_fields_and_validates() {
    let manifest = manifest(&json!({
        "version": "1.2.3",
        "description": "d",
        "homepage": "https://h.example",
        "repository": "https://r.example",
        "license": "MIT",
        "authors": ["Acme <oss@acme.example>", "Other"],
    }));
    let bytes = plugin_json(&manifest);
    let value: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        value,
        json!({
            "$schema": PLUGIN_SCHEMA_URL,
            "name": "demo",
            "version": "1.2.3",
            "description": "d",
            "homepage": "https://h.example",
            "repository": "https://r.example",
            "license": "MIT",
            "author": {"email": "oss@acme.example", "name": "Acme"},
        })
    );
    let schema: Value = serde_json::from_str(include_str!(
        "../../vendor/agent-plugins-1.0.0/plugin.schema.json"
    ))
    .expect("schema");
    let validator = jsonschema::draft202012::options()
        .offline()
        .build(&schema)
        .expect("compiles");
    assert!(validator.is_valid(&value));
}

#[test]
fn author_entries() {
    // `plugin_json_copies_manifest_fields_and_validates` covers a name with an address.
    for (entry, want) in [
        ("Acme", json!({"name": "Acme"})),
        ("<a@b>", json!({"name": "<a@b>"})),
        ("Acme <>", json!({"name": "Acme <>"})),
    ] {
        assert_eq!(author_object(entry), want, "{entry}");
    }
}

#[test]
fn package_servers() {
    let cases = [
        (
            "plain npm",
            npm(&json!({})),
            Some(json!({"type": "stdio", "command": "npx", "args": ["-y", "pkg@1.0.0"]})),
        ),
        (
            "fixed arguments",
            npm(&json!({"packageArguments": [
                {"type": "named", "name": "--mode", "value": "fast"},
                {"type": "positional", "valueHint": "m", "value": "stdio"},
                {"type": "positional", "valueHint": "n", "value": "a{{b}}"},
            ]})),
            Some(json!({"type": "stdio", "command": "npx",
                "args": ["-y", "pkg@1.0.0", "--mode=fast", "stdio", "a{b}"]})),
        ),
        (
            "fixed environment variable",
            npm(&json!({"environmentVariables": [
                {"name": "LOG_LEVEL", "value": "info"}
            ]})),
            Some(
                json!({"type": "stdio", "command": "npx", "args": ["-y", "pkg@1.0.0"],
                "env": {"LOG_LEVEL": "info"}}),
            ),
        ),
        (
            "oci keeps the variable for docker",
            with_method(
                "oci:ghcr.io/x/y",
                "package",
                &json!({
                    "registryType": "oci",
                    "identifier": "ghcr.io/x/y:1.4.0",
                    "transport": {"type": "stdio"},
                    "environmentVariables": [{"name": "LOG_LEVEL", "value": "info"}],
                }),
            ),
            Some(json!({"type": "stdio", "command": "docker",
                "args": ["run", "-i", "--rm", "-e", "LOG_LEVEL", "ghcr.io/x/y:1.4.0"],
                "env": {"LOG_LEVEL": "info"}})),
        ),
    ];
    for (name, manifest, want) in cases {
        assert_eq!(server_of(&manifest), want, "{name}");
    }
}

#[test]
fn package_servers_that_cannot_be_written_are_left_out() {
    let cases = [
        (
            "variable argument",
            npm(&json!({"packageArguments": [
                {"type": "named", "name": "--x", "value": "{v}", "variables": {"v": {}}}
            ]})),
            None,
        ),
        (
            "argument the user may set",
            npm(&json!({"packageArguments": [
                {"type": "named", "name": "--x", "default": "1"}
            ]})),
            None,
        ),
        (
            "workspace argument",
            npm(&json!({"packageArguments": [
                {"type": "positional", "valueHint": "w", "value": "${WORKSPACE}/data"}
            ]})),
            None,
        ),
        (
            "environment variable the user may set",
            npm(&json!({"environmentVariables": [{"name": "TOKEN", "isRequired": true}]})),
            None,
        ),
        (
            "env value with ${",
            npm(&json!({"environmentVariables": [
                {"name": "HOME_DIR", "value": "${HOME}"}
            ]})),
            None,
        ),
        (
            "unsupported default",
            npm(&json!({"version": "^1.0.0"})),
            None,
        ),
        (
            "env name the schema reserves",
            npm(&json!({"environmentVariables": [
                {"name": "PLUGIN_ROOT", "value": "x"}
            ]})),
            None,
        ),
    ];
    for (name, manifest, want) in cases {
        assert_eq!(server_of(&manifest), want, "{name}");
    }
}

#[test]
fn remote_servers() {
    let remote = |kind: &str, changes: Value| {
        let mut body = json!({"type": kind, "url": "https://h.example/mcp"});
        body.as_object_mut()
            .expect("object")
            .extend(changes.as_object().expect("object").clone());
        let url = body["url"].as_str().expect("url").to_owned();
        // Only the default transport, `streamable-http`, leaves the id without a suffix.
        let suffix = if kind == "sse" { "#sse" } else { "" };
        with_method(&format!("remote:{url}{suffix}"), "remote", &body)
    };
    let cases = [
        (
            "literal headers",
            remote(
                "streamable-http",
                json!({"headers": [{"name": "X-Team", "value": "acme"}]}),
            ),
            Some(
                json!({"type": "streamable-http", "url": "https://h.example/mcp",
                "headers": {"X-Team": "acme"}}),
            ),
        ),
        (
            "sse",
            remote("sse", json!({})),
            Some(json!({"type": "sse", "url": "https://h.example/mcp"})),
        ),
        (
            "url variable",
            remote(
                "sse",
                json!({"url": "https://{h}/mcp", "variables": {"h": {"default": "a.example"}}}),
            ),
            None,
        ),
        (
            "workspace in url",
            remote("sse", json!({"url": "https://h.example/${WORKSPACE}"})),
            None,
        ),
        (
            "header the user sets",
            remote(
                "sse",
                json!({"headers": [{"name": "Authorization", "isSecret": true}]}),
            ),
            None,
        ),
        (
            "header value with ${",
            remote(
                "sse",
                json!({"headers": [{"name": "X-Dir", "value": "${HOME}"}]}),
            ),
            None,
        ),
        (
            "header value with a control character, which expansion refuses",
            remote(
                "sse",
                json!({"headers": [{"name": "X-Team", "value": "a\r\nX-Injected: 1"}]}),
            ),
            None,
        ),
        (
            "workspace in header",
            remote(
                "sse",
                json!({"headers": [{"name": "X-Dir", "value": "${WORKSPACE}"}]}),
            ),
            None,
        ),
    ];
    for (name, manifest, want) in cases {
        assert_eq!(server_of(&manifest), want, "{name}");
    }
}

#[test]
fn only_the_default_method_decides() {
    let expressible = json!({
        "id": "npm:pkg",
        "package": {"registryType": "npm", "identifier": "pkg", "version": "1.0.0",
            "transport": {"type": "stdio"}}
    });
    let inexpressible = json!({
        "id": "npm:other",
        "package": {"registryType": "npm", "identifier": "other", "version": "1.0.0",
            "transport": {"type": "stdio"},
            "environmentVariables": [{"name": "TOKEN"}]}
    });
    let build = |default: &str| {
        manifest(&json!({"mcpServers": {"s": {
            "default": default, "methods": [expressible, inexpressible]
        }}}))
    };
    assert!(server_of(&build("npm:pkg")).is_some());
    assert!(server_of(&build("npm:other")).is_none());
}

#[test]
fn server_check_agrees_with_the_mcp_schema() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../vendor/agent-plugins-1.0.0/mcp.schema.json"
    ))
    .expect("schema");
    let server = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "#/$defs/server",
        "$defs": schema["$defs"],
    });
    let validator = jsonschema::draft202012::options()
        .offline()
        .build(&server)
        .expect("compiles");
    let remote = |kind: &str| {
        let body = json!({"type": kind, "url": "https://h.example/mcp",
            "headers": [{"name": "X-Team", "value": "acme"}]});
        let suffix = if kind == "sse" { "#sse" } else { "" };
        with_method(
            &format!("remote:https://h.example/mcp{suffix}"),
            "remote",
            &body,
        )
    };
    let env = |name: &str| npm(&json!({"environmentVariables": [{"name": name, "value": "x"}]}));
    // The entries `server_entry` writes: one of each kind, and the reserved `env` names.
    for (manifest, valid) in [
        (env("LOG_LEVEL"), true),
        (remote("streamable-http"), true),
        (remote("sse"), true),
        (env("PLUGIN_ROOT"), false),
        (env("PLUGIN_DATA"), false),
    ] {
        let server = manifest.mcp_servers.values().next().expect("one server");
        let entry = server_entry(server).expect("the server can be expressed");
        assert_eq!(
            (conforms(&entry), validator.is_valid(&entry)),
            (valid, valid),
            "{entry}"
        );
    }
}

#[test]
fn no_qualifying_server_means_no_mcp_json() {
    assert!(mcp_json(&manifest(&json!({}))).is_none());
    assert!(mcp_json(&npm(&json!({"version": "^1.0.0"}))).is_none());
}
