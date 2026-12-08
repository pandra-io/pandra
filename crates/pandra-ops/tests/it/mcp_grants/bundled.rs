//! A bundled server's allowance compares its code, except for a local project directory, whose
//! user edits that code.

use crate::scripted_prompter;

use std::fs;
use std::sync::Arc;

use pandra_ops::session::{ResumePrompt, ResumeRequest, SessionChoice, resume_in};
use pandra_ops::{
    Answer, BuildOutput, BuildRequest, LockfileMode, Question, RunOutcome, RunRequest,
    TrustRequest, agent_trust, build, run_in,
};
use pandra_protocol::{InteractionMode, IssueCode, Outcome, SessionId};
use scripted_prompter::ScriptedPrompter;

use super::{Asking, Fixture, codes, connected, request};
use crate::common::bundle;

/// The binary bundled server `notes`, whose `NOTES_TOKEN` takes the secret input `token`, and the
/// configuration that gives it the logical secret `notes-token` for the agent `identity`.
fn with_notes(f: &Fixture, identity: &str) -> String {
    f.append(&format!(
        "{}env.NOTES_TOKEN = \"{{token}}\"\n\n[mcp-servers.notes.inputs.token]\nsecret = true\nrequired = true\n",
        bundle::notes(&f.project(), "binary")
    ));
    let config = format!(
        "[secrets.notes-token]\ncommand = \"printf tok\"\n\n[mcp.notes-work]\ninputs.token = {{ secret = \"notes-token\" }}\n\n[agents.\"{identity}\"]\nmcp.notes = \"notes-work\"\n"
    );
    f.write_config(&config);
    config
}

/// Changes one file of the server's code.
fn change_code(f: &Fixture) {
    fs::write(
        f.project().join("servers/notes/bin/notes"),
        "binary server, changed\n",
    )
    .expect("change the entry point");
}

/// The identity of the package file [`package_file`] writes: its path.
fn file_identity(f: &Fixture) -> String {
    let path = f.path().join("reviewer.agent.tar");
    path.to_str().expect("UTF-8").to_owned()
}

/// The package file the project builds into, approved.
async fn package_file(f: &Fixture) -> String {
    let path = f.path().join("reviewer.agent.tar");
    build(
        &f.cx,
        BuildRequest {
            project: None,
            output: BuildOutput::File(path.clone()),
            lockfile: LockfileMode::Update,
        },
    )
    .await
    .expect("build the package file");
    let path = path.to_str().expect("UTF-8").to_owned();
    agent_trust(
        &f.cx,
        TrustRequest {
            reference: path.clone(),
        },
    )
    .await
    .expect("approve the package file");
    path
}

async fn run_of(f: &Fixture, reference: &str) -> RunOutcome {
    let request = RunRequest {
        reference: reference.to_owned(),
        ..request()
    };
    run_in(&f.cx, request, f.path()).await
}

async fn resume(f: &Fixture, session: SessionId) -> RunOutcome {
    let request = ResumeRequest {
        session: SessionChoice::Named(session.to_string()),
        prompt: ResumePrompt::Text("Again.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    };
    resume_in(&f.cx, request, f.path()).await
}

fn assert_completed(f: &Fixture, outcome: &RunOutcome) -> SessionId {
    assert_eq!(
        outcome.result.outcome,
        Outcome::Completed,
        "{:?}",
        f.errors()
    );
    outcome.result.session_id.expect("a session")
}

/// The digests of the allowed and the current code in a change's lines.
fn digests(lines: &str) -> Vec<String> {
    lines
        .split("bundled code sha256:")
        .skip(1)
        .map(|rest| rest.chars().take_while(char::is_ascii_hexdigit).collect())
        .collect()
}

/// The record of `notes` for `identity`, with `digest` lines when it has one.
fn record(identity: &str, digest: &str) -> String {
    format!(
        "\n[allowed-servers.\"{identity}\".notes]\ninputs = {{ token = {{ secret = \"notes-token\" }} }}\nmethod = \"bundle\"\nargs = [\"--root\", \"${{SERVER_ROOT}}\"]\n{digest}"
    )
}

#[tokio::test]
async fn changed_bundled_code_asks_again() {
    // A package file on a terminal: the new revision asks, and so does a resumed session of the
    // first revision, whose code differs from the one allowed last.
    let prompter = Arc::new(ScriptedPrompter::new(
        vec![Answer::Yes, Answer::Yes],
        Vec::new(),
    ));
    let f = Fixture::new(
        &connected(&["notes"]),
        Asking::Answers(Arc::clone(&prompter)),
        &[],
    )
    .await;
    let identity = file_identity(&f);
    let config = with_notes(&f, &identity);
    let first = package_file(&f).await;
    let session = assert_completed(&f, &run_of(&f, &first).await);
    assert!(prompter.asked().is_empty(), "{:?}", prompter.asked());
    let written = f.config();
    assert!(
        written.starts_with(&format!(
            "{config}{}digest = \"sha256:",
            record(&identity, "")
        )),
        "{written}"
    );
    change_code(&f);
    let second = package_file(&f).await;
    assert_completed(&f, &run_of(&f, &second).await);
    assert_completed(&f, &resume(&f, session).await);
    let asked: Vec<String> = prompter
        .asked()
        .into_iter()
        .map(|question| match question {
            Question::Confirm { message, .. } => message,
            other => panic!("a confirmation: {other:?}"),
        })
        .collect();
    let [new_revision, resumed] = asked.as_slice() else {
        panic!("two questions: {asked:?}");
    };
    let (old, new) = (digests(new_revision), digests(resumed));
    assert!(
        old.len() == 2 && old.iter().all(|digest| digest.len() == 12) && old[0] != old[1],
        "{new_revision}"
    );
    assert_eq!(new, [old[1].clone(), old[0].clone()], "{resumed}");

    // The same package file without a terminal: the run fails with the `config mcp use` step.
    let f = Fixture::new(&connected(&["notes"]), Asking::No, &[]).await;
    let identity = file_identity(&f);
    with_notes(&f, &identity);
    let first = package_file(&f).await;
    assert_completed(&f, &run_of(&f, &first).await);
    change_code(&f);
    let second = package_file(&f).await;

    let outcome = run_of(&f, &second).await;

    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let error = f.error();
    assert_eq!(codes(&error), [IssueCode::McpServerChanged]);
    assert_eq!(
        error.remediation[0].command.as_deref(),
        Some(
            format!("pandra config mcp use notes-work --agent {identity} --server notes").as_str()
        )
    );
    pandra_ops::config_mcp_use(
        &f.cx,
        pandra_ops::McpUseRequest {
            name: "notes-work".to_owned(),
            agent: identity.clone(),
            server: "notes".to_owned(),
        },
    )
    .await
    .expect("the step allows the new code");
    assert_completed(&f, &run_of(&f, &second).await);

    // A local project directory: its record has no digest, and neither a run nor a resume after
    // its code changed asks.
    let f = Fixture::new(&connected(&["notes"]), Asking::No, &[]).await;
    let identity = f.identity();
    let config = with_notes(&f, &identity);
    let session = assert_completed(&f, &f.run().await);
    assert_eq!(f.config(), format!("{config}{}", record(&identity, "")));
    change_code(&f);
    assert_completed(&f, &f.run().await);
    assert_completed(&f, &resume(&f, session).await);
    assert_eq!(f.config(), format!("{config}{}", record(&identity, "")));
}
