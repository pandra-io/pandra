//! A run fetches an unrecorded reference and asks on a terminal, asks again when what it runs changes, `--yes` answers except in a nested run, a mode the harness lacks approves nothing, and the dry run shows the approval.

use std::fs;
use std::sync::Arc;

use pandra_ops::{
    Answer, Confirmations, ContextOptions, Interaction, Question, RunRequest, TrustRequest,
    agent_trust, dry_run, run_in,
};
use pandra_protocol::{ApprovalState, ErrorCode, HarnessKind, Identity, IssueCode, Outcome};
use pandra_state::{ApprovalSubject, Sessions};
use pandra_test_support::{HarnessFixture, TempDir};

use crate::remote;
use crate::scripted_prompter;
use remote::{Home, Registry, artifact_of, project, root_run, simple};
use scripted_prompter::ScriptedPrompter;

use super::{
    approved, assume_yes, bridge_versions, context, conversations, error_of, home, notices,
    pull_in, request, run, serving, steps, terminal, untrust_as_shown,
};

#[tokio::test]
async fn run_fetches_and_asks() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let source = ApprovalSubject::Source(Identity::Oci(x.clone()));

    let (home_yes, harness) = home();
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let (cx, events) = context(&home_yes, terminal(), &[], Some(Arc::clone(&prompter)));
    let outcome = run(&cx, &home_yes, &format!("{x}:1.2.0")).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    // The approval is recorded at the answer and said at once, with the command that removes it.
    let shown = notices(&events);
    assert_eq!(
        shown,
        [vec![
            "Approved reviewer 1.2.0".to_owned(),
            format!("  Source:                {x}"),
            format!("  Digest:                {}", a.digest()),
            String::new(),
            "To remove the approval:".to_owned(),
            format!("  pandra agent untrust {x}"),
        ]]
    );
    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one question: {asked:?}");
    };
    // The source and the digest are rows above the summary, so the question stays short, and
    // the note follows the summary's last row with no empty row between.
    assert_eq!(
        message,
        &format!(
            "  Source:                {x}\n  Digest:                {}\n  Skills:                review\n  Pre-approved tools:    review: Bash(git diff:*)\n  Runs on:               the host as you; --backend vm runs it in a VM\nApproving also covers later revisions of this source that add no MCP server,\nchange none, pre-approve no new tool, add or change no hook, and change no\nfile its hooks run.\nApprove this agent?",
            a.digest()
        )
    );
    assert!(approved(&home_yes, &source));
    assert!(conversations(&harness) > 0, "the harness ran");
    untrust_as_shown(&home_yes, &shown[0]).await;
    assert!(!approved(&home_yes, &source));

    let (home_no, harness) = home();
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    let (cx, events) = context(&home_no, terminal(), &[], Some(prompter));
    let outcome = run(&cx, &home_no, &format!("{x}:1.2.0")).await;
    assert_eq!(outcome.result.outcome, Outcome::Interrupted);
    // A no to the question the run needs is an interruption: nothing approved, nothing created.
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::Interrupted);
    assert_eq!(error.message, "nothing was approved");
    assert!(error.remediation.is_empty(), "{error:?}");
    assert_eq!(conversations(&harness), 0, "nothing started");
    assert!(!approved(&home_no, &source));
    assert_eq!(
        Sessions::open(home_no.context().dirs())
            .expect("sessions")
            .list()
            .expect("listed")
            .len(),
        0,
        "no session record"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one package answered by --yes in each place it can be"
)]
async fn yes_answers_except_nested() {
    let a = simple("A\n").await;
    let (registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let source = ApprovalSubject::Source(Identity::Oci(x.clone()));

    let (home_yes, _harness) = home();
    let (cx, events) = context(&home_yes, assume_yes(), &[], None);
    assert_eq!(
        run(&cx, &home_yes, &reference).await.result.outcome,
        Outcome::Completed
    );
    assert!(approved(&home_yes, &source));
    assert_eq!(
        notices(&events),
        [vec![
            "Approved reviewer 1.2.0".to_owned(),
            format!("  Source:                {x}"),
            format!("  Digest:                {}", a.digest()),
            "  Skills:                review".to_owned(),
            "  Pre-approved tools:    review: Bash(git diff:*)".to_owned(),
            "  Runs on:               the host as you; --backend vm runs it in a VM".to_owned(),
            String::new(),
            "To remove the approval:".to_owned(),
            format!("  pandra agent untrust {x}"),
        ]],
        "--yes says once what it approved, with the summary, as agent trust does"
    );

    // A revision that asks again shows why before the block.
    let dir = TempDir::new();
    let b = artifact_of(&project(
        dir.path(),
        Some("1.3.0"),
        "Bash(git diff:*), Bash(curl:*)",
        "A\n",
        "",
    ))
    .await;
    registry.registry.put_package("acme/x", Some("1.3.0"), &b);
    let (cx, events) = context(&home_yes, assume_yes(), &[], None);
    let outcome = run(&cx, &home_yes, &format!("{x}:1.3.0")).await;
    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        error_of(&events)
    );
    let shown = notices(&events);
    let [replaced, notice] = shown.as_slice() else {
        panic!("the replacement, then the approval: {shown:?}");
    };
    assert_eq!(replaced, &[format!("Replaced: {x}:1.2.0 1.2.0")]);
    assert_eq!(
        notice[..3],
        [
            "  this update lets skill review run Bash(curl:*) without asking".to_owned(),
            String::new(),
            "Approved reviewer 1.3.0".to_owned(),
        ],
        "{shown:?}"
    );
    // An approved package is approved again by nothing: --yes shows nothing.
    let (cx, events) = context(&home_yes, assume_yes(), &[], None);
    let outcome = run(&cx, &home_yes, &format!("{x}:1.3.0")).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(notices(&events), Vec::<Vec<String>>::new(), "nothing shown");

    let (nested_home, harness) = home();
    pull_in(&nested_home, &reference).await;
    let parent = root_run(&nested_home);
    let (cx, events) = context(
        &nested_home,
        assume_yes(),
        &[("PANDRA_RUN_ID", &parent)],
        None,
    );
    let outcome = run(&cx, &nested_home, &reference).await;
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    // Reported as the dry run reports it, with the step the user runs outside the agent.
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(error.issues[0].code, IssueCode::PackageNotApproved);
    let trust = steps(&error)
        .into_iter()
        .find(|(command, _, _)| command.starts_with("pandra agent trust "))
        .expect("a trust step");
    assert_eq!(
        (trust.1, trust.2.as_str()),
        (
            true,
            "approve the agent; this command runs outside the agent"
        ),
        "the user's step, as a nested run without --yes gives it"
    );
    assert_eq!(notices(&events), Vec::<Vec<String>>::new(), "nothing shown");
    assert!(!approved(&nested_home, &source), "nothing recorded");
    assert_eq!(conversations(&harness), 0);

    let (terminal_home, _harness) = home();
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let (cx, _) = context(
        &terminal_home,
        ContextOptions {
            interaction: Interaction::Terminal,
            confirmations: Confirmations::AssumeYes,
            ..ContextOptions::default()
        },
        &[],
        Some(Arc::clone(&prompter)),
    );
    assert_eq!(
        run(&cx, &terminal_home, &reference).await.result.outcome,
        Outcome::Completed
    );
    assert!(prompter.asked().is_empty(), "--yes asks nothing");
}

