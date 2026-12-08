//! A resume asks again once its approval is gone, keeps the approval it was created with, and prints steps that approve it.

use std::fs;
use std::sync::Arc;

use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    ContextOptions, InspectForm, InspectRequest, TrustRequest, UntrustRequest, agent_inspect,
    agent_trust, agent_untrust,
};
use pandra_protocol::{ApprovalState, ErrorObject, Identity, IssueCode, Outcome};
use pandra_state::ApprovalSubject;

use crate::remote;
use remote::{Home, project, simple};

use super::{
    approved, assume_yes, context, conversations, error_of, home, notices, pull_in, resume, run,
    serving, untrust_as_shown,
};

#[tokio::test]
async fn resume_asks_again_once_the_approval_is_gone() {
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let (home, harness) = home();
    let (cx, _) = context(&home, assume_yes(), &[], None);
    let outcome = run(&cx, &home, &reference).await;
    let session = outcome.result.session_id.expect("a session");
    agent_untrust(
        &home.context(),
        UntrustRequest {
            reference: x.clone(),
        },
    )
    .await
    .expect("untrusted");
    let before = conversations(&harness);

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    let resumed = resume(&cx, &home, &session.to_string()).await;

    assert_eq!(resumed.result.outcome, Outcome::Failed);
    let error = error_of(&events).expect("an error");
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved),
        "{error:?}"
    );
    // The session records its package, so resuming it again unchanged is no step.
    let last = error.remediation.last().expect("a last step");
    assert!(
        last.command
            .as_deref()
            .unwrap_or_default()
            .starts_with("pandra agent trust "),
        "{last:?}"
    );
    assert_eq!(conversations(&harness), before, "nothing started");
}

#[tokio::test]
async fn resume_of_a_package_only_sessions_keep_takes_the_printed_trust_step() {
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    let (registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let (home, _harness) = home();
    let (cx, _) = context(&home, assume_yes(), &[], None);
    let session = run(&cx, &home, &reference)
        .await
        .result
        .session_id
        .expect("a session");
    // The tag moves on, so only the session keeps A, and the source's approval goes.
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    pull_in(&home, &reference).await;
    agent_untrust(&home.context(), UntrustRequest { reference: x })
        .await
        .expect("untrusted");

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    resume(&cx, &home, &session.to_string()).await;
    let error = error_of(&events).expect("not approved");
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: step_reference(&error, "pandra agent trust "),
        },
    )
    .await
    .expect("the printed step approves");

    let (cx, _) = context(&home, ContextOptions::default(), &[], None);
    let resumed = resume(&cx, &home, &session.to_string()).await;
    assert_eq!(resumed.result.outcome, Outcome::Completed);
}

#[tokio::test]
async fn resume_of_a_package_several_identities_hold() {
    let a = simple("A\n").await;
    let b = simple("B\n").await;
    let (registry, x) = serving(&a);
    let reference = format!("{x}:1.2.0");
    let (home, _harness) = home();
    let (cx, _) = context(&home, assume_yes(), &[], None);
    let session = run(&cx, &home, &reference)
        .await
        .result
        .session_id
        .expect("a session")
        .to_string();
    let file = home.path().join("copy.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    pandra_ops::agent_load(
        &home.context(),
        pandra_ops::LoadRequest {
            file,
            name: Some("copy".parse().expect("a name")),
        },
    )
    .await
    .expect("loaded");
    resume_completes(&home, &session).await;

    // The source's approval goes: the printed steps name the source it was created from, which
    // still holds the package, and approve that source again.
    let untrust = || async {
        agent_untrust(
            &home.context(),
            UntrustRequest {
                reference: x.clone(),
            },
        )
        .await
        .expect("untrusted");
    };
    untrust().await;
    printed_steps_approve(&home, &session, &format!("{x}@{}", a.digest())).await;
    resume_completes(&home, &session).await;

    // The tag moves on, so only the loaded name holds the package: the steps name it instead.
    registry.registry.put_package("acme/x", Some("1.2.0"), &b);
    pull_in(&home, &reference).await;
    untrust().await;
    printed_steps_approve(&home, &session, &format!("copy@{}", a.digest())).await;
    resume_completes(&home, &session).await;
}

/// Resumes `session` without a terminal and expects it to complete.
async fn resume_completes(home: &Home, session: &str) {
    let (cx, _) = context(home, ContextOptions::default(), &[], None);
    let resumed = resume(&cx, home, session).await;
    assert_eq!(
        resumed.result.outcome,
        Outcome::Completed,
        "the resume runs"
    );
}

/// Resumes `session` without a terminal, expects the steps to name `pinned`, and runs the printed
/// inspect and trust steps as given.
async fn printed_steps_approve(home: &Home, session: &str, pinned: &str) {
    let (cx, events) = context(home, ContextOptions::default(), &[], None);
    resume(&cx, home, session).await;
    let error = error_of(&events).expect("not approved");
    let inspect = step_reference(&error, "pandra agent inspect ");
    assert_eq!(inspect, pinned, "the steps name this reference");
    agent_inspect(
        &home.context(),
        InspectRequest {
            reference: inspect,
            form: InspectForm::Json,
        },
    )
    .await
    .expect("the printed inspect step");
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: step_reference(&error, "pandra agent trust "),
        },
    )
    .await
    .expect("the printed trust step");
}

