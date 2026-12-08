//! A quest's commands: the steps and checks that run a bash script instead of a member, and the
//! preflight of a quest that has them.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pandra_fs::{CancelToken, EnvVars};
use pandra_ops::{EventSink, QuestRequest, WorkspaceChoice, quest_run_in};
use pandra_protocol::{
    ConversationUpdate, ErrorCode, Event, IssueCode, Outcome, QuestNotice, QuestOutcome, RunResult,
    Usage, Verdict,
};
use pandra_state::Listed;
use pandra_test_support::{GitFixture, Reply, Scenario, TempDir, one_command_step, skip_as_root};
use serde_json::{Value, json};

use super::checks::runs;
use super::steps::{answer, of_step};
use crate::common::guild::GuildFixture;

use super::{Ran, issues, place, quest, quest_fixture, quest_fixture_playing, request};

/// Links the `bash` of the test's own `PATH` into the fixture's `bin`, which the quest's `PATH`
/// is.
pub(super) fn with_bash(fixture: &GuildFixture) {
    let path = EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let bash = pandra_fs::find_program("bash", &path).expect("bash on PATH");
    std::os::unix::fs::symlink(bash, fixture.root.path().join("bin/bash")).expect("link bash");
}

/// The quest `name` run in the guild's directory, as `pandra quest run` runs it without
/// `--workspace`.
pub(super) fn here(name: &str) -> QuestRequest {
    QuestRequest {
        workspace: WorkspaceChoice::Directory(PathBuf::from(".")),
        ..request(name)
    }
}

/// Whether the preflight passed: the quest listed its members.
fn passed_preflight(ran: &Ran) -> bool {
    ran.events
        .iter()
        .any(|event| matches!(event, Event::Quest(QuestNotice::Members(_))))
}

#[tokio::test]
async fn a_quest_with_a_command_needs_bash_on_path() {
    let in_a_step = r#"[[steps]]
name = "build"
run = "echo built"
output-schema = "schemas/missing.json"
"#;
    let in_a_check = r#"[[steps]]
name = "build"
member = "writer"
output-schema = "schemas/missing.json"

[[steps.checks]]
name = "tests"
run = "true"
"#;
    for quests in [in_a_step, in_a_check] {
        let fixture = quest_fixture().await;
        fixture.write_guild(&fixture.write_quest("build", quests));
        fixture.lock().await;

        let ran = quest(&fixture.context(), here("build")).await;

        let error = ran.error().expect("the preflight fails");
        assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
        assert_eq!(
            issues(error),
            vec![
                (IssueCode::OutputSchemaInvalid, None),
                (IssueCode::ShellNotFound, None),
            ],
            "{quests}: {error:?}"
        );
        assert!(!passed_preflight(&ran));
        assert!(fixture.nothing_created(), "{quests}");
    }
}

/// A quest `build` whose command prints where it runs, then a member's step.
const WHERE: &str = r#"[[steps]]
name = "build"
run = "pwd"

[[steps]]
name = "write"
member = "writer"
"#;

/// The full path the quest's `quest` event names.
fn quest_workspace(ran: &Ran) -> PathBuf {
    ran.events
        .iter()
        .find_map(|event| match event {
            Event::Quest(QuestNotice::Identified(started)) => {
                Some(PathBuf::from(&started.workspace))
            }
            _ => None,
        })
        .expect("a quest event")
}

/// The output the command of `step` gave, without its last newline.
fn printed(ran: &Ran, step: &str) -> String {
    of_step(ran, step)
        .find_map(|event| match event {
            Event::Answer(answer) => answer.text.clone(),
            _ => None,
        })
        .expect("the command's output")
        .trim_end()
        .to_owned()
}

/// The quest `name` with `workspace`, run by `fixture`.
async fn quest_in(fixture: &GuildFixture, name: &str, workspace: WorkspaceChoice) -> Ran {
    quest(
        &fixture.context(),
        QuestRequest {
            workspace,
            ..request(name)
        },
    )
    .await
}

/// The quest's own directory among the generated workspaces, named by its short ID.
fn own_directory(fixture: &GuildFixture, ran: &Ran) -> PathBuf {
    fixture.quest_workspace(ran.outcome.result.quest_id.expect("an ID"))
}

