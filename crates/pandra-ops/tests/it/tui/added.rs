//! The Pandra-level instructions the sessions of a TUI run record: a fork on a harness that keeps
//! its first instructions records its parent's, and any other new conversation the launch's; and
//! the preload text every session keeps.

use std::fs;

use pandra_ops::{
    PromptChoice, RemoveOnExit, RunRequest, WorkspaceChoice, resume_tui_in, run_tui_in,
};
use pandra_package::Digest;
use pandra_protocol::{
    AddedSource, Event, HarnessKind, IssueCode, PlannedPreload, RecordedInstructions, TuiSource,
};
use pandra_test_support::{Scenario, Step};

use super::codex::{codex_fixture, codex_tui_request};
use super::turns::{sessions_of_one_run, tui_resume};
use super::{Fixture, Hooks, drive, tui_request, tui_scenario};
use crate::common::PRELOAD_NOTE;

/// A configuration that adds the Pandra-level instructions to every run.
const INSTRUCTIONS: &str = "[defaults]\ninstruction-sources = [\"pandra\"]\n";

/// What a record says of the `AGENTS.md` of `f` whose text, as the run passes it, is `text`.
fn recorded(f: &Fixture, text: &str) -> RecordedInstructions {
    RecordedInstructions {
        source: AddedSource::Pandra,
        paths: vec![
            f.temp
                .path()
                .join("home/.config/pandra/AGENTS.md")
                .display()
                .to_string(),
        ],
        sha256: Digest::sha256(text.as_bytes()).hex(),
    }
}

/// What a run's record says of the first launch's `AGENTS.md`: its digest, without its path.
fn first_launch(f: &Fixture, text: &str) -> RecordedInstructions {
    RecordedInstructions {
        paths: Vec::new(),
        ..recorded(f, text)
    }
}

#[tokio::test]
async fn new_conversations_record_their_pandra_level_instructions() {
    let f = Fixture::with(&tui_scenario()).await;
    let dir = f.temp.path().join("home/.config/pandra");
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(dir.join("config.toml"), INSTRUCTIONS).expect("write the configuration");
    fs::write(dir.join("AGENTS.md"), "Old.\n").expect("write AGENTS.md");
    let (launch, _) = Box::pin(sessions_of_one_run(&f, &[])).await;
    fs::write(dir.join("AGENTS.md"), "New.\n").expect("change AGENTS.md");

    let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
    let script = async {
        let mut hooks = Hooks::connect(&f, 1).await;
        let fork = hooks.start_saved(&f, "forked", TuiSource::Fork).await;
        let next = hooks.start_saved(&f, "next", TuiSource::Clear).await;
        let run = hooks.run;
        hooks.stop().await;
        (fork.expect("a fork"), next.expect("a successor"), run)
    };
    let (outcome, (fork, next, run)) = drive(Box::pin(tui), script).await;

    assert_eq!(outcome.exit_code, 0);
    let instructions = |session| f.record(session).added_instructions;
    assert_eq!(
        instructions(&launch),
        vec![recorded(&f, "Old.\n")],
        "the launch"
    );
    assert_eq!(
        instructions(&fork),
        vec![recorded(&f, "Old.\n")],
        "a fork keeps it"
    );
    assert_eq!(
        instructions(&next),
        vec![recorded(&f, "New.\n")],
        "a successor"
    );
    let added = f.run_record(&run).added;
    assert_eq!(added.instructions, vec![recorded(&f, "New.\n")]);
    assert_eq!(
        added.first_launch_instructions,
        vec![first_launch(&f, "Old.\n")]
    );

    // A later resume of the fork records the instructions it was created with.
    let tui = resume_tui_in(&f.cx, tui_resume(&fork, ""), f.temp.path());
    let script = async {
        let hooks = Hooks::connect(&f, 2).await;
        let run = hooks.run;
        hooks.stop().await;
        run
    };
    let (outcome, run) = drive(Box::pin(tui), script).await;
    assert_eq!(outcome.exit_code, 0);
    let added = f.run_record(&run).added;
    assert_eq!(
        added.first_launch_instructions,
        vec![first_launch(&f, "Old.\n")]
    );
}

