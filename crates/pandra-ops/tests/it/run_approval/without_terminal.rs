//! Without a terminal a run stops with the steps that approve it, and a package file is approved by its digest.

use std::fs;

use pandra_ops::{ContextOptions, TrustRequest, agent_trust};
use pandra_protocol::{ErrorCode, Identity, IssueCode, Outcome};
use pandra_state::{ApprovalSubject, PackageApproval, Sessions, Store};
use pandra_test_support::TempDir;

use crate::remote;
use remote::{artifact_of, project, root_run, simple};

use super::{
    approved, assume_yes, context, conversations, error_of, home, notices, pull_in, run, serving,
    steps, untrust_as_shown,
};

#[tokio::test]
async fn non_interactive_remediation() {
    let a = simple("A\n").await;
    let dir = TempDir::new();
    let b = artifact_of(&project(
        dir.path(),
        Some("1.2.0"),
        "Bash(git diff:*)",
        "A\n",
        "\n[mcp-servers.slack]\nurl = \"https://slack.example/mcp\"\n",
    ))
    .await;
    let (registry, x) = serving(&a);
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
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    pull_in(&home, &reference).await;

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    let outcome = run(&cx, &home, &reference).await;
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    assert_eq!(error.code, ErrorCode::PreflightFailed);
    assert_eq!(error.issues[0].code, IssueCode::PackageChanged);
    let pinned = format!("{x}@{}", b.digest());
    assert!(
        error.issues[0].message.starts_with(&format!(
            "{pinned} changed since it was approved: server slack was added"
        )),
        "{}",
        error.issues[0].message
    );
    let steps = steps(&error);
    assert_eq!(
        steps[0],
        (
            format!("pandra agent inspect {pinned}"),
            false,
            "show what the agent contains".to_owned()
        )
    );
    assert_eq!(
        steps[1],
        (
            format!("pandra agent trust {pinned}"),
            true,
            "approve the agent, and later revisions that keep its MCP servers and hooks and pre-approve no new tool"
                .to_owned()
        )
    );
    let last = steps.last().expect("a last step");
    assert!(
        last.0.starts_with(&format!("pandra run {pinned} ")) && last.0.contains("--prompt"),
        "{last:?}"
    );

    // Nested, the trust step says it runs outside the agent.
    let parent = root_run(&home);
    let (cx, events) = context(
        &home,
        ContextOptions::default(),
        &[("PANDRA_RUN_ID", &parent)],
        None,
    );
    run(&cx, &home, &reference).await;
    let error = error_of(&events).expect("an error");
    assert_eq!(
        error.remediation[1].description,
        "approve the agent; this command runs outside the agent"
    );
}

#[tokio::test]
async fn package_files_are_checked_by_digest() {
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    let (home, harness) = home();
    let file = home.path().join("x.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    let canonical = fs::canonicalize(&file).expect("canonical");
    let canonical = canonical.to_str().expect("UTF-8").to_owned();

    // A package file approved by a run is removed by its canonical path, which resolves to the
    // digest the approval names.
    let (cx, events) = context(&home, assume_yes(), &[], None);
    run(&cx, &home, "./x.agent.tar").await;
    let shown = notices(&events);
    assert_eq!(
        shown,
        [vec![
            "Approved reviewer 1.2.0".to_owned(),
            format!("  Digest:                {}", a.digest()),
            "  Skills:                review".to_owned(),
            "  Pre-approved tools:    review: Bash(git diff:*)".to_owned(),
            "  Runs on:               the host as you; --backend vm runs it in a VM".to_owned(),
            String::new(),
            "To remove the approval:".to_owned(),
            format!("  pandra agent untrust {canonical}"),
        ]]
    );
    untrust_as_shown(&home, &shown[0]).await;
    assert!(!approved(&home, &ApprovalSubject::Digest(a.digest())));

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    run(&cx, &home, "./x.agent.tar").await;
    let error = error_of(&events).expect("an error");
    let issue = error
        .issues
        .iter()
        .find(|issue| issue.code == IssueCode::PackageNotApproved)
        .expect("not approved");
    assert_eq!(
        issue.details.as_ref().expect("details")["agent"],
        canonical.as_str()
    );
    // The step promises no later revision: a file's approval covers its digest only.
    let trust = steps(&error)
        .into_iter()
        .find(|(command, _, _)| command.starts_with("pandra agent trust "))
        .expect("a trust step");
    assert_eq!(
        trust.2,
        "approve this package only; a package that differs needs approval again"
    );

    agent_trust(
        &home.context(),
        TrustRequest {
            reference: "./x.agent.tar".to_owned(),
        },
    )
    .await
    .expect("approved");
    let (cx, _) = context(&home, ContextOptions::default(), &[], None);
    let outcome = run(&cx, &home, "./x.agent.tar").await;
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let session = outcome.result.session_id.expect("a session");
    let record = Sessions::open(home.context().dirs())
        .expect("sessions")
        .read(&session)
        .expect("read")
        .expect("a record");
    assert_eq!(
        record.agent.identity,
        Identity::LocalPath(canonical.clone())
    );
    assert_eq!(record.agent.package_digest, a.digest());
    assert_eq!(record.agent.approval, PackageApproval::Digest);
    assert!(
        Store::read_only(home.context().dirs())
            .names()
            .expect("names")
            .iter()
            .next()
            .is_none(),
        "no local name"
    );
    let ran = conversations(&harness);

    fs::write(
        &file,
        pandra_package::write_package_file(&b, None).expect("file"),
    )
    .expect("file");
    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    run(&cx, &home, "./x.agent.tar").await;
    assert!(
        error_of(&events)
            .expect("an error")
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved)
    );
    assert_eq!(conversations(&harness), ran, "a changed file asks again");
}

/// A run on a backend this machine cannot start asks nothing, so `--yes` approves nothing.
// Another platform can run a VM, or names another reason.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unavailable_backend_approves_nothing() {
    let rows = [(
        "a machine without the VM",
        assume_yes(),
        pandra_protocol::InteractionMode::Headless,
        IssueCode::BackendUnsupported,
    )];
    for (name, options, interaction, code) in rows {
        let a = simple("A\n").await;
        let (home, harness) = home();
        let file = home.path().join("x.agent.tar");
        fs::write(
            &file,
            pandra_package::write_package_file(&a, None).expect("file"),
        )
        .expect("file");
        let (cx, events) = context(&home, options, &[], None);
        let request = pandra_ops::RunRequest {
            interaction,
            options: pandra_ops::RunOptions {
                backend: Some(pandra_protocol::Backend::Vm),
                ..pandra_ops::RunOptions::default()
            },
            ..super::request("./x.agent.tar")
        };

        pandra_ops::run_in(&cx, request, home.path()).await;

        let error = error_of(&events).expect("an error");
        let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
        assert_eq!(codes, [code], "{name}");
        assert_eq!(notices(&events), Vec::<Vec<String>>::new(), "{name}");
        assert!(
            !approved(&home, &ApprovalSubject::Digest(a.digest())),
            "{name}"
        );
        assert_eq!(conversations(&harness), 0, "{name}");
    }
}
