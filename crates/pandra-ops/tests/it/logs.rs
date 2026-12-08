//! `session logs` through the public operation: the runs' headers, the harness's record opened as
//! untrusted input from the session's harness home, and which entries are shown.

use std::fs;
use std::ops::ControlFlow;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use pandra_ops::RunEnd;
use pandra_ops::session::{LogSelection, LogsRequest, ParseSinceError, Since, session_logs};
use pandra_protocol::{
    IssueCode, LogActivity, LogEvent, LogRun, Outcome, SessionId, Timestamp, ToolStatus, Usage,
};
use pandra_state::{Environments, NativeConversation};
use serde_json::json;

use crate::common::sessions::{COMPLETED, Fixture, START};

mod entries;
mod follow;
mod skills;

/// The request for the whole log of `session`.
fn request(session: &SessionId) -> LogsRequest {
    LogsRequest {
        session: session.to_string(),
        selection: LogSelection::Default,
        tail: None,
        since: None,
        follow: false,
    }
}

/// Every line the log of `request` shows.
async fn logs(fixture: &Fixture, request: &LogsRequest) -> Vec<LogEvent> {
    let mut shown = Vec::new();
    session_logs(&fixture.cx, request, &mut |event| {
        shown.push(event);
        ControlFlow::Continue(())
    })
    .await
    .expect("the log");
    shown
}

/// The harness home of `session`.
fn home(fixture: &Fixture, session: &SessionId) -> PathBuf {
    Environments::open(fixture.cx.dirs())
        .expect("open the environments")
        .home_dir(session)
}

/// A session with one completed run whose conversation the harness records at `path`, made by
/// `place` in the session's harness home before the run ends.
async fn session_recorded_at(fixture: &Fixture, place: impl FnOnce(&Path) -> PathBuf) -> SessionId {
    let mut run = fixture.begin();
    let id = fixture.create(&mut run, None, None).await;
    let home = home(fixture, &id);
    fs::create_dir_all(&home).expect("create the home");
    let path = place(&home);
    run.update_session(&fixture.cx, &id, |record| {
        record.resumable = true;
        record.conversation = Some(NativeConversation {
            id: "c0ffee".to_owned(),
            path: Some(path.to_str().expect("UTF-8").to_owned()),
        });
    })
    .expect("updated");
    run.finish(&fixture.cx, COMPLETED).expect("finished");
    id
}

/// The codes of the warnings among `shown`, and how many headers it has.
fn warnings_and_headers(shown: &[LogEvent]) -> (Vec<IssueCode>, usize) {
    let warnings = shown
        .iter()
        .filter_map(|event| match event {
            LogEvent::Warning(issue) => Some(issue.code),
            _ => None,
        })
        .collect();
    let headers = shown
        .iter()
        .filter(|event| matches!(event, LogEvent::Run(_)))
        .count();
    (warnings, headers)
}

/// Asserts that the log of `id` warns that its record is missing and shows its one run.
async fn assert_record_missing(fixture: &Fixture, id: &SessionId) {
    let shown = logs(fixture, &request(id)).await;
    assert_eq!(
        warnings_and_headers(&shown),
        (vec![IssueCode::ConversationRecordMissing], 1),
        "{shown:?}"
    );
}

/// A file outside every harness home, with a line a reader would show.
fn outside(fixture: &Fixture) -> PathBuf {
    let dir = fixture.temp.path().join("outside");
    fs::create_dir_all(&dir).expect("create the directory");
    let file = dir.join("record.jsonl");
    fs::write(&file, "{}\n").expect("write the file");
    file
}

#[tokio::test]
async fn planted_a_record_outside_the_home_is_not_read() {
    let fixture = Fixture::new().await;
    let file = outside(&fixture);
    let id = session_recorded_at(&fixture, |_| file.clone()).await;
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(
        warnings_and_headers(&shown),
        (vec![IssueCode::ConversationRecordMissing], 1)
    );
    let LogEvent::Warning(issue) = &shown[0] else {
        panic!("the warning first: {shown:?}");
    };
    assert_eq!(
        issue.details,
        Some(json!({"path": file.to_str().expect("UTF-8")}))
    );
}

#[tokio::test]
async fn planted_a_record_reached_through_dot_dot_is_not_read() {
    let fixture = Fixture::new().await;
    outside(&fixture);
    let temp = fixture.temp.path();
    let id = session_recorded_at(&fixture, |home| {
        fs::create_dir_all(home.join("projects")).expect("create the directory");
        // Up from `projects` and every directory of the home below the temporary directory.
        let depth = home.strip_prefix(temp).expect("below").components().count() + 1;
        let mut path = home.join("projects");
        path.extend(std::iter::repeat_n("..", depth));
        path.join("outside/record.jsonl")
    })
    .await;
    assert_record_missing(&fixture, &id).await;
}

