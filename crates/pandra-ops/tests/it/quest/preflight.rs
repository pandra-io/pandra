//! The quest's preflight: every member its steps and checks use, its schemas, its request, and
//! the approval of its remote members, checked before anything starts.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use pandra_fs::CancelToken;
use pandra_ops::session::ResumePrompt;
use pandra_ops::{
    Answer, ContextOptions, EventSink, Interaction, OperationLimits, QuestRequest, quest_run_in,
};
use pandra_package::Limits;
use pandra_protocol::{ErrorCode, Event, IssueCode, Phase, QuestNotice, verdict_schema};
use pandra_state::Store;
use pandra_test_support::{HarnessFixture, Scenario, TempDir, one_step};
use serde_json::json;

use crate::common::Recorder;
use crate::remote::{artifact_of, root_run_in, simple};
use crate::scripted_prompter::ScriptedPrompter;

use crate::common::guild::{assume_yes, member};

use super::{
    CHANGE, SCHEMA, byte_heavy_project, commands, issues, package_with_entries, preflight, quest,
    quest_fixture, request, trust,
};

#[tokio::test]
async fn an_unknown_quest_lists_the_quests() {
    let fixture = quest_fixture().await;
    fixture.write_guild(
        &fixture.write_quests(&[("change", CHANGE), ("fix", &one_step("triage", "writer"))]),
    );

    let error = preflight(&fixture.context(), "deploy")
        .await
        .expect_err("no such quest");

    assert_eq!(error.code, ErrorCode::QuestNotFound);
    assert!(
        error.message.ends_with("its quests are change, fix"),
        "{}",
        error.message
    );
    assert_eq!(
        error.details,
        Some(json!({ "name": "deploy", "quests": ["change", "fix"] }))
    );
}

/// The verdict's schema without `additionalProperties: false` at its root, which a check may
/// answer and Codex's strict mode refuses.
fn loose_verdict() -> String {
    let mut schema = verdict_schema();
    schema
        .as_object_mut()
        .expect("an object")
        .remove("additionalProperties");
    schema.to_string()
}

#[tokio::test]
async fn every_problem_is_listed_before_anything_starts() {
    let fixture = quest_fixture().await;
    fixture.lock().await;
    // A step whose schema is missing, a check whose schema Codex's strict mode refuses, and the
    // lockfile stale since the reviewer's tag changed.
    fixture.write_agent("checker", "Check.\n");
    let _codex = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "codex",
        &Scenario::codex_headless("ok"),
    );
    // With two harnesses installed, each member names its own.
    fixture.write_config(&format!(
        "[targets.x]\nharness = \"codex\"\n\n[targets.c]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"x\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("checker"),
        fixture.member_dir("writer")
    ));
    fixture.write_schema("change", "loose.json", &loose_verdict());
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            fixture.reviewer_member("1.3.0"),
            member("checker", &[("path", "agents/checker")])
        ),
        &fixture.write_quest(
            "change",
            r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/missing.json"

[[steps.checks]]
name = "check"
member = "checker"
prompt = "Check: ${{ steps.previous.output }}"
output-schema = "schemas/loose.json"

[[steps]]
name = "review"
member = "reviewer"
"#,
        ),
    );

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("three problems");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(error.message, "quest change cannot start: 3 problems");
    assert_eq!(
        issues(&error),
        vec![
            (IssueCode::LockfileStale, None),
            (IssueCode::OutputSchemaInvalid, None),
            (
                IssueCode::OutputSchemaUnsupported,
                Some("checker".to_owned())
            ),
        ],
        "{error:?}"
    );
    assert!(
        commands(&error)
            .iter()
            .any(|command| command.ends_with(" guild lock")),
        "{:?}",
        commands(&error)
    );
    assert!(fixture.nothing_created());
}

