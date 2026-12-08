//! A quest's workspace goes with the last of its users: the quest's record and every session that
//! works in it, whichever removal takes the last of them, and a worktree that holds work keeps
//! them unless forced.

use std::ffi::OsStr;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_ops::session::session_prune;
use pandra_ops::{
    Answer, Confirmations, ContextOptions, Interaction, OpError, OperationLimits, PromptError,
    Prompter, PruneRequest, QuestRemoveRequest, QuestRequest, Question, RemoveOnExit, SecretAnswer,
    WorkspaceChoice, quest_rm, system_prune,
};
use pandra_protocol::{
    ErrorCode, Event, IssueCode, QuestId, SessionId, SessionRemoveDocument, SessionState,
};
use pandra_state::testing::quest_record;
use pandra_state::{
    Force, QuestLock, QuestRecord, Sessions, WorkspaceKind, WorkspaceRecord, WorktreeRecord,
};
use pandra_test_support::{ChildTest, GitFixture, TempDir, one_command_step, one_step};

use super::commands::with_bash;
use super::record::{Recorded, kept, quest_dir, recorded, sessions_of};
use crate::common::guild::GuildFixture;

use super::{list, quest_fixture, request};
use crate::common::quests::switch_from;
use crate::owners::{FAILPOINT, FORCE, ROOT, SESSION};
use crate::scripted_prompter::ScriptedPrompter;

mod held;

/// A command that commits a file on the worktree's branch.
pub(super) const COMMIT: &str = "echo work > work.txt && git add work.txt && git -c user.name=t -c user.email=t@example.com commit -qm work";

/// The quest file of a quest `built`: two steps of the member `writer`, then a command that runs
/// `script`.
pub(super) fn built(script: &str) -> String {
    format!(
        "[[steps]]\nname = \"plan\"\nmember = \"writer\"\n\n[[steps]]\nname = \"implement\"\nmember = \"writer\"\n\n[[steps]]\nname = \"build\"\nrun = '''\n{script}'''\n"
    )
}

/// The quest file of a quest `built` with one command step that runs `script`.
pub(super) fn command_only(script: &str) -> String {
    one_command_step("build", script)
}

/// A fixture whose guild has the quest `built` of the quest file `built`, with `bash` on its
/// `PATH`, its guild committed.
pub(super) async fn fixture_with(built: &str) -> GuildFixture {
    fixture_with_quests(&[("built", built)]).await
}

/// A fixture whose guild has each of `quests`, a name and its quest file's text, with `bash` on
/// its `PATH`, its guild committed.
pub(super) async fn fixture_with_quests(quests: &[(&str, &str)]) -> GuildFixture {
    let fixture = quest_fixture().await;
    with_bash(&fixture);
    fixture.write_guild(&fixture.write_quests(quests));
    fixture.lock().await;
    GitFixture::open(&fixture.app()).commit_all("the guild");
    fixture
}

/// The quest `built` run in `workspace`, which has ended once this returns.
pub(super) async fn ended(fixture: &GuildFixture, workspace: WorkspaceChoice) -> Recorded {
    let mut ran = run(fixture, workspace, RemoveOnExit::Keep).await;
    drop(ran.outcome.hold.take());
    ran
}

async fn run(fixture: &GuildFixture, workspace: WorkspaceChoice, remove: RemoveOnExit) -> Recorded {
    recorded(
        fixture,
        QuestRequest {
            workspace,
            remove,
            ..request("built")
        },
    )
    .await
}

/// The quest's own directory among the generated workspaces.
pub(super) fn own_directory(fixture: &GuildFixture, id: QuestId) -> std::path::PathBuf {
    fixture.quest_workspace(id)
}

/// The local branches of the guild's repository.
pub(super) fn branches(fixture: &GuildFixture) -> Vec<String> {
    fixture.branches()
}

async fn rm(
    fixture: &GuildFixture,
    sessions: &[String],
    force: Force,
) -> Result<SessionRemoveDocument, OpError> {
    fixture.session_rm(sessions, force).await
}

fn workspace_removed(document: &SessionRemoveDocument) -> Vec<bool> {
    document
        .removed
        .iter()
        .map(|removed| removed.workspace_removed)
        .collect()
}

