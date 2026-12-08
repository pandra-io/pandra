//! The method body checks of [`support`] against the vendored `server.json` schema of 2025-12-11
//! (specification section 4.1).
//!
//! [`support`] checks the constraints of the schema's `Package` and `RemoteTransport` definitions by
//! hand, so the schema is read only here. A body that breaks them is unsupported
//! ([`Unsupported::Malformed`]), which makes a server without `registry` invalid, so a check
//! stricter than the schema would reject valid packages and a laxer one would run a broken body.
//! This test owns the contract that the two agree, apart from the exceptions the specification
//! makes to the schema and the constraints another rule of section 4.1 already covers.

use serde_json::{Map, Value, json};

use super::method::{Method, MethodBody};
use super::support::{Unsupported, support};

/// The `server.json` schema the MCP Registry published on 2025-12-11.
const SERVER_SCHEMA: &str = include_str!("../../vendor/server.schema.2025-12-11.json");

/// How the hand-written checks and the published schema judge a body.
#[derive(Debug, Clone, Copy)]
enum Judgement {
    /// Both accept it.
    Valid,
    /// Both reject it.
    Invalid,
    /// Only the schema rejects it, and the body stays readable (section 4.2): a transport `type`
    /// outside the enumeration, a `fileSha256` that breaks its pattern, and a `version` the schema
    /// forbids already make the method unsupported for a reason of section 4.1, and the `url`
    /// pattern applies to the expanded URL rather than to the template (section 4.3).
    Exception,
}

/// A validator for the schema's `definition`, which every body of that kind must match.
fn validator(definition: &str) -> jsonschema::Validator {
    let schema: Value = serde_json::from_str(SERVER_SCHEMA).expect("the vendored schema is JSON");
    let root = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": format!("#/definitions/{definition}"),
        "definitions": schema["definitions"],
    });
    jsonschema::draft7::options()
        .offline()
        // `format` is an annotation, as JSON Schema makes it by default.
        .should_validate_formats(false)
        .build(&root)
        .expect("the vendored schema compiles")
}

/// `base` with the top-level fields of `changes` set, or removed where `changes` has `null`.
fn with(base: Value, changes: Value) -> Map<String, Value> {
    let (Value::Object(mut body), Value::Object(changes)) = (base, changes) else {
        panic!("test bodies are objects");
    };
    for (key, value) in changes {
        if value.is_null() {
            body.remove(&key);
        } else {
            body.insert(key, value);
        }
    }
    body
}

fn package(changes: Value) -> MethodBody {
    let base = json!({
        "registryType": "npm",
        "identifier": "x",
        "version": "1.0.0",
        "transport": {"type": "stdio"}
    });
    MethodBody::Package(with(base, changes))
}

fn argument(argument: &Value) -> MethodBody {
    package(json!({ "packageArguments": [argument] }))
}

fn env_var(variable: &Value) -> MethodBody {
    package(json!({ "environmentVariables": [variable] }))
}

fn transport(transport: &Value) -> MethodBody {
    package(json!({ "transport": transport }))
}

fn remote(changes: Value) -> MethodBody {
    let base = json!({"type": "streamable-http", "url": "https://h.example/mcp"});
    MethodBody::Remote(with(base, changes))
}