#[tokio::test]
async fn a_member_s_identical_problems_are_listed_once() {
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
    fixture.write_schema("change", "plan.json", &loose_verdict());
    // Codex's strict mode refuses a step's schema and a check's, the same schema: one problem.
    fixture.write_guild_with(
        &member("checker", &[("path", "agents/checker")]),
        &fixture.write_quest(
            "change",
            r#"[[steps]]
name = "plan"
member = "checker"
output-schema = "schemas/plan.json"

[[steps]]
name = "implement"
member = "writer"

[[steps.checks]]
name = "check"
member = "checker"
output-schema = "schemas/plan.json"
"#,
        ),
    );
    fixture.lock().await;

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("strict mode refuses the schema");

    assert_eq!(
        issues(&error),
        vec![(
            IssueCode::OutputSchemaUnsupported,
            Some("checker".to_owned())
        )],
        "{error:?}"
    );
}

/// Pi answers a step's schema and a check's through Pandra's answer tool, so a Pi member that
/// answers both raises no problem; the writer's missing schema stops the quest before it starts.
#[tokio::test]
async fn a_pi_member_s_schemas_raise_no_problem() {
    let fixture = quest_fixture().await;
    fixture.write_agent("checker", "Check.\n");
    let _pi = HarnessFixture::install_as(
        &fixture.root.path().join("bin"),
        "pi",
        &Scenario::pi_answer("{}"),
    );
    fixture.write_config(&format!(
        "[targets.p]\nharness = \"pi\"\n\n[targets.c]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"p\"\npermission-mode = \"bypass\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("checker"),
        fixture.member_dir("writer")
    ));
    fixture.write_schema("change", "plan.json", r#"{"type":"object"}"#);
    fixture.write_guild_with(
        &member("checker", &[("path", "agents/checker")]),
        &fixture.write_quest(
            "change",
            r#"[[steps]]
name = "plan"
member = "checker"
output-schema = "schemas/plan.json"

[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/missing.json"

[[steps.checks]]
name = "check"
member = "checker"
"#,
        ),
    );
    fixture.lock().await;

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the writer's schema is missing");

    assert_eq!(
        issues(&error),
        vec![(IssueCode::OutputSchemaInvalid, None)],
        "{error:?}"
    );
}

#[tokio::test]
async fn a_later_schema_that_does_not_compile_stops_the_quest() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    fixture.write_schema("change", "ok.json", SCHEMA);
    fixture.write_schema(
        "change",
        "bad.json",
        r#"{"type":"object","properties":{"n":{"type":12}}}"#,
    );
    fixture.write_guild(&fixture.write_quest(
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/ok.json"

[[steps]]
name = "review"
member = "reviewer"
output-schema = "schemas/bad.json"
"#,
    ));

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the second schema does not compile");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(issues(&error), vec![(IssueCode::OutputSchemaInvalid, None)]);
    assert!(
        error.issues[0].message.contains("bad.json"),
        "{}",
        error.issues[0].message
    );
    assert!(fixture.nothing_created());
}

#[tokio::test]
async fn a_schema_that_links_out_is_guild_invalid() {
    let fixture = quest_fixture().await;
    fs::write(fixture.root.path().join("outside.json"), SCHEMA).expect("a schema outside");
    let schemas = fixture.app().join("quests/change/schemas");
    fs::create_dir_all(&schemas).expect("the schemas directory");
    std::os::unix::fs::symlink(
        fixture.root.path().join("outside.json"),
        schemas.join("out.json"),
    )
    .expect("a link out");
    fixture.write_guild(&fixture.write_quest(
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"

[[steps]]
name = "review"
member = "reviewer"
output-schema = "schemas/out.json"
"#,
    ));
    let requests = fixture.registry.request_count();

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the schema leads out");

    assert_eq!(error.code, ErrorCode::GuildInvalid, "{error:?}");
    let [issue] = error.issues.as_slice() else {
        panic!("one issue: {error:?}");
    };
    assert_eq!(issue.code, IssueCode::ValueInvalid);
    let details = issue.details.as_ref().expect("details");
    assert_eq!(details["key"], "steps[1].output-schema");
    assert_eq!(details["line"], 5);
    assert!(
        issue.message.starts_with("quest.toml:"),
        "{}",
        issue.message
    );
    assert_eq!(fixture.registry.request_count(), requests);
}

#[tokio::test]
async fn a_member_used_twice_is_listed_once() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    // Codex is not installed, so the writer cannot start.
    fixture.write_config(&format!(
        "[targets.c]\nharness = \"codex\"\n\n[agents.\"{}\"]\ntarget = \"c\"\n",
        fixture.member_dir("writer")
    ));
    fixture.write_guild(&fixture.write_quest(
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"

[[steps.checks]]
name = "self-review"
member = "writer"

[[steps]]
name = "polish"
member = "writer"
"#,
    ));

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("the writer cannot start");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    let listed = issues(&error);
    assert!(!listed.is_empty(), "{error:?}");
    let mut once = listed.clone();
    once.dedup();
    assert_eq!(listed, once, "{error:?}");
    assert!(
        listed
            .iter()
            .all(|(_, member)| member.as_deref() == Some("writer")),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_missing_pin_is_fetched_before_the_checks() {
    let fixture = quest_fixture().await;
    fixture.lock_unstored().await;
    assert!(!fixture.stored(&fixture.reviewer));

    preflight(&fixture.yes(), "change")
        .await
        .expect("fetched, checked, and approved");

    assert!(fixture.stored(&fixture.reviewer));
}

#[tokio::test]
async fn two_members_share_one_budget() {
    // Packages of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = quest_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let dir = TempDir::new();
    let a = artifact_of(&byte_heavy_project(dir.path(), "big-a", 130 << 10)).await;
    let b = artifact_of(&byte_heavy_project(dir.path(), "big-b", 130 << 10)).await;
    let members = format!(
        "{}\n{}",
        fixture.publish("big-a", &a),
        fixture.publish("big-b", &b)
    );
    fixture.write_guild_with(
        &members, &fixture.write_quest("big", "[[steps]]\nname = \"one\"\nmember = \"big-a\"\n\n[[steps]]\nname = \"two\"\nmember = \"big-b\"\n"),
    );
    fixture.lock_by_hand(&[("big-a", &a), ("big-b", &b)]);
    // Stored and approved, one at a time.
    for name in ["big-a", "big-b"] {
        fixture.write_guild_with(&members, &fixture.write_quest("one", &one_step("s", name)));
        preflight(&fixture.yes(), "one")
            .await
            .expect("one member fits");
    }
    fixture.write_guild_with(
        &members, &fixture.write_quest("big", "[[steps]]\nname = \"one\"\nmember = \"big-a\"\n\n[[steps]]\nname = \"two\"\nmember = \"big-b\"\n"),
    );

    let before = fixture.sessions();
    let error = preflight(&fixture.yes(), "big")
        .await
        .expect_err("two do not fit");

    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    assert_eq!(fixture.sessions(), before, "nothing started");
}

#[tokio::test]
async fn fetched_pins_share_one_budget() {
    // Packages of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = quest_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let dir = TempDir::new();
    let a = artifact_of(&byte_heavy_project(dir.path(), "big-a", 130 << 10)).await;
    let b = artifact_of(&byte_heavy_project(dir.path(), "big-b", 130 << 10)).await;
    let members = format!(
        "{}\n{}",
        fixture.publish("big-a", &a),
        fixture.publish("big-b", &b)
    );
    fixture.write_guild_with(
        &members, &fixture.write_quest("big", "[[steps]]\nname = \"one\"\nmember = \"big-a\"\n\n[[steps]]\nname = \"two\"\nmember = \"big-b\"\n"),
    );
    fixture.lock_by_hand(&[("big-a", &a), ("big-b", &b)]);

    let error = preflight(&fixture.yes(), "big")
        .await
        .expect_err("two do not fit");

    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    assert_eq!(fixture.approvals(), 0);
    assert!(fixture.nothing_created());
}

/// Stops after the quest's preflight succeeds, before a member prepares its environment.
#[derive(Debug, Default)]
struct CancelAfterPreflight {
    token: CancelToken,
    events: Recorder,
}

impl EventSink for CancelAfterPreflight {
    fn emit(&self, event: Event) {
        if matches!(event, Event::Quest(QuestNotice::RunStarted { .. })) {
            self.token.cancel();
        }
        self.events.emit(event);
    }
}

#[tokio::test]
async fn schema_files_are_charged_to_the_budget() {
    let fixture = quest_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_entries: 100,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    // 98 entries and three schema files: one entry past the budget of 100. A file two steps name
    // is read and charged once.
    let big = package_with_entries(98).await;
    let members = fixture.publish("big", &big.artifact);
    // Seed the stored-package fixture without syncing its files. The preflight still reads and
    // validates the complete tree under the entry budget.
    let cx = fixture.context();
    let store = Store::open(cx.dirs()).expect("the store");
    let staged = store
        .write_temporary("schema-budget", big.package.tree())
        .expect("the package tree");
    let stored = cx
        .dirs()
        .data_dir()
        .join("store/packages/sha256")
        .join(big.artifact.digest().hex());
    fs::rename(staged, &stored).expect("seed the stored package");
    fs::set_permissions(stored, fs::Permissions::from_mode(0o555)).expect("read-only package");
    for name in ["a", "b", "c"] {
        fixture.write_schema("big", &format!("{name}.json"), SCHEMA);
    }
    let steps = |names: &[&str]| -> String {
        let mut text = String::new();
        for name in names {
            write!(
                text,
                "[[steps]]\nname = \"{name}\"\nmember = \"big\"\noutput-schema = \"schemas/{name}.json\"\n\n"
            )
            .expect("a string takes text");
        }
        text
    };
    let again =
        "[[steps]]\nname = \"again\"\nmember = \"big\"\noutput-schema = \"schemas/a.json\"\n";
    fixture.write_guild_with(
        &members,
        &fixture.write_quest("big", &format!("{}{again}", steps(&["a", "b"]))),
    );
    fixture.lock_by_hand(&[("big", &big.artifact)]);
    // Only the preflight's reads are under test. Stop before preparing a run environment
    // would durably copy the fixture's entries again.
    let run = async || {
        let sink = Arc::new(CancelAfterPreflight::default());
        let cx = fixture
            .yes()
            .with_cancel(sink.token.clone())
            .with_events(Arc::<CancelAfterPreflight>::clone(&sink));
        let sockets = TempDir::new();
        let outcome = quest_run_in(&cx, request("big"), sockets.path()).await;
        super::Ran {
            outcome,
            events: sink.events.events(),
        }
    };
    let ran = run().await;
    assert!(ran.started(), "two schema files fit: {:?}", ran.events);
    assert_eq!(ran.outcome.exit_code(), 130);
    assert!(fixture.prompts().is_empty(), "no member needs to run");
    fixture.write_guild_with(
        &members,
        &fixture.write_quest("big", &steps(&["a", "b", "c"])),
    );

    let before = fixture.sessions();
    let ran = run().await;
    assert!(!ran.started(), "one entry too many");
    let error = ran.error().expect("the budget error");

    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    assert_eq!(fixture.sessions(), before, "nothing started");

    // A check's schema file is charged as a step's is, once per path a step and a check share.
    let check = "[[steps.checks]]\nname = \"review\"\nmember = \"big\"\noutput-schema = \"schemas/v.json\"\n\n";
    fixture.write_schema(
        "big",
        "v.json",
        &serde_json::to_string(&verdict_schema()).expect("JSON"),
    );
    fixture.write_guild_with(
        &members,
        &fixture.write_quest("big", &format!("{}{check}{}", steps(&["a"]), steps(&["v"]))),
    );
    let ran = run().await;
    assert!(ran.started(), "two schema files fit: {:?}", ran.events);
    fixture.write_guild_with(
        &members,
        &fixture.write_quest("big", &format!("{}{check}{}", steps(&["a"]), steps(&["b"]))),
    );
    let before = fixture.sessions();
    let ran = run().await;
    let error = ran.error().expect("the budget error");
    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    assert_eq!(fixture.sessions(), before, "nothing started");
}

#[tokio::test]
async fn a_schema_whose_compact_form_is_too_large_stops_the_quest() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    // Under 1 MiB as written; each `1e15` is `1000000000000000.0` in the compact bytes a run
    // takes, which pass 1 MiB.
    let mut properties = Vec::new();
    let mut length = 0;
    while length < 900 * 1024 {
        let property = format!("\"p{}\":{{\"minimum\":1e15}}", properties.len());
        length += property.len() + 1;
        properties.push(property);
    }
    let text = format!(
        "{{\"type\":\"object\",\"properties\":{{{}}}}}",
        properties.join(",")
    );
    assert!(text.len() < 1024 * 1024, "the file is under 1 MiB");
    fixture.write_schema("change", "wide.json", &text);
    fixture.write_guild(&fixture.write_quest(
        "change",
        &CHANGE.replace(
            "prompt = \"Implement",
            "output-schema = \"schemas/wide.json\"\nprompt = \"Implement",
        ),
    ));

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("too large once compact");

    assert_eq!(issues(&error), vec![(IssueCode::OutputSchemaInvalid, None)]);
    assert!(fixture.nothing_created());
}

#[tokio::test]
async fn a_build_shares_the_budget() {
    // A package and a path member of 130 KiB of data each: one fits the 256 KiB budget, the
    // build of the second does not.
    let fixture = quest_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let dir = TempDir::new();
    let a = artifact_of(&byte_heavy_project(dir.path(), "big-a", 130 << 10)).await;
    let members = fixture.publish("big-a", &a);
    byte_heavy_project(&fixture.app().join("agents"), "local", 130 << 10);
    fixture.write_guild_with(
        &format!("{members}\n{}", member("local", &[("path", "agents/local")])), &fixture.write_quest("big", "[[steps]]\nname = \"one\"\nmember = \"big-a\"\n\n[[steps]]\nname = \"two\"\nmember = \"local\"\n"),
    );
    fixture.lock().await;

    let error = preflight(&fixture.yes(), "big")
        .await
        .expect_err("the build reads too much");

    assert_eq!(error.code, ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.message;
    assert!(message.contains("the project at"), "{message}");
    assert!(fixture.nothing_created());
}

#[tokio::test]
async fn a_member_is_charged_once() {
    let fixture = quest_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    let dir = TempDir::new();
    // 130 KiB, more than half the 256 KiB budget: charged twice, it would not fit.
    let big = artifact_of(&byte_heavy_project(dir.path(), "big", 130 << 10)).await;
    fixture.write_guild_with(
        &fixture.publish("big", &big), &fixture.write_quest("big", "[[steps]]\nname = \"one\"\nmember = \"big\"\n\n[[steps.checks]]\nname = \"again\"\nmember = \"big\"\n"),
    );
    fixture.lock().await;

    preflight(&fixture.yes(), "big")
        .await
        .expect("fetched, loaded, and approved under one charge");

    assert_eq!(fixture.approvals(), 1);
}

#[tokio::test]
async fn approval_without_a_terminal_is_a_problem_with_its_step() {
    let fixture = quest_fixture().await;
    fixture.lock().await;
    fixture.write_guild(&fixture.write_quest(
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
output-schema = "schemas/answer.json"

[[steps]]
name = "review"
member = "reviewer"
"#,
    ));
    fixture.lock().await;

    let error = preflight(&fixture.context(), "change")
        .await
        .expect_err("not approved, and a missing schema");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(
        issues(&error),
        vec![
            (IssueCode::OutputSchemaInvalid, None),
            (IssueCode::PackageNotApproved, Some("reviewer".to_owned())),
        ]
    );
    assert_eq!(
        commands(&error),
        vec![
            "pandra --config-file CONFIG guild trust --yes reviewer"
                .replace("CONFIG", fixture.config_file().to_str().expect("UTF-8"))
        ],
        "{error:?}"
    );
    assert_eq!(fixture.approvals(), 0);
    assert!(fixture.nothing_created());

    // The steps work: the schema written, the member approved, the quest starts.
    fixture.write_schema("change", "answer.json", SCHEMA);
    trust(&fixture.yes(), &["reviewer"])
        .await
        .expect("approved");
    preflight(&fixture.context(), "change")
        .await
        .expect("ready");
}

#[tokio::test]
async fn yes_approves_before_the_quest() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&fixture.write_quest("change", CHANGE));
    fixture.lock().await;

    preflight(&fixture.yes(), "change").await.expect("approved");

    assert_eq!(fixture.approvals(), 1);
}