#[tokio::test]
async fn removing_every_session_of_an_ended_quest_takes_its_worktree_and_branch() {
    let fixture = fixture_with(&built("git branch made-by-step")).await;
    let ran = ended(&fixture, WorkspaceChoice::Worktree).await;
    let id = ran.id();
    let sessions = sessions_of(&fixture, id);
    assert_eq!(sessions.len(), 2);

    let removed = rm(&fixture, &sessions, Force::No).await.expect("removed");

    assert_eq!(workspace_removed(&removed), [false, true]);
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
    let branches = branches(&fixture);
    assert!(
        !branches.contains(&format!("pandra/{}", id.short())),
        "{branches:?}"
    );
    assert!(
        branches.contains(&"made-by-step".to_owned()),
        "{branches:?}"
    );
}

#[tokio::test]
async fn the_last_session_keeps_a_worktree_with_a_commit_until_forced() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let sessions = sessions_of(&fixture, id);
    rm(&fixture, &sessions[..1], Force::No)
        .await
        .expect("the first goes");

    let refused = rm(&fixture, &sessions[1..], Force::No)
        .await
        .expect_err("protected");
    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    assert!(own_directory(&fixture, id).is_dir());
    assert!(quest_dir(&fixture, id).is_dir());

    let forced = rm(&fixture, &sessions[1..], Force::Yes)
        .await
        .expect("forced");
    assert_eq!(workspace_removed(&forced), [true]);
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
    assert!(!branches(&fixture).contains(&format!("pandra/{}", id.short())));
}

#[tokio::test]
async fn prune_finishes_a_forced_removal_of_the_last_session_with_its_worktree() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let sessions = sessions_of(&fixture, id);
    rm(&fixture, &sessions[..1], Force::No)
        .await
        .expect("the first goes");
    let last = sessions[1].clone();

    let mut child = ChildTest::spawn(
        "owners::remover_role",
        "remover",
        &[
            (ROOT, fixture.root.path().as_os_str()),
            (SESSION, OsStr::new(&last)),
            (FAILPOINT, OsStr::new("AfterRemovalIntent")),
            (FORCE, OsStr::new("1")),
        ],
    );
    assert!(!child.wait().success(), "the remover died");
    let last: SessionId = last.parse().expect("an ID");
    let removing = fixture
        .open_sessions()
        .read(&last)
        .expect("readable")
        .expect("a record");
    assert_eq!(removing.state, SessionState::Removing);

    session_prune(&fixture.yes()).await.expect("pruned");

    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
    assert!(!branches(&fixture).contains(&format!("pandra/{}", id.short())));
}

#[tokio::test]
async fn a_session_a_tui_run_created_keeps_the_quests_worktree() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let switched = switch_from(
        &fixture.context(),
        sockets.path(),
        &sessions[1].parse().expect("an ID"),
    )
    .await
    .to_string();

    let removed = rm(&fixture, &sessions, Force::No).await.expect("removed");
    assert_eq!(workspace_removed(&removed), [false, false]);
    assert!(!quest_dir(&fixture, id).exists(), "the record went");
    assert!(
        own_directory(&fixture, id).is_dir(),
        "the switched session keeps it"
    );

    let refused = rm(&fixture, std::slice::from_ref(&switched), Force::No)
        .await
        .expect_err("protected");
    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    let forced = rm(&fixture, &[switched], Force::Yes).await.expect("forced");
    assert_eq!(workspace_removed(&forced), [true]);
    assert!(!own_directory(&fixture, id).exists());
}

