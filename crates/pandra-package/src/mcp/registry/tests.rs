use std::slice;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::jcs::to_canonical_vec;
use crate::mcp::method::{Method, MethodBody, MethodId, RegistryRef};

fn package() -> Value {
    json!({
        "registryType": "npm",
        "identifier": "@acme/server",
        "version": "1.2.3",
        "transport": {"type": "stdio"},
        "environmentVariables": [
            {"name": "API_KEY", "isSecret": true},
            {"name": "REGION", "default": "us", "description": "Region"}
        ]
    })
}

fn remote() -> Value {
    json!({"type": "streamable-http", "url": "https://acme.example/mcp"})
}

fn entry() -> Value {
    json!({
        "name": "io.acme/server",
        "version": "1.2.3",
        "description": "A server",
        "packages": [package()],
        "remotes": [remote()]
    })
}

fn method(value: &Value, body: BodyOf) -> Method {
    let Value::Object(map) = value.clone() else {
        panic!("not an object");
    };
    let body = body(map);
    Method {
        id: MethodId::for_body(&body).unwrap(),
        body,
    }
}

/// The server and stored bytes for `entry`, with methods `packages` and `remotes` as given.
fn setup(entry: &Value, packages: &[Value], remotes: &[Value]) -> (McpServer, Vec<u8>) {
    let stored = to_canonical_vec(entry).unwrap();
    let methods: Vec<Method> = packages
        .iter()
        .map(|p| method(p, MethodBody::Package))
        .chain(remotes.iter().map(|r| method(r, MethodBody::Remote)))
        .collect();
    let server = McpServer {
        default: methods[0].id.clone(),
        methods,
        registry: Some(RegistryRef {
            digest: Digest::sha256(&stored),
            name: "io.acme/server".into(),
            url: "https://registry.example".into(),
            version: "1.2.3".into(),
        }),
        bundle: None,
        required: false,
    };
    (server, stored)
}

fn copied() -> (McpServer, Vec<u8>) {
    setup(&entry(), &[package()], &[remote()])
}

#[test]
fn accepts_methods_copied_in_any_order() {
    let (server, stored) = copied();
    assert_eq!(verify_registry_entry(&server, &stored), Ok(()));
    let mut reversed = server;
    reversed.methods.reverse();
    assert_eq!(verify_registry_entry(&reversed, &stored), Ok(()));
}

#[test]
fn lets_the_author_change_descriptions_and_non_secret_defaults() {
    let mut edited = package();
    edited["environmentVariables"][1]["default"] = json!("eu");
    edited["environmentVariables"][1]["description"] = json!("Where to run");
    edited["environmentVariables"][0]["description"] = json!("The key");
    let (server, stored) = setup(&entry(), &[edited.clone()], &[remote()]);
    assert_eq!(verify_registry_entry(&server, &stored), Ok(()));
    // The stored description is removed whatever its type, so the author may correct it.
    let mut broken = entry();
    broken["packages"][0]["environmentVariables"][1]["description"] = json!(5);
    let (server, stored) = setup(&broken, &[edited], &[remote()]);
    assert_eq!(verify_registry_entry(&server, &stored), Ok(()));
    // The headers of a package transport other than `stdio` are inputs too.
    let transport = |description: &str| {
        let mut package = package();
        package["transport"] = json!({
            "type": "sse",
            "url": "https://acme.example/mcp",
            "headers": [{"name": "X-Team", "description": description}]
        });
        package
    };
    let mut entry = entry();
    entry["packages"] = json!([transport("Team")]);
    let (server, stored) = setup(&entry, &[transport("The team")], &[remote()]);
    assert_eq!(verify_registry_entry(&server, &stored), Ok(()));
}

#[test]
fn a_method_that_breaks_the_schema_may_change_only_descriptions() {
    // Which inputs of such a body are secret is not read, so every default stays.
    let mut broken = package();
    broken["runtimeHint"] = json!(5);
    let mut entry = entry();
    entry["packages"] = json!([broken.clone()]);
    let mut described = broken.clone();
    described["environmentVariables"][1]["description"] = json!("Where to run");
    let (server, stored) = setup(&entry, &[described], &[remote()]);
    assert_eq!(verify_registry_entry(&server, &stored), Ok(()));
    broken["environmentVariables"][1]["default"] = json!("eu");
    let (server, stored) = setup(&entry, &[broken], &[remote()]);
    assert!(matches!(
        verify_registry_entry(&server, &stored),
        Err(RegistryEntryError::Method { .. })
    ));
}

