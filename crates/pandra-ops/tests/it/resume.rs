//! Resuming through the public operations, with the fake harness on `PATH`: a resume continues
//! the recorded conversation with this invocation's options only, refuses sessions that cannot be
//! resumed without touching them, and ends a session whose conversation the harness lost; and the
//! run options that both operations share, from the preflight to the answer.

use std::fs::{self, File};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::common::guild_label;
use crate::common::runs::{RunFixture, request};
use pandra_backend::process_start_time;
use pandra_fs::Clock;
use pandra_ops::session::{PickScope, ResumePrompt, ResumeRequest, SessionChoice};
use pandra_ops::{
    Context, ContextOptions, DetachError, Detacher, Force, OperationLimits, OutputSchemaSource,
    RunOutcome, RunRequest, Started, WorkspaceChoice, dry_run_resume,
};
use pandra_protocol::{
    CommandLine, Effort, ErrorCode, ErrorObject, Event, FinalAnswer, GuildLabel, InteractionMode,
    IssueCode, Origin, Outcome, PermissionMode, Phase, RunId, SessionId, SessionName, SessionState,
    StreamEvent, Timestamp,
};
use pandra_state::testing::session_record;
use pandra_state::{
    LaunchRecord, LockAttempt, NativeConversation, RemovalIntent, RunRecord, SessionLock,
    SessionRecord, Sessions, Store,
};
use pandra_test_support::{Invocation, Scenario};
use serde_json::json;

mod cost;
mod instructions;
mod names;
mod steps;

/// The answer the fake harness gives.
const ANSWER: &str = "Looks good.";

/// 2026-11-10T00:00:00Z, the time of every test clock.
const NOW: &str = "2026-11-10T00:00:00Z";

#[derive(Debug)]
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        timestamp(NOW).to_system_time()
    }
}

/// A project `reviewer` made by `pandra init`, with a home of its own and the fake harness on
/// `PATH` playing `scenario`.
struct Fixture {
    inner: RunFixture,
    cx: Context,
}

impl Fixture {
    async fn new(scenario: &Scenario) -> Self {
        Self::with_limits(scenario, OperationLimits::default()).await
    }

    /// The fixture whose context has `limits`.
    async fn with_limits(scenario: &Scenario, limits: OperationLimits) -> Self {
        let inner = RunFixture::builder()
            .scenario(scenario)
            .clock(Arc::new(FixedClock))
            .options(ContextOptions {
                limits,
                ..ContextOptions::default()
            })
            .build()
            .await;
        let cx = inner.context(&[]);
        Self { inner, cx }
    }

    /// Makes the fake harness play `scenario` from its next start on.
    fn play(&self, scenario: &Scenario) {
        self.inner.play(scenario);
    }

    async fn run(&self, request: RunRequest) -> RunOutcome {
        self.inner.forget_events();
        self.inner.run_in(&self.cx, request).await
    }

    async fn resume(&self, request: ResumeRequest) -> RunOutcome {
        self.inner.forget_events();
        self.inner.resume_in(&self.cx, request).await
    }

    fn sessions(&self) -> Sessions {
        self.inner.sessions()
    }

    fn record(&self, id: &SessionId) -> SessionRecord {
        self.inner.record(id)
    }

    fn run_record(&self, id: &RunId) -> RunRecord {
        self.sessions()
            .read_run(id)
            .expect("a readable run record")
            .expect("a run record")
    }

    /// Rewrites the record of the run `id` as a Pandra that died leaves it: its launch names
    /// `launch`, and the harness was never seen to exit.
    fn leave_launch(&self, id: &RunId, launch: LaunchRecord) {
        let sessions = self.sessions();
        let mut record = self.run_record(id);
        record.launch = Some(launch);
        record.exit_code = None;
        sessions.write_run(&record).expect("write the run");
    }

    /// The error event of the last operation.
    fn error_event(&self) -> ErrorObject {
        self.inner
            .errors()
            .into_iter()
            .next()
            .expect("an error event")
    }

    /// The answer event of the last operation, when there was one.
    fn answer_event(&self) -> Option<FinalAnswer> {
        self.inner.answers().into_iter().next()
    }