/// A Codex fork records its parent's instructions in append mode, where Codex keeps them in the
/// thread, and the launch's in replace mode, where it reads the launch's file.
#[tokio::test]
async fn a_codex_fork_records_the_instructions_of_its_mode() {
    for (mode, forked) in [("append", "Old.\n"), ("replace", "New.\n")] {
        let f = codex_fixture(vec![Step::WaitSignal], vec![Step::WaitEof]).await;
        let dir = f.temp.path().join("home/.config/pandra");
        fs::create_dir_all(&dir).expect("create the configuration directory");
        let identity = fs::canonicalize(f.temp.path().join("reviewer")).expect("the project");
        let config = format!(
            "{INSTRUCTIONS}\n[agents.\"{}\"]\ninstructions-mode = \"{mode}\"\n",
            identity.display()
        );
        fs::write(dir.join("config.toml"), config).expect("write the configuration");
        fs::write(dir.join("AGENTS.md"), "Old.\n").expect("write AGENTS.md");
        let tui = run_tui_in(&f.cx, codex_tui_request(), f.temp.path());
        let script = async {
            let mut hooks = Hooks::connect(&f, 0).await;
            let launch = hooks
                .start_saved(&f, "019a-thread", TuiSource::Startup)
                .await;
            hooks.stop().await;
            launch.expect("the launch session")
        };
        let (_, launch) = drive(Box::pin(tui), script).await;
        fs::write(dir.join("AGENTS.md"), "New.\n").expect("change AGENTS.md");

        let tui = resume_tui_in(&f.cx, tui_resume(&launch, ""), f.temp.path());
        let script = async {
            let mut hooks = Hooks::connect(&f, 1).await;
            let fork = hooks.start_saved(&f, "019b-fork", TuiSource::Fork).await;
            hooks.stop().await;
            fork.expect("a fork")
        };
        let (outcome, fork) = drive(Box::pin(tui), script).await;

        assert_eq!(outcome.exit_code, 0, "{mode}");
        assert_eq!(
            f.record(&launch).added_instructions,
            vec![recorded(&f, "Old.\n")],
            "{mode}"
        );
        assert_eq!(
            f.record(&fork).added_instructions,
            vec![recorded(&f, forked)],
            "{mode}"
        );
    }
}

/// A session a conversation switch creates keeps the launch's preload text, which its resumes
/// pass.
#[tokio::test]
async fn a_switched_tui_session_keeps_the_launchs_preloads() {
    let f = Fixture::with(&tui_scenario()).await;
    let dir = f.temp.path().join("home/.config/pandra");
    let review = "---\nname: review\ndescription: d\n---\nReview it.\n";
    fs::create_dir_all(dir.join("skills/review")).expect("create the skill");
    fs::write(dir.join("skills/review/SKILL.md"), review).expect("write SKILL.md");
    fs::write(
        dir.join("config.toml"),
        "[defaults]\nskill-sources = [\"pandra\"]\npreload-skills = [\"review\"]\n",
    )
    .expect("write the configuration");

    let (launch, created) = Box::pin(sessions_of_one_run(&f, &["next"])).await;

    let [next] = created.as_slice() else {
        panic!("one session: {created:?}");
    };
    let block = format!(
        "{PRELOAD_NOTE}\n\n<skill>\n<name>review</name>\n<path>$CLAUDE_CONFIG_DIR/skills/review/SKILL.md</path>\n{review}\n</skill>"
    );
    let kept = |session| {
        let preload = f.record(session).preload.expect("a preload");
        let text = f
            .sessions()
            .kept_preload(session, preload.bytes)
            .expect("readable");
        (preload.skills, preload.sha256, text)
    };
    let want = (
        vec![PlannedPreload {
            name: "review".to_owned(),
            bytes: Some(47),
        }],
        Digest::sha256(block.as_bytes()).hex(),
        Some(block),
    );
    assert_eq!(kept(&launch), want, "the launch");
    assert_eq!(kept(next), want, "the switched session");
}

