use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::mcp::method::{Method, MethodBody};
use crate::mcp::support::{Unsupported, support};

/// `base` with the top-level fields of `changes` set.
fn with(mut base: Value, changes: Value) -> Value {
    let Value::Object(changes) = changes else {
        panic!("test changes are not an object: {changes}");
    };
    for (key, value) in changes {
        base[key] = value;
    }
    base
}

fn npm(changes: Value) -> Value {
    let base = json!({
        "registryType": "npm",
        "identifier": "pkg",
        "version": "1.0.0",
        "transport": {"type": "stdio"}
    });
    with(base, changes)
}

fn remote(changes: Value) -> Value {
    with(
        json!({"type": "streamable-http", "url": "https://h/mcp"}),
        changes,
    )
}

fn env_vars(env_vars: &Value) -> Value {
    npm(json!({ "environmentVariables": env_vars }))
}

fn method(body: Value) -> Method {
    let Value::Object(body) = body else {
        panic!("test body is not an object: {body}");
    };
    let body = if body.contains_key("registryType") {
        MethodBody::Package(body)
    } else {
        MethodBody::Remote(body)
    };
    Method {
        id: "test:id".into(),
        body,
    }
}

/// The inputs of the method `body` and its input problems, as [`support`] reports them.
fn read(body: &Value) -> (BTreeMap<String, InputDecl>, Vec<InputProblem>) {
    let support = support(&method(body.clone()));
    let problems = support
        .unsupported()
        .iter()
        .filter_map(|reason| match reason {
            Unsupported::Input(problem) => Some(problem.clone()),
            _ => None,
        })
        .collect();
    (support.inputs().clone(), problems)
}

fn decls(body: &Value) -> BTreeMap<String, InputDecl> {
    let (decls, problems) = read(body);
    assert_eq!(problems, [], "{body}");
    decls
}

fn problems(body: &Value) -> Vec<InputProblem> {
    let (decls, problems) = read(body);
    assert!(!problems.is_empty(), "{body}: no problem, inputs {decls:?}");
    problems
}

#[test]
fn secret_inputs_stay_out_of_arguments_and_urls_and_have_no_stored_value() {
    use InputProblem::*;
    let arguments = |arguments: Value| npm(json!({ "packageArguments": arguments }));
    for (body, want) in [
        (
            arguments(json!([{"type": "named", "name": "--token", "isSecret": true}])),
            vec![SecretInArgument {
                name: "--token".into(),
            }],
        ),
        (
            arguments(json!([{
                "type": "named",
                "name": "--auth",
                "value": "{token}",
                "variables": {"token": {"isSecret": true}}
            }])),
            vec![SecretInArgument {
                name: "token".into(),
            }],
        ),
        (
            arguments(json!([{"type": "positional", "value": "hunter2", "isSecret": true}])),
            vec![
                SecretInArgument {
                    name: "packageArguments[0]".into(),
                },
                SecretFixed {
                    name: "packageArguments[0]".into(),
                },
            ],
        ),
        (
            remote(json!({"url": "https://h/{key}", "variables": {"key": {"isSecret": true}}})),
            vec![SecretInUrl { name: "key".into() }],
        ),
        (
            remote(
                json!({"url": "https://h/mcp", "variables": {"key": {"isSecret": true, "default": "x"}}}),
            ),
            vec![
                SecretInUrl { name: "key".into() },
                SecretWithDefault { name: "key".into() },
            ],
        ),
        (
            // The secret variable makes the header secret, and with it the header's default.
            remote(json!({"headers": [{
                "name": "Authorization",
                "value": "Bearer {token}",
                "default": "Bearer x",
                "variables": {"token": {"isSecret": true}}
            }]})),
            vec![SecretWithDefault {
                name: "Authorization".into(),
            }],
        ),
        (
            env_vars(&json!([{"name": "TOKEN", "isSecret": true, "default": "x"}])),
            vec![SecretWithDefault {
                name: "TOKEN".into(),
            }],
        ),
        (
            env_vars(&json!([{"name": "TOKEN", "isSecret": true, "value": "x"}])),
            vec![SecretFixed {
                name: "TOKEN".into(),
            }],
        ),
        (
            // A value without placeholders is fixed, whatever `variables` declares.
            env_vars(&json!([{
                "name": "TOKEN",
                "isSecret": true,
                "value": "stored-secret",
                "variables": {"unused": {}}
            }])),
            vec![SecretFixed {
                name: "TOKEN".into(),
            }],
        ),
    ] {
        assert_eq!(problems(&body), want, "{body}");
    }
}

