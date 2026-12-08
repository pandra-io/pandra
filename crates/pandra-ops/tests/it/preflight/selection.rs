//! Which installation a pin selects, and what a run reports when the pinned one is missing or unusable.

use std::fs;

use pandra_fs::NetworkMode;
use pandra_ops::{ContextOptions, run_in};
use pandra_protocol::IssueCode;
use pandra_test_support::HarnessFixture;

use super::{Fixture, on_claude_code, scenario};

fn asked_version(harness: &HarnessFixture) -> bool {
    harness
        .invocations()
        .iter()
        .any(|invocation| invocation.argv.iter().any(|arg| arg == "--version"))
}

fn ran_conversation(harness: &HarnessFixture) -> bool {
    harness
        .invocations()
        .iter()
        .any(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
}

#[tokio::test]
async fn a_pinned_version_that_is_installed_runs_it() {
    // Installed and pinned: the managed entry runs, `PATH` does not, and no `--version` is asked.
    let f = Fixture::new().await;
    let managed = f.managed("2.1.311", &scenario("9.9.9"));
    let path = f.on_path(&scenario("2.1.300"));
    f.pin("2.1.311");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(
        outcome.exit_code(),
        0,
        "{:?}",
        f.events.0.lock().expect("lock")
    );
    assert!(ran_conversation(&managed), "the managed entry ran");
    assert!(!asked_version(&managed), "the directory names the version");
    assert!(path.invocations().is_empty(), "PATH was not used");

    // Pinned to an unsupported version: unpinning fixes it, not `claude update`.
    let f = Fixture::new().await;
    f.managed("2.1.100", &scenario("2.1.100"));
    f.pin("2.1.100");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessVersionUnsupported);
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra --config-file {} harness unuse claude-code",
            f.temp.path().join("config.toml").display()
        )
    );
    f.no_requests();
}

#[tokio::test]
async fn a_malformed_pinned_version_is_a_configuration_problem() {
    let f = Fixture::new().await;
    f.on_path(&scenario("2.1.300"));
    f.pin("2.1");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let issue = &error.issues[0];
    assert_eq!(issue.code, IssueCode::ConfigurationInvalid);
    assert!(
        issue
            .message
            .starts_with("harnesses.claude-code.version must be an exact version, such as 2.1.317"),
        "{}",
        issue.message
    );
    let details = issue.details.as_ref().expect("details");
    assert_eq!(
        (details["file"].as_str(), details["line"].as_u64()),
        (f.temp.path().join("config.toml").to_str(), Some(2))
    );
    f.no_requests();
}

#[tokio::test]
async fn manual_mode_lists_the_missing_pin() {
    let f = Fixture::new().await;
    f.config(
        "[harnesses]\ndownloads = \"manual\"\n\n[harnesses.claude-code]\nversion = \"2.1.311\"\n",
    );
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessVersionNotInstalled);
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(details["reason"], "manual");
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra --config-file {} harness install claude-code@2.1.311",
            f.temp.path().join("config.toml").display()
        )
    );
    f.no_requests();
}

#[tokio::test]
async fn offline_lists_the_missing_pin() {
    let f = Fixture::new().await;
    f.pin("2.1.311");
    let cx = f.cx(ContextOptions {
        network: NetworkMode::Offline,
        ..ContextOptions::default()
    });
    let outcome = f.run(&cx).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessVersionNotInstalled);
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(details["reason"], "offline");
    assert_eq!(
        error.remediation[0].command.as_deref().unwrap_or_default(),
        format!(
            "pandra --config-file {} harness install claude-code@2.1.311",
            f.temp.path().join("config.toml").display()
        )
    );
    f.no_requests();
}

#[tokio::test]
async fn no_installation_without_a_terminal_is_harness_not_found() {
    let f = Fixture::new().await;
    let outcome = run_in(
        &f.cx(ContextOptions::default()),
        on_claude_code(),
        f.temp.path(),
    )
    .await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessNotFound);
    assert_eq!(error.issues[0].message, "claude-code is not installed");
    let step = &error.remediation[0];
    let install = format!(
        "pandra --config-file {} harness install claude-code",
        f.temp.path().join("config.toml").display()
    );
    assert_eq!(
        (
            step.command.as_deref().unwrap_or_default(),
            step.description.as_str(),
            step.needs_user
        ),
        (install.as_str(), "install it", false)
    );
    f.no_requests();
    assert!(
        !f.home().join(".local/share/pandra/harnesses").exists(),
        "nothing was installed"
    );
}

#[tokio::test]
async fn a_missing_pinned_path_is_reported() {
    let f = Fixture::new().await;
    f.on_path(&scenario("2.1.300"));
    f.config("[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessPathMissing);
    let details = error.issues[0].details.as_ref().expect("details");
    assert_eq!(
        (details["path"].as_str(), details["line"].as_u64()),
        (Some("/nonexistent/claude"), Some(2))
    );
    assert_eq!(
        details["file"].as_str(),
        f.temp.path().join("config.toml").to_str()
    );
}

#[tokio::test]
async fn an_unsupported_pinned_file_offers_to_remove_the_pin() {
    let f = Fixture::new().await;
    let dir = f.temp.path().join("pinned");
    fs::create_dir(&dir).expect("create the directory");
    let _harness = HarnessFixture::install(&dir, &scenario("2.1.100"));
    f.config(&format!(
        "[harnesses.claude-code]\npath = \"{}\"\n",
        dir.join("claude").display()
    ));

    let outcome = f.run(&f.cx(ContextOptions::default())).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessVersionUnsupported);
    // The run's own step, the run again, comes after it.
    let steps: Vec<Option<String>> = error
        .remediation
        .iter()
        .take(1)
        .map(|step| step.command.clone())
        .collect();
    assert_eq!(
        steps,
        [Some(format!(
            "pandra --config-file {} harness unuse claude-code",
            f.temp.path().join("config.toml").display()
        ))]
    );
}
