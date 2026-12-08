//! Traversal of an already-parsed JSON Schema over its subschema keywords.
//!
//! Traversal relies on `serde_json`'s parse-time recursion limit on the [`Value`] tree rather than
//! adding a second depth check.

use std::fmt::Write as _;

use serde_json::{Map, Value};

/// The keywords whose values hold subschemas for one JSON Schema dialect or subset.
#[derive(Debug, Clone, Copy)]
pub struct SchemaKeywords<'a> {
    /// Keywords whose value is one subschema (or an object among other forms, such as `items`).
    pub single: &'a [&'a str],
    /// Keywords whose value is an array of subschemas.
    pub list: &'a [&'a str],
    /// Keywords whose value maps names to subschemas.
    pub map: &'a [&'a str],
}

/// Visits every JSON object node of `schema`, starting at the root pointer `""`, recursing into
/// every subschema named by `keywords`.
///
/// Non-object schemas (such as `true` or `false`) are skipped. For each object node, `visit`
/// receives the object and its JSON pointer (`""` at the root, `/keyword`, `/keyword/0`, or
/// `/keyword/name` with `~` escaped as `~0` and `/` as `~1`).
pub fn walk_schema(
    schema: &Value,
    keywords: &SchemaKeywords<'_>,
    visit: &mut impl FnMut(&Map<String, Value>, &str),
) {
    walk(schema, &mut String::new(), keywords, visit);
}

// One pointer buffer for the whole walk, each token pushed on descent and cut on return: copying a
// parent's pointer into each child would cost a long name once for every node below it.
fn walk(
    schema: &Value,
    pointer: &mut String,
    keywords: &SchemaKeywords<'_>,
    visit: &mut impl FnMut(&Map<String, Value>, &str),
) {
    let Some(object) = schema.as_object() else {
        return;
    };
    visit(object, pointer);
    for (keyword, value) in object {
        let name = keyword.as_str();
        let single = keywords.single.contains(&name);
        let list = keywords.list.contains(&name);
        let map = keywords.map.contains(&name);
        if !single && !list && !map {
            continue;
        }
        let parent = pointer.len();
        push_token(pointer, name);
        if single {
            walk(value, pointer, keywords, visit);
        }
        if list {
            let here = pointer.len();
            for (index, subschema) in value.as_array().into_iter().flatten().enumerate() {
                write!(pointer, "/{index}").expect("writing to a String cannot fail");
                walk(subschema, pointer, keywords, visit);
                pointer.truncate(here);
            }
        }
        if map {
            let here = pointer.len();
            for (entry, subschema) in value.as_object().into_iter().flatten() {
                push_token(pointer, entry);
                walk(subschema, pointer, keywords, visit);
                pointer.truncate(here);
            }
        }
        pointer.truncate(parent);
    }
}

/// Appends `/` and `token` as one JSON pointer reference token: `~` as `~0` and `/` as `~1`.
fn push_token(pointer: &mut String, token: &str) {
    pointer.push('/');
    for c in token.chars() {
        match c {
            '~' => pointer.push_str("~0"),
            '/' => pointer.push_str("~1"),
            c => pointer.push(c),
        }
    }
}