    /// The starts of the harness that ran a conversation, oldest first; `--version` excluded.
    fn conversations(&self) -> Vec<Invocation> {
        self.inner.conversations()
    }

    /// Writes the record of a session as another process left it and returns its lock; a test
    /// keeps it to play the run that owns the session, and drops it otherwise.
    async fn write(&self, record: &SessionRecord) -> SessionLock {
        let sessions = self.sessions();
        let lock = sessions
            .lock_new_session(&record.id)
            .expect("a new session's lock");
        let store = Store::open(self.cx.dirs()).expect("open the store");
        let locks = store.lock_dir().expect("the lock directory");
        let store_lock = locks.store(|| {}).await.expect("the store lock");
        sessions
            .create_session(&store_lock, &lock, record)
            .expect("write the record");
        lock
    }

    /// The record of an idle session `n` with a generated workspace, as another agent left it.
    fn idle_record(&self, n: u8) -> SessionRecord {
        SessionRecord {
            created_at: timestamp(NOW),
            updated_at: timestamp(NOW),
            conversation: Some(NativeConversation {
                id: "conversation".to_owned(),
                path: None,
            }),
            resumable: true,
            ..session_record(self.cx.dirs().data_dir(), session_id(n))
        }
    }

    /// The record of an unavailable session `n` named `name_text`, as a run that ended before its
    /// harness created a conversation leaves one it could not remove, such as one in a protected
    /// worktree.
    fn unavailable_record(&self, n: u8, name_text: &str) -> SessionRecord {
        SessionRecord {
            name: Some(name(name_text)),
            state: SessionState::Unavailable,
            conversation: None,
            resumable: false,
            ..self.idle_record(n)
        }
    }
}

fn timestamp(text: &str) -> Timestamp {
    text.parse().expect("a valid time")
}

fn session_id(n: u8) -> SessionId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

fn run_id(n: u8) -> RunId {
    format!("{n:032x}").parse().expect("32 hex digits")
}

fn name(text: &str) -> SessionName {
    SessionName::try_new(text).expect("a session name")
}

/// A detacher that records whether the process `pid` was still running at the hand-over.
#[derive(Debug)]
struct Probe {
    pid: u32,
    running: Mutex<Option<bool>>,
}

impl Detacher for Probe {
    fn detach(&self, _started: Started<'_>, _stderr: File) -> Result<(), DetachError> {
        *self.running.lock().expect("not poisoned") = Some(process_start_time(self.pid).is_some());
        Ok(())
    }
}

/// A request to resume `session` with a prompt.
fn resume_request(session: SessionChoice) -> ResumeRequest {
    ResumeRequest {
        session,
        prompt: ResumePrompt::Text("Now fix it.".to_owned()),
        output_schema: None,
        interaction: InteractionMode::Headless,
        options: pandra_ops::RunOptions::default(),
    }
}

fn session_of(outcome: &RunOutcome) -> SessionId {
    outcome.result.session_id.expect("a session was created")
}

/// The value after `flag` in `argv`, when the flag is there.
fn value_after<'a>(invocation: &'a Invocation, flag: &str) -> Option<&'a str> {
    if let Some(value) = invocation
        .argv
        .iter()
        .find_map(|arg| arg.strip_prefix(&format!("{flag}=")))
    {
        return Some(value);
    }
    let at = invocation.argv.iter().position(|arg| arg == flag)?;
    invocation.argv.get(at + 1).map(String::as_str)
}

/// The commands of the error's steps, with whether each is left to the user.
fn steps(error: &ErrorObject) -> Vec<(String, bool)> {
    error
        .remediation
        .iter()
        .map(|step| (step.command.clone().unwrap_or_default(), step.needs_user))
        .collect()
}

/// Whether the fake harness read a user message in `invocation`.
fn got_prompt(invocation: &Invocation) -> bool {
    invocation
        .stdin
        .iter()
        .any(|line| line.contains("\"type\":\"user\""))
}

