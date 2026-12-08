//! What `inspect` reports of a base, and a dry run that fetches one.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use crate::common::Fixture;
use pandra_fs::NetworkMode;
use pandra_ops::{
    BuildOutput, BuildRequest, InspectForm, InspectRequest, LockfileMode, RunRequest,
    agent_inspect, agent_ls, build, dry_run,
};
use pandra_project::LockMode;
use pandra_protocol::{BasePartKind, ErrorCode, HarnessKind, HookSummary, PartFate};

use super::{
    add_base, fresh_home, git_base, locked_digest, part, reviewer_in_repository, store_files,
    write_project,
};

#[tokio::test]
async fn inspect_reports_the_base() {
    let fixture = Fixture::new();
    let base = fixture.root.path().join("base");
    write_project(
        &base,
        "reviewer",
        "\n[[hooks]]\nevent = \"Stop\"\ncommand = \"hooks/deny.sh\"\n",
        &["triage", "review"],
    );
    fs::create_dir(base.join("hooks")).expect("create hooks/");
    fs::write(base.join("hooks/deny.sh"), "#!/bin/sh\n").expect("write the hook");
    fs::set_permissions(
        base.join("hooks/deny.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("make the hook executable");
    write_project(
        &fixture.project(),
        "mine",
        "\n[base]\npath = \"../base\"\n",
        &["review"],
    );
    let base_build = build(
        &fixture.context_at(NetworkMode::Offline, base),
        BuildRequest {
            project: None,
            output: BuildOutput::File(fixture.root.path().join("base.pandra")),
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("the base builds");

    let document = agent_inspect(
        &fixture.context(NetworkMode::Offline),
        InspectRequest {
            form: InspectForm::Json,
            reference: ".".to_owned(),
        },
    )
    .await
    .expect("inspected");

    let report = document.base.expect("the base's report");
    assert_eq!(report.digest, base_build.package.package_digest);
    assert_eq!(
        part(&report, BasePartKind::Skill, Some("triage")).fate,
        PartFate::Inherited
    );
    assert_eq!(
        part(&report, BasePartKind::Skill, Some("review")).fate,
        PartFate::Replaced
    );
    let hook = part(&report, BasePartKind::Hook, None);
    assert_eq!(
        (hook.hook.as_ref(), hook.fate),
        (
            Some(&HookSummary {
                event: "Stop".to_owned(),
                matcher: None,
                runs: "hooks/agents/reviewer/deny.sh".to_owned(),
                plugin: None,
            }),
            PartFate::Inherited
        )
    );
}

#[tokio::test]
async fn a_dry_run_fetches_and_keeps_its_base() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    let home = fresh_home(&fixture, "fresh");
    let cx = fixture.context_with(NetworkMode::Online, home.clone());
    let offline = fixture.context_with(NetworkMode::Offline, home);
    let request = RunRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..crate::common::runs::request()
    };

    let error = dry_run(&offline, request.clone())
        .await
        .expect_err("the base needs fetching");
    assert_eq!(error.code(), ErrorCode::OfflineUnavailable);
    assert_eq!(
        error.to_error_object().message,
        format!(
            "{}//agents/reviewer needs fetching, and --offline forbids it",
            fixture.git_url()
        )
    );
    assert_eq!(store_files(&cx), (BTreeMap::new(), BTreeMap::new()));

    dry_run(&cx, request.clone())
        .await
        .expect("the dry run fetches the base");
    let (packages, records) = store_files(&cx);
    assert_ne!(packages, BTreeMap::new(), "the base's package is kept");
    assert_ne!(records, BTreeMap::new(), "the base's reference is recorded");
    dry_run(&offline, request)
        .await
        .expect("the kept base serves an offline dry run");
}

#[tokio::test]
async fn a_base_that_cannot_be_fetched_is_named_by_its_source() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(
        &fixture.project(),
        "mine",
        &git_base(&fixture, "agents/reviewer", "tag = \"reviewer-v1\""),
        &[],
    );
    fixture.lock(LockMode::Sync).await.expect("locked");
    // The server no longer has the repository.
    let remote = fixture.root.path().join("remote");
    std::fs::rename(remote.join("skills"), remote.join("moved")).expect("move the repository");
    let cx = fixture.context_with(NetworkMode::Online, fresh_home(&fixture, "fresh"));
    let request = RunRequest {
        harness: Some(HarnessKind::ClaudeCode),
        ..crate::common::runs::request()
    };

    let error = dry_run(&cx, request).await.expect_err("unreachable");

    assert_eq!(error.code(), ErrorCode::SourceUnreachable, "{error}");
    let message = error.to_error_object().message;
    let named = format!("cannot fetch {}//agents/reviewer: ", fixture.git_url());
    assert!(message.starts_with(&named), "{message}");
}

#[tokio::test]
async fn a_listed_base_can_be_inspected() {
    let fixture = Fixture::new();
    reviewer_in_repository(&fixture);
    write_project(&fixture.project(), "mine", "", &[]);
    add_base(
        &fixture,
        &format!("{}//agents/reviewer@reviewer-v1", fixture.git_url()),
    )
    .await
    .expect("added");
    let cx = fixture.context(NetworkMode::Offline);
    let listed = agent_ls(&cx, pandra_ops::ListScope::All)
        .await
        .expect("listed")
        .agents;
    let [entry] = listed.as_slice() else {
        panic!("one row: {listed:?}");
    };

    let document = agent_inspect(
        &cx,
        InspectRequest {
            form: InspectForm::Json,
            reference: entry.reference.clone(),
        },
    )
    .await
    .expect("inspected");

    assert_eq!(document.agent.package_digest, locked_digest(&fixture));
}