#[tokio::test]
async fn yes_approves_nothing_while_another_problem_stands() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&fixture.write_quest(
        "change",
        &CHANGE.replace(
            "prompt = \"Implement",
            "output-schema = \"schemas/missing.json\"\nprompt = \"Implement",
        ),
    ));
    fixture.lock().await;

    let error = preflight(&fixture.yes(), "change")
        .await
        .expect_err("the schema is missing");

    assert_eq!(
        issues(&error),
        vec![
            (IssueCode::OutputSchemaInvalid, None),
            (IssueCode::PackageNotApproved, Some("reviewer".to_owned())),
        ],
        "{error:?}"
    );
    assert_eq!(fixture.approvals(), 0);
}

#[tokio::test]
async fn on_a_terminal_the_trust_step_leaves_the_question_to_the_user() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&fixture.write_quest(
        "change",
        &CHANGE.replace(
            "prompt = \"Implement",
            "output-schema = \"schemas/missing.json\"\nprompt = \"Implement",
        ),
    ));
    fixture.lock().await;
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let cx = fixture
        .context_with(
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
            &[],
        )
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let error = preflight(&cx, "change")
        .await
        .expect_err("the schema is missing");

    let steps = commands(&error);
    assert!(
        steps
            .iter()
            .any(|step| step.ends_with(" guild trust reviewer")),
        "{steps:?}"
    );
    assert!(prompter.asked().is_empty(), "{:?}", prompter.asked());
    assert_eq!(fixture.approvals(), 0);
}

