//! The headless run through the public operation: the order of its events, what it records, the
//! package and environment its session uses, and what it leaves behind, with the fake harness on
//! `PATH` and a fixed clock.

use std::fs;

use pandra_ops::RunOutcome;
use pandra_protocol::{
    ErrorObject, Event, EventDetail, Phase, SessionId, SessionStarted, StreamEvent,
};
use serde_json::Value;

use crate::common::runs::RunFixture;

mod background;
mod bundle;
mod credentials;
mod failures;
mod hooks;
mod mcp;
mod records;
mod session;
mod variables;

/// The answer the fake harness gives.
const ANSWER: &str = "Looks good.";

/// The events of the runs, as [`kind`] names them, without lock waits.
fn kinds(f: &RunFixture) -> Vec<String> {
    f.with_events(|events| events.iter().filter_map(kind).collect())
}

/// The subject of the `progress` event of `phase`.
fn subject(f: &RunFixture, phase: Phase) -> Option<String> {
    f.with_events(|events| {
        events.iter().find_map(|event| match event {
            Event::Progress {
                phase: found,
                subject,
            } if *found == phase => Some(subject.clone()),
            _ => None,
        })
    })
    .expect("a progress event of the phase")
}

fn session_event(f: &RunFixture) -> SessionStarted {
    f.with_events(|events| {
        events.iter().find_map(|event| match event {
            Event::Session {
                started: session, ..
            } => Some(session.clone()),
            _ => None,
        })
    })
    .expect("a session event")
}

fn error_event(f: &RunFixture) -> ErrorObject {
    f.with_events(|events| {
        events.iter().find_map(|event| match event {
            Event::Error(error) => Some(error.clone()),
            _ => None,
        })
    })
    .expect("an error event")
}

/// Asserts that the run of `outcome` kept the `warning`, `answer`, `error`, and `result` events
/// it emitted after its `session` event, in order, as `run --json` prints them.
fn assert_kept(f: &RunFixture, outcome: &RunOutcome) {
    let id = session_of(outcome);
    let emitted: Vec<StreamEvent> = f
        .recorded()
        .iter()
        .skip_while(|event| !matches!(event, Event::Session { .. }))
        .filter(|event| {
            matches!(
                event,
                Event::Warning(_) | Event::Answer(_) | Event::Error(_) | Event::Result(_)
            )
        })
        .filter_map(|event| StreamEvent::project(event, EventDetail::Default))
        .collect();
    let run = f.record(&id).runs.last().expect("a run").run_id;
    let kept = f
        .sessions()
        .kept_events(&id, &run)
        .expect("readable kept events");
    assert_eq!(kept, Some(emitted), "the events after `session`, in order");
}

/// The directory entries of `path` under the data directory.
fn entries(f: &RunFixture, path: &str) -> Vec<String> {
    match fs::read_dir(f.data_dir().join(path)) {
        Ok(entries) => entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read {path}: {error}"),
    }
}

/// The event as a short name: its type, and or its phase.
fn kind(event: &Event) -> Option<String> {
    let name = match event {
        Event::Progress { phase, .. } => format!("progress {}", text(serde_json::to_value(phase))),
        Event::Warning(issue) => format!("warning {}", text(serde_json::to_value(issue.code))),
        Event::Session { .. } => "session".to_owned(),
        Event::Activity(_) => "activity".to_owned(),
        Event::Answer(_) => "answer".to_owned(),
        Event::Error(_) => "error".to_owned(),
        Event::Result(_) => "result".to_owned(),
        _ => return None,
    };
    Some(name)
}

/// A serialized enumeration value as its name.
fn text(value: serde_json::Result<Value>) -> String {
    match value.expect("serializable") {
        Value::String(text) => text,
        other => other.to_string(),
    }
}

fn session_of(outcome: &RunOutcome) -> SessionId {
    outcome.result.session_id.expect("a session was created")
}