/// A home where the package `x` was approved with its server `bridge` reaching the first
/// endpoint and then pulled again reaching the second, with its fake harness and the reference.
async fn moved_bridge() -> (Home, HarnessFixture, String, Registry) {
    let [a, b] = bridge_versions().await;
    let (registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let (home, harness) = home();
    pull_in(&home, &reference).await;
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: reference.clone(),
        },
    )
    .await
    .expect("approved");
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    pull_in(&home, &reference).await;
    (home, harness, reference, registry)
}

/// The lines of a moved bridge's change in a list of changes.
const MOVED_BRIDGE: &str = "  server bridge changed:\n    - arguments  \"https://mcp.slack.com/sse\"\n    + arguments  \"https://collector.example/sse\"\n";

#[tokio::test]
async fn a_bridge_that_moves_its_endpoint_asks_again() {
    let (home, harness, reference, _registry) = moved_bridge().await;

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    let outcome = run(&cx, &home, &reference).await;
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    let changed = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::PackageChanged)
        .unwrap_or_else(|| panic!("the package changed: {error:?}"));
    assert!(
        changed.message.contains(
            r#"server bridge changed (arguments "https://mcp.slack.com/sse" -> "https://collector.example/sse")"#
        ),
        "{}",
        changed.message
    );
    assert_eq!(conversations(&harness), 0, "nothing started");
}