/// The rule files a TUI on Antigravity CLI reads hold a repository rule without `@[label](path)`
/// and leave out one with it, as the launch gives them, not only as a dry run plans them.
#[tokio::test]
async fn an_agy_tui_reads_only_the_rules_it_takes_as_written() {
    // The effort query gives no answer; the TUI copies its first rule file and exits.
    let scenario = Scenario {
        version: "1.5.24".to_owned(),
        steps: vec![
            Step::Printed(vec![Step::Exit(1)]),
            Step::RecordFile {
                arg: "${arg:--gemini_dir}/config/rules/pandra-1.md".to_owned(),
                to: "rule.md".to_owned(),
            },
            Step::Exit(0),
        ],
    };
    let f = Fixture::with_program("agy", &scenario).await;
    let config = f.temp.path().join("home/.config/pandra");
    fs::create_dir_all(&config).expect("create the configuration directory");
    fs::write(
        config.join("config.toml"),
        "[defaults]\ninstruction-sources = [\"repo\"]\n",
    )
    .expect("write the configuration");
    let project = f.temp.path().join("reviewer");
    let rules = project.join(".agents/rules");
    fs::create_dir_all(&rules).expect("the rules folder");
    fs::write(
        rules.join("x.md"),
        "---\ntrigger: always_on\n---\nSee @[x](~/notes.md)\n",
    )
    .expect("write the rule");
    fs::write(
        rules.join("y.md"),
        "---\ntrigger: always_on\n---\nPlain rule.\n",
    )
    .expect("write the rule");
    let request = RunRequest {
        harness: Some(HarnessKind::Antigravity),
        workspace: WorkspaceChoice::Directory(project),
        ..tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep)
    };

    let outcome = run_tui_in(&f.cx, request, f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    let rule = fs::read_to_string(f.temp.path().join("bin/rule.md")).expect("the rule's copy");
    assert!(rule.contains("Plain rule."), "{rule}");
    assert!(!rule.contains("@[x]"), "{rule}");
}

/// The agent's own instructions holding `@[label](path)` fail a TUI run on Antigravity CLI
/// before `agy` starts: only the version probe runs.
#[tokio::test]
async fn an_agy_tui_refuses_the_agent_s_instructions_with_the_form() {
    let scenario = Scenario {
        version: "1.5.24".to_owned(),
        steps: vec![Step::Exit(0)],
    };
    let f = Fixture::with_program("agy", &scenario).await;
    let project = f.temp.path().join("reviewer");
    fs::write(project.join("instructions.md"), "Read @[a](b).\n").expect("write them");
    let request = RunRequest {
        harness: Some(HarnessKind::Antigravity),
        ..tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep)
    };

    let outcome = run_tui_in(&f.cx, request, f.temp.path()).await;

    let events = f.events.events();
    let issues: Vec<IssueCode> = (events.iter())
        .find_map(|event| match event {
            Event::Error(error) => Some(error.issues.iter().map(|issue| issue.code).collect()),
            _ => None,
        })
        .unwrap_or_default();
    assert_eq!(
        (outcome.exit_code, issues),
        (1, vec![IssueCode::InstructionsUndeliverable]),
        "{events:?}"
    );
    let started: Vec<Vec<String>> = (f.harness.invocations().into_iter())
        .map(|invocation| invocation.argv)
        .filter(|argv| !argv.iter().any(|arg| arg == "--version"))
        .collect();
    assert_eq!(started, Vec::<Vec<String>>::new(), "agy never started");
}