#[tokio::test]
async fn resume_keeps_the_approval_it_was_created_with() {
    let a = simple("A\n").await;
    let (home, harness) = home();
    let file = home.path().join("x.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    pandra_ops::agent_load(
        &home.context(),
        pandra_ops::LoadRequest {
            file,
            name: Some("copy".parse().expect("a name")),
        },
    )
    .await
    .expect("loaded");
    let (cx, _) = context(&home, assume_yes(), &[], None);
    let session = run(&cx, &home, "copy")
        .await
        .result
        .session_id
        .expect("a session");
    // The name moves to a build, and the loaded package loses its approval.
    let dir = project(home.path(), Some("1.0.0"), "Read", "Built.\n", "");
    let builder = ContextBuilder::new(dir)
        .vars(home.vars())
        .clock(Arc::new(remote::FixedClock))
        .build()
        .expect("HOME is set");
    pandra_ops::build(
        &builder,
        pandra_ops::BuildRequest {
            project: None,
            output: pandra_ops::BuildOutput::Store {
                name: Some("copy".parse().expect("a name")),
            },
            lockfile: pandra_ops::LockfileMode::Frozen,
        },
    )
    .await
    .expect("built");
    agent_untrust(
        &home.context(),
        UntrustRequest {
            reference: a.digest().to_string(),
        },
    )
    .await
    .expect("untrusted");
    let before = conversations(&harness);

    let (cx, events) = context(&home, ContextOptions::default(), &[], None);
    resume(&cx, &home, &session.to_string()).await;

    let error = error_of(&events).expect("the loaded package asks again");
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved),
        "{error:?}"
    );
    assert_eq!(conversations(&harness), before);

    // The printed inspect step shows the package as not approved.
    let inspected = agent_inspect(
        &home.context(),
        InspectRequest {
            form: InspectForm::Json,
            reference: step_reference(&error, "pandra agent inspect "),
        },
    )
    .await
    .expect("the printed step inspects");
    assert_eq!(inspected.agent.approval.state, ApprovalState::NotApproved);

    // The printed trust step works as given, and the resume then runs.
    agent_trust(
        &home.context(),
        TrustRequest {
            reference: step_reference(&error, "pandra agent trust "),
        },
    )
    .await
    .expect("the printed step approves");
    let (cx, _) = context(&home, ContextOptions::default(), &[], None);
    let resumed = resume(&cx, &home, &session.to_string()).await;
    assert_eq!(resumed.result.outcome, Outcome::Completed);
}

/// The reference of the remediation step of `error` whose command starts with `command`.
fn step_reference(error: &ErrorObject, command: &str) -> String {
    error
        .remediation
        .iter()
        .find_map(|step| {
            step.command
                .as_deref()
                .unwrap_or_default()
                .strip_prefix(command)
        })
        .unwrap_or_else(|| panic!("a step {command}"))
        .to_owned()
}

#[tokio::test]
async fn a_resumed_digest_approval_never_shows_a_step_that_removes_another() {
    // A session from a package file is approved by its digest; the same bytes are also pulled and
    // approved under a remote identity, which `agent untrust sha256:...` must leave alone.
    let a = simple("A\n").await;
    let (_registry, x) = serving(&a);
    let (home, _harness) = home();
    let file = home.path().join("x.agent.tar");
    fs::write(
        &file,
        pandra_package::write_package_file(&a, None).expect("file"),
    )
    .expect("file");
    let (cx, _) = context(&home, assume_yes(), &[], None);
    let session = run(&cx, &home, "./x.agent.tar")
        .await
        .result
        .session_id
        .expect("a session")
        .to_string();
    let reference = format!("{x}:1.2.0");
    pull_in(&home, &reference).await;
    agent_trust(&home.context(), TrustRequest { reference })
        .await
        .expect("the source is approved");
    let digest = ApprovalSubject::Digest(a.digest());
    let source = ApprovalSubject::Source(Identity::Oci(x.clone()));
    agent_untrust(
        &home.context(),
        UntrustRequest {
            reference: "./x.agent.tar".to_owned(),
        },
    )
    .await
    .expect("the digest approval goes");
    assert!(!approved(&home, &digest) && approved(&home, &source));

    let (cx, events) = context(&home, assume_yes(), &[], None);
    let resumed = resume(&cx, &home, &session).await;
    assert_eq!(resumed.result.outcome, Outcome::Completed);
    assert!(approved(&home, &digest), "--yes approved the digest again");
    let shown = notices(&events);
    let [notice] = shown.as_slice() else {
        panic!("one notice: {shown:?}");
    };
    assert_eq!(
        notice[..2],
        [
            "Approved reviewer 1.2.0".to_owned(),
            format!("  Digest:                {}", a.digest())
        ]
    );
    // The bare digest names the digest's own approval, so the step removes exactly that one.
    assert_eq!(
        notice[notice.len() - 3..notice.len() - 1],
        [String::new(), "To remove the approval:".to_owned()],
        "{notice:?}"
    );
    untrust_as_shown(&home, notice).await;
    assert!(
        !approved(&home, &digest),
        "the step removed the digest's approval"
    );
    assert!(
        approved(&home, &source),
        "the source's approval is untouched: {notice:?}"
    );
}
