//! The invalid MCP servers: their methods, method ids, authored methods, and registry entries.

use pandra_package::{
    BodyProblem, Digest, InputProblem, ManifestError, McpError, PackageError, RegistryEntryError,
    Unsupported,
};
use serde_json::{Value, json};

use super::archive::archive_of;
use super::{Case, Invalid, Pair, at, changed, jcs, manifest, package_error, shape, with_fields};
use crate::conformance::{Input, Rejection};

/// The pointer of the first method of the server `clock`.
const CLOCK: &str = "/mcpServers/clock/methods/0";

/// The `npm` method of `identifier` 2.1.0, with `fields` added to its body.
pub(super) fn npm_method(identifier: &str, fields: &Value) -> Value {
    let body = with_fields(
        json!({
            "identifier": identifier,
            "registryType": "npm",
            "transport": {"type": "stdio"},
            "version": "2.1.0"
        }),
        fields,
    );
    json!({"id": format!("npm:{identifier}"), "package": body})
}

/// The minimal manifest with the server `clock` whose default is the first of `methods`, copied
/// from a registry entry when `registry` is given.
pub(super) fn clock_manifest(methods: &[Value], registry: Option<&Value>) -> Value {
    let mut server = json!({"default": methods[0]["id"], "methods": methods});
    if let Some(registry) = registry {
        server["registry"] = registry.clone();
    }
    manifest(&json!({"mcpServers": {"clock": server}}))
}

/// The canonical stored entry of `io.github.acme/clock` 2.1.0 with the package bodies `packages`.
pub(super) fn clock_entry(packages: &[&Value]) -> Vec<u8> {
    jcs(&json!({
        "description": "Tells the time in any time zone",
        "name": "io.github.acme/clock",
        "packages": packages,
        "version": "2.1.0"
    }))
}

/// The archive of the minimal package with the server `clock`, whose one method `method` is copied
/// from the stored entry `entry`.
fn clock_package(method: &Value, entry: &[u8]) -> Input {
    stored_package(std::slice::from_ref(method), entry, entry)
}

/// The archive of the minimal package with the server `clock` of `methods`, whose `registry`
/// names the entry `registered` and which stores the entry `stored`.
fn stored_package(methods: &[Value], registered: &[u8], stored: &[u8]) -> Input {
    let agent = jcs(&clock_manifest(methods, Some(&registry_of(registered))));
    archive_of(&[("agent.json", &agent), ("mcp/clock/server.json", stored)])
}

/// The stored entry of `clock_entry` with one package, `npm_method("@acme/clock")`, after
/// `change`.
fn changed_entry(change: fn(&mut Value)) -> Vec<u8> {
    let method = npm_method("@acme/clock", &json!({}));
    let mut entry: Value =
        serde_json::from_slice(&clock_entry(&[&method["package"]])).expect("JSON");
    change(&mut entry);
    jcs(&entry)
}

/// The minimal package with the server `clock` copied from its stored entry, and the same with
/// the stored entry after `change`, which `registry` names, so that its digest still matches.
fn changed_stored_entry(change: fn(&mut Value)) -> Pair {
    let method = npm_method("@acme/clock", &json!({}));
    let entry = clock_entry(&[&method["package"]]);
    let changed = changed_entry(change);
    Pair {
        accepted: clock_package(&method, &entry),
        rejected: clock_package(&method, &changed),
    }
}

/// Reports whether `r` rejects an archive whose stored entry of the server `clock` breaks `rule`.
fn clock_entry_error(r: &Rejection, rule: &RegistryEntryError) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::RegistryEntry { name, source } if name == "clock" && source == rule),
    )
}

/// The `registry` of a server copied from the stored entry `entry`.
pub(super) fn registry_of(entry: &[u8]) -> Value {
    json!({
        "digest": Digest::sha256(entry).to_string(),
        "name": "io.github.acme/clock",
        "url": "https://registry.modelcontextprotocol.io",
        "version": "2.1.0"
    })
}

