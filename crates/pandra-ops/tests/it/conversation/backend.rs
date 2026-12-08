//! An endpoint on a backend this version cannot start.

use std::sync::Arc;

use pandra_ops::{
    BuildOutput, BuildRequest, Confirmations, ContextOptions, EndpointRequest, LockfileMode,
    RunOptions, VmOptions, build, resolve_endpoint_in,
};
use pandra_protocol::{Backend, ErrorCode, Event, IssueCode};

use super::endpoint_request;
use crate::common::Recorder;
use crate::common::runs::RunFixture;

/// An endpoint whose backend rules the run out refuses before it asks for approval, so `--yes`
/// records nothing: the VM backend, and a VM option on the host.
#[tokio::test]
async fn an_unavailable_backend_approves_nothing() {
    let f = RunFixture::new().await;
    build(
        &f.context(&[]),
        BuildRequest {
            project: None,
            output: BuildOutput::File(f.project().join("r.agent.tar")),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("the project builds");
    let events = Arc::new(Recorder::default());
    let options = ContextOptions {
        confirmations: Confirmations::AssumeYes,
        ..ContextOptions::default()
    };
    let cx = f
        .context_with(options, &[])
        .with_events(Arc::<Recorder>::clone(&events));
    let mut rows = vec![(
        "--cpus on the host",
        RunOptions {
            vm: VmOptions {
                cpus: Some(2),
                memory: None,
                ..VmOptions::default()
            },
            ..RunOptions::default()
        },
        ErrorCode::UsageError,
        Vec::new(),
    )];
    // Another platform can run a VM, or names another reason.
    if cfg!(target_os = "linux") {
        rows.push((
            "the vm backend",
            RunOptions {
                backend: Some(Backend::Vm),
                ..RunOptions::default()
            },
            ErrorCode::PreflightFailed,
            vec![IssueCode::BackendUnsupported],
        ));
    }
    for (name, options, code, issues) in rows {
        let request = EndpointRequest {
            reference: "./r.agent.tar".to_owned(),
            options,
            ..endpoint_request()
        };

        let error = resolve_endpoint_in(&cx, request, f.temp.path())
            .await
            .expect_err("refused")
            .to_error_object();

        let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
        assert_eq!((error.code, codes), (code, issues), "{name}");
        assert!(events.events().is_empty(), "{name}: {:?}", events.events());
    }
    let unapproved = resolve_endpoint_in(
        &f.context(&[]),
        EndpointRequest {
            reference: "./r.agent.tar".to_owned(),
            ..endpoint_request()
        },
        f.temp.path(),
    )
    .await
    .expect_err("still unapproved")
    .to_error_object();
    assert!(
        unapproved
            .issues
            .iter()
            .any(|issue| issue.code == IssueCode::PackageNotApproved),
        "{unapproved:?}"
    );
}

/// An endpoint's approval names the backend `--backend` gives over the configuration's.
#[tokio::test]
async fn the_approval_names_the_flags_backend() {
    let f = RunFixture::new().await;
    f.configure("[defaults]\nbackend = \"vm\"\n");
    build(
        &f.context(&[]),
        BuildRequest {
            project: None,
            output: BuildOutput::File(f.project().join("r.agent.tar")),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("the project builds");
    let events = Arc::new(Recorder::default());
    let cx = f
        .context_with(
            ContextOptions {
                confirmations: Confirmations::AssumeYes,
                ..ContextOptions::default()
            },
            &[],
        )
        .with_events(Arc::<Recorder>::clone(&events));
    let request = EndpointRequest {
        reference: "./r.agent.tar".to_owned(),
        options: RunOptions {
            backend: Some(Backend::Host),
            ..RunOptions::default()
        },
        ..endpoint_request()
    };

    resolve_endpoint_in(&cx, request, f.temp.path())
        .await
        .expect("approved and resolved");

    let notice: Vec<String> = events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice(lines) => Some(lines),
            _ => None,
        })
        .flatten()
        .filter(|line| line.starts_with("  Runs on:"))
        .collect();
    assert_eq!(
        notice,
        ["  Runs on:               the host as you; --backend vm runs it in a VM"]
    );
}

/// `--backend vm` is refused before the reference is resolved, so the refusal is not hidden
/// behind the reference's error.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_flag_is_refused_before_the_reference() {
    let f = RunFixture::new().await;
    let request = EndpointRequest {
        reference: "missing-agent".to_owned(),
        options: RunOptions {
            backend: Some(Backend::Vm),
            ..RunOptions::default()
        },
        ..endpoint_request()
    };

    let error = resolve_endpoint_in(&f.context(&[]), request, f.temp.path())
        .await
        .expect_err("refused")
        .to_error_object();

    let codes: Vec<IssueCode> = error.issues.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::BackendUnsupported], "{error:?}");
}
