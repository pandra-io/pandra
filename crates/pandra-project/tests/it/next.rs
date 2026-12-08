//! How a case of `next` matches a step's output and which case decides.

use pandra_project::{AskCase, Case, FieldMissing, Next, Scalar, asks_user, decide};
use serde_json::json;

use super::quest::{COMMANDS, field, parse};

/// One case of `next` comparing each `(path, value)` of `when`.
fn case(when: &[(&[&str], Scalar)], to: Next) -> Case {
    Case {
        when: when
            .iter()
            .map(|(path, value)| (field(path), value.clone()))
            .collect(),
        to,
    }
}

#[test]
fn a_case_matches_values_of_the_same_type_and_numbers_by_exact_value() {
    let rows: [(&str, Scalar, serde_json::Value, bool); 16] = [
        (
            "a string",
            Scalar::String("ok".to_owned()),
            json!("ok"),
            true,
        ),
        (
            "another string",
            Scalar::String("ok".to_owned()),
            json!("no"),
            false,
        ),
        (
            "false and \"false\"",
            Scalar::Boolean(false),
            json!("false"),
            false,
        ),
        ("false and 0", Scalar::Boolean(false), json!(0), false),
        (
            "false and false",
            Scalar::Boolean(false),
            json!(false),
            true,
        ),
        ("1 and 1.0", Scalar::Integer(1), json!(1.0), true),
        ("1.0 and 1", Scalar::Float(1.0), json!(1), true),
        ("1 and \"1\"", Scalar::Integer(1), json!("1"), false),
        (
            "an integer and a float it does not equal past 2^53",
            Scalar::Integer(9_007_199_254_740_993),
            json!(9_007_199_254_740_992.0),
            false,
        ),
        (
            "an integer and a u64 above i64",
            Scalar::Integer(-1),
            json!(u64::MAX),
            false,
        ),
        ("0.5 and 0.5", Scalar::Float(0.5), json!(0.5), true),
        ("-3 and -3.0", Scalar::Integer(-3), json!(-3.0), true),
        ("1 and 1.5", Scalar::Integer(1), json!(1.5), false),
        ("1.5 and 1", Scalar::Float(1.5), json!(1), false),
        ("0.5 and 0", Scalar::Float(0.5), json!(0), false),
        (
            "2^62 and 2^62 as a float",
            Scalar::Integer(4_611_686_018_427_387_904),
            json!(4_611_686_018_427_387_904.0),
            true,
        ),
    ];
    for (label, value, output, expected) in rows {
        let case = case(&[(&["v"], value)], Next::End);
        assert_eq!(
            case.matches(&json!({ "v": output })),
            Ok(expected),
            "{label}"
        );
    }
}

#[test]
fn a_case_compares_nested_fields_and_fails_on_a_missing_one() {
    let nested = case(
        &[(&["review", "verdict"], Scalar::String("ok".to_owned()))],
        Next::End,
    );
    assert_eq!(
        nested.matches(&json!({ "review": { "verdict": "ok" } })),
        Ok(true)
    );
    let rows: [(&str, serde_json::Value); 2] = [
        ("a missing field", json!({ "review": {} })),
        ("a field of a string", json!({ "review": "ok" })),
    ];
    for (label, output) in rows {
        assert_eq!(
            nested.matches(&output),
            Err(FieldMissing {
                expression: "review.verdict".to_owned()
            }),
            "{label}"
        );
    }
    // The first comparison fails, and the second names a field the output lacks.
    let misspelled = case(
        &[
            (&["ok"], Scalar::Boolean(true)),
            (&["sise"], Scalar::String("small".to_owned())),
        ],
        Next::End,
    );
    assert_eq!(
        misspelled.matches(&json!({ "ok": false, "size": "small" })),
        Err(FieldMissing {
            expression: "sise".to_owned()
        })
    );
}

#[test]
fn the_first_matching_case_decides() {
    let cases = [
        case(&[(&["reproduced"], Scalar::Boolean(false))], Next::End),
        case(
            &[(&["size"], Scalar::String("small".to_owned()))],
            Next::Step(2),
        ),
        case(
            &[(&["size"], Scalar::String("small".to_owned()))],
            Next::Fail,
        ),
    ];
    assert_eq!(
        decide(&cases, &json!({ "reproduced": true, "size": "small" })),
        Ok(Some(&Next::Step(2)))
    );
    assert_eq!(
        decide(&cases, &json!({ "reproduced": true, "size": "large" })),
        Ok(None)
    );
    assert_eq!(
        decide(&cases, &json!({ "reproduced": true })),
        Err(FieldMissing {
            expression: "size".to_owned()
        })
    );
}

#[test]
fn a_command_steps_case_compares_its_whole_output_exactly() {
    let quest = parse(COMMANDS);
    let labels = &quest.steps[1];
    let rows = [
        ("true", Some(&Next::Step(3))),
        ("True", None),
        ("true ", None),
    ];
    for (output, expected) in rows {
        assert_eq!(
            decide(&labels.next, &json!(output)),
            Ok(expected),
            "{output:?}"
        );
    }
}

#[test]
fn asks_user_tries_cases_in_order_and_reports_a_missing_field() {
    let ask = |path: &[&str], value: &str| AskCase {
        when: vec![(field(path), Scalar::String(value.to_owned()))],
    };
    let rows = [
        (
            "the second case matches",
            ["status", "status"],
            json!({ "status": "blocked" }),
            Ok(true),
        ),
        (
            "no case matches",
            ["status", "status"],
            json!({ "status": "done" }),
            Ok(false),
        ),
        (
            "the first case names a missing field, the second would match",
            ["state", "status"],
            json!({ "status": "blocked" }),
            Err(FieldMissing {
                expression: "state".to_owned(),
            }),
        ),
    ];
    for (label, [first, second], output, expected) in rows {
        let cases = [ask(&[first], "questions"), ask(&[second], "blocked")];
        assert_eq!(asks_user(&cases, &output), expected, "{label}");
    }
}