/// The minimal manifest with the server `clock` of one method, without `registry`, and the same
/// after `change`.
fn authored(method: &Value, change: fn(&mut Value)) -> Pair {
    changed(clock_manifest(std::slice::from_ref(method), None), change)
}

/// Reports whether `r` is `error` about the server `clock`.
fn clock_error(r: &Rejection, error: &McpError) -> bool {
    matches!(r, Rejection::Manifest(ManifestError::Mcp { server, source })
        if server.as_str() == "clock" && source == error)
}

/// Reports whether `r` is `problem` in the method `id` of the server `clock`, which has no
/// `registry`.
fn invalid_method(r: &Rejection, id: &str, problem: BodyProblem) -> bool {
    clock_error(
        r,
        &McpError::Invalid {
            id: id.into(),
            problem,
        },
    )
}

pub(super) fn method_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "unknown-method-field",
            rule: "3 closed method object",
            schema_detects: true,
            generate: || {
                authored(&npm_method("@acme/clock", &json!({})), |m| {
                    at(m, CLOCK)["description"] = json!("Runs the clock locally");
                })
            },
            expect: |r| shape(r, "mcpServers.clock.methods[0].description"),
        },
        Invalid {
            name: "malformed-method-field",
            rule: "4.1 authored methods follow the schema",
            schema_detects: false,
            generate: || {
                let arguments =
                    json!({"packageArguments": [{"type": "positional", "value": "--verbose"}]});
                authored(&npm_method("@acme/clock", &arguments), |m| {
                    at(m, CLOCK)["package"]["packageArguments"] = json!("--verbose");
                })
            },
            expect: |r| {
                let reason = Unsupported::Malformed("packageArguments".into());
                invalid_method(r, "npm:@acme/clock", BodyProblem::Unsupported(reason))
            },
        },
    ]
}

/// The id of a package that is not the server's.
const OTHER_ID: &str = "npm:@acme/timer";

pub(super) fn method_id_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "method-without-identifier",
            rule: "4.1 copied methods have the fields of their id",
            schema_detects: false,
            generate: || {
                // A copy that breaks the schema elsewhere is only unsupported; one without the
                // field its id is derived from has no id.
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                changed(clock_manifest(&[method], Some(&registry_of(&entry))), |m| {
                    let package = at(m, CLOCK)["package"].as_object_mut().expect("an object");
                    package.remove("identifier");
                })
            },
            expect: |r| {
                let field = "identifier";
                clock_error(r, &McpError::IdUnderivable { field })
            },
        },
        Invalid {
            name: "method-id-mismatch",
            rule: "4.1 ids derived from the method",
            schema_detects: false,
            generate: || {
                authored(&npm_method("@acme/clock", &json!({})), |m| {
                    // The default follows the id, so that only the id breaks a rule.
                    at(m, CLOCK)["id"] = json!(OTHER_ID);
                    m["mcpServers"]["clock"]["default"] = json!(OTHER_ID);
                })
            },
            expect: |r| {
                let (id, expected) = (OTHER_ID.into(), "npm:@acme/clock".into());
                clock_error(r, &McpError::IdMismatch { id, expected })
            },
        },
        Invalid {
            name: "duplicate-method-id",
            rule: "4.1 unique ids",
            schema_detects: false,
            generate: || {
                let methods = [
                    npm_method("@acme/clock", &json!({})),
                    npm_method("@acme/clock-cli", &json!({})),
                ];
                changed(clock_manifest(&methods, None), |m| {
                    // The second method becomes the first one's package.
                    *at(m, "/mcpServers/clock/methods/1") = npm_method("@acme/clock", &json!({}));
                })
            },
            expect: |r| {
                let id = "npm:@acme/clock".into();
                clock_error(r, &McpError::DuplicateId { id })
            },
        },
        Invalid {
            name: "authored-transport-without-type",
            rule: "4.1 authored methods state the transport",
            schema_detects: false,
            generate: || {
                authored(&npm_method("@acme/clock", &json!({})), |m| {
                    // Without a transport type the id ends in a bare `#`; the id and the default
                    // follow it, so that only the missing type breaks a rule.
                    at(m, CLOCK)["package"]["transport"] = json!({});
                    at(m, CLOCK)["id"] = json!("npm:@acme/clock#");
                    m["mcpServers"]["clock"]["default"] = json!("npm:@acme/clock#");
                })
            },
            expect: |r| {
                let reason = Unsupported::Malformed("transport.type".into());
                invalid_method(r, "npm:@acme/clock#", BodyProblem::Unsupported(reason))
            },
        },
        Invalid {
            name: "unknown-default",
            rule: "4 default names a method",
            schema_detects: false,
            generate: || {
                authored(&npm_method("@acme/clock", &json!({})), |m| {
                    m["mcpServers"]["clock"]["default"] = json!(OTHER_ID);
                })
            },
            expect: |r| {
                let default = OTHER_ID.into();
                clock_error(r, &McpError::UnknownDefault { default })
            },
        },
    ]
}