#[tokio::test]
async fn a_nested_quest_approves_nothing() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&fixture.write_quest("change", CHANGE));
    fixture.lock().await;
    let run = root_run_in(&fixture.context());
    let nested = fixture.context_with(assume_yes(), &[("PANDRA_RUN_ID", &run)]);

    let error = preflight(&nested, "change")
        .await
        .expect_err("a nested quest never approves");

    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert_eq!(
        issues(&error),
        vec![(IssueCode::PackageNotApproved, Some("reviewer".to_owned()))]
    );
    let steps = commands(&error);
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].ends_with("guild trust reviewer"), "{steps:?}");
    assert_eq!(fixture.approvals(), 0);
}

#[tokio::test]
async fn one_question_and_nothing_after_a_no() {
    let fixture = quest_fixture().await;
    let helper = simple("Help.\n").await;
    let members = format!(
        "{}\n{}",
        fixture.reviewer_member("1.2.0"),
        fixture.publish("helper", &helper)
    );
    fixture.write_guild_with(
        &members,
        &fixture.write_quest(
            "change",
            &format!("{CHANGE}\n[[steps]]\nname = \"help\"\nmember = \"helper\"\n"),
        ),
    );
    fixture.lock().await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    let cx = fixture
        .context_with(
            ContextOptions {
                interaction: Interaction::Terminal,
                ..ContextOptions::default()
            },
            &[],
        )
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let ran = quest(&cx, request("change")).await;

    let error = ran.error().expect("a no");
    assert_eq!(error.code, ErrorCode::Interrupted, "{error:?}");
    assert_eq!(ran.outcome.exit_code(), 130);
    assert_eq!(prompter.asked().len(), 1, "{:?}", prompter.asked());
    let notice = ran
        .events
        .iter()
        .find_map(|event| match event {
            Event::Notice(lines) => Some(lines),
            _ => None,
        })
        .expect("the approval blocks");
    assert!(
        notice.contains(&"reviewer needs approval".to_owned()),
        "{notice:?}"
    );
    assert!(
        notice.contains(&"helper needs approval".to_owned()),
        "{notice:?}"
    );
    assert_eq!(fixture.approvals(), 0);
    assert!(fixture.nothing_created());
}

