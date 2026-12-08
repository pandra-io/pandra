//! The structure a check's own `output-schema` keeps: the fields a check's verdict is read from,
//! written where Pandra reads them.

use std::path::Path;

use pandra_package::Escaped;
use pandra_protocol::{Issue, IssueCode};
use serde_json::Value;

/// Returns `None` when `schema`, the check schema at `path`, keeps the fields a verdict is read
/// from, or else one `output_schema_invalid` issue listing every rule it breaks.
///
/// It reads a fixed set of keywords where they are written and never walks the schema: a field
/// given only through `$ref`, `allOf`, `anyOf`, or `oneOf` does not count, and a `$ref` beside
/// the keywords it reads is refused, since draft-07 ignores every keyword beside a `$ref`.
pub(super) fn check_schema_issue(path: &Path, schema: &Value) -> Option<Issue> {
    let mut problems = Vec::new();
    no_ref(Some(schema), "", &mut problems);
    let approved = field(Some(schema), "", "approved", &mut problems);
    typed(approved, "/properties/approved", "boolean", &mut problems);
    let findings = field(Some(schema), "", "findings", &mut problems);
    if typed(findings, "/properties/findings", "array", &mut problems) {
        let items = findings.and_then(|findings| findings.get("items"));
        let at = "/properties/findings/items";
        no_ref(items, at, &mut problems);
        if typed(items, at, "object", &mut problems) {
            let priority = field(items, at, "priority", &mut problems);
            let pointer = format!("{at}/properties/priority");
            typed(priority, &pointer, "integer", &mut problems);
            let priorities = priority
                .and_then(|priority| priority.get("enum"))
                .and_then(Value::as_array);
            if !priorities
                .is_some_and(|values| !values.is_empty() && values.iter().all(is_priority))
            {
                problems.push(format!("{pointer}/enum must be integers from 0 to 3"));
            }
            let message = field(items, at, "message", &mut problems);
            typed(
                message,
                &format!("{at}/properties/message"),
                "string",
                &mut problems,
            );
        }
    }
    if problems.is_empty() {
        return None;
    }
    Some(Issue {
        code: IssueCode::OutputSchemaInvalid,
        message: format!(
            "the output schema {} does not keep the fields a check's verdict is read from: {}",
            Escaped(path.display()),
            problems.join("; ")
        ),
        details: None,
    })
}