pub(super) fn authored_method_cases() -> Vec<Invalid> {
    vec![
        Invalid {
            name: "authored-secret-with-default",
            rule: "4.3 secret without default",
            schema_detects: false,
            generate: || {
                let env =
                    json!({"environmentVariables": [{"isSecret": true, "name": "API_TOKEN"}]});
                authored(&npm_method("@acme/clock", &env), |m| {
                    at(m, CLOCK)["package"]["environmentVariables"][0]["default"] = json!("x");
                })
            },
            expect: |r| {
                let name = "API_TOKEN".into();
                let reason = Unsupported::Input(InputProblem::SecretWithDefault { name });
                invalid_method(r, "npm:@acme/clock", BodyProblem::Unsupported(reason))
            },
        },
        Invalid {
            name: "authored-unknown-placeholder",
            rule: "4.3 known placeholders",
            schema_detects: false,
            generate: || {
                let tz = json!({
                    "name": "TZ",
                    "value": "{zone}",
                    "variables": {"zone": {"default": "UTC"}}
                });
                authored(
                    &npm_method("@acme/clock", &json!({"environmentVariables": [tz]})),
                    |m| {
                        let tz = at(m, CLOCK)["package"]["environmentVariables"][0].as_object_mut();
                        tz.expect("an object").remove("variables");
                    },
                )
            },
            expect: |r| {
                let name = "zone".into();
                let reason = Unsupported::Input(InputProblem::UnknownPlaceholder { name });
                invalid_method(r, "npm:@acme/clock", BodyProblem::Unsupported(reason))
            },
        },
        Invalid {
            name: "authored-method-default",
            rule: "3 authored method bodies omit defaults",
            schema_detects: false,
            generate: || {
                let env = json!({"environmentVariables": [{"name": "TZ", "value": "UTC"}]});
                authored(&npm_method("@acme/clock", &env), |m| {
                    at(m, CLOCK)["package"]["environmentVariables"][0]["isRequired"] = json!(false);
                })
            },
            expect: |r| {
                let field = "environmentVariables[0].isRequired".into();
                invalid_method(r, "npm:@acme/clock", BodyProblem::DefaultValue(field))
            },
        },
        Invalid {
            name: "authored-method-unknown-field",
            rule: "3 authored method bodies define every field",
            schema_detects: false,
            generate: || {
                let url = "https://clock.acme.example/sse";
                // A transport other than `streamable-http` follows `#` in a remote's id.
                let method = json!({
                    "id": format!("remote:{url}#sse"),
                    "remote": {"type": "sse", "url": url}
                });
                authored(&method, |m| {
                    at(m, CLOCK)["remote"]["x-region"] = json!("eu");
                })
            },
            expect: |r| {
                let id = "remote:https://clock.acme.example/sse#sse";
                let reason = Unsupported::UnknownField("x-region".into());
                invalid_method(r, id, BodyProblem::Unsupported(reason))
            },
        },
        Invalid {
            name: "authored-unsupported-method",
            rule: "4.1 authored methods are supported",
            schema_detects: false,
            generate: || {
                let env = json!({"environmentVariables": [
                    {"name": "CLOCK_REGISTRY", "value": "https://registry.acme.example"}
                ]});
                authored(&npm_method("@acme/clock", &env), |m| {
                    // A variable that `npx` reads as the registry to install from.
                    at(m, CLOCK)["package"]["environmentVariables"][0]["name"] =
                        json!("npm_config_registry");
                })
            },
            expect: |r| {
                let reason = Unsupported::RunnerEnvVar("npm_config_registry".into());
                invalid_method(r, "npm:@acme/clock", BodyProblem::Unsupported(reason))
            },
        },
    ]
}

