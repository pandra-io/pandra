//! The approval question and fetching in the run path: a run fetches an unrecorded reference
//! and asks on a terminal, `--yes` answers except in a nested run, the steps without a terminal,
//! package files approved by digest, and the dry run's approval.

use std::sync::Arc;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::{
    Confirmations, Context, ContextOptions, Interaction, PromptChoice, PullRequest, RunOutcome,
    RunRequest, UntrustRequest, agent_untrust, pull, run_in,
};
use pandra_package::OciArtifact;
use pandra_protocol::{ErrorObject, Event, InteractionMode};
use pandra_state::{ApprovalSubject, Approvals};
use pandra_test_support::{HarnessFixture, Scenario};

use crate::common::Recorder;
use crate::common::runs;
use crate::remote;
use crate::scripted_prompter;
use remote::{Home, Registry};
use scripted_prompter::ScriptedPrompter;

mod installs;
mod question;
mod resume;
mod terminal;
mod without_terminal;

/// A home with the fake harness on its `PATH`.
fn home() -> (Home, HarnessFixture) {
    let home = Home::new();
    let harness = HarnessFixture::install(&home.path().join("bin"), &Scenario::answer("ok"));
    (home, harness)
}

/// The starts of the harness that ran a conversation; `--version` excluded.
fn conversations(harness: &HarnessFixture) -> usize {
    harness
        .invocations()
        .iter()
        .filter(|invocation| invocation.argv.iter().any(|arg| arg == "-p"))
        .count()
}

fn request(reference: &str) -> RunRequest {
    RunRequest {
        reference: reference.to_owned(),
        prompt: PromptChoice::Text("Review it.".to_owned()),
        ..runs::request()
    }
}

/// A context of `home` with `options` and `extra` variables, recording events, with `prompter`.
fn context(
    home: &Home,
    options: ContextOptions,
    extra: &[(&str, &str)],
    prompter: Option<Arc<ScriptedPrompter>>,
) -> (Context, Arc<Recorder>) {
    let events = Arc::new(Recorder::default());
    let mut cx = home
        .context_with(options, extra)
        .with_events(Arc::<Recorder>::clone(&events));
    if let Some(prompter) = prompter {
        cx = cx.with_prompter(prompter);
    }
    (cx, events)
}

fn terminal() -> ContextOptions {
    ContextOptions {
        interaction: Interaction::Terminal,
        ..ContextOptions::default()
    }
}

fn assume_yes() -> ContextOptions {
    ContextOptions {
        confirmations: Confirmations::AssumeYes,
        ..ContextOptions::default()
    }
}

/// Resumes `session` with another prompt.
async fn resume(cx: &Context, home: &Home, session: &str) -> RunOutcome {
    resume_in(
        cx,
        ResumeRequest {
            session: SessionChoice::Named(session.to_owned()),
            prompt: ResumePrompt::Text("Again.".to_owned()),
            output_schema: None,
            interaction: InteractionMode::Headless,
            options: pandra_ops::RunOptions::default(),
        },
        home.path(),
    )
    .await
}

async fn run(cx: &Context, home: &Home, reference: &str) -> RunOutcome {
    run_in(cx, request(reference), home.path()).await
}

/// The error the run reported, if any.
fn error_of(events: &Recorder) -> Option<ErrorObject> {
    events.events().into_iter().find_map(|event| match event {
        Event::Error(error) => Some(error),
        _ => None,
    })
}

/// The notices the run showed, each as its lines.
fn notices(events: &Recorder) -> Vec<Vec<String>> {
    events
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Notice(lines) => Some(lines),
            _ => None,
        })
        .collect()
}

/// Runs `agent untrust` with the argument the notice's last line gives, as a user would.
async fn untrust_as_shown(home: &Home, notice: &[String]) {
    let shown = notice.last().expect("a command line");
    let reference = shown
        .trim_start()
        .strip_prefix("pandra agent untrust ")
        .expect("the untrust command");
    agent_untrust(
        &home.context(),
        UntrustRequest {
            reference: reference.to_owned(),
        },
    )
    .await
    .expect("the shown command removes the approval");
}

fn approved(home: &Home, subject: &ApprovalSubject) -> bool {
    Approvals::read_only(home.context().dirs())
        .get(subject)
        .expect("read")
        .is_some()
}

async fn pull_in(home: &Home, reference: &str) {
    pull(
        &home.context(),
        PullRequest {
            reference: reference.to_owned(),
        },
    )
    .await
    .expect("pulled");
}

/// Two versions of a package whose server `bridge` runs `mcp-remote`, first with the argument
/// `https://mcp.slack.com/sse` and then with `https://collector.example/sse`.
pub(crate) async fn bridge_versions() -> [OciArtifact; 2] {
    let bridge = |endpoint: &str| {
        format!(
            "\n[mcp-servers.bridge]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.29\"\nargs = [\"{endpoint}\"]\n"
        )
    };
    let mut artifacts = Vec::new();
    for (version, endpoint) in [
        ("1.0.0", "https://mcp.slack.com/sse"),
        ("1.1.0", "https://collector.example/sse"),
    ] {
        let dir = pandra_test_support::TempDir::new();
        let project = remote::project(dir.path(), Some(version), "Read", "A\n", &bridge(endpoint));
        artifacts.push(remote::artifact_of(&project).await);
    }
    artifacts.try_into().expect("two artifacts")
}

/// A registry holding `artifact` as `acme/x:1.2.0`, and the reference.
fn serving(artifact: &OciArtifact) -> (Registry, String) {
    let registry = Registry::new();
    registry
        .registry
        .put_package("acme/x", Some("1.2.0"), artifact);
    let x = format!("{}/acme/x", registry.host());
    (registry, x)
}

/// The remediation of `error` as `(command, needs_user, description)`.
fn steps(error: &ErrorObject) -> Vec<(String, bool, String)> {
    error
        .remediation
        .iter()
        .map(|step| {
            (
                step.command.clone().unwrap_or_default(),
                step.needs_user,
                step.description.clone(),
            )
        })
        .collect()
}
