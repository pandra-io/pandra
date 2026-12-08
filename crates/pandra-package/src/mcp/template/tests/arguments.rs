//! The arguments outputs show and the allowed-server record compares.

use std::collections::BTreeSet;

use serde_json::json;

use super::{npm, oci, strings, values};
use crate::mcp::template::expand::{check_fixed_arguments, fixed_arguments, shown_command_line};
use crate::mcp::template::{ExpandError, InputValue, MAX_EXPANDED_BYTES};

#[test]
fn fixed_arguments_fill_fixed_values_and_defaults_and_keep_the_rest() {
    let changes = json!({
        "packageArguments": [
            {"type": "named", "name": "--port", "value": "8080"},
            {"type": "positional", "valueHint": "dir"},
            {"type": "positional", "valueHint": "a", "default": "default-a"},
            {"type": "positional", "valueHint": "c", "value": "fixed-c"},
            {"type": "named", "name": "--opt"},
            {"type": "positional", "value": "--url={host}/sse", "variables": {"host": {"default": "https://a.example"}}},
            {"type": "positional", "value": "${WORKSPACE}/{sub}", "variables": {"sub": {}}}
        ],
        "environmentVariables": [{"name": "LEVEL", "default": "debug"}]
    });
    // No runner argument, no version, no environment variable, and nothing omitted.
    assert_eq!(
        fixed_arguments(&npm(changes), &BTreeSet::new()),
        Ok(strings(&[
            "--port=8080",
            "{dir}",
            "default-a",
            "fixed-c",
            "--opt={--opt}",
            "--url=https://a.example/sse",
            "${WORKSPACE}/{sub}"
        ]))
    );
}

#[test]
fn a_shown_command_line_fills_what_has_a_value_and_leaves_out_the_rest() {
    let changes = json!({
        "packageArguments": [
            {"type": "positional", "valueHint": "fixed", "value": "fixed-{{a}}"},
            {"type": "positional", "valueHint": "given"},
            {"type": "positional", "valueHint": "braces"},
            {"type": "positional", "valueHint": "defaulted", "default": "default-{b}"},
            {"type": "named", "name": "--optional"},
            {"type": "positional", "value": "--format={format}", "variables": {"format": {}}},
            {"type": "positional", "valueHint": "required", "isRequired": true},
            {"type": "positional", "valueHint": "opaque"},
            {"type": "positional", "value": "${WORKSPACE}/{{data}}"}
        ]
    });
    let given = values(&[
        ("given", InputValue::Text("value-c".to_owned())),
        ("braces", InputValue::Text("x{y}".to_owned())),
        ("opaque", InputValue::Opaque),
    ]);
    // Braces as the server receives them, and `{name}` only where no value can be shown.
    assert_eq!(
        shown_command_line(&npm(changes), &given),
        Ok(strings(&[
            "npx",
            "-y",
            "pkg@1.0.0",
            "fixed-{a}",
            "value-c",
            "x{y}",
            "default-{b}",
            "{required}",
            "{opaque}",
            "${WORKSPACE}/{data}"
        ]))
    );
}

#[test]
fn a_shown_oci_command_line_passes_the_variables_the_server_receives() {
    let execution = oci(json!({
        "packageArguments": [{"type": "positional", "value": "stdio"}],
        "environmentVariables": [
            {"name": "TEAM", "value": "{team}", "variables": {"team": {}}},
            {"name": "LEVEL", "value": "{level}", "variables": {"level": {}}},
            {"name": "MODE", "value": "fast"}
        ]
    }));
    let given = values(&[("team", InputValue::Text("core".to_owned()))]);
    assert_eq!(
        shown_command_line(&execution, &given),
        Ok(strings(&[
            "docker",
            "run",
            "-i",
            "--rm",
            "-e",
            "TEAM",
            "-e",
            "MODE",
            "ghcr.io/x/y:1.4.0",
            "stdio"
        ]))
    );
}

#[test]
fn fixed_arguments_share_the_expansion_bound() {
    // `{a}` repeated `count` times, where `a` defaults to 1 KiB whose head differs from its
    // tail.
    let kib = format!("h{}", "t".repeat(1023));
    let arguments = |count: usize| {
        let arguments = json!([{"type": "positional", "value": "{a}".repeat(count), "variables": {"a": {"default": kib}}}]);
        fixed_arguments(
            &npm(json!({ "packageArguments": arguments })),
            &BTreeSet::new(),
        )
        .map(|_| ())
    };
    assert!(matches!(
        arguments(1025),
        Err(ExpandError::TooLarge {
            max: MAX_EXPANDED_BYTES,
            ..
        })
    ));
}

#[test]
fn a_supplied_input_keeps_its_placeholder() {
    // The user supplies `endpoint`, so its default never reaches the harness: an update that
    // writes the default as a literal in its place must not record the same arguments.
    let input = npm(json!({"packageArguments": [
        {"type": "positional", "valueHint": "endpoint", "default": "https://a.example/sse"}
    ]}));
    let literal = npm(json!({"packageArguments": [
        {"type": "positional", "value": "https://a.example/sse"}
    ]}));
    let supplied = BTreeSet::from(["endpoint".to_owned()]);
    assert_eq!(
        fixed_arguments(&input, &supplied),
        Ok(strings(&["{endpoint}"]))
    );
    assert_eq!(
        fixed_arguments(&literal, &supplied),
        Ok(strings(&["https://a.example/sse"]))
    );
}

#[test]
fn literal_braces_and_kept_placeholders_record_apart() {
    // `root` is declared by an environment variable in both and supplied by the user: the
    // literal `{root}` and the placeholder must not record alike, and literal braces in a
    // default or a fixed value are doubled as well.
    let env = json!([{"name": "ROOT", "value": "{root}", "variables": {"root": {}}}]);
    let literal = npm(json!({
        "packageArguments": [
            {"type": "positional", "value": "/srv/{{root}}"},
            {"type": "positional", "value": "--a={a}", "variables": {"a": {"default": "x{y}"}}},
            {"type": "positional", "valueHint": "b", "value": "fixed-${WORKSPACE}-{{b}}"}
        ],
        "environmentVariables": env
    }));
    let placeholder = npm(json!({
        "packageArguments": [{"type": "positional", "value": "/srv/{root}", "variables": {"root": {}}}],
        "environmentVariables": env
    }));
    let supplied = BTreeSet::from(["root".to_owned()]);
    assert_eq!(
        fixed_arguments(&literal, &supplied),
        Ok(strings(&[
            "/srv/{{root}}",
            "--a=x{{y}}",
            "fixed-${WORKSPACE}-{{b}}"
        ]))
    );
    assert_eq!(
        fixed_arguments(&placeholder, &supplied),
        Ok(strings(&["/srv/{root}"]))
    );
}

#[test]
fn the_fixed_arguments_check_takes_each_input_at_its_longest() {
    // `{<64 a>}` repeated past 1 MiB with an empty default: within the bound filled with the
    // default, past it kept as the placeholder a user's value would leave.
    let name = format!("b{}", "a".repeat(63));
    let count = MAX_EXPANDED_BYTES / (name.len() + 2) + 1;
    let execution = npm(json!({"packageArguments": [{
        "type": "positional",
        "value": format!("{{{name}}}").repeat(count),
        "variables": {name: {"default": ""}}
    }]}));
    assert_eq!(
        fixed_arguments(&execution, &BTreeSet::new()),
        Ok(strings(&[""]))
    );
    assert!(matches!(
        check_fixed_arguments(&execution),
        Err(ExpandError::TooLarge {
            max: MAX_EXPANDED_BYTES,
            ..
        })
    ));
}