/// One row per constraint of the `Package` definition and the definitions it refers to.
fn package_rows() -> Vec<(MethodBody, Judgement)> {
    use Judgement::*;
    let hex = |digit: &str, count: usize| json!({ "fileSha256": digit.repeat(count) });
    vec![
        (package(json!({})), Valid),
        // The definitions are open: a field they do not define is the specification's concern.
        (package(json!({"foo": 1})), Valid),
        // Required fields.
        (package(json!({"registryType": null})), Invalid),
        (package(json!({"identifier": null})), Invalid),
        (package(json!({"transport": null})), Invalid),
        // Types.
        (package(json!({"registryType": 1})), Invalid),
        (package(json!({"identifier": 1})), Invalid),
        (package(json!({"version": 1})), Invalid),
        (package(json!({"runtimeHint": 1})), Invalid),
        (package(json!({"registryBaseUrl": 1})), Invalid),
        (package(json!({"fileSha256": 1})), Invalid),
        (package(json!({"packageArguments": {}})), Invalid),
        (package(json!({"runtimeArguments": {}})), Invalid),
        (package(json!({"environmentVariables": {}})), Invalid),
        (package(json!({"transport": "stdio"})), Invalid),
        // `version`: `minLength: 1` and `not: {const: "latest"}`.
        (package(json!({"version": ""})), Exception),
        (package(json!({"version": "latest"})), Exception),
        // `fileSha256`: `^[a-f0-9]{64}$`.
        (package(hex("a", 64)), Valid),
        (package(hex("a", 63)), Exception),
        // `Argument`: a `PositionalArgument` or a `NamedArgument`, told apart by `type`.
        (argument(&json!(42)), Invalid),
        // `runtimeArguments` holds the same `Argument` definition.
        (package(json!({"runtimeArguments": [42]})), Invalid),
        (argument(&json!({"name": "--x"})), Invalid),
        (argument(&json!({"type": 1, "name": "--x"})), Invalid),
        (argument(&json!({"type": "flag", "name": "--x"})), Invalid),
        (argument(&json!({"type": "named"})), Invalid),
        (argument(&json!({"type": "named", "name": 1})), Invalid),
        (
            argument(&json!({"type": "named", "name": "--x", "isRepeated": "no"})),
            Invalid,
        ),
        (argument(&json!({"type": "positional"})), Invalid),
        (
            argument(&json!({"type": "positional", "valueHint": "v"})),
            Valid,
        ),
        (
            argument(&json!({"type": "positional", "value": "v"})),
            Valid,
        ),
        (
            argument(&json!({"type": "positional", "valueHint": 1})),
            Invalid,
        ),
        // `KeyValueInput`, and the `Input` and `variables` fields every input shares.
        (env_var(&json!(42)), Invalid),
        (env_var(&json!({})), Invalid),
        (env_var(&json!({"name": 1})), Invalid),
        (env_var(&json!({"name": "X", "description": 1})), Invalid),
        (env_var(&json!({"name": "X", "isRequired": "yes"})), Invalid),
        (env_var(&json!({"name": "X", "isSecret": "yes"})), Invalid),
        (env_var(&json!({"name": "X", "default": 1})), Invalid),
        (env_var(&json!({"name": "X", "placeholder": 1})), Invalid),
        (env_var(&json!({"name": "X", "value": 1})), Invalid),
        (env_var(&json!({"name": "X", "format": 1})), Invalid),
        (env_var(&json!({"name": "X", "format": "date"})), Invalid),
        (env_var(&json!({"name": "X", "format": "filepath"})), Valid),
        (env_var(&json!({"name": "X", "choices": "a"})), Invalid),
        (env_var(&json!({"name": "X", "choices": [1]})), Invalid),
        (env_var(&json!({"name": "X", "variables": []})), Invalid),
        (
            env_var(&json!({"name": "X", "variables": {"v": 1}})),
            Invalid,
        ),
        (
            env_var(&json!({"name": "X", "variables": {"v": {"isSecret": "yes"}}})),
            Invalid,
        ),
        // `LocalTransport`: a `StdioTransport`, `StreamableHttpTransport`, or `SseTransport`.
        (transport(&json!({})), Invalid),
        (transport(&json!({"type": 1})), Invalid),
        (transport(&json!({"type": "websocket"})), Exception),
        // The exception covers only `type`: the other fields keep their types.
        (transport(&json!({"type": "websocket", "url": 1})), Invalid),
        // A field the stdio transport does not define.
        (transport(&json!({"type": "stdio", "url": 1})), Valid),
        (transport(&json!({"type": "streamable-http"})), Invalid),
        (
            transport(&json!({"type": "streamable-http", "url": 1})),
            Invalid,
        ),
        (transport(&json!({"type": "sse"})), Invalid),
        (transport(&json!({"type": "sse", "url": 1})), Invalid),
        (
            transport(&json!({"type": "sse", "url": "{base}/mcp"})),
            Exception,
        ),
        (
            transport(&json!({"type": "sse", "url": "https://h/mcp", "headers": {}})),
            Invalid,
        ),
        (
            transport(&json!({"type": "sse", "url": "https://h/mcp", "headers": [{}]})),
            Invalid,
        ),
    ]
}

/// One row per constraint of the `RemoteTransport` definition and the definitions it refers to.
fn remote_rows() -> Vec<(MethodBody, Judgement)> {
    use Judgement::*;
    vec![
        (remote(json!({})), Valid),
        (remote(json!({"type": "sse"})), Valid),
        (remote(json!({"foo": 1})), Valid),
        (remote(json!({"type": null})), Invalid),
        (remote(json!({"type": 1})), Invalid),
        (remote(json!({"type": "websocket"})), Exception),
        // Every transport the enumeration names requires `url`.
        (remote(json!({"type": "websocket", "url": null})), Invalid),
        (remote(json!({"url": null})), Invalid),
        (remote(json!({"url": 1})), Invalid),
        (remote(json!({"url": "{base}/mcp"})), Exception),
        (remote(json!({"headers": {}})), Invalid),
        (remote(json!({"headers": [{"name": 1}]})), Invalid),
        (remote(json!({"variables": []})), Invalid),
        (remote(json!({"variables": {"v": 1}})), Invalid),
        (remote(json!({"variables": {"v": {"default": 1}}})), Invalid),
    ]
}

#[test]
fn body_checks_agree_with_the_server_schema() {
    let package_schema = validator("Package");
    let remote_schema = validator("RemoteTransport");
    for (body, judgement) in package_rows().into_iter().chain(remote_rows()) {
        let (schema, value) = match &body {
            MethodBody::Package(map) => (&package_schema, Value::Object(map.clone())),
            MethodBody::Remote(map) => (&remote_schema, Value::Object(map.clone())),
            MethodBody::Bundle(_) => unreachable!("the rows hold packages and remotes"),
        };
        let method = Method {
            id: "test:id".into(),
            body,
        };
        let support = support(&method);
        let readable = !support
            .unsupported()
            .iter()
            .any(|reason| matches!(reason, Unsupported::Malformed(_)));
        let got = (readable, schema.is_valid(&value));
        let want = match judgement {
            Judgement::Valid => (true, true),
            Judgement::Invalid => (false, false),
            Judgement::Exception => (true, false),
        };
        assert_eq!(
            got, want,
            "{value}: (hand-written, schema) for {judgement:?}"
        );
    }
}