#[tokio::test]
async fn the_request_is_read_as_pandra_run_reads_it() {
    let fixture = quest_fixture().await;
    fixture.approved().await;
    fixture.write_guild(&fixture.write_quest("change", CHANGE));
    let cx = fixture.context();
    let with = |prompt| QuestRequest {
        prompt,
        ..request("change")
    };

    let empty = quest(&cx, with(None)).await;
    let stdin = quest(&cx, with(Some(ResumePrompt::Stdin(b"Fix it.\n".to_vec())))).await;
    let invalid = quest(&cx, with(Some(ResumePrompt::Stdin(vec![0xff])))).await;

    assert_eq!(empty.outcome.exit_code(), 0, "{:?}", empty.events);
    assert_eq!(stdin.outcome.exit_code(), 0, "{:?}", stdin.events);
    // The invalid request starts nothing.
    let steps: Vec<String> = fixture
        .prompts()
        .into_iter()
        .filter(|prompt| prompt.starts_with("Implement: "))
        .collect();
    assert_eq!(steps, ["Implement: ", "Implement: Fix it."]);
    let invalid = invalid.error().expect("not UTF-8");
    assert_eq!(invalid.code, ErrorCode::PreflightFailed);
    assert_eq!(issues(invalid), vec![(IssueCode::PromptInputInvalid, None)]);
}