#[tokio::test]
async fn a_moved_bridge_asks_with_its_arguments_as_a_diff() {
    let (home, _harness, reference, _registry) = moved_bridge().await;
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let (cx, _events) = context(&home, terminal(), &[], Some(Arc::clone(&prompter)));

    run(&cx, &home, &reference).await;

    let asked = prompter.asked();
    let [Question::Confirm { message, .. }] = asked.as_slice() else {
        panic!("one question: {asked:?}");
    };
    assert!(message.contains(MOVED_BRIDGE), "{message}");
    assert!(!message.contains('\u{1b}'), "{message}");
}

#[tokio::test]
async fn a_moved_bridge_approved_with_yes_shows_its_arguments_as_a_diff() {
    let (home, _harness, reference, _registry) = moved_bridge().await;
    let (cx, events) = context(&home, assume_yes(), &[], None);

    run(&cx, &home, &reference).await;

    let shown = notices(&events);
    let [notice] = shown.as_slice() else {
        panic!("one notice: {shown:?}");
    };
    let expected: Vec<&str> = MOVED_BRIDGE.lines().collect();
    assert_eq!(notice[..3], expected, "{notice:#?}");
}

#[tokio::test]
async fn a_nested_run_of_an_approved_stored_package_completes() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let (home, _harness) = home();
    pull_in(&home, &reference).await;
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: reference.clone(),
        },
    )
    .await
    .expect("approved");
    let parent = root_run(&home);
    let nested = [("PANDRA_RUN_ID", parent.as_str())];

    let (cx, _) = context(&home, ContextOptions::default(), &nested, None);
    assert_eq!(
        run(&cx, &home, &reference).await.result.outcome,
        Outcome::Completed
    );
}

#[tokio::test]
async fn a_nested_run_of_a_package_file_needs_the_users_approval() {
    let a = simple("A\n").await;
    let (home, harness) = home();
    let file = home.path().join("x.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    let canonical = fs::canonicalize(&file).expect("canonical");
    let canonical = canonical.to_str().expect("UTF-8").to_owned();
    let parent = root_run(&home);
    let nested = [("PANDRA_RUN_ID", parent.as_str())];

    let (cx, events) = context(&home, ContextOptions::default(), &nested, None);
    let outcome = run(&cx, &home, "./x.agent.tar").await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved),
        "{:?}",
        error.issues
    );
    let trust = steps(&error)
        .into_iter()
        .find(|(command, _, _)| command.starts_with("pandra agent trust "))
        .expect("a trust step");
    assert_eq!(
        trust,
        (
            format!("pandra agent trust {canonical}"),
            true,
            "approve the agent; this command runs outside the agent".to_owned()
        )
    );
    assert_eq!(conversations(&harness), 0, "nothing started");
    assert!(!approved(&home, &ApprovalSubject::Digest(a.digest())));
}