#[tokio::test]
async fn resume_continues_the_conversation() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let started = f
        .run(RunRequest {
            name: Some(name("pr-12")),
            ..request()
        })
        .await;
    let id = session_of(&started);

    let outcome = f
        .resume({
            let mut request = resume_request(SessionChoice::Named("pr-12".to_owned()));
            request.options.model = Some("claude-opus-4".to_owned());
            request
        })
        .await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(outcome.result.session_id, Some(id));
    assert_eq!(outcome.result.outcome, Outcome::Completed);
    assert_eq!(
        f.answer_event().and_then(|answer| answer.text).as_deref(),
        Some(ANSWER)
    );
    let record = f.record(&id);
    assert_eq!(record.state, SessionState::Idle);
    let native = record.conversation.as_ref().expect("the conversation");
    let [first, second] = f.conversations().try_into().expect("two conversations");
    assert_eq!(
        value_after(&first, "--session-id"),
        Some(native.id.as_str())
    );
    assert_eq!(value_after(&second, "--resume"), Some(native.id.as_str()));
    assert_eq!(value_after(&second, "--model"), Some("claude-opus-4"));
    let [first, resumed] = record.runs.as_slice() else {
        panic!("two runs: {:?}", record.runs);
    };
    let kept = |run: &RunId| {
        f.sessions()
            .kept_events(&id, run)
            .expect("readable kept events")
    };
    assert!(kept(&first.run_id).is_some(), "the first run's events stay");
    assert_eq!(
        kept(&resumed.run_id)
            .expect("the resume keeps its own events")
            .last(),
        Some(&StreamEvent::Result(outcome.result)),
        "the resume's own result"
    );
    let run = f
        .sessions()
        .read_run(&resumed.run_id)
        .expect("a readable run record")
        .expect("a run record");
    assert_eq!(run.effective.model.as_deref(), Some("claude-opus-4"));
    assert_eq!(run.outcome, Some(Outcome::Completed));
}

/// A run records the label it was started with, and its session the label without the turn;
/// a resume, which no guild starts, records none and leaves the session's label.
#[tokio::test]
async fn runs_record_their_guild_label() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let label = guild_label();
    let started = f
        .run({
            let mut request = request();
            request.options.guild = Some(label.clone());
            request
        })
        .await;
    let id = session_of(&started);
    let [first] = f.record(&id).runs.try_into().expect("one run");
    assert_eq!(f.run_record(&first.run_id).guild, Some(label.clone()));

    let outcome = f
        .resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    let record = f.record(&id);
    assert_eq!(record.guild, Some(GuildLabel::from(&label)));
    let [_, resumed] = record.runs.try_into().expect("two runs");
    assert_eq!(f.run_record(&resumed.run_id).guild, None);
}

#[tokio::test]
async fn per_invocation_options_are_not_kept() {
    let f = Fixture::new(&Scenario::answer(ANSWER).with_effort(Some("high"))).await;
    let started = f
        .run({
            let mut request = request();
            request.options.model = Some("claude-haiku-4-5".to_owned());
            request.options.effort = Some(Effort::High);
            request
        })
        .await;
    f.play(&Scenario::answer(ANSWER));
    let id = session_of(&started);

    let outcome = f
        .resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;

    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    let [first, second] = f.conversations().try_into().expect("two conversations");
    assert_eq!(value_after(&first, "--model"), Some("claude-haiku-4-5"));
    assert_eq!(value_after(&first, "--effort"), Some("high"));
    assert_eq!(value_after(&second, "--model"), None, "{second:?}");
    assert!(
        !second.argv.iter().any(|arg| arg == "--effort"),
        "{second:?}"
    );
}