/// Returns the schema of `name` under `properties` of the object schema at `at`, after the
/// problems of `required` not listing it and of a `$ref` beside its keywords.
fn field<'s>(
    object: Option<&'s Value>,
    at: &str,
    name: &str,
    problems: &mut Vec<String>,
) -> Option<&'s Value> {
    let listed = object
        .and_then(|object| object.get("required"))
        .and_then(Value::as_array)
        .is_some_and(|required| required.iter().any(|item| item.as_str() == Some(name)));
    if !listed {
        problems.push(format!(r#"{at}/required must list "{name}""#));
    }
    let schema = object
        .and_then(|object| object.get("properties"))
        .and_then(|properties| properties.get(name));
    no_ref(schema, &format!("{at}/properties/{name}"), problems);
    schema
}

/// Adds the problem of a `type` at `at` other than the JSON string `expected`, and reports whether
/// the schema has that type.
fn typed(schema: Option<&Value>, at: &str, expected: &str, problems: &mut Vec<String>) -> bool {
    let matches = schema
        .and_then(|schema| schema.get("type"))
        .and_then(Value::as_str)
        == Some(expected);
    if !matches {
        problems.push(format!(r#"{at}/type must be "{expected}""#));
    }
    matches
}

/// Adds the problem of a `$ref` in the schema object at `at`.
fn no_ref(schema: Option<&Value>, at: &str, problems: &mut Vec<String>) {
    if schema.is_some_and(|schema| schema.get("$ref").is_some()) {
        problems.push(format!(
            "{at}/$ref must not stand beside the fields Pandra reads"
        ));
    }
}

/// Whether `value` is a whole number from 0 to 3, which JSON Schema counts an integer also when it
/// is written `1.0`.
fn is_priority(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.fract() == 0.0 && (0.0..=3.0).contains(&number))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use pandra_protocol::{Issue, IssueCode, verdict_schema};
    use serde_json::{Value, json};

    use super::check_schema_issue;

    /// The schema of a check's own that the user guide shows: the second JSON block under the
    /// checks page's `## Give a check a schema of its own` heading, after the built-in schema.
    fn spec_example() -> Value {
        let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/quests/checks.md");
        let text = std::fs::read_to_string(page).expect("read the checks page");
        let (_, section) = text
            .split_once("\n## Give a check a schema of its own\n")
            .expect("the page has the section");
        let block = section
            .split("```json\n")
            .nth(2)
            .expect("the section has a second JSON block");
        let (block, _) = block.split_once("```").expect("the JSON block is closed");
        serde_json::from_str(block).expect("the block is JSON")
    }

    fn issue_of(schema: &Value) -> Option<Issue> {
        check_schema_issue(&PathBuf::from("schemas/review.json"), schema)
    }

    /// Asserts that `schema` gives one `output_schema_invalid` issue naming the schema's path and
    /// holding every fragment.
    fn assert_issue(label: &str, schema: &Value, fragments: &[&str]) {
        let issue = issue_of(schema).unwrap_or_else(|| panic!("{label}: an issue"));
        assert_eq!(issue.code, IssueCode::OutputSchemaInvalid, "{label}");
        assert!(
            issue.message.contains("schemas/review.json"),
            "{label}: {}",
            issue.message
        );
        for fragment in fragments {
            assert!(
                issue.message.contains(fragment),
                "{label}: `{fragment}` in {}",
                issue.message
            );
        }
    }

    /// The spec's example with `change` applied to the value at `pointer`.
    fn changed(pointer: &str, change: impl FnOnce(&mut Value)) -> Value {
        let mut schema = spec_example();
        change(schema.pointer_mut(pointer).expect(pointer));
        schema
    }

    const ITEMS: &str = "/properties/findings/items";
    const PRIORITY: &str = "/properties/findings/items/properties/priority";

    #[test]
    fn the_spec_s_example_and_the_built_in_schema_keep_the_fields() {
        assert_eq!(issue_of(&spec_example()), None, "the guide's example");
        assert_eq!(issue_of(&verdict_schema()), None, "the built-in schema");
        let findings =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../quests/develop/findings.json");
        let text = std::fs::read_to_string(findings).expect("read pandra-develop's findings");
        let findings = serde_json::from_str(&text).expect("JSON");
        assert_eq!(issue_of(&findings), None, "pandra-develop's findings");
    }

    #[test]
    fn each_broken_keyword_is_named() {
        let rows: Vec<(&str, Value, Vec<&str>)> = vec![
            (
                "approved left out of required",
                changed("/required", |required| {
                    *required = json!(["findings", "feedback"]);
                }),
                vec![r#"/required must list "approved""#],
            ),
            (
                "approved typed as a boolean or null",
                changed("/properties/approved", |approved| {
                    approved["type"] = json!(["boolean", "null"]);
                }),
                vec!["/properties/approved/type"],
            ),
            (
                "findings left out of required",
                changed("/required", |required| {
                    *required = json!(["approved", "feedback"]);
                }),
                vec![r#"/required must list "findings""#],
            ),
            (
                "findings typed as an object",
                changed("/properties/findings", |findings| {
                    findings["type"] = json!("object");
                }),
                vec!["/properties/findings/type"],
            ),
            (
                "items typed as an array",
                changed(ITEMS, |items| items["type"] = json!("array")),
                vec!["/properties/findings/items/type"],
            ),
            (
                "priority left out of the items' required",
                changed(&format!("{ITEMS}/required"), |required| {
                    *required = json!(["message", "rule", "fix"]);
                }),
                vec![r#"/properties/findings/items/required must list "priority""#],
            ),
            (
                "priority typed as a number",
                changed(PRIORITY, |priority| priority["type"] = json!("number")),
                vec!["/properties/findings/items/properties/priority/type"],
            ),
            (
                "a priority enum with 4",
                changed(PRIORITY, |priority| {
                    priority["enum"] = json!([0, 1, 2, 3, 4]);
                }),
                vec!["/properties/findings/items/properties/priority/enum"],
            ),
            (
                "a priority enum with 1.5",
                changed(PRIORITY, |priority| priority["enum"] = json!([0, 1.5])),
                vec!["/properties/findings/items/properties/priority/enum"],
            ),
            (
                "an empty priority enum",
                changed(PRIORITY, |priority| priority["enum"] = json!([])),
                vec!["/properties/findings/items/properties/priority/enum"],
            ),
            (
                "a priority without an enum",
                changed(PRIORITY, |priority| {
                    priority.as_object_mut().expect("an object").remove("enum");
                }),
                vec!["/properties/findings/items/properties/priority/enum"],
            ),
            (
                "message typed as a string or null",
                changed(&format!("{ITEMS}/properties/message"), |message| {
                    message["type"] = json!(["string", "null"]);
                }),
                vec!["/properties/findings/items/properties/message/type"],
            ),
            (
                "message left out of the items' required",
                changed(&format!("{ITEMS}/required"), |required| {
                    *required = json!(["priority", "rule", "fix"]);
                }),
                vec![r#"/properties/findings/items/required must list "message""#],
            ),
        ];
        for (label, schema, fragments) in &rows {
            assert_issue(label, schema, fragments);
        }
    }

    /// JSON Schema counts `1.0` an integer, so an `enum` that writes it is taken.
    #[test]
    fn a_priority_enum_with_a_whole_float_is_taken() {
        let schema = changed(PRIORITY, |priority| {
            priority["enum"] = json!([0, 1.0, 2, 3]);
        });
        assert_eq!(issue_of(&schema), None);
    }

    #[test]
    fn a_ref_beside_the_fields_is_refused() {
        // Each schema object Pandra reads, with every keyword kept beside the `$ref`.
        for pointer in [
            "",
            "/properties/approved",
            "/properties/findings",
            ITEMS,
            PRIORITY,
            "/properties/findings/items/properties/message",
        ] {
            let schema = changed(pointer, |object| {
                object["$ref"] = json!("#/definitions/loose");
            });
            assert_issue(
                pointer,
                &schema,
                &[&format!("{pointer}/$ref must not stand")],
            );
        }
        let elsewhere = changed("/properties/findings/items/properties/rule", |rule| {
            rule["$ref"] = json!("#/definitions/loose");
        });
        assert_eq!(issue_of(&elsewhere), None, "a user field");
    }

    #[test]
    fn fields_given_through_ref_or_a_combinator_do_not_count() {
        let referenced = changed("/properties/findings", |findings| {
            *findings = json!({"$ref": "#/definitions/findings"});
        });
        assert_issue(
            "findings through $ref",
            &referenced,
            &["/properties/findings/$ref", "/properties/findings/type"],
        );
        let combined = changed("", |root| {
            let approved = root["properties"]
                .as_object_mut()
                .expect("the properties")
                .remove("approved")
                .expect("approved");
            root["required"] = json!(["findings", "feedback"]);
            root["allOf"] =
                json!([{"required": ["approved"], "properties": {"approved": approved}}]);
        });
        assert_issue(
            "approved in an allOf",
            &combined,
            &[
                r#"/required must list "approved""#,
                "/properties/approved/type",
            ],
        );
    }

    #[test]
    fn every_problem_is_listed() {
        let schema = json!({"type": "object", "properties": {}});
        assert_issue(
            "an empty schema",
            &schema,
            &[
                r#"/required must list "approved""#,
                r#"/required must list "findings""#,
                "/properties/approved/type",
                "/properties/findings/type",
            ],
        );
        let issue = issue_of(&schema).expect("an issue");
        assert!(
            !issue.message.contains("/properties/findings/items"),
            "{}",
            issue.message
        );
    }
}
