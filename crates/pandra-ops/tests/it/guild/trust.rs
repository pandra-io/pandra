//! `guild trust`: one question for every member, under one budget, and what it refuses.

use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::{Answer, ContextOptions, Interaction, OperationLimits, Question};
use pandra_package::Limits;
use pandra_protocol::{ErrorCode, Event, GuildDocument, GuildMemberOutcome, MemberOutcome};

use crate::common::Recorder;
use crate::common::guild::{GuildFixture, assume_yes};
use crate::run_approval::bridge_versions;
use crate::scripted_prompter::ScriptedPrompter;

use super::{
    approvals_in, big_members, guild_fixture, outcomes, pull_in, pulled, teammate, trust_in,
};

fn on_a_terminal() -> ContextOptions {
    ContextOptions {
        interaction: Interaction::Terminal,
        ..ContextOptions::default()
    }
}

/// The text of every notice, one line each.
fn notices(events: &Recorder) -> Vec<String> {
    events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice(lines) => Some(lines),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The entry of the member `name`.
fn member<'a>(document: &'a GuildDocument, name: &str) -> &'a GuildMemberOutcome {
    document
        .members
        .iter()
        .find(|member| member.name == name)
        .expect("the member")
}

/// The notice's `Reference:` row of the member `name`, with its value at column `width`.
fn reference_row(document: &GuildDocument, name: &str, width: usize) -> String {
    let reference = member(document, name).reference.as_deref().expect("a pin");
    format!("{:<width$}{reference}", "  Reference:")
}

/// The notice's `Digest:` row of the member `name`, with its value at column `width`.
fn digest_row(document: &GuildDocument, name: &str, width: usize) -> String {
    let digest = member(document, name)
        .package_digest
        .as_ref()
        .expect("a digest");
    format!("{:<width$}{digest}", "  Digest:")
}

/// `lines` without the rows of the approval summary, which `pull`'s and a run's tests own.
fn without_summary(lines: &[String]) -> Vec<String> {
    const SUMMARY: [&str; 7] = [
        "  Description:",
        "  Skills:",
        "  Pre-approved tools:",
        "  Removed from skills:",
        "  MCP servers:",
        "  Secrets requested:",
        "  Runs on:",
    ];
    lines
        .iter()
        .filter(|line| !SUMMARY.iter().any(|row| line.starts_with(row)) && !line.starts_with("   "))
        .cloned()
        .collect()
}

#[tokio::test]
async fn one_question_names_every_member() {
    let fixture = guild_fixture().await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let (cx, events) = pulled(&fixture, on_a_terminal(), &prompter).await;

    let document = trust_in(&cx, &[]).await.expect("approved");

    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one question: {:?}", prompter.asked());
    };
    assert_eq!(
        message,
        "Approving also covers later revisions of these sources that add no MCP server,\nchange none, pre-approve no new tool, add or change no hook, and change no\nfile their hooks run.\nApprove reviewer and docs-writer?"
    );
    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::Approved),
            ("docs-writer", MemberOutcome::Approved),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    let lines = notices(&events);
    // The OCI member's pin ends with its digest, so only the Git member has a `Digest:` row.
    let expected = vec![
        "reviewer needs approval".to_owned(),
        reference_row(&document, "reviewer", 25),
        String::new(),
        "docs-writer needs approval".to_owned(),
        reference_row(&document, "docs-writer", 25),
        digest_row(&document, "docs-writer", 25),
        String::new(),
        "release-notes is a local project, which needs no approval".to_owned(),
        String::new(),
    ];
    assert_eq!(without_summary(&lines), expected, "{lines:#?}");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("  Skills:"))
            .count(),
        1,
        "the reviewer's summary; docs-writer's has no row to show: {lines:#?}"
    );
    assert_eq!(approvals_in(&cx), 2);

    let again = trust_in(&cx, &[]).await.expect("nothing to approve");
    assert_eq!(prompter.asked().len(), 1);
    assert_eq!(
        outcomes(&again),
        vec![
            ("reviewer", MemberOutcome::ApprovedAlready),
            ("docs-writer", MemberOutcome::ApprovedAlready),
            ("release-notes", MemberOutcome::Local),
        ]
    );
}