#[tokio::test]
async fn planted_a_linked_directory_is_not_followed() {
    let fixture = Fixture::new().await;
    let file = outside(&fixture);
    let id = session_recorded_at(&fixture, |home| {
        symlink(file.parent().expect("a parent"), home.join("projects")).expect("link");
        home.join("projects/record.jsonl")
    })
    .await;
    assert_record_missing(&fixture, &id).await;
}

#[tokio::test]
async fn planted_a_linked_file_is_not_followed() {
    let fixture = Fixture::new().await;
    let file = outside(&fixture);
    let id = session_recorded_at(&fixture, |home| {
        let link = home.join("record.jsonl");
        symlink(&file, &link).expect("link");
        link
    })
    .await;
    assert_record_missing(&fixture, &id).await;
}

#[tokio::test]
async fn planted_a_fifo_is_not_waited_on() {
    let fixture = Fixture::new().await;
    let id = session_recorded_at(&fixture, |home| {
        let fifo = home.join("record.jsonl");
        let status = Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo: {status}");
        fifo
    })
    .await;
    // Finishing at all shows that nothing waited for a writer.
    assert_record_missing(&fixture, &id).await;
}

#[tokio::test]
async fn a_record_in_the_home_is_read_without_a_warning() {
    let fixture = Fixture::new().await;
    let id = session_recorded_at(&fixture, |home| {
        fs::create_dir_all(home.join("projects")).expect("create the directory");
        let file = home.join("projects/record.jsonl");
        fs::write(&file, "").expect("write the record");
        file
    })
    .await;
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(warnings_and_headers(&shown), (vec![], 1));
}

#[tokio::test]
async fn a_record_spelled_under_the_resolved_home_is_read() {
    // Codex records the path with the links of its home resolved: here `HOME` is a link.
    let fixture = Fixture::new().await;
    let temp = fixture.temp.path();
    let real = fs::canonicalize(temp).expect("resolve").join("real-home");
    let id = session_recorded_at(&fixture, |home| {
        fs::create_dir_all(home.join("sessions")).expect("create the directory");
        fs::write(home.join("sessions/rollout.jsonl"), "").expect("write the record");
        let below = home.strip_prefix(temp.join("home")).expect("below HOME");
        real.join(below).join("sessions/rollout.jsonl")
    })
    .await;
    fs::rename(temp.join("home"), &real).expect("move HOME");
    symlink(&real, temp.join("home")).expect("link HOME");
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(warnings_and_headers(&shown), (vec![], 1));
}

#[tokio::test]
async fn a_session_without_a_conversation_shows_its_runs_alone() {
    let fixture = Fixture::new().await;
    let mut run = fixture.begin();
    let id = fixture.create(&mut run, None, None).await;
    run.finish(&fixture.cx, COMPLETED).expect("finished");
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(warnings_and_headers(&shown), (vec![], 1));
}