#[tokio::test]
async fn a_forced_removal_of_the_last_user_takes_a_record_the_quest_kept() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let mut ran = run(&fixture, WorkspaceChoice::Worktree, RemoveOnExit::Keep).await;
    let id = ran.id();
    let sessions = sessions_of(&fixture, id);
    let sockets = TempDir::new();
    let switched = switch_from(
        &fixture.context(),
        sockets.path(),
        &sessions[1].parse().expect("an ID"),
    )
    .await
    .to_string();
    // Removed while the quest still holds its lock, so no sweep takes the record.
    rm(&fixture, &sessions, Force::No).await.expect("removed");
    drop(ran.outcome.hold.take());
    assert!(quest_dir(&fixture, id).is_dir());

    let refused = rm(&fixture, std::slice::from_ref(&switched), Force::No)
        .await
        .expect_err("protected");
    assert_eq!(refused.code(), ErrorCode::WorkspaceProtected, "{refused:?}");
    let forced = rm(&fixture, &[switched], Force::Yes).await.expect("forced");

    assert_eq!(workspace_removed(&forced), [true]);
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn prune_keeps_a_sessionless_quest_whose_worktree_holds_work() {
    let fixture = fixture_with(&command_only(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(kept(&pruned.warnings), [format!("\"{id}\"")]);
    let warning = &pruned.warnings[0];
    let config = fixture.config_file();
    let step = format!(
        "pandra --config-file {} quest remove --force {id}",
        config.display()
    );
    // `quest remove` works from any directory, so the step stands alone on its line.
    assert!(
        warning
            .message
            .ends_with(&format!("To remove both anyway:\n  {step}")),
        "{}",
        warning.message
    );
    assert!(own_directory(&fixture, id).is_dir());
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn prune_removes_a_sessionless_quest_with_its_worktree() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(kept(&pruned.warnings), Vec::<String>::new());
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn prune_removes_a_quest_whose_worktree_was_never_created() {
    let fixture = fixture_with(&command_only("true")).await;
    let repo = GitFixture::open(&fixture.app());
    let id = QuestId::from_random_bytes([6; 16]);
    let sessions = fixture.open_sessions();
    // Its owner wrote the record and died before it created the worktree.
    let created = sessions
        .create_quest(
            &QuestRecord {
                name: "built".parse().expect("a quest name"),
                guild: fixture.guild_file(),
                guild_identity: fixture.guild_file(),
                workspace: WorkspaceRecord {
                    path: own_directory(&fixture, id).display().to_string(),
                    kind: WorkspaceKind::Worktree(WorktreeRecord {
                        common_dir: fixture.app().join(".git").display().to_string(),
                        branch: format!("pandra/{}", id.short()),
                        start_commit: repo.git(&["rev-parse", "HEAD"]).trim().to_owned(),
                    }),
                },
                ..quest_record(id)
            },
            "",
        )
        .expect("the record");
    drop(created);

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert!(pruned.warnings.is_empty(), "{:?}", pruned.warnings);
    assert!(!quest_dir(&fixture, id).exists());
}

/// A context in the guild's directory that asks `prompter` on a terminal.
fn asking(fixture: &GuildFixture, prompter: Arc<dyn Prompter>) -> pandra_ops::Context {
    fixture
        .context_with(
            ContextOptions {
                interaction: Interaction::Terminal,
                confirmations: Confirmations::Ask,
                ..ContextOptions::default()
            },
            &[],
        )
        .with_prompter(prompter)
}

#[tokio::test]
async fn prune_asks_before_it_removes_a_sessionless_quests_files() {
    let fixture = fixture_with(&command_only("echo made > made.txt")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let made = own_directory(&fixture, id).join("made.txt");

    let nobody = fixture.context_with(
        ContextOptions {
            interaction: Interaction::NonInteractive,
            confirmations: Confirmations::Ask,
            ..ContextOptions::default()
        },
        &[],
    );
    let refused = session_prune(&nobody).await.expect_err("nobody to ask");
    assert_eq!(refused.code(), ErrorCode::ConfirmationRequired);
    assert!(made.is_file());

    let no = Arc::new(ScriptedPrompter::new(vec![Answer::No], Vec::new()));
    session_prune(&asking(&fixture, no))
        .await
        .expect("declined");
    assert!(made.is_file() && quest_dir(&fixture, id).is_dir());

    let yes = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    session_prune(&asking(&fixture, Arc::<ScriptedPrompter>::clone(&yes)))
        .await
        .expect("pruned");
    let asked: Vec<String> = yes
        .asked()
        .into_iter()
        .map(|question| match question {
            Question::Confirm { message, .. } => message,
            other => panic!("a confirmation: {other:?}"),
        })
        .collect();
    assert_eq!(
        asked,
        ["Remove 1 quest? 1 workspace with content will be deleted with it."]
    );
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn prune_asks_for_sessions_and_quests_counting_only_workspaces_with_files() {
    let fixture = fixture_with_quests(&[
        ("built", &command_only("true")),
        ("wrote", &one_step("plan", "writer")),
    ])
    .await;
    // A quest with no session, whose workspace stays empty, and one with a session.
    let sessionless = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let mut wrote = recorded(
        &fixture,
        QuestRequest {
            workspace: WorkspaceChoice::Generated,
            remove: RemoveOnExit::Keep,
            ..request("wrote")
        },
    )
    .await;
    drop(wrote.outcome.hold.take());
    assert_eq!(sessions_of(&fixture, wrote.id()).len(), 1);

    let yes = Arc::new(ScriptedPrompter::new(vec![Answer::Yes], Vec::new()));
    session_prune(&asking(&fixture, Arc::<ScriptedPrompter>::clone(&yes)))
        .await
        .expect("pruned");

    let asked: Vec<String> = yes
        .asked()
        .into_iter()
        .map(|question| match question {
            Question::Confirm { message, .. } => message,
            other => panic!("a confirmation: {other:?}"),
        })
        .collect();
    assert_eq!(
        asked,
        ["Remove 1 session and 1 quest? 0 workspaces with content will be deleted with them."]
    );
    assert!(!quest_dir(&fixture, sessionless).exists());
    assert!(!quest_dir(&fixture, wrote.id()).exists());
}

#[tokio::test]
async fn prune_asks_nothing_for_a_quest_it_keeps_for_its_work() {
    let fixture = fixture_with(&command_only(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    // Nobody can be asked, so a question would fail the prune.
    let nobody = fixture.context_with(
        ContextOptions {
            interaction: Interaction::NonInteractive,
            confirmations: Confirmations::Ask,
            ..ContextOptions::default()
        },
        &[],
    );

    let pruned = session_prune(&nobody).await.expect("asked nothing");

    assert_eq!(kept(&pruned.warnings), [format!("\"{id}\"")]);
    assert!(quest_dir(&fixture, id).is_dir());
}

/// Ends the quest whose lock it holds, then answers yes, as when a quest ends while the person
/// reads the question.
#[derive(Debug)]
struct EndsAQuest(Mutex<Option<QuestLock>>);

impl Prompter for EndsAQuest {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        drop(self.0.lock().expect("not poisoned").take());
        Ok(Answer::Yes)
    }

    fn ask_secret(&self, _message: &str) -> Result<SecretAnswer, PromptError> {
        unreachable!("prune asks for no hidden value")
    }
}

#[tokio::test]
async fn a_quest_that_ends_while_prune_asks_is_not_removed() {
    let fixture = fixture_with(&command_only("echo made > made.txt")).await;
    let first = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let mut running = run(&fixture, WorkspaceChoice::Generated, RemoveOnExit::Keep).await;
    let second = running.id();
    let prompter = Arc::new(EndsAQuest(Mutex::new(running.outcome.hold.take())));

    session_prune(&asking(&fixture, prompter))
        .await
        .expect("pruned");

    assert!(!quest_dir(&fixture, first).exists());
    assert!(quest_dir(&fixture, second).is_dir());
    assert!(own_directory(&fixture, second).join("made.txt").is_file());
}

/// The codes of the warnings of a quest that ran.
fn warnings(ran: &Recorded) -> Vec<IssueCode> {
    ran.events()
        .iter()
        .filter_map(|event| match event {
            Event::Warning(issue) => Some(issue.code),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn rm_takes_the_quests_worktree_without_work_with_its_record() {
    let fixture = fixture_with(&built("true")).await;

    let ran = run(&fixture, WorkspaceChoice::Worktree, RemoveOnExit::Remove).await;

    let id = ran.id();
    assert_eq!(warnings(&ran), []);
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn rm_keeps_a_sessionless_quest_whose_worktree_holds_work() {
    let fixture = fixture_with(&command_only(COMMIT)).await;

    let ran = run(&fixture, WorkspaceChoice::Worktree, RemoveOnExit::Remove).await;

    let id = ran.id();
    assert_eq!(warnings(&ran), [IssueCode::WorkspaceProtected]);
    assert!(own_directory(&fixture, id).is_dir());
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn rm_takes_a_command_quests_directory_with_its_record() {
    let fixture = fixture_with(&command_only("echo made > made.txt")).await;

    let ran = run(&fixture, WorkspaceChoice::Generated, RemoveOnExit::Remove).await;

    let id = ran.id();
    assert!(!own_directory(&fixture, id).exists());
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn rm_leaves_the_worktree_to_a_session_a_tui_run_created_meanwhile() {
    // The command waits until the test has switched conversations from the first session.
    let script = format!("{COMMIT}\n: > ../ready-$$\nwhile [ ! -e ../go ]; do sleep 0.05; done\n");
    let fixture = fixture_with(&built(&script)).await;
    let path =
        pandra_fs::EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    std::os::unix::fs::symlink(sleep, fixture.root.path().join("bin/sleep")).expect("link sleep");
    let sockets = TempDir::new();
    let workspaces = fixture.data().join("workspaces");
    let cx = fixture.context();

    let (ran, switched) = tokio::join!(
        run(&fixture, WorkspaceChoice::Worktree, RemoveOnExit::Remove),
        async {
            let ready = || {
                fs::read_dir(&workspaces).is_ok_and(|entries| {
                    entries
                        .flatten()
                        .any(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
                })
            };
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "the command started");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let first = Sessions::open(cx.dirs())
                .expect("open the sessions")
                .list()
                .expect("listed")
                .into_iter()
                .find_map(|listed| match listed {
                    pandra_state::Listed::Record(record) if record.guild.is_some() => {
                        Some(record.id)
                    }
                    _ => None,
                })
                .expect("the quest's first session");
            let switched = switch_from(&cx, sockets.path(), &first).await;
            fs::write(workspaces.join("go"), "").expect("let the command end");
            switched
        }
    );

    let id = ran.id();
    assert_eq!(warnings(&ran), []);
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
    assert!(!quest_dir(&fixture, id).exists());
    let kept = Sessions::open(cx.dirs())
        .expect("open the sessions")
        .read(&switched)
        .expect("readable");
    assert!(kept.is_some(), "the switched session stays");
    assert!(own_directory(&fixture, id).join("work.txt").is_file());
}

#[tokio::test]
async fn a_quest_record_naming_another_worktree_removes_nothing_outside_the_data_directory() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let outside = fixture.root.path().join("outside");
    fs::create_dir(&outside).expect("a directory of the user's");
    fs::write(outside.join("keep.txt"), "Kept.\n").expect("a file");
    // An agent edits the quest's record to name a worktree elsewhere.
    let file = quest_dir(&fixture, id).join("quest.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&file).expect("read")).expect("JSON");
    record["workspace"] = serde_json::json!({
        "path": outside,
        "kind": { "worktree": {
            "common_dir": fixture.app().join(".git"),
            "branch": format!("pandra/{}", id.short()),
            "start_commit": "01".repeat(20),
        }},
    });
    fs::write(&file, record.to_string()).expect("write");

    rm(&fixture, &sessions_of(&fixture, id), Force::Yes)
        .await
        .expect("removed");

    assert_eq!(
        fs::read_to_string(outside.join("keep.txt")).expect("the file"),
        "Kept.\n"
    );
}

#[tokio::test]
async fn rm_keeps_the_last_session_that_remains_when_the_first_is_gone() {
    // The command commits, then waits until the test has removed the first session.
    let script = format!("{COMMIT}\n: > ../ready-$$\nwhile [ ! -e ../go ]; do sleep 0.05; done\n");
    let fixture = fixture_with(&built(&script)).await;
    let path =
        pandra_fs::EnvVars::from_vars(std::env::var_os("PATH").map(|path| ("PATH".into(), path)));
    let sleep = pandra_fs::find_program("sleep", &path).expect("sleep on PATH");
    std::os::unix::fs::symlink(sleep, fixture.root.path().join("bin/sleep")).expect("link sleep");
    let workspaces = fixture.data().join("workspaces");

    let (ran, (first, second)) = tokio::join!(
        run(&fixture, WorkspaceChoice::Worktree, RemoveOnExit::Remove),
        async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !fs::read_dir(&workspaces).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
            }) {
                assert!(std::time::Instant::now() < deadline, "the command started");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut quest_sessions = fixture
                .open_sessions()
                .list()
                .expect("listed")
                .into_iter()
                .filter_map(|listed| match listed {
                    pandra_state::Listed::Record(record) => Some(record),
                    pandra_state::Listed::Invalid { .. } => None,
                })
                .collect::<Vec<_>>();
            quest_sessions.sort_by_key(|record| record.created_at);
            let first = quest_sessions[0].id.to_string();
            let second = quest_sessions[1].id.to_string();
            rm(&fixture, std::slice::from_ref(&first), Force::No)
                .await
                .expect("the first session goes");
            fs::write(workspaces.join("go"), "").expect("let the command end");
            (first, second)
        }
    );

    let kept: Vec<_> = ran
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Warning(issue) if issue.code == IssueCode::WorkspaceProtected => issue.details,
            _ => None,
        })
        .collect();
    assert_eq!(kept, [serde_json::json!({ "session_id": second })]);
    assert_eq!(sessions_of(&fixture, ran.id()), [second]);
    assert!(!sessions_of(&fixture, ran.id()).contains(&first));
}

/// Appends `lines` to the output of the quest `id`, as its owner appends them.
fn append(fixture: &GuildFixture, id: QuestId, lines: &[String]) {
    append_to(&quest_dir(fixture, id).join("events.jsonl"), lines);
}

/// Appends `lines` to the quest output `events`.
fn append_to(events: &Path, lines: &[String]) {
    let mut events = fs::OpenOptions::new()
        .append(true)
        .open(events)
        .expect("open the output");
    for line in lines {
        writeln!(events, "{line}").expect("append the line");
    }
}

/// The quest `built`, ended, that then asked the user.
async fn waiting(fixture: &GuildFixture) -> QuestId {
    let id = ended(fixture, WorkspaceChoice::Generated).await.id();
    append(fixture, id, &list::waiting(id));
    id
}

/// A quest that waits as [`waiting`] does, as a resume interrupted before the answer's turn
/// leaves it.
async fn waiting_after_a_stopped_take_over(fixture: &GuildFixture) -> QuestId {
    let id = waiting(fixture).await;
    append(fixture, id, &list::stopped_take_over(id));
    id
}

/// The IDs of the sessions a prune removed, and of those it skipped with their reasons.
fn pruned_sessions(
    document: &pandra_protocol::SessionPruneDocument,
) -> (Vec<String>, Vec<(String, IssueCode)>) {
    let mut removed: Vec<String> = document
        .removed
        .iter()
        .map(|removed| removed.session_id.to_string())
        .collect();
    removed.sort();
    let skipped = document
        .skipped
        .iter()
        .map(|skipped| (skipped.session_id.to_string(), skipped.reason))
        .collect();
    (removed, skipped)
}

#[tokio::test]
async fn prune_leaves_out_a_quest_that_waits_for_the_user() {
    let fixture = fixture_with(&built("true")).await;
    let waits = waiting(&fixture).await;
    let stopped = waiting_after_a_stopped_take_over(&fixture).await;
    let completed = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let mut gone = sessions_of(&fixture, completed);
    gone.sort();

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(pruned_sessions(&pruned), (gone, Vec::new()));
    assert_eq!(pruned.warnings, []);
    for quest in [waits, stopped] {
        assert_eq!(sessions_of(&fixture, quest).len(), 2, "{quest}");
        assert!(quest_dir(&fixture, quest).is_dir(), "{quest}");
    }
    assert!(!quest_dir(&fixture, completed).exists());
}

#[tokio::test]
async fn system_prune_leaves_out_a_quest_that_waits_for_the_user() {
    let fixture = fixture_with(&built("true")).await;
    let waits = waiting_after_a_stopped_take_over(&fixture).await;
    let completed = ended(&fixture, WorkspaceChoice::Generated).await.id();

    let pruned = system_prune(&fixture.yes(), PruneRequest { sessions: true })
        .await
        .expect("pruned")
        .sessions
        .expect("the sessions");

    assert_eq!(pruned.skipped, []);
    assert_eq!(sessions_of(&fixture, waits).len(), 2);
    assert!(quest_dir(&fixture, waits).is_dir());
    assert!(!quest_dir(&fixture, completed).exists());
}

/// Makes the record of the session `id` one of an older form: `resumable` holds a string.
fn make_older(fixture: &GuildFixture, id: &str) {
    let file = fixture
        .data()
        .join("sessions")
        .join(id)
        .join("session.json");
    let text = fs::read_to_string(&file).expect("read the record");
    let older = text.replacen(r#""resumable": true"#, r#""resumable": "yes""#, 1);
    assert_ne!(older, text, "{text}");
    fs::write(&file, older).expect("write the record");
}

/// Prune removes a record of an older form before a quest's sessions, so the record does not keep
/// the quest's last session from protecting the worktree's work: the count without `--sessions`
/// leaves that session out, as the removals do.
#[tokio::test]
async fn system_prune_counts_a_quest_s_last_session_as_kept_past_an_older_record() {
    let fixture = fixture_with(&built(COMMIT)).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let sessions = sessions_of(&fixture, id);
    make_older(&fixture, &sessions[0]);

    let pruned = system_prune(&fixture.yes(), PruneRequest::default())
        .await
        .expect("pruned");
    assert_eq!(pruned.sessions_kept.map(|kept| kept.sessions), Some(1));

    system_prune(&fixture.yes(), PruneRequest { sessions: true })
        .await
        .expect("pruned with the sessions");
    assert_eq!(sessions_of(&fixture, id), sessions[1..]);
}

#[tokio::test]
async fn system_prune_gives_no_hint_for_a_sessionless_quest() {
    let fixture = fixture_with(&command_only("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();

    let pruned = system_prune(&fixture.yes(), PruneRequest::default())
        .await
        .expect("pruned");

    // `--sessions` would remove the quest, but the hint counts sessions only.
    assert_eq!(pruned.sessions_kept, None);
    assert!(quest_dir(&fixture, id).is_dir());
}

#[tokio::test]
async fn prune_keeps_a_quest_whose_output_it_cannot_read() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let events = quest_dir(&fixture, id).join("events.jsonl");
    fs::remove_file(&events).expect("remove the output");
    fs::create_dir(&events).expect("a directory in its place");

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(kept(&pruned.warnings), [format!("\"{id}\"")]);
    let config = fixture.config_file();
    let step = format!(
        "pandra --config-file {} quest remove {id}",
        config.display()
    );
    let message = &pruned.warnings[0].message;
    assert!(
        message.ends_with(&format!("To remove it:\n  {step}")),
        "{message}"
    );
    assert!(message.contains(&events.display().to_string()), "{message}");
    assert_eq!(pruned_sessions(&pruned), (Vec::new(), Vec::new()));
    assert_eq!(sessions_of(&fixture, id).len(), 2);

    // The step, as printed: `quest remove` of the quest's ID.
    quest_rm(
        &fixture.context(),
        QuestRemoveRequest {
            quests: vec![id.to_string()],
            force: Force::No,
        },
    )
    .await
    .expect("removed as the warning says");
    assert!(!quest_dir(&fixture, id).exists());
    assert_eq!(sessions_of(&fixture, id), Vec::<String>::new());
}

/// `fixture`, whose prunes read at most `bytes` of the quests' outputs.
fn reading(fixture: GuildFixture, bytes: u64) -> GuildFixture {
    fixture.with_limits(OperationLimits {
        prune_tail_bytes: bytes,
        ..OperationLimits::default()
    })
}

/// The size of the output of the quest `id`.
fn output_size(fixture: &GuildFixture, id: QuestId) -> u64 {
    fs::metadata(quest_dir(fixture, id).join("events.jsonl"))
        .expect("the output")
        .len()
}

#[tokio::test]
async fn the_prune_budget_is_shared() {
    let fixture = fixture_with(&built("true")).await;
    let mut quests = [
        ended(&fixture, WorkspaceChoice::Generated).await.id(),
        ended(&fixture, WorkspaceChoice::Generated).await.id(),
    ];
    // Prune decides in the order of the quests' IDs, before its question and again when it
    // removes. A byte short of reading the first twice and the second once, all of it fits
    // before the question, which would leave nothing to read either again after it.
    quests.sort();
    let [first, second] = quests;
    let bytes = 2 * output_size(&fixture, first) + output_size(&fixture, second) - 1;

    let fixture = reading(fixture, bytes);

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert!(!quest_dir(&fixture, first).exists());
    assert_eq!(kept(&pruned.warnings), [format!("\"{second}\"")]);
    // It says why: the bound that the reads spent.
    let message = &pruned.warnings[0].message;
    assert!(
        message.contains(&format!("bound of {bytes} bytes")),
        "{message}"
    );
    assert_eq!(sessions_of(&fixture, second).len(), 2);
}

#[tokio::test]
async fn a_quest_that_stays_leaves_its_second_read_to_one_that_goes() {
    let fixture = fixture_with(&built("true")).await;
    let mut quests = [
        ended(&fixture, WorkspaceChoice::Generated).await.id(),
        ended(&fixture, WorkspaceChoice::Generated).await.id(),
    ];
    // The first in the order prune decides in waits, so prune reads it once; the second is read
    // twice, with exactly what is left.
    quests.sort();
    let [waits, goes] = quests;
    append(&fixture, waits, &list::waiting(waits));
    let bytes = output_size(&fixture, waits) + 2 * output_size(&fixture, goes);
    let fixture = reading(fixture, bytes);

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(pruned.warnings, []);
    assert!(!quest_dir(&fixture, goes).exists());
    assert_eq!(sessions_of(&fixture, waits).len(), 2);
}

#[tokio::test]
async fn two_reads_of_a_quest_s_output_are_all_prune_takes() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let bytes = 2 * output_size(&fixture, id);
    let fixture = reading(fixture, bytes);

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    assert_eq!(pruned.warnings, []);
    assert_eq!(pruned.removed.len(), 2);
    assert!(!quest_dir(&fixture, id).exists());
}

#[tokio::test]
async fn prune_keeps_the_last_session_of_a_worktree_that_holds_work() {
    let fixture = fixture_with(&built("echo work > work.txt")).await;
    let id = ended(&fixture, WorkspaceChoice::Worktree).await.id();
    let sessions = sessions_of(&fixture, id);

    let pruned = session_prune(&fixture.yes()).await.expect("pruned");

    let (removed, skipped) = pruned_sessions(&pruned);
    assert_eq!(removed.len(), 1);
    let [(last, reason)] = skipped.as_slice() else {
        panic!("one session skipped: {skipped:?}");
    };
    assert_eq!(*reason, IssueCode::WorkspaceProtected);
    assert_eq!(sessions_of(&fixture, id), std::slice::from_ref(last));
    assert!(sessions.contains(last) && !removed.contains(last));
    assert!(own_directory(&fixture, id).join("work.txt").is_file());
    // The quest stays with the session that still follows it.
    assert!(quest_dir(&fixture, id).is_dir());
}

/// Makes the quest it names wait for the user, then answers yes, as when a quest is answered and
/// asks again while the person reads the question.
#[derive(Debug)]
struct MakesAQuestWait {
    /// The quest's output.
    events: PathBuf,
    /// What a quest that asks the user appends to it.
    lines: Vec<String>,
}

impl Prompter for MakesAQuestWait {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        append_to(&self.events, &self.lines);
        Ok(Answer::Yes)
    }

    fn ask_secret(&self, _message: &str) -> Result<SecretAnswer, PromptError> {
        unreachable!("prune asks for no hidden value")
    }
}

#[tokio::test]
async fn a_quest_that_comes_to_wait_during_the_question_stays() {
    let fixture = fixture_with(&built("true")).await;
    let id = ended(&fixture, WorkspaceChoice::Generated).await.id();
    let prompter = MakesAQuestWait {
        events: quest_dir(&fixture, id).join("events.jsonl"),
        lines: list::waiting(id),
    };
    let cx = asking(&fixture, Arc::new(prompter));

    session_prune(&cx).await.expect("pruned");

    assert_eq!(sessions_of(&fixture, id).len(), 2);
    assert!(quest_dir(&fixture, id).is_dir());
}