#[tokio::test]
async fn refusals() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let mut owned = f.idle_record(1);
    owned.state = SessionState::Active;
    owned.owner = Some(run_id(7));
    let _held = f.write(&owned).await;
    let mut removing = f.idle_record(2);
    removing.state = SessionState::Removing;
    removing.removal = Some(RemovalIntent {
        started_at: timestamp(NOW),
        force: Force::No,
    });
    drop(f.write(&removing).await);
    let mut unavailable = f.idle_record(3);
    unavailable.state = SessionState::Unavailable;
    unavailable.resumable = false;
    drop(f.write(&unavailable).await);
    let external = f.inner.temp.path().join("external");
    fs::create_dir(&external).expect("create the external workspace");
    let started = f
        .run(RunRequest {
            workspace: WorkspaceChoice::Directory(external.clone()),
            ..request()
        })
        .await;
    let deleted = session_of(&started);
    fs::remove_dir_all(&external).expect("delete the external workspace");

    let rows = [
        (session_id(1), ErrorCode::SessionBusy),
        (session_id(2), ErrorCode::SessionRemoving),
        (session_id(3), ErrorCode::SessionUnavailable),
        (deleted, ErrorCode::WorkspaceMissing),
    ];
    for (session, code) in rows {
        let before = f.record(&session);
        let outcome = f
            .resume(resume_request(SessionChoice::Named(session.to_string())))
            .await;
        assert_eq!(outcome.result.session_id, Some(session), "{session}");
        assert_eq!(f.error_event().code, code, "{session}");
        assert_eq!(outcome.exit_code(), 1, "{session}");
        assert_eq!(
            f.record(&session),
            before,
            "{session}: the record is untouched"
        );
    }
    assert_eq!(f.conversations().len(), 1, "no refusal started a harness");
}

#[tokio::test]
async fn gone_conversation_makes_unavailable() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let started = f.run(request()).await;
    let id = session_of(&started);
    f.play(&Scenario::no_conversation());

    // Resumed with --detach and a permission mode, which the new session is started with too.
    let outcome = f
        .resume(ResumeRequest {
            options: pandra_ops::RunOptions {
                detach: true,
                permission: Some(PermissionMode::ReadOnly),
                ..pandra_ops::RunOptions::default()
            },
            ..resume_request(SessionChoice::Named(id.to_string()))
        })
        .await;

    let error = f.error_event();
    assert_eq!(error.code, ErrorCode::SessionUnavailable);
    assert_eq!(error.origin, Origin::Harness);
    let identity = f.record(&id).agent.identity.to_string();
    assert_eq!(
        steps(&error),
        [(
            CommandLine::new([
                "pandra",
                "run",
                &identity,
                "--permission-mode",
                "read-only",
                "--detach",
                "--prompt",
                "..."
            ])
            .render(),
            false
        )]
    );
    assert_eq!(outcome.result.session_id, Some(id));
    assert_eq!(outcome.result.outcome, Outcome::Failed);
    let record = f.record(&id);
    assert_eq!(record.state, SessionState::Unavailable);
    assert!(!record.resumable);
    let [_, resumed] = f.conversations().try_into().expect("two starts");
    assert!(!got_prompt(&resumed), "{:?}", resumed.stdin);

    // Resumed again, and planned, the session says why it cannot be and how to free it.
    let refused = |error: &ErrorObject| {
        (
            error.code,
            error.message.clone(),
            error.details.clone(),
            steps(error),
        )
    };
    f.inner.forget_events();
    f.resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;
    let resumed = refused(&f.error_event());
    let planned = dry_run_resume(&f.cx, resume_request(SessionChoice::Named(id.to_string())))
        .await
        .expect_err("refused")
        .to_error_object();
    assert_eq!(refused(&planned), resumed);
    assert_eq!(
        resumed,
        (
            ErrorCode::SessionUnavailable,
            format!("session {id} cannot be resumed: the harness no longer has its conversation"),
            Some(json!({"session_id": id, "state": "unavailable"})),
            vec![(format!("pandra session remove {id}"), true)],
        )
    );
}

#[tokio::test]
async fn an_ignored_effort_warns_and_runs() {
    let f = Fixture::new(&Scenario::answer(ANSWER).with_effort(None)).await;

    let outcome = f
        .run({
            let mut request = request();
            request.options.effort = Some(Effort::High);
            request
        })
        .await;

    assert_eq!(outcome.exit_code(), 0);
    let events = f.inner.recorded();
    let warnings: Vec<(usize, IssueCode)> = events
        .iter()
        .enumerate()
        .filter_map(|(at, event)| match event {
            Event::Warning(issue) => Some((at, issue.code)),
            _ => None,
        })
        .collect();
    // The prompt is sent after the running phase starts.
    let sent = events
        .iter()
        .position(|event| {
            matches!(
                event,
                Event::Progress {
                    phase: Phase::Running,
                    ..
                }
            )
        })
        .expect("the running phase");
    let [(warned, IssueCode::EffortAdjusted)] = warnings.as_slice() else {
        panic!("one effort_adjusted warning: {warnings:?}");
    };
    assert!(
        *warned < sent,
        "the warning comes before the prompt is sent"
    );
    let [only] = f.conversations().try_into().expect("one start");
    assert_eq!(value_after(&only, "--effort"), Some("high"));
    assert!(got_prompt(&only), "{:?}", only.stdin);
}

