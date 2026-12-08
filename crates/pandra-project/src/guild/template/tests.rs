//! The template grammar and its expansion, through the module's interface: only the guild file's
//! parser makes templates.

use serde_json::{Value, json};

use super::{ExpandError, Expr, FieldMissing, StepRef, Template};

fn named(step: &str, field: &[&str]) -> Expr {
    Expr::Output {
        step: StepRef::Named(step.parse().expect("a step name")),
        field: field.iter().map(|name| (*name).to_owned()).collect(),
    }
}

fn exprs(text: &str) -> Vec<Expr> {
    let template = Template::parse(text).expect("a valid template");
    template.exprs().cloned().collect()
}

#[test]
fn reads_expressions_with_and_without_inner_spaces() {
    assert_eq!(
        exprs(
            "a ${{quest.prompt}} b ${{ steps.previous.output }} ${{  steps.plan.output.fix-size.of_it  }}"
        ),
        vec![
            Expr::QuestPrompt,
            Expr::Output {
                step: StepRef::Previous,
                field: Vec::new()
            },
            named("plan", &["fix-size", "of_it"]),
        ]
    );
}

#[test]
fn refuses_an_unclosed_expression() {
    let error = Template::parse("before ${{ quest.prompt } after").expect_err("unclosed");
    assert_eq!(error, "`${{` has no `}}` after it");
}

#[test]
fn refuses_unknown_expressions() {
    let cases = [
        ("env", "${{ env.HOME }}"),
        ("outputs", "${{ steps.x.outputs }}"),
        ("trailing dot", "${{ steps.previous.output. }}"),
        ("empty", "${{ }}"),
        ("field of the request", "${{ quest.prompt.x }}"),
        ("step name outside the grammar", "${{ steps.Plan.output }}"),
        (
            "field starting with a digit",
            "${{ steps.plan.output.1st }}",
        ),
        ("nested opening", "${{ ${{ quest.prompt }}"),
    ];
    for (case, text) in cases {
        let error = Template::parse(text).expect_err(case);
        assert!(error.contains("is not an expression"), "{case}: {error}");
    }
}

#[test]
fn inserts_strings_as_they_are_and_other_values_as_compact_json() {
    let template = Template::parse(
        "[${{ quest.prompt }}] [${{ steps.plan.output }}] [${{ steps.plan.output.size }}] [${{ steps.plan.output.review.verdict }}]",
    )
    .expect("a valid template");
    let request = json!("fix it\n  now");
    let plan = json!({"size": 3, "review": {"verdict": "ok", "notes": [1, 2]}});
    let text = template
        .expand(usize::MAX, |expr| match expr {
            Expr::QuestPrompt => &request,
            Expr::Output { .. } => &plan,
        })
        .expect("every field exists");
    assert_eq!(
        text,
        r#"[fix it
  now] [{"review":{"notes":[1,2],"verdict":"ok"},"size":3}] [3] [ok]"#
    );
}

#[test]
fn expansion_is_one_pass() {
    let template =
        Template::parse("${{ steps.previous.output }} then ${{ quest.prompt }}").expect("valid");
    let output = json!("contains ${{ quest.prompt }} and ${{ steps.x.output }}");
    let request = json!("REQUEST");
    let text = template
        .expand(usize::MAX, |expr| match expr {
            Expr::QuestPrompt => &request,
            Expr::Output { .. } => &output,
        })
        .expect("no fields");
    assert_eq!(
        text,
        "contains ${{ quest.prompt }} and ${{ steps.x.output }} then REQUEST"
    );
}

#[test]
fn a_missing_field_names_the_expression_as_written() {
    let cases: [(&str, &str, Value, &str); 2] = [
        (
            "missing",
            "${{steps.plan.output.size}}",
            json!({"other": 1}),
            "steps.plan.output.size",
        ),
        (
            "field of a string",
            "${{ steps.plan.output.size.kind }}",
            json!({"size": "small"}),
            "steps.plan.output.size.kind",
        ),
    ];
    for (case, text, output, expression) in cases {
        let template = Template::parse(text).expect(case);
        assert_eq!(
            template.expand(usize::MAX, |_| &output),
            Err(ExpandError::FieldMissing(FieldMissing {
                expression: expression.to_owned()
            })),
            "{case}"
        );
    }
}

#[test]
fn expansion_stops_at_its_bound() {
    let template = Template::parse("<${{ steps.previous.output }}|${{ steps.previous.output }}>")
        .expect("a valid template");
    for (case, output) in [("a string", json!("abcd")), ("JSON", json!(1234))] {
        // The literal text is three bytes, and each value four: eleven in all.
        let expand = |max| template.expand(max, |_| &output);
        assert_eq!(expand(11).map(|text| text.len()), Ok(11), "{case}");
        assert_eq!(expand(10), Err(ExpandError::TooLarge), "{case}");
    }
}
