//! `agent list` and the dry runs of a run and a resume report the same selection.

use std::fs;

use pandra_ops::{
    BuildOutput, BuildRequest, ContextOptions, LockfileMode, RunRequest, agent_ls, build, dry_run,
    dry_run_resume,
};
use pandra_protocol::{
    DryRunDocument, InstallationSource, IssueCode, LocalName, PlannedInstallation, SessionId,
    ValueOriginKind,
};
use pandra_test_support::HarnessFixture;

use super::{Fixture, request, resume_request, scenario};

/// Stores the project as `reviewer`, for `agent list`.
async fn store(f: &Fixture) {
    build(
        &f.cx(ContextOptions::default()),
        BuildRequest {
            project: None,
            output: BuildOutput::Store {
                name: Some(LocalName::try_new("reviewer").expect("a name")),
            },
            lockfile: LockfileMode::Frozen,
        },
    )
    .await
    .expect("build");
}

#[tokio::test]
async fn readiness_uses_the_same_selection() {
    let f = Fixture::new().await;
    store(&f).await;
    let ls = async |f: &Fixture| {
        let document = agent_ls(
            &f.cx(ContextOptions::default()),
            pandra_ops::ListScope::Held,
        )
        .await
        .expect("agent list");
        let entry = document.agents.into_iter().next().expect("one agent");
        let codes: Vec<IssueCode> = entry.blockers.iter().map(|issue| issue.code).collect();
        (entry.harness, entry.ready, codes)
    };

    // Nothing on PATH, one managed harness.
    let managed = f.managed("2.1.311", &scenario("2.1.311"));
    assert_eq!(ls(&f).await, (Some("claude-code".to_owned()), true, vec![]));
    fs::remove_dir_all(managed.path_dir()).expect("remove the installation");

    // A supported pin that a run would download.
    f.pin("2.1.311");
    assert_eq!(ls(&f).await, (Some("claude-code".to_owned()), true, vec![]));

    // An unsupported pin that a run would refuse.
    f.pin("2.1.100");
    assert_eq!(
        ls(&f).await,
        (None, false, vec![IssueCode::HarnessVersionUnsupported])
    );

    // Under manual downloads, a missing pin is missing, as the run reports it.
    f.config(
        "[harnesses]\ndownloads = \"manual\"\n\n[harnesses.claude-code]\nversion = \"2.1.100\"\n",
    );
    assert_eq!(
        ls(&f).await,
        (None, false, vec![IssueCode::HarnessVersionNotInstalled])
    );
    f.no_requests();
}

/// A session made by one run with the fake harness on `PATH`, which is then removed.
async fn session(f: &Fixture) -> SessionId {
    let path = f.on_path(&scenario("2.1.300"));
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(
        outcome.exit_code(),
        0,
        "{:?}",
        f.events.0.lock().expect("lock")
    );
    fs::remove_file(path.path_dir().join("claude")).expect("take claude off PATH");
    outcome.result.session_id.expect("a session")
}

/// The dry run of a run and of a resume of `session`, in that order.
async fn dry_runs(f: &Fixture, session: SessionId) -> [DryRunDocument; 2] {
    let cx = f.cx(ContextOptions::default());
    [
        dry_run(&cx, request()).await.expect("a run's plan"),
        dry_run_resume(&cx, resume_request(session))
            .await
            .expect("a resume's plan"),
    ]
}

fn codes(document: &DryRunDocument) -> Vec<IssueCode> {
    document
        .problems
        .iter()
        .map(|problem| problem.issue.code)
        .collect()
}

#[tokio::test]
async fn dry_run_shows_the_installation() {
    let f = Fixture::new().await;
    let session = session(&f).await;

    // A managed pin: the directory's version, with nothing started.
    let managed = f.managed("2.1.311", &scenario("2.1.311"));
    f.pin("2.1.311");
    for document in Box::pin(dry_runs(&f, session)).await {
        assert_eq!(
            document.plan.harness.installation,
            Some(PlannedInstallation {
                source: InstallationSource::Managed,
                path: managed
                    .path_dir()
                    .join("claude")
                    .to_string_lossy()
                    .into_owned(),
                version: Some("2.1.311".to_owned()),
            })
        );
        assert_eq!((document.exit_code, codes(&document)), (0, vec![]));
        assert!(
            !document
                .checked_at_start
                .contains(&"harness version support".to_owned()),
            "a managed version is known: {:?}",
            document.checked_at_start
        );
    }
    assert!(managed.invocations().is_empty(), "nothing started");
    fs::remove_dir_all(managed.path_dir()).expect("remove the installation");

    // A missing supported pin, automatic and online: the run would download it.
    for document in Box::pin(dry_runs(&f, session)).await {
        assert_eq!(document.plan.harness.installation, None);
        assert_eq!(document.plan.harness.version.as_deref(), Some("2.1.311"));
        assert_eq!(
            document.plan.harness.origin.kind,
            ValueOriginKind::Harness,
            "the pin's key is the origin"
        );
        assert!(
            document
                .checked_at_start
                .contains(&"downloads claude-code 2.1.311 at start".to_owned()),
            "{:?}",
            document.checked_at_start
        );
        assert_eq!((document.exit_code, codes(&document)), (0, vec![]));
    }

    // The options are still checked against the version the run would download.
    let with_provider = RunRequest {
        provider: Some("nope".to_owned()),
        ..request()
    };
    let document = dry_run(&f.cx(ContextOptions::default()), with_provider)
        .await
        .expect("a plan");
    assert_eq!(codes(&document), vec![IssueCode::ProviderUnsupported]);

    // A missing unsupported pin stays a problem.
    f.pin("2.1.100");
    for document in Box::pin(dry_runs(&f, session)).await {
        assert_eq!(
            (document.exit_code, codes(&document)),
            (1, vec![IssueCode::HarnessVersionUnsupported])
        );
        assert!(
            !document
                .checked_at_start
                .iter()
                .any(|item| item.starts_with("downloads")),
            "{:?}",
            document.checked_at_start
        );
    }

    // Nothing installed and nothing pinned.
    f.config("");
    for document in Box::pin(dry_runs(&f, session)).await {
        assert_eq!(
            (document.exit_code, codes(&document)),
            (1, vec![IssueCode::HarnessNotFound])
        );
    }

    // A pinned path: its version is not read.
    let pinned_dir = f.temp.path().join("pinned");
    fs::create_dir(&pinned_dir).expect("create the pinned directory");
    let pinned = HarnessFixture::install(&pinned_dir, &scenario("2.1.300"));
    let program = pinned_dir.join("claude");
    f.config(&format!(
        "[harnesses.claude-code]\npath = \"{}\"\n",
        program.display()
    ));
    for document in Box::pin(dry_runs(&f, session)).await {
        assert_eq!(
            document.plan.harness.installation,
            Some(PlannedInstallation {
                source: InstallationSource::PinnedPath,
                path: program.to_string_lossy().into_owned(),
                version: None,
            })
        );
    }
    assert!(pinned.invocations().is_empty(), "no --version");
    f.no_requests();
}