#[test]
fn secrecy_spreads_through_env_vars_and_headers() {
    for (body, name) in [
        (
            env_vars(&json!([{
                "name": "AUTH",
                "isSecret": true,
                "value": "Bearer {token}",
                "variables": {"token": {}}
            }])),
            "token",
        ),
        (
            remote(json!({"headers": [{
                "name": "X-Key",
                "value": "{prefix}{key}",
                "variables": {"prefix": {}, "key": {"isSecret": true}}
            }]})),
            "prefix",
        ),
        (
            // `B` comes first, so it turns secret only after `A` has made `shared` secret.
            remote(json!({"headers": [
                {"name": "B", "value": "{shared}{other}", "variables": {"shared": {}, "other": {}}},
                {"name": "A", "isSecret": true, "value": "{shared}", "variables": {"shared": {}}}
            ]})),
            "other",
        ),
    ] {
        assert!(decls(&body)[name].is_secret, "{body}");
    }
}

#[test]
fn secrecy_spreads_along_a_reverse_chain_and_is_enforced_where_it_arrives() {
    // `E{i}` holds `v{i}` and `v{i+1}`, and only the last link is secret, so secrecy reaches
    // `v0` against the order of the elements, one link at a time. Spreading by repeated scans
    // takes time quadratic in the links, about 30 seconds for 5,000 in a debug build; a queue
    // takes a fraction of a second.
    const LINKS: usize = 5000;
    /// Far above the queue's time and far below the repeated scans'.
    const LIMIT: Duration = Duration::from_secs(5);
    let env_vars: Vec<Value> = (0..LINKS)
        .map(|i| {
            let (this, next) = (format!("v{i}"), format!("v{}", i + 1));
            let mut env_var = json!({
                "name": format!("E{i}"),
                "value": format!("{{{this}}}{{{next}}}"),
                "variables": {}
            });
            env_var["variables"][this] = json!({});
            env_var["variables"][next] = json!({});
            if i == LINKS - 1 {
                env_var["isSecret"] = json!(true);
            }
            env_var
        })
        .collect();
    let body = npm(json!({
        "packageArguments": [{"type": "named", "name": "--x", "value": "{v0}", "variables": {"v0": {}}}],
        "environmentVariables": env_vars
    }));
    let started = Instant::now();
    assert_eq!(
        problems(&body),
        [InputProblem::SecretInArgument { name: "v0".into() }]
    );
    let elapsed = started.elapsed();
    assert!(elapsed < LIMIT, "{LINKS} links took {elapsed:?}");
}

#[test]
fn a_name_used_twice_is_one_input_when_its_occurrences_agree() {
    let twice = |first: Value, second: Value| {
        env_vars(&json!([
            {"name": "A", "value": "{t}", "variables": {"t": first}},
            {"name": "B", "value": "{t}", "variables": {"t": second}}
        ]))
    };
    assert_eq!(
        decls(&twice(
            json!({"description": "first"}),
            json!({"description": "second"})
        )),
        BTreeMap::from([(
            "t".into(),
            InputDecl {
                description: Some("first".into()),
                ..InputDecl::default()
            }
        )])
    );
    // Each second occurrence differs from an empty first one in one agreement field.
    for second in [
        json!({"isRequired": true}),
        json!({"isSecret": true}),
        json!({"format": "number"}),
        json!({"choices": ["a"]}),
        json!({"value": "x"}),
        json!({"default": "x"}),
    ] {
        assert_eq!(
            problems(&twice(json!({}), second.clone())),
            [InputProblem::Conflict { name: "t".into() }],
            "{second}"
        );
    }
    assert_eq!(
        problems(&env_vars(&json!([
            {"name": "TOKEN"},
            {"name": "AUTH", "value": "{TOKEN}", "variables": {"TOKEN": {}}}
        ]))),
        [InputProblem::VariableNamesInput {
            name: "TOKEN".into()
        }]
    );
}

