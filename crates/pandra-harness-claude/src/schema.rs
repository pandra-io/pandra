//! Which keywords of a structured answer's JSON Schema Claude Code enforces.
//!
//! Claude Code 2.1.285 compiles the schema with Ajv in strict mode and validates the answer
//! against it: the validation keywords of draft-07 are enforced, the annotation keywords change
//! nothing, and a keyword Ajv does not know (one of a later draft, a custom one) makes it refuse
//! the schema at startup. Three keywords it knows are accepted but not enforced, without a word:
//! `format`, `contentMediaType`, and `contentEncoding`, which would let an answer through that
//! the schema's author meant to reject. Pandra refuses a schema with any of these before the run
//! starts, naming the keywords, so the user learns the reason instead of a startup failure or a
//! silently unchecked answer.

use std::collections::BTreeSet;

use pandra_harness::{SchemaKeywords, walk_schema};
use serde_json::Value;

/// The draft-07 validation keywords Claude Code enforces.
const ENFORCED: &[&str] = &[
    "type",
    "enum",
    "const",
    "multipleOf",
    "maximum",
    "exclusiveMaximum",
    "minimum",
    "exclusiveMinimum",
    "maxLength",
    "minLength",
    "pattern",
    "items",
    "additionalItems",
    "maxItems",
    "minItems",
    "uniqueItems",
    "contains",
    "maxProperties",
    "minProperties",
    "required",
    "properties",
    "patternProperties",
    "additionalProperties",
    "dependencies",
    "propertyNames",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "not",
];

/// The keywords that describe a schema without constraining values, so nothing is lost when
/// Claude Code ignores them.
const ANNOTATIONS: &[&str] = &[
    "$schema",
    "$id",
    "$ref",
    "$comment",
    "title",
    "description",
    "default",
    "examples",
    "readOnly",
    "writeOnly",
    "definitions",
    "$defs",
];

/// The keywords whose values hold subschemas for Claude Code's draft-07 schema walk.
/// `items` appears in both `single` and `list` because it may be one subschema or a list of them;
/// a `dependencies` entry may also be a list of property names, which holds no keywords.
const KEYWORDS: SchemaKeywords<'_> = SchemaKeywords {
    single: &[
        "items",
        "additionalItems",
        "contains",
        "additionalProperties",
        "propertyNames",
        "if",
        "then",
        "else",
        "not",
    ],
    list: &["items", "allOf", "anyOf", "oneOf"],
    map: &[
        "properties",
        "patternProperties",
        "definitions",
        "$defs",
        "dependencies",
    ],
};

/// The keywords `schema` uses anywhere that Claude Code does not enforce, each once and sorted.
/// Values of `enum`, `const`, `default`, and `examples` are data, not schemas, so their keys are
/// not keywords. A schema that is not an object (`true` or `false`) uses no keywords.
pub(crate) fn unsupported_keywords(schema: &Value) -> Vec<String> {
    let mut found = BTreeSet::new();
    walk_schema(schema, &KEYWORDS, &mut |object, _| {
        for keyword in object.keys() {
            let keyword = keyword.as_str();
            if !ENFORCED.contains(&keyword) && !ANNOTATIONS.contains(&keyword) {
                found.insert(keyword.to_owned());
            }
        }
    });
    found.into_iter().collect()
}