#[tokio::test]
async fn structured_answers_end_to_end() {
    let f = Fixture::new(&Scenario::structured(&json!({"ok": true}))).await;
    let schema = f.inner.temp.path().join("answer.schema.json");
    fs::write(
        &schema,
        r#"{"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}"#,
    )
    .expect("write the schema");
    let request = || RunRequest {
        output_schema: Some(OutputSchemaSource::File(schema.clone())),
        ..request()
    };

    let valid = f.run(request()).await;

    assert_eq!(valid.exit_code(), 0, "{:?}", valid.result);
    assert_eq!(
        f.answer_event(),
        Some(FinalAnswer {
            text: None,
            data: Some(json!({"ok": true})),
        })
    );
    let record = f.record(&session_of(&valid));
    let run = f
        .sessions()
        .read_run(&record.runs[0].run_id)
        .expect("a readable run record")
        .expect("a run record");
    let sha256 = run
        .effective
        .output_schema_sha256
        .expect("the schema's digest");
    assert!(
        sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{sha256}"
    );

    f.play(&Scenario::structured(&json!({"ok": "yes"})));
    let invalid = f.run(request()).await;

    let error = f.error_event();
    assert_eq!(error.code, ErrorCode::OutputSchemaMismatch);
    assert_eq!(error.origin, Origin::Pandra);
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|details| details["answer"].as_str()),
        Some(r#"{"ok":"yes"}"#)
    );
    assert_eq!(f.answer_event(), None, "no answer event");
    assert_eq!(invalid.exit_code(), 1);
    assert_eq!(invalid.result.outcome, Outcome::Failed);
}

/// A step names a session whose name has the full ID's shape by its own ID: that name, as a
/// selector, is another session's ID.
#[tokio::test]
async fn a_step_reaches_a_session_named_like_an_id() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let other = session_of(&f.run(request()).await);
    let request = || RunRequest {
        name: Some(name(&other.to_string())),
        ..request()
    };
    let held = session_id(1);
    drop(f.write(&f.unavailable_record(1, &other.to_string())).await);

    f.run(request()).await;

    let error = f.error_event();
    assert_eq!(
        steps(&error)[0],
        (format!("pandra session remove {held}"), true),
        "not the session whose ID the name is"
    );
}

/// A session that records no conversation is refused the same way by the resume and its dry run:
/// why, its ID and state, and the step that removes it.
#[tokio::test]
async fn no_conversation_is_refused_alike() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let id = session_of(&f.run(request()).await);
    let sessions = f.sessions();
    let LockAttempt::Acquired(lock) = sessions.try_lock_session(&id).expect("tried") else {
        panic!("the idle session's lock is free");
    };
    let mut record = f.record(&id);
    record.conversation = None;
    sessions.update(&lock, &record).expect("updated");
    drop(lock);
    let refused = |error: &ErrorObject| {
        (
            error.code,
            error.message.clone(),
            error.details.clone(),
            steps(error),
        )
    };

    f.resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;
    let planned = dry_run_resume(&f.cx, resume_request(SessionChoice::Named(id.to_string())))
        .await
        .expect_err("refused")
        .to_error_object();

    let resumed = refused(&f.error_event());
    assert_eq!(refused(&planned), resumed);
    assert_eq!(
        resumed,
        (
            ErrorCode::SessionUnavailable,
            format!(
                "session {id} records no conversation to resume: it ended before the harness started a conversation"
            ),
            Some(json!({"session_id": id, "state": "idle"})),
            vec![(format!("pandra session remove {id}"), true)],
        )
    );
}