#[test]
fn placeholders_must_refer_to_inputs() {
    use InputProblem::*;
    for (body, want) in [
        (
            remote(json!({"url": "https://h/{nope}"})),
            UnknownPlaceholder {
                name: "nope".into(),
            },
        ),
        (
            // A value refers to its own variables, so a fixed value refers to none.
            env_vars(&json!([{"name": "A", "value": "{B}"}, {"name": "B"}])),
            UnknownPlaceholder { name: "B".into() },
        ),
        (
            env_vars(&json!([{"name": "A", "value": "{x", "variables": {"x": {}}}])),
            MalformedTemplate {
                text: "{x".into(),
                error: TemplateError::Unclosed { offset: 0 },
            },
        ),
        (
            // A remote's URL refers to the remote's variables only.
            remote(json!({
                "url": "https://h/{tenant}",
                "headers": [{"name": "X-Tenant", "value": "t-{tenant}", "variables": {"tenant": {}}}]
            })),
            UnknownPlaceholder {
                name: "tenant".into(),
            },
        ),
        (
            remote(json!({"url": "https://h/{X-Tenant}", "headers": [{"name": "X-Tenant"}]})),
            UnknownPlaceholder {
                name: "X-Tenant".into(),
            },
        ),
        (
            // A package transport's URL refers to arguments and environment variables by name,
            // not to their variables.
            npm(json!({
                "environmentVariables": [{"name": "AUTH", "value": "x{t}", "variables": {"t": {}}}],
                "transport": {"type": "streamable-http", "url": "http://localhost/{t}"}
            })),
            UnknownPlaceholder { name: "t".into() },
        ),
        (
            npm(json!({"transport": {
                "type": "streamable-http",
                "url": "http://localhost/{X}",
                "headers": [{"name": "X"}]
            }})),
            UnknownPlaceholder { name: "X".into() },
        ),
    ] {
        assert_eq!(problems(&body), [want], "{body}");
    }
    decls(&npm(json!({
        "packageArguments": [{"type": "named", "name": "--port", "value": "{p}", "variables": {"p": {}}}],
        "environmentVariables": [{"name": "AUTH", "value": "x{t}", "variables": {"t": {}}}],
        "transport": {"type": "streamable-http", "url": "http://localhost:{--port}/{AUTH}"}
    })));
}

#[test]
fn every_place_a_method_uses_inputs_is_checked() {
    use InputProblem::*;
    for (body, want) in [
        (
            npm(
                json!({"runtimeArguments": [{"type": "named", "name": "--token", "isSecret": true}]}),
            ),
            SecretInArgument {
                name: "--token".into(),
            },
        ),
        (
            npm(json!({
                "environmentVariables": [{"name": "TOKEN", "isSecret": true}],
                "transport": {"type": "streamable-http", "url": "http://localhost/{TOKEN}"}
            })),
            SecretInUrl {
                name: "TOKEN".into(),
            },
        ),
        (
            npm(json!({"transport": {
                "type": "streamable-http",
                "url": "http://localhost/mcp",
                "headers": [{"name": "X", "value": "{nope}"}]
            }})),
            UnknownPlaceholder {
                name: "nope".into(),
            },
        ),
    ] {
        assert_eq!(problems(&body), [want], "{body}");
    }
}

#[test]
fn a_conflict_does_not_hide_another_problem() {
    use InputProblem::*;
    for (body, want) in [
        (
            env_vars(&json!([
                {"name": "A", "value": "{t}", "variables": {"t": {}}},
                {"name": "B", "value": "{t}", "variables": {"t": {"isRequired": true}}},
                {"name": "S", "isSecret": true, "default": "x"}
            ])),
            [
                Conflict { name: "t".into() },
                SecretWithDefault { name: "S".into() },
            ],
        ),
        (
            // The second occurrence makes the input secret, so the first one's default breaks
            // a secret rule.
            env_vars(&json!([
                {"name": "TOKEN", "default": "x"},
                {"name": "TOKEN", "isSecret": true}
            ])),
            [
                Conflict {
                    name: "TOKEN".into(),
                },
                SecretWithDefault {
                    name: "TOKEN".into(),
                },
            ],
        ),
    ] {
        assert_eq!(problems(&body), want, "{body}");
    }
}