/// The outcome, whether an end is recorded, and the cost of each header among `shown`.
fn headers(shown: &[LogEvent]) -> Vec<(Option<Outcome>, bool, Option<f64>)> {
    shown
        .iter()
        .filter_map(|event| match event {
            LogEvent::Run(LogRun {
                outcome,
                ended_at,
                usage,
                ..
            }) => Some((*outcome, ended_at.is_some(), usage.cost_usd)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn headers_show_every_run_in_order_as_inspect_does() {
    let fixture = Fixture::new().await;
    let mut first = fixture.begin();
    let id = fixture.create(&mut first, None, None).await;
    first
        .update_session(&fixture.cx, &id, |record| record.resumable = true)
        .expect("updated");
    first
        .finish(
            &fixture.cx,
            RunEnd {
                outcome: Outcome::Completed,
                exit_code: Some(0),
                skills: Vec::new(),
                usage: Usage {
                    input_tokens: None,
                    output_tokens: None,
                    cached_input_tokens: None,
                    cost_usd: Some(0.0012),
                },
            },
        )
        .expect("finished");
    fixture.clock.advance();
    // A run that took the session and left no end behind.
    drop(fixture.resume(&id));
    fixture.clock.advance();
    let running = fixture.resume(&id);

    let expected = [
        (Some(Outcome::Completed), true, Some(0.0012)),
        (Some(Outcome::Interrupted), false, None),
        (None, false, None),
    ];
    let shown = logs(&fixture, &request(&id)).await;
    assert_eq!(headers(&shown), expected);
    // `--full` shows more of each entry and filters no run out.
    let full = LogsRequest {
        selection: LogSelection::Full,
        ..request(&id)
    };
    assert_eq!(headers(&logs(&fixture, &full).await), expected);
    drop(running);
}

#[tokio::test]
async fn a_break_from_show_ends_the_log_quietly() {
    let fixture = Fixture::new().await;
    let id = fixture.idle_session(None).await;
    let run = fixture.resume(&id);
    run.finish(&fixture.cx, COMPLETED).expect("finished");
    let mut shown = 0;
    session_logs(&fixture.cx, &request(&id), &mut |_| {
        shown += 1;
        ControlFlow::Break(())
    })
    .await
    .expect("stopped quietly");
    assert_eq!(shown, 1);
}

#[test]
fn since_reads_durations_and_times() {
    let ago = |seconds| Ok(Since::Ago(Duration::from_secs(seconds)));
    assert_eq!("1h30m".parse::<Since>(), ago(5400));
    assert_eq!("0s".parse::<Since>(), ago(0));
    assert_eq!("10m".parse::<Since>(), ago(600));
    assert_eq!(
        "18446744073709551615s".parse::<Since>(),
        ago(18_446_744_073_709_551_615)
    );
    assert_eq!(
        "2026-11-10T00:00:00.5Z".parse::<Since>(),
        Ok(Since::At(
            SystemTime::UNIX_EPOCH + Duration::from_millis(START * 1000 + 500)
        ))
    );
    assert_eq!(
        "18446744073709551616s".parse::<Since>(),
        Err(ParseSinceError::Overflow)
    );
    assert_eq!(
        "5124095576030432h".parse::<Since>(),
        Err(ParseSinceError::Overflow)
    );
    for invalid in ["2d", "10x", "", "m", "10", "1h 30m", "-1s"] {
        assert_eq!(
            invalid.parse::<Since>(),
            Err(ParseSinceError::Invalid),
            "{invalid:?}"
        );
    }
}

/// A line of a Claude Code record, its time `seconds` and `millis` after [`START`], or none.
struct Line {
    at: Option<(i64, u32)>,
    message: serde_json::Value,
    kind: &'static str,
}

/// RFC 3339 for `seconds` and `millis` after [`START`].
fn time(seconds: i64, millis: u32) -> String {
    let at = SystemTime::UNIX_EPOCH
        + Duration::from_secs(START.checked_add_signed(seconds).expect("after the epoch"))
        + Duration::from_millis(millis.into());
    let whole = Timestamp::from_system_time(at).to_string();
    format!("{}.{millis:03}Z", whole.trim_end_matches('Z'))
}

impl Line {
    fn new(kind: &'static str, at: Option<(i64, u32)>, message: serde_json::Value) -> Self {
        Self { at, message, kind }
    }

    fn json(&self) -> String {
        let mut line = json!({"type": self.kind, "message": self.message});
        if let Some((seconds, millis)) = self.at {
            line["timestamp"] = json!(time(seconds, millis));
        }
        line.to_string()
    }
}

/// A prompt.
fn prompt(at: Option<(i64, u32)>, text: &str) -> Line {
    Line::new("user", at, json!({"role": "user", "content": text}))
}

/// Blocks of the agent's message.
fn agent(at: Option<(i64, u32)>, blocks: &serde_json::Value) -> Line {
    Line::new(
        "assistant",
        at,
        json!({"role": "assistant", "content": blocks}),
    )
}

/// A message of the agent.
fn say(at: Option<(i64, u32)>, text: &str) -> Line {
    agent(at, &json!([{"type": "text", "text": text}]))
}

/// The agent's thinking.
fn think(at: Option<(i64, u32)>, text: &str) -> Line {
    agent(
        at,
        &json!([{"type": "thinking", "thinking": text, "signature": ""}]),
    )
}

/// A `Bash` call of `command`.
fn call(at: Option<(i64, u32)>, id: &str, command: &str) -> Line {
    agent(
        at,
        &json!([{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}]),
    )
}

/// `count` messages of the agent, each a line of 1 KiB with its line end.
fn kib_lines(count: usize) -> Vec<Line> {
    let empty = say(Some((1, 0)), "").json().len();
    let text = "x".repeat(1023 - empty);
    (0..count).map(|_| say(Some((1, 0)), &text)).collect()
}

/// The result of the call `id`.
fn result(at: Option<(i64, u32)>, id: &str, status: ToolStatus, output: &str) -> Line {
    Line::new(
        "user",
        at,
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "is_error": status == ToolStatus::Failed, "content": output}
        ]}),
    )
}

