//! `pandra quest run`: the preflight that checks every member a quest uses, its schemas, its
//! request, and its workspace, and approves its remote members once, before anything starts.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pandra_fs::CancelToken;
use pandra_ops::session::ResumePrompt;
use pandra_ops::{
    Context, EventSink, GuildOptions, GuildTrustRequest, OpError, QuestEnded, QuestRequest,
    QuestWork, RemoveOnExit, WorkspaceChoice, guild_trust, quest_run_in,
};
use pandra_package::PackageFile;
use pandra_protocol::{CommandLine, ErrorObject, Event, IssueCode, QuestId, QuestNotice};
use pandra_test_support::{Reply, Scenario, TempDir};
use serde_json::json;

use crate::common::Recorder;
use crate::common::guild::GuildFixture;
use crate::remote::{package_file_of, project};

mod answered;
mod answers;
mod asks;
mod check_schemas;
mod checks;
mod commands;
mod detached;
mod history;
mod input;
mod inspect;
mod list;
mod older_form;
mod preflight;
mod profile;
mod record;
mod removal;
mod remove;
mod resume;
mod resume_changes;
mod resume_messages;
mod resume_steps;
mod resumed_runs;
mod steps;
mod unchosen_harness;
mod vm_member;

/// A schema every harness that takes schemas can enforce.
const SCHEMA: &str = r#"{"type":"object","properties":{"ok":{"type":"boolean"}}}"#;

/// The first line of the message that sends a step back.
const SENT_BACK: &str = "These checks asked for changes. Fix each finding, or say why you will not fix it, then report what you changed.";

/// A guild with the path member `writer`, whose project the guild's repository holds, the OCI
/// member `reviewer`, and the quest `change`, with the fake Claude Code answering "Done.", and
/// approving as a check that is asked to review.
async fn quest_fixture() -> GuildFixture {
    let approve = json!({ "approved": true, "findings": [], "notes": "" });
    quest_fixture_playing(&Scenario::choosing(&[
        ("Review: ", Reply::Structured(approve)),
        ("", Reply::Text("Done.".to_owned())),
    ]))
    .await
}

/// The guild of [`quest_fixture`] with the fake Claude Code playing `scenario`.
async fn quest_fixture_playing(scenario: &Scenario) -> GuildFixture {
    let fixture = GuildFixture::new().await.with_harness(scenario);
    fixture.write_agent("writer", "Write.\n");
    fixture.write_guild(&fixture.write_quest("change", CHANGE));
    fixture
}

/// A locked guild whose quest `name` has the quest file `quest`, with the schemas `schemas` (a
/// name and its text) in its directory, and the fake Claude Code answering by `replies` after
/// the steps' answers: a step sent back answers "Fixed.", `implement` "Draft.", and `ship`
/// "Shipped.".
async fn checks_fixture(
    replies: &[(&str, Reply)],
    name: &str,
    quest: &str,
    schemas: &[(&str, &str)],
) -> GuildFixture {
    let text = |text: &str| Reply::Text(text.to_owned());
    let mut all = vec![
        (SENT_BACK, text("Fixed.")),
        ("Implement: ", text("Draft.")),
        ("Ship: ", text("Shipped.")),
    ];
    all.extend(replies.iter().cloned());
    let fixture = quest_fixture_playing(&Scenario::choosing(&all)).await;
    for (schema, text) in schemas {
        fixture.write_schema(name, schema, text);
    }
    fixture.write_guild(&fixture.write_quest(name, quest));
    fixture.lock().await;
    fixture
}

async fn trust(cx: &Context, names: &[&str]) -> Result<(), OpError> {
    guild_trust(
        cx,
        GuildTrustRequest {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        },
    )
    .await
    .map(drop)
}

/// Where `work` stays, and whether a session of its quest remains.
fn place(work: Option<&QuestWork>) -> Option<(PathBuf, bool)> {
    work.map(|work| (work.path.clone(), work.sessions))
}

/// The step that resumes the quest `id`, with the fixture's configuration file.
fn resume_step(fixture: &GuildFixture, id: QuestId) -> CommandLine {
    CommandLine::new([
        "pandra".to_owned(),
        "--config-file".to_owned(),
        fixture.config_file().display().to_string(),
        "quest".to_owned(),
        "resume".to_owned(),
        id.short(),
    ])
}

fn request(name: &str) -> QuestRequest {
    QuestRequest {
        name: name.to_owned(),
        prompt: Some(ResumePrompt::Text("Add a flag.".to_owned())),
        workspace: WorkspaceChoice::Generated,
        remove: RemoveOnExit::Keep,
        guild: GuildOptions::default(),
    }
}

/// A quest that ran: how it ended, and every event it emitted, in order.
struct Ran {
    outcome: QuestEnded,
    events: Vec<Event>,
}

impl Ran {
    /// Whether the preflight passed and the first step started.
    fn started(&self) -> bool {
        self.events
            .iter()
            .any(|event| matches!(event, Event::Quest(QuestNotice::RunStarted { .. })))
    }