#[tokio::test]
async fn trust_reads_the_members_under_one_budget() {
    // Members of 130 KiB of data each: one fits the 256 KiB budget, two do not.
    let fixture = guild_fixture().await.with_limits(OperationLimits {
        read: Limits {
            max_bytes: 256 << 10,
            ..Limits::default()
        },
        ..OperationLimits::default()
    });
    big_members(&fixture, 130 << 10).await;
    // Pulled one at a time, as one pull of both is refused.
    let cx = teammate(&fixture, NetworkMode::Online);
    pull_in(&cx, &["big-a"]).await.expect("pulled");
    pull_in(&cx, &["big-b"]).await.expect("pulled");
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let events = Arc::new(Recorder::default());
    let cx = fixture
        .context_as("teammate", &fixture.app(), on_a_terminal(), &[])
        .with_events(Arc::<Recorder>::clone(&events))
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let error = trust_in(&cx, &[]).await.expect_err("trust reads too much");

    assert_eq!(error.code(), ErrorCode::PackageTooLarge, "{error:?}");
    let message = error.to_error_object().message;
    assert!(message.contains("up to the member big-b"), "{message}");
    assert_eq!(prompter.asked(), Vec::new());
    assert_eq!(notices(&events), Vec::<String>::new());
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn an_approved_member_is_not_asked_about() {
    let fixture = guild_fixture().await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let (cx, events) = pulled(&fixture, on_a_terminal(), &prompter).await;
    let yes = fixture.context_as("teammate", &fixture.app(), assume_yes(), &[]);
    trust_in(&yes, &["reviewer"]).await.expect("approved");

    let document = trust_in(&cx, &[]).await.expect("approved");

    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one question: {asked:?}");
    };
    assert!(message.ends_with("\nApprove docs-writer?"), "{message}");
    assert_eq!(
        outcomes(&document),
        vec![
            ("reviewer", MemberOutcome::ApprovedAlready),
            ("docs-writer", MemberOutcome::Approved),
            ("release-notes", MemberOutcome::Local),
        ]
    );
    let lines = notices(&events);
    let expected = vec![
        "reviewer is approved already".to_owned(),
        reference_row(&document, "reviewer", 14),
        String::new(),
        "docs-writer needs approval".to_owned(),
        reference_row(&document, "docs-writer", 25),
        digest_row(&document, "docs-writer", 25),
    ];
    assert_eq!(
        without_summary(&lines)[..expected.len()],
        expected,
        "{lines:#?}"
    );
}

#[tokio::test]
async fn no_approves_nothing() {
    let fixture = guild_fixture().await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    let (cx, _) = pulled(&fixture, on_a_terminal(), &prompter).await;

    let error = trust_in(&cx, &[]).await.expect_err("declined");

    assert_eq!(error.code(), ErrorCode::Interrupted);
    assert_eq!(error.exit_code(), 130);
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn missing_package_fails_before_the_question() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    // The member before it is present and needs approval.
    pull_in(&teammate(&fixture, NetworkMode::Online), &["reviewer"])
        .await
        .expect("pulled");
    let cx = fixture
        .context_as("teammate", &fixture.app(), on_a_terminal(), &[])
        .with_prompter(Arc::<ScriptedPrompter>::clone(&prompter));

    let error = trust_in(&cx, &[])
        .await
        .expect_err("docs-writer is not pulled");

    assert_eq!(error.code(), ErrorCode::AgentNotFound);
    assert_eq!(prompter.asked(), Vec::new());
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn without_a_terminal_it_requires_yes() {
    let fixture = guild_fixture().await;
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let (cx, _) = pulled(&fixture, ContextOptions::default(), &prompter).await;

    let error = trust_in(&cx, &["docs-writer"])
        .await
        .expect_err("nobody to ask");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::ConfirmationRequired);
    assert_eq!(
        object
            .remediation
            .iter()
            .map(|step| (step.command.as_deref().unwrap_or_default(), step.needs_user))
            .collect::<Vec<_>>(),
        vec![("pandra guild trust --yes docs-writer", true)]
    );
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn nested_trust_is_refused() {
    let fixture = guild_fixture().await;
    fixture.lock().await;
    let cx = fixture.context_with(
        assume_yes(),
        &[("PANDRA_RUN_ID", "00000000000000000000000000000001")],
    );

    let error = trust_in(&cx, &["reviewer"]).await.expect_err("nested");

    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::NestedRefused);
    assert_eq!(
        object
            .remediation
            .iter()
            .map(|step| (step.command.as_deref().unwrap_or_default(), step.needs_user))
            .collect::<Vec<_>>(),
        vec![("pandra guild trust reviewer", true)]
    );
    assert_eq!(approvals_in(&cx), 0);
}

#[tokio::test]
async fn a_member_whose_bridge_moved_shows_its_arguments_as_a_diff() {
    let fixture = GuildFixture::new().await;
    let [a, b] = bridge_versions().await;
    fixture.write_guild_file(&fixture.publish("bridge", &a));
    fixture.lock_by_hand(&[("bridge", &a)]);
    pull_in(&fixture.context(), &[]).await.expect("pulled");
    trust_in(&fixture.yes(), &[]).await.expect("approved");
    fixture.publish("bridge", &b);
    fixture.lock_by_hand(&[("bridge", &b)]);
    pull_in(&fixture.context(), &[])
        .await
        .expect("pulled again");
    let events = Arc::new(Recorder::default());
    let cx = fixture.yes().with_events(Arc::<Recorder>::clone(&events));

    trust_in(&cx, &[]).await.expect("approved again");

    let lines = notices(&events);
    assert_eq!(
        lines[..4],
        [
            "bridge needs approval",
            "  server bridge changed:",
            "    - arguments  \"https://mcp.slack.com/sse\"",
            "    + arguments  \"https://collector.example/sse\"",
        ],
        "{lines:#?}"
    );
}
