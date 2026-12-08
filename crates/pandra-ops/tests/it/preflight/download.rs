//! Downloading a pinned version on first use, and the terminal's offer to install the newest.

use std::sync::Arc;

use pandra_ops::{
    Answer, ContextOptions, Interaction, PromptError, Prompter, Question, RunOutcome, run_in,
};
use pandra_protocol::{ErrorCode, Event, IssueCode, Phase};

use super::{Fixture, on_claude_code, request};

fn fetched(f: &Fixture, subject: &str) -> bool {
    f.events.0.lock().expect("lock").iter().any(|event| {
        matches!(event, Event::Progress { phase: Phase::Fetching, subject: Some(s) } if s == subject)
    })
}

/// Whether the preflight passed: the run failed later, if at all, since the fake release's
/// binary only answers `--version`.
fn passed_preflight(f: &Fixture, outcome: &RunOutcome) -> bool {
    outcome.exit_code() == 0
        || !f
            .events
            .0
            .lock()
            .expect("lock")
            .iter()
            .any(|event| matches!(event, Event::Error(error) if error.code == ErrorCode::PreflightFailed))
}

#[tokio::test]
async fn a_pinned_version_is_downloaded_on_first_use() {
    // Automatic and online: the pin is installed by the run.
    let f = Fixture::new().await;
    f.pin("2.1.311");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert!(
        passed_preflight(&f, &outcome),
        "{:?}",
        f.events.0.lock().expect("lock")
    );
    assert!(fetched(&f, "claude-code 2.1.311"));
    assert!(
        f.home()
            .join(".local/share/pandra/harnesses/claude-code/2.1.311/claude")
            .is_file()
    );

    // An unsupported pin is refused before any request.
    let f = Fixture::new().await;
    f.pin("2.1.100");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    assert_eq!(
        f.last_error().issues[0].code,
        IssueCode::HarnessVersionUnsupported
    );
    f.no_requests();

    // A failed download keeps its reason and the install step.
    let f = Fixture::new().await;
    f.server.remove_version("2.1.311");
    f.pin("2.1.311");
    let outcome = f.run(&f.cx(ContextOptions::default())).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    let issue = &error.issues[0];
    assert_eq!(issue.code, IssueCode::HarnessVersionNotInstalled);
    assert_eq!(
        issue.details.as_ref().expect("details")["reason"],
        "download_failed"
    );
    assert!(
        issue.message.contains("was not found at localhost"),
        "{}",
        issue.message
    );
    // Installing the pin again fails the same way: the steps leave the pin.
    let pandra = format!(
        "pandra --config-file {}",
        f.temp.path().join("config.toml").display()
    );
    let steps: Vec<String> = error
        .remediation
        .iter()
        .take(2)
        .map(|step| step.command.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        steps,
        [
            format!("{pandra} harness unuse claude-code"),
            format!("{pandra} harness install claude-code"),
        ]
    );
}

/// A version only `--harness-version` named that fails to download leaves the pin alone, since no
/// pin chose it, and gets no step, since installing it again would fail the same way.
#[tokio::test]
async fn a_harness_version_flag_that_fails_to_download_keeps_the_pin() {
    let f = Fixture::new().await;
    f.server.remove_version("2.1.311");
    f.pin("2.1.300");

    let outcome = run_in(
        &f.cx(ContextOptions::default()),
        {
            let mut request = request();
            request.options.harness_version = Some("2.1.311".parse().expect("a release"));
            request
        },
        f.temp.path(),
    )
    .await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessVersionNotInstalled);
    let steps: Vec<Option<String>> = (error.remediation.iter())
        .map(|step| step.command.clone())
        .collect();
    assert_eq!(steps, Vec::<Option<String>>::new());
}

/// Answers every question with one answer.
#[derive(Debug)]
struct Answering(Answer);

impl Prompter for Answering {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn the_terminal_question_installs_the_newest() {
    let terminal = ContextOptions {
        interaction: Interaction::Terminal,
        ..ContextOptions::default()
    };
    let f = Fixture::new().await;
    let cx = f
        .cx(terminal.clone())
        .with_prompter(Arc::new(Answering(Answer::Yes)));
    let outcome = run_in(&cx, on_claude_code(), f.temp.path()).await;
    assert!(
        passed_preflight(&f, &outcome),
        "{:?}",
        f.events.0.lock().expect("lock")
    );
    assert!(fetched(&f, "claude-code 2.1.311"));

    let f = Fixture::new().await;
    let cx = f
        .cx(terminal)
        .with_prompter(Arc::new(Answering(Answer::No)));
    let outcome = run_in(&cx, on_claude_code(), f.temp.path()).await;
    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(error.issues[0].code, IssueCode::HarnessNotFound);
    assert_eq!(
        error.issues[0].message,
        "claude-code is not installed (installation declined)"
    );
    assert_eq!(f.server.requests(), ["stable", "2.1.311/manifest.json"]);
}

#[tokio::test]
async fn a_broken_agents_md_fails_before_the_download() {
    let f = Fixture::new().await;
    f.config(
        "[defaults]\ninstruction-sources = [\"pandra\"]\n\n\
         [harnesses.claude-code]\nversion = \"2.1.311\"\n",
    );
    let path = f.temp.path().join("AGENTS.md");
    std::fs::write(&path, b"Be brief.\n\xc3\x28\n").expect("write AGENTS.md");

    let outcome = f.run(&f.cx(ContextOptions::default())).await;

    assert_eq!(outcome.exit_code(), 1);
    let error = f.last_error();
    assert_eq!(
        error.code,
        ErrorCode::ConfigurationInvalid,
        "{}",
        error.message
    );
    assert!(
        error
            .message
            .contains(&format!("{}: is not UTF-8", path.display())),
        "{}",
        error.message
    );
    f.no_requests();
    assert!(
        !f.home()
            .join(".local/share/pandra/harnesses/claude-code/2.1.311")
            .exists()
    );
}