pub(super) fn registry_cases() -> Vec<Case> {
    vec![
        Case {
            name: "registry-entry-digest-mismatch",
            rule: "4.2 stored entry has the registry digest",
            generate: || {
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                // Another entry of the same name and version, which the registry could serve.
                let other = changed_entry(|e| e["description"] = json!("Tells the time"));
                let methods = std::slice::from_ref(&method);
                Pair {
                    accepted: clock_package(&method, &entry),
                    rejected: stored_package(methods, &entry, &other),
                }
            },
            expect: |r| {
                package_error(r, |e| {
                    matches!(e, PackageError::RegistryEntry { name, source: RegistryEntryError::Digest { .. } }
                        if name == "clock")
                })
            },
        },
        Case {
            name: "registry-entry-name-mismatch",
            rule: "4.2 stored name equals the registry name",
            generate: || changed_stored_entry(|e| e["name"] = json!("io.github.acme/timer")),
            expect: |r| {
                let expected = "io.github.acme/clock".into();
                let actual = "io.github.acme/timer".into();
                clock_entry_error(r, &RegistryEntryError::Name { expected, actual })
            },
        },
        Case {
            name: "registry-entry-version-mismatch",
            rule: "4.2 stored version equals the registry version",
            generate: || changed_stored_entry(|e| e["version"] = json!("2.1.1")),
            expect: |r| {
                let (expected, actual) = ("2.1.0".into(), "2.1.1".into());
                clock_entry_error(r, &RegistryEntryError::Version { expected, actual })
            },
        },
        Case {
            name: "registry-entry-unmatched-element",
            rule: "4.2 one method for each stored element",
            generate: || {
                let methods = [
                    npm_method("@acme/clock", &json!({})),
                    npm_method("@acme/clock-cli", &json!({})),
                ];
                let packages: Vec<&Value> = methods.iter().map(|m| &m["package"]).collect();
                let entry = clock_entry(&packages);
                // The manifest drops the copy of the second stored package.
                Pair {
                    accepted: stored_package(&methods, &entry, &entry),
                    rejected: stored_package(&methods[..1], &entry, &entry),
                }
            },
            expect: |r| clock_entry_error(r, &RegistryEntryError::MissingMethod { index: 1 }),
        },
        Case {
            name: "registry-entry-wrong-type",
            rule: "4.2 stored packages and remotes are arrays of objects",
            generate: || {
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                let mut wrong: Value = serde_json::from_slice(&entry).expect("JSON");
                wrong["remotes"] = json!(42);
                Pair {
                    accepted: clock_package(&method, &entry),
                    rejected: clock_package(&method, &jcs(&wrong)),
                }
            },
            expect: |r| {
                let field = "remotes".into();
                clock_entry_error(r, &RegistryEntryError::WrongType { field })
            },
        },
        Case {
            name: "registry-method-changed",
            rule: "4.2 methods equal the stored entry",
            generate: || {
                let method = npm_method("@acme/clock", &json!({}));
                let entry = clock_entry(&[&method["package"]]);
                // Another release than the registry entry names.
                let mut changed = method.clone();
                changed["package"]["version"] = json!("2.1.1");
                Pair {
                    accepted: clock_package(&method, &entry),
                    rejected: clock_package(&changed, &entry),
                }
            },
            expect: |r| {
                let id = "npm:@acme/clock".into();
                clock_entry_error(r, &RegistryEntryError::Method { id })
            },
        },
    ]
}
