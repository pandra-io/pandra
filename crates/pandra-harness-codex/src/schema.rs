//! Which structured answer schemas OpenAI's strict mode refuses, so that a run with one is refused
//! before its prompt is sent rather than failing at the API.
//!
//! Codex sends a turn's `outputSchema` as the model request's strict JSON Schema. The checks are
//! the three structural rules of strict mode: the root is an object and not a set of
//! alternatives, every object forbids other properties (`additionalProperties: false`), and every
//! property is required. Which keywords, `format` values, and sizes the API takes is left to it:
//! OpenAI has widened them over time.

use pandra_harness::{SchemaKeywords, walk_schema};
use serde_json::{Map, Value};

/// The keywords whose values hold subschemas for Codex's strict-mode check.
const KEYWORDS: SchemaKeywords<'_> = SchemaKeywords {
    single: &["items", "additionalProperties", "not", "contains"],
    list: &["anyOf", "allOf", "oneOf", "prefixItems"],
    map: &["properties", "$defs", "definitions"],
};

/// The rules `schema` breaks, each as its name and the JSON pointer of the schema that breaks it:
/// `root`, `additionalProperties`, or `required`.
pub(crate) fn strict_mode_violations(schema: &Value) -> Vec<String> {
    let mut found = Vec::new();
    let root = schema.as_object();
    let alternatives = root.is_some_and(|root| root.contains_key("anyOf"));
    if alternatives || !root.is_some_and(is_object_schema) {
        found.push(violation("root", ""));
    }
    walk_schema(schema, &KEYWORDS, &mut |object, pointer| {
        if !is_object_schema(object) {
            return;
        }
        if object.get("additionalProperties") != Some(&Value::Bool(false)) {
            found.push(violation("additionalProperties", pointer));
        }
        let required: Vec<&str> = object
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let properties = object.get("properties").and_then(Value::as_object);
        if properties.is_some_and(|properties| {
            properties
                .keys()
                .any(|name| !required.contains(&name.as_str()))
        }) {
            found.push(violation("required", pointer));
        }
    });
    found
}

/// Whether `schema` describes an object: its `type` is or lists `object`, or it has `properties`.
fn is_object_schema(schema: &Map<String, Value>) -> bool {
    let typed = match schema.get("type") {
        Some(Value::String(kind)) => kind == "object",
        Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
        _ => false,
    };
    typed || schema.contains_key("properties")
}

/// A rule broken at `pointer`, `/` for the root.
fn violation(rule: &str, pointer: &str) -> String {
    let pointer = if pointer.is_empty() { "/" } else { pointer };
    format!("{rule} at {pointer}")
}