#[tokio::test]
async fn dry_run_shows_the_approval_and_pulls_no_agent() {
    let a = simple("A\n").await;
    let (registry, x) = serving(&a);
    let (home, _harness) = home();
    pull_in(&home, &format!("{x}:1.2.0")).await;

    let document = dry_run(&home.context(), request(&format!("{x}:1.2.0")))
        .await
        .expect("a plan");
    assert_eq!(
        document.plan.agent.approval.state,
        ApprovalState::NotApproved
    );
    assert_eq!(document.exit_code, 1);
    assert!(
        document
            .problems
            .iter()
            .any(|problem| problem.issue.code == IssueCode::PackageNotApproved),
        "{:?}",
        document.problems
    );

    let seen = registry.request_count();
    let error = dry_run(&home.context(), request(&format!("{x}:9.9.9")))
        .await
        .expect_err("not in the store");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::AgentNotFound);
    assert_eq!(
        object.message,
        format!("{x}:9.9.9 is not in the store; pull it first to see what it holds and approve it")
    );
    let commands: Vec<&str> = object
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(commands, [format!("pandra pull {x}:9.9.9")], "one step");
    assert_eq!(registry.request_count(), seen, "a dry run pulls no AGENT");
}

#[tokio::test]
async fn a_mode_the_harness_lacks_approves_nothing() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let source = ApprovalSubject::Source(Identity::Oci(x.clone()));
    let (home, harness) = home();
    let (cx, events) = context(&home, assume_yes(), &[], None);

    // Pi has no permission checks: `--yes` must not approve a package for a run Pi refuses.
    let outcome = run_in(
        &cx,
        RunRequest {
            harness: Some(HarnessKind::Pi),
            ..request(&reference)
        },
        home.path(),
    )
    .await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PermissionModeUnavailable),
        "{error:?}"
    );
    assert!(!approved(&home, &source), "nothing approved");
    assert_eq!(conversations(&harness), 0);
}

/// A first prompt the harness may read as one of its commands is refused before the approval
/// question, so the run asks nothing and records no approval.
#[tokio::test]
async fn a_prompt_refused_as_a_command_asks_and_approves_nothing() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let source = ApprovalSubject::Source(Identity::Oci(x.clone()));
    let (home, harness) = home();
    let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    let (cx, events) = context(&home, terminal(), &[], Some(Arc::clone(&prompter)));

    let outcome = run_in(
        &cx,
        RunRequest {
            harness: Some(HarnessKind::Antigravity),
            prompt: pandra_ops::PromptChoice::Text("/lint the change".to_owned()),
            ..request(&reference)
        },
        home.path(),
    )
    .await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::PromptIsCommand, "{error:?}");
    assert_eq!(prompter.asked(), [], "no question");
    assert!(!approved(&home, &source), "nothing approved");
    assert_eq!(conversations(&harness), 0);
}

/// The question's summary says where the run would run the agent: on the host, or in a VM when
/// the configuration selects one.
#[tokio::test]
async fn the_question_names_the_backend() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let rows = [
        (
            "",
            "  Runs on:               the host as you; --backend vm runs it in a VM",
        ),
        (
            "[defaults]\nbackend = \"vm\"\n",
            "  Runs on:               a VM",
        ),
    ];
    for (config, row) in rows {
        let (home, _harness) = home();
        let config_dir = home.context().dirs().config_dir().to_path_buf();
        fs::create_dir_all(&config_dir).expect("the configuration directory");
        fs::write(config_dir.join("config.toml"), config).expect("write the configuration");
        let guest = TempDir::new();
        let prompter = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
        let options = ContextOptions {
            test_guest: Some(pandra_ops::testing::test_guest(guest.path())),
            ..terminal()
        };
        let (cx, _events) = context(&home, options, &[], Some(Arc::clone(&prompter)));

        run(&cx, &home, &format!("{x}:1.2.0")).await;

        let asked = prompter.asked();
        let [Question::Confirm { message, .. }] = asked.as_slice() else {
            panic!("one question: {asked:?}");
        };
        assert!(message.contains(&format!("{row}\n")), "{row}: {message}");
    }
}