/// A session of `runs` runs a minute apart, from [`START`], whose record holds `lines`.
async fn recorded(fixture: &Fixture, runs: usize, lines: &[Line]) -> SessionId {
    let mut record = String::new();
    for line in lines {
        record.push_str(&line.json());
        record.push('\n');
    }
    recorded_bytes(fixture, runs, record.as_bytes()).await
}

/// A session of `runs` runs a minute apart, from [`START`], whose record is `bytes`.
async fn recorded_bytes(fixture: &Fixture, runs: usize, bytes: &[u8]) -> SessionId {
    let id = session_recorded_at(fixture, |home| {
        fs::create_dir_all(home.join("projects")).expect("create the directory");
        home.join("projects/record.jsonl")
    })
    .await;
    for _ in 1..runs {
        fixture.clock.advance();
        fixture
            .resume(&id)
            .finish(&fixture.cx, COMPLETED)
            .expect("finished");
    }
    fs::write(home(fixture, &id).join("projects/record.jsonl"), bytes).expect("write the record");
    id
}

/// The log of `id` with `selection`, as one line per header, entry, and warning.
async fn view(fixture: &Fixture, id: &SessionId, selection: LogSelection) -> Vec<String> {
    let request = LogsRequest {
        selection,
        ..request(id)
    };
    brief(&logs(fixture, &request).await)
}

/// One line per header (`run N`, the minutes after [`START`] it started), entry (its number,
/// update, and status), and warning (its code).
fn brief(shown: &[LogEvent]) -> Vec<String> {
    shown
        .iter()
        .map(|event| match event {
            LogEvent::Run(run) => {
                let after = run
                    .started_at
                    .to_system_time()
                    .duration_since(SystemTime::UNIX_EPOCH + Duration::from_secs(START));
                format!("run {}", after.expect("after the start").as_secs() / 60)
            }
            LogEvent::Activity(entry) => {
                let status = entry
                    .activity
                    .status
                    .map_or_else(String::new, |status| format!(" {status:?}"));
                format!("#{} {:?}{status}", entry.seq, entry.activity.update)
            }
            LogEvent::Warning(issue) => format!("warning {:?}", issue.code),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The entries among `shown`.
fn entries(shown: &[LogEvent]) -> Vec<&LogActivity> {
    shown
        .iter()
        .filter_map(|event| match event {
            LogEvent::Activity(entry) => Some(entry),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_tail_shows_the_headers_of_runs_after_its_entries() {
    let tail = |id: &SessionId, tail: usize| LogsRequest {
        tail: Some(tail),
        ..request(id)
    };

    // Two runs and no record: the warning, then both headers.
    let fixture = Fixture::new().await;
    let missing = session_recorded_at(&fixture, |home| home.join("absent.jsonl")).await;
    fixture.clock.advance();
    fixture
        .resume(&missing)
        .finish(&fixture.cx, COMPLETED)
        .expect("finished");
    assert_eq!(
        brief(&logs(&fixture, &tail(&missing, 100)).await),
        ["warning ConversationRecordMissing", "run 0", "run 1"],
        "missing record"
    );

    // Run 0 with three entries and run 1 with none.
    let fixture = Fixture::new().await;
    let first: Vec<Line> = (1..=3).map(|at| say(Some((at, 0)), "first")).collect();
    let id = recorded(&fixture, 2, &first).await;
    assert_eq!(
        brief(&logs(&fixture, &tail(&id, 2)).await),
        ["run 0", "#2 AgentMessage", "#3 AgentMessage", "run 1"],
        "tail in the first run"
    );
    let since = LogsRequest {
        since: Some("10m".parse().expect("a duration")),
        ..tail(&id, 2)
    };
    assert_eq!(
        brief(&logs(&fixture, &since).await),
        ["run 0", "#2 AgentMessage", "#3 AgentMessage", "run 1"],
        "tail with since"
    );

    // Three entries in each run: no header of run 0, whose entries the tail leaves out.
    let fixture = Fixture::new().await;
    let both: Vec<Line> = (1..=3)
        .map(|at| say(Some((at, 0)), "first"))
        .chain((61..=63).map(|at| say(Some((at, 0)), "second")))
        .collect();
    let id = recorded(&fixture, 2, &both).await;
    assert_eq!(
        brief(&logs(&fixture, &tail(&id, 2)).await),
        ["run 1", "#5 AgentMessage", "#6 AgentMessage"],
        "tail in the second run"
    );
}