/// Two members that name one project, each in a step of the quest, build it once in the
/// preflight.
#[tokio::test]
async fn a_project_two_members_name_is_built_once() {
    let fixture = quest_fixture().await;
    fixture.write_guild_with(
        &format!(
            "{}\n{}",
            member("first", &[("path", "agents/writer")]),
            member("second", &[("path", "agents/writer")])
        ),
        &fixture.write_quest(
            "pair",
            "[[steps]]\nname = \"one\"\nmember = \"first\"\n\n[[steps]]\nname = \"two\"\nmember = \"second\"\n",
        ),
    );
    fixture.lock().await;

    let ran = quest(&fixture.context(), request("pair")).await;

    assert!(ran.started(), "{:?}", ran.events);
    let before_the_runs: Vec<&Event> = ran
        .events
        .iter()
        .take_while(|event| !matches!(event, Event::Quest(QuestNotice::RunStarted { .. })))
        .collect();
    let builds = before_the_runs
        .iter()
        .filter(|event| {
            matches!(
                event,
                Event::Progress {
                    phase: Phase::Building,
                    ..
                }
            )
        })
        .count();
    assert_eq!(builds, 1, "{before_the_runs:?}");
}

/// A quest runs the guild's pin of a member and leaves the installed reference as it is.
#[tokio::test]
async fn a_quest_member_installs_nothing() {
    let fixture = quest_fixture().await;
    fixture.write_guild(&fixture.write_quest("change", CHANGE));
    fixture.lock().await;
    let newer = simple("Newer.\n").await;
    fixture
        .registry
        .registry
        .put_package("acme/reviewer", Some("1.3.0"), &newer);
    let repository = fixture.reviewer_repository();
    pandra_ops::pull(
        &fixture.context(),
        pandra_ops::PullRequest {
            reference: format!("{repository}:1.3.0"),
        },
    )
    .await
    .expect("pulled 1.3.0");

    preflight(&fixture.yes(), "change").await.expect("ready");

    let installed = Store::read_only(fixture.context().dirs())
        .reference_record(&pandra_protocol::Identity::Oci(repository))
        .expect("read the record")
        .and_then(|record| record.installed)
        .map(|held| held.key);
    assert_eq!(installed.as_deref(), Some("tag:1.3.0"));
}