#[tokio::test]
async fn a_command_first_quest_works_in_the_worktree_it_creates() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("build", WHERE));
    let repo = GitFixture::open(&fixture.app());
    repo.commit_all("the guild");
    let commit = repo.git(&["rev-parse", "HEAD"]);

    let ran = quest_in(&fixture, "build", WorkspaceChoice::Worktree).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        ran.events
    );
    let id = ran.outcome.result.quest_id.expect("an ID");
    let worktree = own_directory(&fixture, &ran);
    assert_eq!(quest_workspace(&ran), worktree);
    assert_eq!(printed(&ran, "build"), worktree.display().to_string());
    assert_eq!(
        fixture.cwds(),
        std::slice::from_ref(&worktree),
        "the member's step works there too"
    );
    let branch = format!("pandra/{}", id.short());
    assert_eq!(repo.git(&["rev-parse", &branch]), commit);
    assert_eq!(
        GitFixture::open(&worktree)
            .git(&["symbolic-ref", "HEAD"])
            .trim(),
        format!("refs/heads/{branch}")
    );
    let sessions = fixture.open_sessions();
    let quests: Vec<_> = sessions
        .list()
        .expect("listed")
        .into_iter()
        .map(|listed| match listed {
            Listed::Record(record) => record.workspace_quest,
            Listed::Invalid { .. } => panic!("an invalid record: {listed:?}"),
        })
        .collect();
    assert_eq!(quests, [Some(id)]);
}

#[tokio::test]
async fn a_command_first_quest_works_in_the_directory_it_creates() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("build", WHERE));

    let ran = quest_in(&fixture, "build", WorkspaceChoice::Generated).await;

    assert_eq!(
        ran.outcome.result.outcome,
        QuestOutcome::Completed,
        "{:?}",
        ran.events
    );
    let directory = own_directory(&fixture, &ran);
    assert_eq!(quest_workspace(&ran), directory);
    assert_eq!(printed(&ran, "build"), directory.display().to_string());
    assert_eq!(fixture.cwds(), std::slice::from_ref(&directory));
    assert!(!directory.join(".git").exists(), "not a worktree");
}

#[tokio::test]
async fn a_worktree_in_a_repository_with_no_commit_refuses_the_quest_before_any_approval() {
    let fixture = quest_fixture().await;
    // The reviewer is pinned and not approved, which the quest would approve with `--yes`.
    fixture.lock().await;

    let ran = quest(
        &fixture.yes(),
        QuestRequest {
            workspace: WorkspaceChoice::Worktree,
            ..request("change")
        },
    )
    .await;

    let error = ran.error().expect("the preflight fails");
    assert_eq!(error.code, ErrorCode::PreflightFailed, "{error:?}");
    assert!(
        issues(error).contains(&(IssueCode::WorktreeUnavailable, None)),
        "{error:?}"
    );
    assert_eq!(ran.outcome.result.quest_id, None);
    assert_eq!(fixture.approvals(), 0, "no approval was written");
    assert!(fixture.nothing_created());
    assert!(!fixture.data().join("quests").exists());
}

#[tokio::test]
async fn a_workspace_that_cannot_be_created_leaves_no_quest() {
    if skip_as_root() {
        return;
    }
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("build", &one_command_step("build", "echo built")));
    let workspaces = fixture.data().join("workspaces");
    fs::create_dir_all(&workspaces).expect("the workspaces' directory");
    fs::set_permissions(&workspaces, fs::Permissions::from_mode(0o500)).expect("read-only");

    let ran = quest_in(&fixture, "build", WorkspaceChoice::Generated).await;

    fs::set_permissions(&workspaces, fs::Permissions::from_mode(0o700)).expect("writable");
    let error = ran.error().expect("the creation fails");
    assert_eq!(error.code, ErrorCode::IoError, "{error:?}");
    assert_eq!(ran.outcome.result.quest_id, None);
    assert!(ran.outcome.hold.is_none());
    assert_eq!(
        fs::read_dir(fixture.data().join("quests")).map_or(0, Iterator::count),
        0,
        "no quest's record stays"
    );
}