    /// The quest's own error: its untagged `error` event, not a run's inside a step.
    fn error(&self) -> Option<&ErrorObject> {
        self.events.iter().find_map(|event| match event {
            Event::Error(error) => Some(error),
            _ => None,
        })
    }
}

/// Runs the quest as `request` asks with `cx`, recording its events.
async fn quest(cx: &Context, request: QuestRequest) -> Ran {
    let events = Arc::new(Recorder::default());
    let sockets = TempDir::new();
    let outcome = quest_run_in(
        &cx.clone().with_events(Arc::<Recorder>::clone(&events)),
        request,
        sockets.path(),
    )
    .await;
    Ran {
        outcome,
        events: events.events(),
    }
}

/// A sink that keeps every event and cancels `token` on the first event `when` matches.
#[derive(Debug)]
struct CancelOn {
    token: CancelToken,
    when: fn(&Event) -> bool,
    events: Mutex<Vec<Event>>,
}

impl EventSink for CancelOn {
    fn emit(&self, event: Event) {
        if (self.when)(&event) {
            self.token.cancel();
        }
        self.events.lock().expect("not poisoned").push(event);
    }
}

/// Runs the quest `name` with the request "Add a flag.", interrupted as the first event `when`
/// matches is emitted, recording its events.
async fn quest_interrupted_on(fixture: &GuildFixture, name: &str, when: fn(&Event) -> bool) -> Ran {
    let sink = Arc::new(CancelOn {
        token: CancelToken::new(),
        when,
        events: Mutex::default(),
    });
    let cx = fixture
        .context()
        .with_cancel(sink.token.clone())
        .with_events(Arc::<CancelOn>::clone(&sink));
    let sockets = TempDir::new();
    let outcome = quest_run_in(&cx, request(name), sockets.path()).await;
    let events = sink.events.lock().expect("not poisoned").clone();
    Ran { outcome, events }
}

/// Runs the quest `name` with the request "Add a flag.": whether its preflight let it start, or
/// the error that kept it from starting.
async fn preflight(cx: &Context, name: &str) -> Result<(), ErrorObject> {
    let ran = quest(cx, request(name)).await;
    if ran.started() {
        return Ok(());
    }
    assert_eq!(
        ran.outcome.result.quest_id, None,
        "a quest that does not start gets no ID"
    );
    assert_eq!(
        ran.outcome.work, None,
        "a quest that does not start has no work"
    );
    assert!(
        !ran.events
            .iter()
            .any(|event| matches!(event, Event::Quest(QuestNotice::Identified(_)))),
        "{:?}",
        ran.events
    );
    Err(ran
        .error()
        .cloned()
        .expect("a quest that does not start says why"))
}

/// The quest file of a quest `change`: `writer` implements, with `reviewer` checking.
const CHANGE: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps.checks]]
name = "review"
member = "reviewer"
prompt = "Review: ${{ steps.previous.output }}"
"#;

/// Each issue's code and the member it names.
fn issues(error: &ErrorObject) -> Vec<(IssueCode, Option<String>)> {
    error
        .issues
        .iter()
        .map(|issue| {
            let member = issue
                .details
                .as_ref()
                .and_then(|details| details.get("member"))
                .and_then(|member| member.as_str())
                .map(str::to_owned);
            (issue.code, member)
        })
        .collect()
}

fn commands(error: &ErrorObject) -> Vec<String> {
    error
        .remediation
        .iter()
        .map(|step| step.command.as_deref().unwrap_or_default().to_owned())
        .collect()
}

/// A project `name` of `files` data files beside its skill, under `dir`.
fn big_project(dir: &Path, name: &str, files: usize) -> PathBuf {
    let made = project(dir, Some("1.0.0"), "Bash(ls)", &format!("{name}.\n"), "");
    let renamed = dir.join(name);
    fs::rename(&made, &renamed).expect("rename the project");
    let manifest = renamed.join("pandra.toml");
    let text = fs::read_to_string(&manifest).expect("pandra.toml");
    fs::write(
        &manifest,
        text.replace("name = \"reviewer\"", &format!("name = \"{name}\"")),
    )
    .expect("pandra.toml");
    let data = renamed.join("skills/review/data");
    fs::create_dir_all(&data).expect("a directory");
    for n in 0..files {
        fs::write(data.join(format!("{n}.txt")), "x").expect("a file");
    }
    renamed
}

/// A package whose tree holds exactly `entries` entries.
async fn package_with_entries(entries: usize) -> PackageFile {
    let dir = TempDir::new();
    let probe = big_project(dir.path(), "probe", 1);
    let base = package_file_of(&probe).await.package.tree().iter().count() - 1;
    let dir = TempDir::new();
    let made = big_project(dir.path(), "big", entries - base);
    let file = package_file_of(&made).await;
    assert_eq!(
        file.package.tree().iter().count(),
        entries,
        "the package's entries"
    );
    file
}

/// A project with a data file of `large` bytes.
fn byte_heavy_project(dir: &Path, name: &str, large: usize) -> PathBuf {
    let made = big_project(dir, name, 0);
    fs::write(made.join("skills/review/data/large.txt"), vec![b'x'; large])
        .expect("the large skill file");
    made
}
