//! A member check with its own `output-schema`: the preflight holds the schema to the fields a
//! verdict is read from and to the harness, the check's harness gets that schema, and the whole
//! output goes back to the step and into the quest's failure.

use std::fmt::Write as _;
use std::fs;

use pandra_protocol::{ErrorCode, Event, IssueCode, QuestNotice, Verdict, verdict_schema};
use pandra_test_support::{HarnessFixture, Reply, Scenario};
use serde_json::{Value, json};

use crate::common::guild::{GuildFixture, member};

use super::{Ran, SENT_BACK, checks_fixture, issues, preflight, quest, quest_fixture, request};

/// The example of the quest specification's check schemas.
const REVIEW: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["approved", "findings", "feedback"],
  "properties": {
    "approved": {"type": "boolean"},
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["priority", "message", "rule", "fix"],
        "properties": {
          "priority": {"type": "integer", "enum": [0, 1, 2, 3]},
          "message": {"type": "string"},
          "rule": {"type": "string", "description": "the rule the work breaks"},
          "fix": {"type": "string", "description": "how to fix it"}
        }
      }
    },
    "feedback": {"type": "array", "items": {"type": "string"}, "description": "what got in your way"}
  }
}"#;

/// A check schema that keeps the fields and adds a required `area`.
const AUDIT: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["approved", "findings", "area"],
  "properties": {
    "approved": {"type": "boolean"},
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["priority", "message"],
        "properties": {
          "priority": {"type": "integer", "enum": [0, 1, 2, 3]},
          "message": {"type": "string"}
        }
      }
    },
    "area": {"type": "string"}
  }
}"#;

/// A schema without the fields a verdict is read from.
const BARE: &str = r#"{"type": "object", "properties": {}}"#;

/// A quest `change`: `implement`, checked by `style`, with the built-in schema, and `review`,
/// with its own; then `ship`, checked by `audit`, with another.
const CHANGE: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "style"
member = "writer"
prompt = "Style: ${{ steps.previous.output }}"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/review.json"
prompt = "Review: ${{ steps.previous.output }}"

[[steps]]
name = "ship"
member = "writer"
prompt = "Ship: ${{ steps.previous.output }}"

[[steps.checks]]
name = "audit"
member = "writer"
output-schema = "schemas/audit.json"
prompt = "Audit: ${{ steps.previous.output }}"
"#;

/// The check schemas of [`CHANGE`], each in the quest's directory.
const SCHEMAS: &[(&str, &str)] = &[("review.json", REVIEW), ("audit.json", AUDIT)];

/// `review`'s refusal, with fields beside the verdict's.
fn refusal() -> Value {
    json!({
        "approved": false,
        "findings": [{"priority": 1, "message": "Rename x.", "rule": "naming-rule", "fix": "Call it count."}],
        "feedback": ["The prompt named no file."],
    })
}

/// Each start of the fake Claude Code that was given a message: the message's first line and
/// the schema its `initialize` request held, sorted by the line.
fn schemas_given(fixture: &GuildFixture) -> Vec<(String, Option<Value>)> {
    let mut given: Vec<(String, Option<Value>)> = fixture
        .claude()
        .invocations()
        .iter()
        .filter_map(|invocation| {
            let lines: Vec<Value> = invocation
                .stdin
                .iter()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            let prompt = lines
                .iter()
                .find(|line| line["type"] == "user")?
                .pointer("/message/content")?
                .as_str()?;
            let schema = lines
                .iter()
                .find(|line| line["request"]["subtype"] == "initialize")
                .and_then(|line| line["request"].get("jsonSchema").cloned());
            Some((prompt.lines().next().unwrap_or_default().to_owned(), schema))
        })
        .collect();
    given.sort_by(|a, b| a.0.cmp(&b.0));
    given
}

/// Each verdict the quest reported: the check and its verdict.
fn verdicts(ran: &Ran) -> Vec<(String, Verdict)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::Verdict { check, verdict, .. }) => {
                Some((check.clone(), verdict.clone()))
            }
            _ => None,
        })
        .collect()
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("JSON")
}

