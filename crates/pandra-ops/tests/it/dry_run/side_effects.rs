//! A dry run starts, writes, and creates nothing, nested or not.

use std::fs;
use std::path::Path;

use pandra_ops::{
    BuildOutput, BuildRequest, LockfileMode, RunRequest, WorkspaceChoice, build, dry_run,
    dry_run_resume, run_in,
};
use pandra_protocol::{ErrorCode, InteractionMode, IssueCode, LocalName, Outcome, SessionName};
use pandra_test_support::{HttpResponse, TempDir, TlsServer};

use super::{Fixture, config, request, resume_request, tree};
use crate::common::bundle;

#[tokio::test]
async fn dry_run_starts_nothing() {
    let server = TlsServer::start(|_| HttpResponse::new(200));
    let marker = TempDir::new();
    let marker = marker.path().join("read");
    let command = format!("touch {}; printf v", marker.display());
    let f = Fixture::new(&config(&command, &server.url(""))).await;
    let workspace = f.temp.path().join("not-yet");

    let document = dry_run(
        &f.cx,
        RunRequest {
            workspace: WorkspaceChoice::Directory(workspace.clone()),
            name: Some(SessionName::try_new("pr-12").expect("a name")),
            ..request()
        },
    )
    .await
    .expect("a plan");

    assert_eq!(f.harness.invocations(), [], "the harness was started");
    for dir in ["sessions", "workspaces", "tmp"] {
        assert!(!f.data_dir().join(dir).exists(), "{dir} was created");
    }
    assert!(!workspace.exists(), "the workspace was created");
    assert!(!marker.exists(), "a secret store was read");
    assert_eq!(server.requests(), [], "a request was sent");
    assert_eq!(document.plan.credentials[0].secret.name, "k");
    assert!(
        document
            .checked_at_start
            .contains(&"secret values".to_owned())
    );
    let codes: Vec<IssueCode> = document.problems.iter().map(|p| p.issue.code).collect();
    assert_eq!(
        codes,
        [IssueCode::WorkspaceNotFound],
        "the missing workspace is a problem"
    );
}

/// Every path below `dir`, files included, relative to it and sorted.
fn paths(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("read a directory") {
            let path = entry.expect("an entry").path();
            found.push(path.strip_prefix(dir).expect("below").display().to_string());
            if path.is_dir() && !path.is_symlink() {
                pending.push(path);
            }
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn a_bundled_server_s_plan_keeps_and_starts_nothing() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let project = f.temp.path().join("reviewer");
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(&bundle::notes(&project, "binary"));
    fs::write(&definition, &text).expect("write pandra.toml");
    let started = f.temp.path().join("started");
    // A redirection, since the fixture's `PATH` holds only the fake harness.
    fs::write(
        project.join("servers/notes/bin/notes"),
        format!("#!/bin/sh\n: > '{}'\n", started.display()),
    )
    .expect("write the server");
    let before = paths(f.temp.path());

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    let servers: Vec<&str> = document
        .plan
        .mcp_servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    assert_eq!(servers, ["notes"], "the server was planned");
    assert_eq!(document.exit_code, 0, "{:?}", document.problems);
    assert_eq!(f.harness.invocations(), [], "the harness was started");
    assert!(!started.exists(), "the server was started");
    // A build kept in the store, a generation written, a session recorded, or a workspace made.
    assert_eq!(paths(f.temp.path()), before);
    assert_eq!(
        fs::read_to_string(&definition).expect("read pandra.toml"),
        text
    );
}

#[tokio::test]
async fn replace_without_instructions_is_listed_and_starts_nothing() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let project = f.temp.path().join("reviewer");
    fs::write(project.join("pandra.toml"), "name = \"reviewer\"\n")
        .expect("write a definition without instructions");
    let identity = fs::canonicalize(&project).expect("canonical");
    fs::write(
        f.temp.path().join("config.toml"),
        format!(
            "{}\n[agents.\"{}\"]\ninstructions-mode = \"replace\"\n",
            config("printf v", "https://gw.example"),
            identity.display()
        ),
    )
    .expect("write the configuration");

    let document = dry_run(&f.cx, request()).await.expect("a plan");

    assert!(
        document
            .problems
            .iter()
            .any(|problem| problem.issue.code == IssueCode::InstructionsMissing),
        "{:?}",
        document.problems
    );
    assert_eq!(f.harness.invocations(), [], "the harness was started");
    for dir in ["sessions", "workspaces", "tmp"] {
        assert!(!f.data_dir().join(dir).exists(), "{dir} was created");
    }
}

