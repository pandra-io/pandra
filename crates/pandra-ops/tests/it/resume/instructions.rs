//! A resume and the instructions: it keeps the session's instructions mode, and a Claude Code
//! resume checks this launch's instructions again.

use std::fs;

use pandra_ops::session::{InspectSessionsRequest, SessionChoice, session_inspect};
use pandra_ops::{
    RunRequest, Scope, SetRequest, SetValue, UnsetRequest, WorkspaceChoice, config_set,
    config_unset,
};
use pandra_protocol::{InstructionsMode, IssueCode, Outcome};
use pandra_test_support::{GitFixture, Scenario, link_git};

use super::{ANSWER, Fixture, request, resume_request, session_of, value_after};

#[tokio::test]
async fn a_resume_keeps_the_instructions_mode() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let scope = || Scope::Agent(request().reference);
    config_set(
        &f.cx,
        SetRequest {
            scope: scope(),
            key: "instructions-mode".to_owned(),
            value: SetValue::Text("replace".to_owned()),
        },
    )
    .await
    .expect("the key is set");
    let first = f.run(request()).await;
    let id = session_of(&first);
    config_unset(
        &f.cx,
        UnsetRequest {
            scope: scope(),
            key: "instructions-mode".to_owned(),
        },
    )
    .await
    .expect("the key is removed");

    f.play(&Scenario::answer(ANSWER));
    let resumed = f
        .resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;
    assert_eq!(resumed.exit_code(), 0, "{:?}", resumed.result);
    f.play(&Scenario::answer(ANSWER));
    let third = f.run(request()).await;

    let conversations = f.conversations();
    let flags: Vec<&str> = conversations
        .iter()
        .map(|invocation| {
            invocation
                .argv
                .iter()
                .map(String::as_str)
                .find(|arg| ["--system-prompt-file", "--append-system-prompt-file"].contains(arg))
                .unwrap_or("none")
        })
        .collect();
    assert_eq!(
        flags,
        [
            "--system-prompt-file",
            "--system-prompt-file",
            "--append-system-prompt-file"
        ],
        "the resume keeps the mode; a new session reads the configuration"
    );
    assert_eq!(
        f.record(&id).instructions_mode,
        Some(InstructionsMode::Replace)
    );
    assert_eq!(f.record(&session_of(&third)).instructions_mode, None);
    let inspected = session_inspect(
        &f.cx,
        InspectSessionsRequest {
            sessions: vec![id.to_string()],
            run: None,
        },
    )
    .await
    .expect("inspected");
    assert_eq!(
        inspected.sessions[0].instructions_mode,
        Some(InstructionsMode::Replace),
        "session inspect shows what the record holds"
    );
}

/// A Claude Code resume checks the instructions again: it uses this launch's text once the
/// conversation compacts.
#[tokio::test]
async fn a_resume_without_the_replacing_agents_md_fails() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let agent = fs::canonicalize(f.inner.project()).expect("canonical");
    fs::write(agent.join("pandra.toml"), "name = \"reviewer\"\n").expect("no instructions");
    let dir = f.cx.dirs().config_dir().to_owned();
    fs::create_dir_all(&dir).expect("create the configuration directory");
    // A path's `Debug` form is a TOML basic string.
    let config = format!(
        "[agents.{agent:?}]\ninstructions-mode = \"replace\"\ninstruction-sources = [\"pandra\"]\n"
    );
    fs::write(dir.join("config.toml"), config).expect("write the configuration");
    fs::write(dir.join("AGENTS.md"), "Be brief.\n").expect("write AGENTS.md");
    let session = SessionChoice::Named(session_of(&f.run(request()).await).to_string());
    fs::write(dir.join("AGENTS.md"), "\n").expect("empty AGENTS.md");

    let resumed = f.resume(resume_request(session)).await;

    assert_eq!(resumed.result.outcome, Outcome::Failed);
    let issues: Vec<IssueCode> = f.error_event().issues.iter().map(|i| i.code).collect();
    assert_eq!(issues, [IssueCode::InstructionsMissing]);
    assert_eq!(f.conversations().len(), 1, "the resume starts nothing");
}

/// A resume reads the repository of the session's recorded workspace again, so it passes the
/// text the files hold now.
#[tokio::test]
async fn a_resume_reads_the_recorded_workspace_s_repository() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let dir = f.cx.dirs().config_dir().to_owned();
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(
        dir.join("config.toml"),
        "[defaults]\ninstruction-sources = [\"repo\"]\n",
    )
    .expect("write the configuration");
    fs::write(f.inner.project().join("instructions.md"), "Package.\n")
        .expect("write the instructions");
    let repo = f.inner.temp.path().join("R");
    // A run in a repository reads it with Git.
    link_git(&f.inner.bin());
    GitFixture::init(&repo);
    fs::write(repo.join("CLAUDE.md"), "First.\n").expect("write CLAUDE.md");
    let first = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(repo.clone()),
            ..request()
        })
        .await;
    let session = SessionChoice::Named(session_of(&first).to_string());
    fs::write(repo.join("CLAUDE.md"), "Second.\n").expect("change CLAUDE.md");

    f.play(&Scenario::answer(ANSWER));
    let resumed = f.resume(resume_request(session)).await;

    assert_eq!(resumed.exit_code(), 0, "{:?}", resumed.result);
    let conversations = f.conversations();
    let resume = conversations.last().expect("the resume");
    let file = value_after(resume, "--append-system-prompt-file").expect("instructions");
    assert_eq!(
        fs::read_to_string(file).expect("read the instructions"),
        "Second.\n\nPackage.\n"
    );
}