#[tokio::test]
async fn a_failed_command_first_quest_leaves_its_work_in_its_worktree_without_sessions() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("say", &say("exit 3\n")));
    GitFixture::open(&fixture.app()).commit_all("the guild");

    let ran = quest_in(&fixture, "say", WorkspaceChoice::Worktree).await;

    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(
        place(ran.outcome.work.as_ref()),
        Some((own_directory(&fixture, &ran), false))
    );
}

#[tokio::test]
async fn a_quest_names_the_directory_it_created_when_a_step_left_files_in_it() {
    for (script, noticed) in [("echo built > built.txt\n", true), ("echo built\n", false)] {
        let fixture = quest_fixture().await;
        with_bash(&fixture);
        fixture.write_guild(&fixture.write_quest("say", &say(script)));

        let ran = quest_in(&fixture, "say", WorkspaceChoice::Generated).await;

        assert_eq!(
            ran.outcome.result.outcome,
            QuestOutcome::Completed,
            "{script}"
        );
        assert_eq!(
            ran.outcome.workspace_notice,
            noticed.then(|| own_directory(&fixture, &ran)),
            "{script}"
        );
    }
}

#[tokio::test]
async fn a_command_first_quest_in_the_current_directory_passes_the_preflight() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("build", &one_command_step("build", "echo built")));

    let ran = quest(&fixture.context(), here("build")).await;

    assert!(passed_preflight(&ran), "{:?}", ran.error());
    assert_eq!(
        quest_workspace(&ran),
        fs::canonicalize(fixture.app()).expect("the current directory")
    );
    // No workspace is created; the directory itself may be, as the quest opens the sessions to
    // record itself.
    assert_eq!(
        fs::read_dir(fixture.data().join("workspaces")).map_or(0, Iterator::count),
        0
    );
}

/// The quest file of a quest `say`: one command step that runs `script`.
pub(super) fn say(script: &str) -> String {
    one_command_step("say", script)
}

/// A fixture whose guild has `quests`, each a name and its quest file, with the schema
/// `schemas/done.json` in each quest's directory, `bash` on its `PATH`, and its members locked.
pub(super) async fn commands_fixture(quests: &[(&str, &str)]) -> GuildFixture {
    with_quests(quest_fixture().await, quests).await
}

/// `fixture` with `bash` on its `PATH`, and its guild's `quests`, each a name and its quest file,
/// with the schema `schemas/done.json` in each quest's directory, its members locked.
pub(super) async fn with_quests(fixture: GuildFixture, quests: &[(&str, &str)]) -> GuildFixture {
    with_bash(&fixture);
    for (name, _) in quests {
        fixture.write_schema(name, "done.json", DONE);
    }
    fixture.write_guild(&fixture.write_quests(quests));
    fixture.lock().await;
    fixture
}

/// A schema whose `done` decides the `next`.
const DONE: &str =
    r#"{"type":"object","properties":{"done":{"type":"boolean"}},"required":["done"]}"#;

/// The `step_result` of the run of `step`.
pub(super) fn step_result(ran: &Ran, step: &str) -> RunResult {
    of_step(ran, step)
        .find_map(|event| match event {
            Event::Result(result) => Some(result.clone()),
            _ => None,
        })
        .expect("a step_result")
}

/// A command's `step_result`: no session and no usage.
fn command_result(outcome: Outcome, exit_code: i32) -> RunResult {
    RunResult {
        refused_beyond_limit: 0,
        session_id: None,
        outcome,
        exit_code,
        skills: None,
        usage: NO_USAGE,
    }
}

/// The usage of a run that reported none.
const NO_USAGE: Usage = Usage {
    input_tokens: None,
    output_tokens: None,
    cached_input_tokens: None,
    cost_usd: None,
};