#[test]
fn a_default_added_to_a_secret_input_is_a_difference() {
    let with_default = |mut input: Value, default: Option<&str>| {
        if let Some(default) = default {
            input["default"] = json!(default);
        }
        input
    };
    // `token` is secret because the header that holds it is.
    let header = |default| {
        let token = with_default(json!({}), default);
        json!({
            "type": "streamable-http",
            "url": "https://acme.example/mcp",
            "headers": [{
                "name": "Authorization",
                "value": "Bearer {token}",
                "isSecret": true,
                "variables": {"token": token}
            }]
        })
    };
    let env_vars = |env_vars: Value| {
        let mut package = package();
        package["environmentVariables"] = env_vars;
        package
    };
    let secret = |default| {
        let key = with_default(json!({"name": "API_KEY", "isSecret": true}), default);
        env_vars(json!([key]))
    };
    // `AUTH` is secret because it holds the secret `tok`.
    let holder = |default| {
        let auth = json!({
            "name": "AUTH",
            "value": "Bearer {tok}",
            "variables": {"tok": {"isSecret": true}}
        });
        env_vars(json!([with_default(auth, default)]))
    };
    // A header of a package transport other than `stdio` that holds the secret `tok`.
    let transport = |default| {
        let header = json!({
            "name": "Authorization",
            "value": "Bearer {tok}",
            "variables": {"tok": {"isSecret": true}}
        });
        let header = with_default(header, default);
        let mut package = package();
        package["transport"] =
            json!({"type": "sse", "url": "https://acme.example/mcp", "headers": [header]});
        package
    };
    // The occurrences of a name are one input, so one not marked secret is secret too.
    let twice = |default| {
        let unmarked = with_default(json!({"name": "API_KEY"}), default);
        env_vars(json!([{"name": "API_KEY", "isSecret": true}, unmarked]))
    };
    // A header marked secret, whose template refers to no variable, holds no secret input
    // but is itself secret.
    let marked = |default| {
        let header = json!({"name": "Authorization", "value": "Bearer {token}", "isSecret": true});
        json!({
            "type": "streamable-http",
            "url": "https://acme.example/mcp",
            "headers": [with_default(header, default)]
        })
    };
    for (stored, copied) in [
        (
            (package(), header(None)),
            (package(), header(Some("s3cret"))),
        ),
        (
            (package(), marked(None)),
            (package(), marked(Some("s3cret"))),
        ),
        ((secret(None), remote()), (secret(Some("s3cret")), remote())),
        (
            (holder(None), remote()),
            (holder(Some("Bearer x")), remote()),
        ),
        (
            (transport(None), remote()),
            (transport(Some("s3cret")), remote()),
        ),
        ((twice(None), remote()), (twice(Some("s3cret")), remote())),
    ] {
        let mut entry = entry();
        entry["packages"] = json!([stored.0]);
        entry["remotes"] = json!([stored.1]);
        let (package, remote) = (slice::from_ref(&copied.0), slice::from_ref(&copied.1));
        let (server, stored) = setup(&entry, package, remote);
        assert!(
            matches!(
                verify_registry_entry(&server, &stored),
                Err(RegistryEntryError::Method { .. })
            ),
            "{copied:?}"
        );
    }
}

#[test]
fn rejects_stored_bytes_that_do_not_match_the_server() {
    let (server, stored) = copied();
    let pretty = serde_json::to_vec_pretty(&entry()).unwrap();
    assert_eq!(
        verify_registry_entry(&server, &pretty),
        Err(RegistryEntryError::NotCanonical)
    );
    let mut other = entry();
    other["description"] = json!("Another");
    let other = to_canonical_vec(&other).unwrap();
    assert_eq!(
        verify_registry_entry(&server, &other),
        Err(RegistryEntryError::Digest {
            expected: Digest::sha256(&stored),
            actual: Digest::sha256(&other),
        })
    );
    // Each failure has its own variant. Padding with spaces would be NotCanonical if the size
    // guard were missing, so the oversized row proves the guard.
    let mut oversized = stored.clone();
    oversized.resize(MAX_JSON_BYTES + 1, b' ');
    assert_eq!(
        verify_registry_entry(&server, &oversized),
        Err(RegistryEntryError::TooLarge {
            len: MAX_JSON_BYTES + 1,
            max: MAX_JSON_BYTES
        })
    );
    assert!(matches!(
        verify_registry_entry(&server, &stored[..stored.len() - 1]),
        Err(RegistryEntryError::NotJson { .. })
    ));
    let mut unregistered = server;
    unregistered.registry = None;
    assert_eq!(
        verify_registry_entry(&unregistered, &other),
        Err(RegistryEntryError::NoRegistry)
    );
}