#[tokio::test]
async fn a_tui_plan_leaves_the_harness_version_to_the_start() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;

    let document = dry_run(
        &f.cx,
        RunRequest {
            interaction: InteractionMode::Tui,
            ..request()
        },
    )
    .await
    .expect("a plan");

    // The program on `PATH` was not run for its version, which decides whether it has the TUI.
    assert_eq!(f.harness.invocations(), [], "the harness was started");
    assert_eq!(
        document.problems,
        [],
        "no version was assumed to refuse the TUI"
    );
    assert!(
        document
            .checked_at_start
            .contains(&"harness version support".to_owned()),
        "the version is left to the start: {:?}",
        document.checked_at_start
    );
    assert_eq!(document.exit_code, 0);
}

#[tokio::test]
async fn planning_creates_no_directory() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let named = || RunRequest {
        reference: "reviewer".to_owned(),
        ..request()
    };
    // A machine that has stored nothing yet.
    let before = tree(f.data_dir());
    let error = dry_run(&f.cx, named())
        .await
        .expect_err("no such name")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::AgentNotFound);
    assert_eq!(tree(f.data_dir()), before);

    // A data directory that holds only some of the directories a run creates.
    build(
        &f.cx,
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
    let outcome = run_in(&f.cx, named(), f.temp.path()).await;
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    let session = outcome.result.session_id.expect("a session");
    for dir in ["locks", "tmp", "sockets", "store/references"] {
        let dir = f.data_dir().join(dir);
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("remove the directory");
        }
    }
    let before = tree(f.data_dir());
    dry_run(&f.cx, named()).await.expect("a plan");
    assert_eq!(tree(f.data_dir()), before, "the plan of a run");
    dry_run_resume(&f.cx, resume_request(&session.to_string()))
        .await
        .expect("a resume plan");
    assert_eq!(tree(f.data_dir()), before);
}

/// A nested dry run checks that it can write the data directory without writing anything, also
/// when the data directory does not exist yet.
#[tokio::test]
async fn a_nested_dry_run_writes_nothing() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let parent = format!("{:032x}", 9);
    let data = f.temp.path().join("fresh-data");
    let cx = f.cx_with(vec![
        ("PANDRA_RUN_ID".into(), parent.into()),
        ("XDG_DATA_HOME".into(), data.clone().into()),
    ]);
    let before = tree(f.temp.path());

    dry_run(&cx, request()).await.expect("a plan");

    assert_eq!(tree(f.temp.path()), before);
    assert!(!data.exists(), "no data directory");
}

/// A dry run of a reference pinned to a package a pin holds installs nothing, as the run it
/// previews would.
#[tokio::test]
async fn a_dry_run_installs_nothing() {
    let f = Fixture::new(&config("printf v", "https://gw.example")).await;
    let source = TempDir::new();
    let file = crate::remote::package_file_of(&crate::remote::project(
        source.path(),
        Some("1.0.0"),
        "Read",
        "A\n",
        "",
    ))
    .await;
    let store = pandra_state::Store::open(f.cx.dirs()).expect("open the store");
    {
        let locks = store.lock_dir().expect("the lock directory");
        let lock = locks
            .store(|| panic!("nothing else holds the lock"))
            .await
            .expect("lock");
        let staged = store.stage(&file.package).expect("stage");
        store.publish(&lock, staged).expect("publish");
    }
    let identity = pandra_protocol::Identity::Oci("reg.example/acme/r".to_owned());
    let digest = file.artifact.digest();
    crate::common::record_held(
        &f.cx,
        (&identity, pandra_state::RemoteRef::Tag("1.0.0".to_owned())),
        digest,
        None,
        pandra_state::FetchHolder::Pin {
            lockfile: f.temp.path().join("w/pandra-guild.lock"),
        },
    );

    dry_run(
        &f.cx,
        RunRequest {
            reference: format!("reg.example/acme/r@{digest}"),
            ..request()
        },
    )
    .await
    .expect("a plan");

    let record = store
        .reference_record(&identity)
        .expect("read the record")
        .expect("the pin's record");
    assert_eq!(record.installed, None);
}