#[tokio::test]
async fn a_command_steps_output_is_its_stdout_without_trailing_newlines() {
    let fixture = commands_fixture(&[
        ("say", &say("printf 'hi\\n\\n'\n")),
        (
            "pass",
            r#"[[steps]]
name = "say"
run = "printf 'hi\\n\\n'"

[[steps]]
name = "write"
member = "writer"
prompt = "Got: ${{ steps.previous.output }}."
"#,
        ),
    ])
    .await;

    let said = quest(&fixture.context(), here("say")).await;
    let passed = quest(&fixture.context(), here("pass")).await;

    assert_eq!(said.outcome.exit_code(), 0, "{:?}", said.events);
    let answer = answer(&said).expect("the quest's answer");
    assert_eq!((answer.text.as_deref(), &answer.data), (Some("hi"), &None));
    assert_eq!(
        step_result(&said, "say"),
        command_result(Outcome::Completed, 0)
    );
    assert_eq!(
        said.outcome.result.usage, NO_USAGE,
        "a command adds no usage"
    );
    assert_eq!(passed.outcome.exit_code(), 0, "{:?}", passed.events);
    assert_eq!(fixture.prompts(), ["Got: hi."]);
    assert_eq!(
        passed.outcome.result.usage,
        step_result(&passed, "write").usage,
        "the member's usage alone"
    );
}