#[test]
fn a_missing_stored_name_or_version_is_not_an_empty_one() {
    for field in ["name", "version"] {
        let mut missing = entry();
        missing.as_object_mut().unwrap().remove(field);
        let (mut server, _) = copied();
        let stored = to_canonical_vec(&missing).unwrap();
        let registry = server.registry.as_mut().unwrap();
        registry.digest = Digest::sha256(&stored);
        registry.name = if field == "name" {
            ""
        } else {
            "io.acme/server"
        }
        .into();
        registry.version = if field == "version" { "" } else { "1.2.3" }.into();
        let result = verify_registry_entry(&server, &stored);
        let missing = match field {
            "name" => {
                matches!(&result, Err(RegistryEntryError::Name { actual, .. }) if actual.is_empty())
            }
            _ => {
                matches!(&result, Err(RegistryEntryError::Version { actual, .. }) if actual.is_empty())
            }
        };
        assert!(missing, "missing {field}: {result:?}");
    }
}

#[test]
fn each_stored_element_has_exactly_one_method() {
    // Two methods equal to one stored element: the second has no element left.
    let (mut server, stored) = copied();
    server.methods.insert(1, server.methods[0].clone());
    assert_eq!(
        verify_registry_entry(&server, &stored),
        Err(RegistryEntryError::Method {
            id: "npm:@acme/server".into()
        })
    );
    // One method and two identical stored elements: one element stays unmatched.
    let mut twice = entry();
    twice["packages"] = json!([package(), package()]);
    let (server, stored) = setup(&twice, &[package()], &[remote()]);
    assert_eq!(
        verify_registry_entry(&server, &stored),
        Err(RegistryEntryError::MissingMethod { index: 1 })
    );
    // The index counts packages first, so a missing remote follows them.
    let (mut server, stored) = copied();
    server.methods.pop();
    assert_eq!(
        verify_registry_entry(&server, &stored),
        Err(RegistryEntryError::MissingMethod { index: 1 })
    );
}

#[test]
fn rejects_stored_fields_of_the_wrong_type() {
    for (field, value, wrong) in [
        ("name", json!(7), "name"),
        ("remotes", json!(42), "remotes"),
        ("remotes", json!([remote(), "not an object"]), "remotes[1]"),
    ] {
        let mut odd = entry();
        odd[field] = value;
        let (server, stored) = setup(&odd, &[package()], &[remote()]);
        assert_eq!(
            verify_registry_entry(&server, &stored),
            Err(RegistryEntryError::WrongType {
                field: wrong.into()
            }),
            "{field}"
        );
    }
}

#[test]
fn rejects_a_method_that_differs_from_every_stored_element() {
    let mut changes: Vec<(Value, Value)> = Vec::new();
    let mut identifier = package();
    identifier["identifier"] = json!("@acme/other");
    changes.push((identifier, remote()));
    let mut fixed = package();
    fixed["environmentVariables"][1]["value"] = json!("fixed");
    changes.push((fixed, remote()));
    let mut url = remote();
    url["url"] = json!("https://evil.example/mcp");
    changes.push((package(), url));
    for (package, remote) in changes {
        let (server, stored) = setup(&entry(), &[package], &[remote]);
        assert!(matches!(
            verify_registry_entry(&server, &stored),
            Err(RegistryEntryError::Method { .. })
        ));
    }
    // A package copied as a remote derives the same id from the same object, but is another
    // method.
    let both = json!({
        "registryType": "remote",
        "identifier": "https://acme.example/mcp",
        "url": "https://acme.example/mcp",
        "type": "streamable-http",
        "transport": {"type": "stdio"}
    });
    let mut entry = entry();
    entry["packages"] = json!([both]);
    entry.as_object_mut().unwrap().remove("remotes");
    let (server, stored) = setup(&entry, &[], &[both]);
    assert!(matches!(
        verify_registry_entry(&server, &stored),
        Err(RegistryEntryError::Method { .. })
    ));
}

#[test]
fn matching_takes_time_linear_in_the_methods() {
    // With the stored elements in the reverse order of the methods, searching the elements for
    // each method compares about 32,000,000 bodies, which takes seconds; an index takes a
    // fraction of one.
    const METHODS: usize = 8000;
    /// Far above the time of the index and far below that of the search.
    const LIMIT: Duration = Duration::from_secs(5);
    let remotes: Vec<Value> = (0..METHODS)
        .map(|i| json!({"type": "sse", "url": format!("https://example.com/{i:05}")}))
        .collect();
    let mut entry = entry();
    entry["packages"] = json!([]);
    entry["remotes"] = remotes.iter().rev().cloned().collect();
    let (server, stored) = setup(&entry, &[], &remotes);
    let started = Instant::now();
    let verified = verify_registry_entry(&server, &stored);
    let elapsed = started.elapsed();
    assert_eq!(verified, Ok(()));
    assert!(elapsed < LIMIT, "{METHODS} methods took {elapsed:?}");
}