/// `--last` names the session it chose when that session's target is gone.
#[tokio::test]
async fn last_names_its_session_when_its_target_is_gone() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let dir = f.cx.dirs().config_dir().to_owned();
    fs::create_dir_all(&dir).expect("create the configuration directory");
    fs::write(
        dir.join("config.toml"),
        "[targets.work]\nharness = \"claude-code\"\n",
    )
    .expect("write the configuration");
    let started = f
        .run(RunRequest {
            target: Some("work".to_owned()),
            ..request()
        })
        .await;
    let id = session_of(&started);
    fs::write(dir.join("config.toml"), "").expect("remove the target");

    f.resume(resume_request(SessionChoice::Last {
        scope: PickScope::All,
    }))
    .await;

    assert_eq!(
        f.error_event().message,
        format!(
            "session {} was created with target \"work\", which no longer exists",
            id.short()
        )
    );
}

#[tokio::test]
async fn leftover_harness_is_stopped_when_the_session_is_taken() {
    let f = Fixture::new(&Scenario::answer(ANSWER)).await;
    let started = f.run(request()).await;
    let id = session_of(&started);
    // The run recorded the harness it started.
    let [invocation] = f.conversations().try_into().expect("one conversation");
    let first = f.record(&id).runs[0].run_id;
    let launch = f.run_record(&first).launch.expect("the launch is recorded");
    assert_eq!(i64::from(launch.pid), i64::from(invocation.pid));
    assert!(!launch.started_at.is_empty(), "with its start time");

    // A process left under a recorded ID, leading its own group as a harness does.
    let mut leftover = Command::new("/bin/sleep")
        .arg("1000")
        .process_group(0)
        .spawn()
        .expect("a leftover process");
    let pid = leftover.id();
    let started_at = process_start_time(pid).expect("its start time");

    // The ID was reused since: the start time differs, so the process is left alone.
    f.leave_launch(
        &first,
        LaunchRecord {
            pid,
            started_at: "0".to_owned(),
        },
    );
    let outcome = f
        .resume(resume_request(SessionChoice::Named(id.to_string())))
        .await;
    if outcome.exit_code() != 0 {
        let _ = leftover.kill();
        let _ = leftover.wait();
    }
    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(
        leftover.try_wait().expect("try"),
        None,
        "a reused ID is left alone"
    );

    // The process is the recorded harness: it is stopped before the session's harness starts.
    let second = f.record(&id).runs[1].run_id;
    f.leave_launch(&second, LaunchRecord { pid, started_at });
    // The crashed run's private directory, with the certificate bundle a proxy run leaves.
    let leftover_dir = pandra_state::launch_dir(f.cx.dirs().data_dir(), &second);
    std::fs::create_dir_all(&leftover_dir).expect("the leftover directory");
    std::fs::write(leftover_dir.join("ca-bundle.pem"), b"bundle").expect("the bundle");
    // Reaped as init reaps a leftover whose Pandra died.
    let reaped = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(status) = leftover.try_wait().expect("try") {
                return status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = leftover.kill();
                let _ = leftover.wait();
                panic!("the leftover harness was not stopped");
            }
            std::thread::yield_now();
        }
    });
    // Resumed detached: the harness is stopped before the hand-over, while Pandra still shares
    // its command's process group, which a rewritten record must not name.
    let probe = Arc::new(Probe {
        pid,
        running: Mutex::new(None),
    });
    let outcome = f
        .inner
        .resume_in(
            &f.cx.clone().with_detacher(Arc::<Probe>::clone(&probe)),
            resume_request(SessionChoice::Named(id.to_string())),
        )
        .await;
    let status = reaped.join().expect("joined");
    assert_eq!(outcome.exit_code(), 0, "{:?}", outcome.result);
    assert_eq!(status.signal(), Some(15), "stopped with SIGTERM: {status}");
    assert_eq!(
        *probe.running.lock().expect("not poisoned"),
        Some(false),
        "stopped before the hand-over"
    );
    assert!(
        !leftover_dir.exists(),
        "the last run's private directory is removed when its session is taken"
    );
}