#[tokio::test]
async fn a_command_steps_next_compares_its_output() {
    let fixture = commands_fixture(&[(
        "jump",
        r#"[[steps]]
name = "labels"
run = "echo true"
next = [{ when = { output = "true" }, to = "last" }]

[[steps]]
name = "skipped"
run = "exit 9"

[[steps]]
name = "last"
run = "echo last"
"#,
    )])
    .await;

    let ran = quest(&fixture.context(), here("jump")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    assert_eq!(answer(&ran).and_then(|a| a.text.as_deref()), Some("last"));
    assert_eq!(of_step(&ran, "skipped").count(), 0);
}

/// The quest file of a quest `json`: a command step with `output-schema` that runs `script`,
/// ending the quest when its output is done, then a step that fails.
fn json_quest(script: &str) -> String {
    format!(
        r#"[[steps]]
name = "decide"
run = "{script}"
output-schema = "schemas/done.json"
next = [{{ when = {{ output.done = true }}, to = "end" }}]

[[steps]]
name = "after"
run = "exit 9"
"#
    )
}

#[tokio::test]
async fn a_command_step_with_a_schema_answers_its_json() {
    let fixture = commands_fixture(&[("json", &json_quest(r#"echo '{\"done\":true}'"#))]).await;

    let ran = quest(&fixture.context(), here("json")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let answer = answer(&ran).expect("the quest's answer");
    assert_eq!(answer.data, Some(json!({ "done": true })));
    let step_answer = of_step(&ran, "decide").find_map(|event| match event {
        Event::Answer(answer) => Some(answer.clone()),
        _ => None,
    });
    assert_eq!(step_answer, Some(answer.clone()), "the step's own answer");
    assert_eq!(of_step(&ran, "after").count(), 0);
}

#[tokio::test]
async fn a_command_steps_output_that_does_not_match_its_schema_fails_the_quest() {
    let fixture = commands_fixture(&[("json", &json_quest("echo nope"))]).await;

    let ran = quest(&fixture.context(), here("json")).await;

    let error = ran.error().expect("the quest's error");
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch);
    assert_eq!(
        error.details.as_ref().map(|d| &d["answer"]),
        Some(&json!("nope"))
    );
    assert_eq!(ran.outcome.exit_code(), 1);
    let result = step_result(&ran, "decide");
    assert_eq!((result.outcome, result.exit_code), (Outcome::Completed, 0));
    assert!(!of_step(&ran, "decide").any(|event| matches!(event, Event::Answer(_))));
}

#[tokio::test]
async fn a_failed_command_step_fails_the_quest_with_its_report() {
    let fixture = commands_fixture(&[(
        "say",
        &format!(
            "{}{}",
            say("echo out\nexit 3\n\n"),
            "[[steps]]\nname = \"after\"\nrun = \"echo after\"\n"
        ),
    )])
    .await;

    let ran = quest(&fixture.context(), here("say")).await;

    let error = ran.error().expect("the quest's error");
    assert_eq!(error.code, ErrorCode::QuestCommandFailed);
    assert_eq!(
        error.message,
        "The script exited with status 3.\n\nScript:\necho out\nexit 3\n\nOutput:\nout"
    );
    assert_eq!(
        error.details,
        Some(json!({
            "step": "say",
            "status": 3,
            "script": "echo out\nexit 3\n\n",
            "output": "out",
        }))
    );
    assert_eq!(ran.outcome.exit_code(), 3);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(step_result(&ran, "say"), command_result(Outcome::Failed, 3));
    assert_eq!(of_step(&ran, "after").count(), 0);
}

#[tokio::test]
async fn a_failed_commands_report_is_inert_in_its_message_only() {
    let fixture =
        commands_fixture(&[("say", &say("printf 'a\\033[31m\\nb\\n' >&2; exit 1\n"))]).await;

    let ran = quest(&fixture.context(), here("say")).await;

    let error = ran.error().expect("the quest's error");
    assert!(
        error.message.ends_with("\n\nOutput:\na\\u{1b}[31m\nb"),
        "{}",
        error.message
    );
    assert_eq!(
        error.details.as_ref().map(|d| &d["output"]),
        Some(&json!("a\u{1b}[31m\nb"))
    );
}

#[tokio::test]
async fn a_command_step_that_writes_too_much_fails_the_quest() {
    // 16 MiB and one byte, without a newline.
    let fixture = commands_fixture(&[("say", &say("printf '%*s' 16777217 ''\n"))]).await;

    let ran = quest(&fixture.context(), here("say")).await;

    let error = ran.error().expect("the quest's error");
    assert_eq!(error.code, ErrorCode::QuestCommandFailed);
    assert!(
        error
            .message
            .starts_with("The script was stopped for writing more than 16 MiB on stdout.\n"),
        "{}",
        error.message.lines().next().unwrap_or_default()
    );
    assert_eq!(
        error.details.as_ref().map(|d| &d["status"]),
        Some(&Value::Null)
    );
    assert_eq!(ran.outcome.exit_code(), 1);
    let result = step_result(&ran, "say");
    assert_eq!((result.outcome, result.exit_code), (Outcome::Failed, 1));
}

#[tokio::test]
async fn a_script_that_cannot_start_fails_inside_its_step() {
    let fixture = quest_fixture().await;
    let bash = fixture.root.path().join("bin/bash");
    fs::write(&bash, "#!/nonexistent/interpreter\n").expect("write bash");
    fs::set_permissions(&bash, fs::Permissions::from_mode(0o755)).expect("make it executable");
    fixture.write_guild(&fixture.write_quest("say", &say("echo hi\n")));

    let ran = quest(&fixture.context(), here("say")).await;

    assert_eq!(ran.error(), None, "no error of the quest's own");
    let error = of_step(&ran, "say")
        .find_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
        .expect("the step's error");
    assert_eq!(error.code, ErrorCode::LaunchFailed);
    let result = step_result(&ran, "say");
    assert_eq!((result.outcome, result.exit_code), (Outcome::Failed, 1));
    assert_eq!(ran.outcome.exit_code(), 1);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
}

/// A sink that keeps every event and cancels `token` when a command writes its first line.
#[derive(Debug, Default)]
struct CancelOnOutput {
    token: CancelToken,
    events: Mutex<Vec<Event>>,
}

impl EventSink for CancelOnOutput {
    fn emit(&self, event: Event) {
        if let Event::Step { event: inner, .. } = &event
            && matches!(**inner, Event::Activity(ConversationUpdate::Output { .. }))
        {
            self.token.cancel();
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

#[tokio::test]
async fn an_interrupted_command_step_ends_the_quest_interrupted() {
    let fixture = commands_fixture(&[("say", &say("echo ready\nwhile :; do :; done\n"))]).await;
    let sink = Arc::new(CancelOnOutput::default());
    let cx = fixture
        .context()
        .with_cancel(sink.token.clone())
        .with_events(Arc::<CancelOnOutput>::clone(&sink));
    let sockets = TempDir::new();

    let outcome = quest_run_in(&cx, here("say"), sockets.path()).await;

    let ran = Ran {
        outcome,
        events: sink.events.lock().expect("not poisoned").clone(),
    };
    assert_eq!(ran.outcome.exit_code(), 130, "{:?}", ran.events);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Interrupted);
    let result = step_result(&ran, "say");
    assert_eq!(
        (result.outcome, result.exit_code),
        (Outcome::Interrupted, 130)
    );
    assert!(
        of_step(&ran, "say").any(
            |event| matches!(event, Event::Error(error) if error.code == ErrorCode::Interrupted)
        ),
        "the step reports its interruption as a member run does"
    );
    assert_eq!(ran.error(), None, "no error of the quest's own");
}

#[tokio::test]
async fn a_command_after_a_member_works_in_the_quests_new_workspace() {
    let fixture = commands_fixture(&[(
        "where",
        r#"[[steps]]
name = "write"
member = "writer"

[[steps]]
name = "where"
run = "pwd"
"#,
    )])
    .await;

    let ran = quest(&fixture.context(), request("where")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let cwds = fixture.cwds();
    let pwd = answer(&ran).and_then(|a| a.text.clone()).expect("pwd");
    assert_eq!(
        fs::canonicalize(pwd).expect("canonical"),
        fs::canonicalize(&cwds[0]).expect("canonical")
    );
    assert_ne!(cwds[0], fixture.app());
}

#[tokio::test]
async fn a_command_works_in_a_relative_directory_of_the_current_one() {
    let fixture = commands_fixture(&[("say", &say("pwd"))]).await;
    let sub = fixture.app().join("sub");
    fs::create_dir(&sub).expect("create sub");
    let request = QuestRequest {
        workspace: WorkspaceChoice::Directory(PathBuf::from("sub")),
        ..request("say")
    };

    let ran = quest(&fixture.context(), request).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let pwd = answer(&ran).and_then(|a| a.text.clone()).expect("pwd");
    assert_eq!(
        fs::canonicalize(pwd).expect("canonical"),
        fs::canonicalize(sub).expect("canonical")
    );
}

/// The quest file of a quest `checked`: `write`, checked by a command `tests` that runs `script`,
/// with `max-retries` and `more` written after the check.
fn checked(script: &str, max_retries: u32, more: &str) -> String {
    format!(
        r#"[[steps]]
name = "write"
member = "writer"
max-retries = {max_retries}

[[steps.checks]]
name = "tests"
run = '''
{script}'''
{more}"#
    )
}

/// A check starts as soon as the checks it needs approve, while another check still runs:
/// `tests` approves only once `code` ran, which waits for `quick` alone.
#[tokio::test]
async fn a_check_starts_while_an_unrelated_check_still_runs() {
    // Only `bash` is on the fixture's `PATH`, and macOS may have bash 3.2: a loop of builtins
    // that waits at most 5 s.
    let slow = "while (( SECONDS < 5 )); do [[ -e code-ran ]] && exit 0; done\nexit 1\n";
    let more = "\n[[steps.checks]]\nname = \"quick\"\nrun = \"true\"\n\n[[steps.checks]]\nname = \"code\"\nneeds = [\"quick\"]\nrun = \": > code-ran\"\n";
    let fixture = commands_fixture(&[("checked", &checked(slow, 0, more))]).await;

    let ran = quest(&fixture.context(), here("checked")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let mut approved: Vec<(String, bool)> = verdicts(&ran)
        .into_iter()
        .map(|(check, verdict, _)| (check, verdict.approved))
        .collect();
    approved.sort();
    assert_eq!(
        approved,
        [
            ("code".to_owned(), true),
            ("quick".to_owned(), true),
            ("tests".to_owned(), true)
        ]
    );
}

/// Each verdict the quest reported: the check, its verdict, and its exit status.
pub(super) fn verdicts(ran: &Ran) -> Vec<(String, Verdict, Option<i32>)> {
    ran.events
        .iter()
        .filter_map(|event| match event {
            Event::Quest(QuestNotice::Verdict {
                check,
                verdict,
                exit_status,
                ..
            }) => Some((check.clone(), verdict.clone(), *exit_status)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_command_check_that_fails_sends_the_step_back_with_its_report() {
    let script = "test -f approved || { echo nope; : > approved; exit 1; }\n";
    let fixture = commands_fixture(&[("checked", &checked(script, 1, ""))]).await;

    let ran = quest(&fixture.context(), here("checked")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let report = "The script exited with status 1.\n\nScript:\ntest -f approved || { echo nope; : > approved; exit 1; }\n\nOutput:\nnope";
    let refused = json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": report }],
        "notes": "",
    });
    let approved = json!({ "approved": true, "findings": [], "notes": "" });
    let verdict =
        |value: &Value| serde_json::from_value::<Verdict>(value.clone()).expect("a verdict");
    assert_eq!(
        verdicts(&ran),
        [
            ("tests".to_owned(), verdict(&refused), Some(1)),
            ("tests".to_owned(), verdict(&approved), Some(0)),
        ]
    );
    let answers: Vec<_> = of_step(&ran, "tests")
        .filter_map(|event| match event {
            Event::Answer(answer) => answer.data.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(answers, [refused.clone(), approved]);
    assert_eq!(
        runs(&ran),
        [
            ("write".to_owned(), 1),
            ("tests".to_owned(), 1),
            ("write".to_owned(), 2),
            ("tests".to_owned(), 2),
        ]
    );
    assert_eq!(
        step_result(&ran, "tests"),
        command_result(Outcome::Completed, 1)
    );
    let prompts = fixture.prompts();
    assert_eq!(
        prompts.len(),
        2,
        "the step, then its send-back: {prompts:?}"
    );
    assert!(
        prompts[1].ends_with(&format!("## tests\n{refused}")),
        "{}",
        prompts[1]
    );
    assert_ne!(
        ran.outcome.result.usage, NO_USAGE,
        "the member's usage alone: a command check adds no usage"
    );
}

#[tokio::test]
async fn a_failing_member_check_interrupts_a_command_check() {
    let review = "\n[[steps.checks]]\nname = \"review\"\nmember = \"writer\"\nprompt = \"Review: ${{ steps.previous.output }}\"\n";
    let fixture = quest_fixture_playing(&Scenario::choosing(&[
        (
            "Review: ",
            Reply::Fail {
                subtype: "error_during_execution".to_owned(),
                text: "Broken.".to_owned(),
                exit: 3,
            },
        ),
        ("", Reply::Text("Done.".to_owned())),
    ]))
    .await;
    let fixture = with_quests(
        fixture,
        &[("checked", &checked("while :; do :; done\n", 1, review))],
    )
    .await;

    let ran = quest(&fixture.context(), here("checked")).await;

    let result = step_result(&ran, "tests");
    assert_eq!(
        (result.outcome, result.exit_code),
        (Outcome::Interrupted, 130),
        "{:?}",
        ran.events
    );
    let failed = step_result(&ran, "review");
    assert_eq!(failed.outcome, Outcome::Failed);
    assert_eq!(ran.outcome.result.outcome, QuestOutcome::Failed);
    assert_eq!(ran.outcome.result.exit_code, failed.exit_code);
    assert_eq!(verdicts(&ran), Vec::new());
}

#[tokio::test]
async fn a_quest_in_another_quests_workspace_is_a_usage_error() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quest("build", &one_command_step("build", "echo built")));

    let ran = quest_in(
        &fixture,
        "build",
        WorkspaceChoice::Quest(pandra_protocol::QuestId::from_random_bytes([1; 16])),
    )
    .await;

    let error = ran.error().expect("refused");
    assert_eq!(error.code, ErrorCode::UsageError, "{error:?}");
    assert_eq!(ran.outcome.result.quest_id, None);
}

/// A member's run builds its project again after the preflight, so it gets what an earlier step
/// changed in it.
#[tokio::test]
async fn a_member_a_command_changed_is_built_again() {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_agent("writer", "Before.\n");
    fixture.write_guild(&fixture.write_quest(
        "edit",
        "[[steps]]\nname = \"edit\"\nrun = \"printf 'After.\\\\n' > agents/writer/instructions.md\"\n\n[[steps]]\nname = \"write\"\nmember = \"writer\"\nprompt = \"Write.\"\n",
    ));
    fixture.lock().await;

    let ran = quest(&fixture.context(), here("edit")).await;

    assert_eq!(ran.outcome.exit_code(), 0, "{:?}", ran.events);
    let launch = fixture
        .claude()
        .invocations()
        .into_iter()
        .find(|invocation| !invocation.stdin.is_empty())
        .expect("the member's launch");
    let flag = launch
        .argv
        .iter()
        .position(|arg| arg == "--append-system-prompt-file")
        .expect("the instructions");
    let instructions = fs::read_to_string(&launch.argv[flag + 1]).expect("the instructions");
    assert!(instructions.contains("After."), "{instructions}");
    assert!(!instructions.contains("Before."), "{instructions}");
}