#[tokio::test]
async fn a_check_answers_in_its_own_schema() {
    let fixture = checks_fixture(
        &[
            (
                "Style: ",
                Reply::Structured(json!({"approved": true, "findings": [], "notes": ""})),
            ),
            ("Review: Draft.", Reply::Structured(refusal())),
            (
                "Review: Fixed.",
                Reply::Structured(json!({"approved": true, "findings": [], "feedback": []})),
            ),
            (
                "Audit: ",
                Reply::Structured(json!({"approved": true, "findings": [], "area": "docs"})),
            ),
        ],
        "change",
        CHANGE,
        SCHEMAS,
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(
        schemas_given(&fixture),
        [
            ("Audit: Shipped.".to_owned(), Some(parsed(AUDIT))),
            ("Implement: Add a flag.".to_owned(), None),
            ("Review: Draft.".to_owned(), Some(parsed(REVIEW))),
            ("Review: Fixed.".to_owned(), Some(parsed(REVIEW))),
            ("Ship: Fixed.".to_owned(), None),
            ("Style: Draft.".to_owned(), Some(verdict_schema())),
            (SENT_BACK.to_owned(), None),
        ]
    );
    let review: Vec<Verdict> = verdicts(&ran)
        .into_iter()
        .filter(|(check, _)| check == "review")
        .map(|(_, verdict)| verdict)
        .collect();
    assert_eq!(
        serde_json::to_value(&review).ok(),
        Some(json!([
            {"approved": false, "findings": [{"priority": 1, "message": "Rename x."}]},
            {"approved": true, "findings": []},
        ]))
    );
    let sent_back = fixture
        .prompts()
        .into_iter()
        .find(|prompt| prompt.starts_with(SENT_BACK))
        .expect("the step is sent back");
    assert_eq!(
        sent_back,
        format!(
            "{SENT_BACK}\n\n## review\n{}",
            r#"{"approved":false,"feedback":["The prompt named no file."],"findings":[{"fix":"Call it count.","message":"Rename x.","priority":1,"rule":"naming-rule"}]}"#
        )
    );
}

#[tokio::test]
async fn a_custom_refusal_stays_whole_in_the_failure() {
    let fixture = checks_fixture(
        &[("Review: ", Reply::Structured(refusal()))],
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/review.json"
prompt = "Review: ${{ steps.previous.output }}"
"#,
        SCHEMAS,
    )
    .await;

    let ran = quest(&fixture.context(), request("change")).await;

    let error = ran.error().expect("the check failed the quest");
    assert_eq!(error.code, ErrorCode::QuestChecksFailed, "{error:?}");
    assert_eq!(
        error.details,
        Some(json!({
            "checks": [{"name": "review", "output": refusal()}],
            "not_started": [],
        }))
    );
}

/// A quest whose step `implement` and checks `review` and `audit` all name `schemas/shared.json`.
const SHARED: &str = r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/shared.json"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/shared.json"

[[steps.checks]]
name = "audit"
member = "writer"
output-schema = "schemas/shared.json"
"#;

#[tokio::test]
async fn a_check_schema_without_the_fields_stops_the_quest() {
    let fixture = checks_fixture(&[], "change", SHARED, SCHEMAS).await;
    fixture.write_schema("change", "shared.json", BARE);

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the check schema lacks the fields");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(issues(&error), [(IssueCode::OutputSchemaInvalid, None)]);
    assert!(
        error.issues[0].message.contains("schemas/shared.json"),
        "{}",
        error.issues[0].message
    );
    assert!(fixture.nothing_created());

    // The same text, named by a step only, is not held to a check schema's rules.
    fixture.write_schema("solo", "shared.json", BARE);
    fixture.write_guild(&fixture.write_quest(
        "solo",
        "[[steps]]\nname = \"implement\"\nmember = \"writer\"\noutput-schema = \"schemas/shared.json\"\n",
    ));
    preflight(&fixture.context(), "solo")
        .await
        .expect("a step's schema needs no verdict fields");
}

#[tokio::test]
async fn a_check_schema_is_named_by_its_own_path() {
    let fixture = checks_fixture(
        &[],
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/plan.json"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/review.json"
"#,
        SCHEMAS,
    )
    .await;
    fixture.write_schema("change", "plan.json", BARE);
    fixture.write_schema("change", "review.json", BARE);

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the check schema lacks the fields");

    assert_eq!(issues(&error), [(IssueCode::OutputSchemaInvalid, None)]);
    let message = &error.issues[0].message;
    assert!(message.contains("schemas/review.json"), "{message}");
    assert!(!message.contains("schemas/plan.json"), "{message}");
}

#[tokio::test]
async fn a_codex_check_s_own_schema_is_held_to_strict_mode() {
    let fixture = quest_fixture().await;
    fixture.write_agent("checker", "Check.\n");
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    fixture.write_config(&format!(
        "[targets.x]\nharness = \"codex\"\n\n[targets.c]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"x\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("checker"),
        fixture.member_dir("writer")
    ));
    // The spec's example without `additionalProperties` on a finding, which strict mode needs.
    let mut loose = parsed(REVIEW);
    loose["properties"]["findings"]["items"]
        .as_object_mut()
        .expect("the items")
        .remove("additionalProperties");
    fixture.write_schema("change", "review.json", &loose.to_string());
    let quest = |schema: &str| {
        format!(
            "[[steps]]\nname = \"implement\"\nmember = \"writer\"\n\n[[steps.checks]]\nname = \"review\"\nmember = \"checker\"\n{schema}"
        )
    };
    fixture.write_guild_with(
        &member("checker", &[("path", "agents/checker")]),
        &fixture.write_quest(
            "change",
            &quest("output-schema = \"schemas/review.json\"\n"),
        ),
    );
    fixture.lock().await;

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("Codex's strict mode refuses the schema");

    assert_eq!(
        issues(&error),
        [(
            IssueCode::OutputSchemaUnsupported,
            Some("checker".to_owned())
        )]
    );

    // The built-in schema is one strict mode takes.
    fixture.write_guild_with(
        &member("checker", &[("path", "agents/checker")]),
        &fixture.write_quest("change", &quest("")),
    );
    preflight(&fixture.context(), "change")
        .await
        .expect("the built-in schema passes");
}

#[tokio::test]
async fn a_check_schema_that_links_out_is_guild_invalid() {
    let fixture = quest_fixture().await;
    fs::write(fixture.root.path().join("outside.json"), REVIEW).expect("a schema outside");
    let quest = fixture.write_quest(
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"

[[steps.checks]]
name = "review"
member = "writer"
output-schema = "schemas/out.json"
"#,
    );
    let schemas = fixture.app().join("quests/change/schemas");
    fs::create_dir_all(&schemas).expect("the schemas directory");
    std::os::unix::fs::symlink(
        fixture.root.path().join("outside.json"),
        schemas.join("out.json"),
    )
    .expect("a link out");
    fixture.write_guild(&quest);

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the schema leads out");

    assert_eq!(error.code, ErrorCode::GuildInvalid, "{error:?}");
    let [issue] = error.issues.as_slice() else {
        panic!("one issue: {error:?}");
    };
    assert_eq!(
        issue
            .details
            .as_ref()
            .and_then(|details| details.get("key")),
        Some(&json!("steps[0].checks[0].output-schema"))
    );
    assert!(
        issue.message.starts_with("quest.toml:"),
        "{}",
        issue.message
    );
}

/// A schema file that is not UTF-8 is read whole before it is refused, so each path that reads
/// it is charged: 33 links to one such file of 4 MiB are past the preflight's 128 MiB.
#[tokio::test]
async fn an_unreadable_schema_is_charged_to_the_budget() {
    let fixture = quest_fixture().await;
    fixture.write_schema("change", "bad.json", "");
    // Written again as bytes, which `write_schema` does not take.
    let schemas = fixture.app().join("quests/change/schemas");
    let size = usize::try_from(pandra_project::MAX_PROJECT_FILE_BYTES).expect("a size");
    fs::write(schemas.join("bad.json"), vec![0xff; size]).expect("a schema that is not UTF-8");
    let mut quest = "[[steps]]\nname = \"implement\"\nmember = \"writer\"\n".to_owned();
    for n in 0..33 {
        std::os::unix::fs::symlink("bad.json", schemas.join(format!("l{n}.json"))).expect("a link");
        write!(
            quest,
            "\n[[steps.checks]]\nname = \"c{n}\"\nmember = \"writer\"\noutput-schema = \"schemas/l{n}.json\"\n"
        )
        .expect("a string takes text");
    }
    fixture.write_guild(&fixture.write_quest("change", &quest));
    fixture.lock().await;

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the reads are past the budget");

    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    assert!(fixture.nothing_created());
}
