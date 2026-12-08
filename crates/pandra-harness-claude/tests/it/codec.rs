//! The Claude Code codec, fed with the output of Claude Code as the transcripts in
//! `tests/transcripts/<version>/` record it: 2.1.285, 2.1.322 for the permission requests of ACP
//! sessions, 2.1.327 for background work, and 2.1.337 for a structured answer refused while it
//! runs.

mod background;
mod messages;
mod requests;
mod startup;
mod turns;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::iter;

use pandra_fs::EnvVars;
use pandra_harness::testing::{Dir, Recorded, Transcript, parse_json_line};
use pandra_harness::{
    Adapter, AllowScope, Codec, CodecEvent, CodecIo, ConversationStart, EffortReport,
    ElicitationAnswer, FailureKind, HarnessFailure, HarnessReport, HarnessRequest, InputAnswer,
    InputKind, InputQuestion, LaunchInput, LoginReport, McpServerStatus, McpStatus, ModeReport,
    RequestAnswer, RequestId, RetryCause, SubmissionId, TurnEnd, Voice,
};
use pandra_harness_claude::{ClaudeCode, ClaudeCodec, CodecConfig};
use pandra_protocol::{
    ConversationUpdate, Effort, Outcome, PermissionMode, PlanEntry, PlanPriority, PlanStatus,
    SessionId, ToolKind, ToolStatus, Usage,
};
use serde_json::{Value, json};

/// The conversation ID `mock-01` was launched with.
const MOCK_01_SESSION: &str = "11111111-2222-4333-8444-555555555555";

/// The conversation of `perm-02`, and the ID of its Bash call.
const PERM_02_SESSION: &str = "82776759-8dee-4782-8d7f-c333a3bf47ca";
const PERM_02_CALL: &str = "toolu_6139b7e7d2f2482a8f02";

fn transcript(name: &str) -> Vec<Recorded> {
    transcript_of("2.1.285", name)
}

/// The transcript `name` of Claude Code `version`.
fn transcript_of(version: &str, name: &str) -> Vec<Recorded> {
    Transcript::load(env!("CARGO_MANIFEST_DIR"), version, name)
}

/// The first line Claude Code wrote that `matches`.
fn find_out(lines: &[Recorded], matches: impl Fn(&Value) -> bool) -> String {
    lines
        .iter()
        .find(|line| line.dir == Dir::Out && line.json().is_some_and(|message| matches(&message)))
        .expect("the transcript has the line")
        .text
        .clone()
}

/// `line` with `edit` applied to its JSON.
fn edited(line: &str, edit: impl FnOnce(&mut Value)) -> String {
    let mut message: Value = serde_json::from_str(line).expect("a JSON line");
    edit(&mut message);
    message.to_string()
}

/// The submission whose UUID form is `uuid`.
fn submission(uuid: &str) -> SubmissionId {
    let hex: Vec<u8> = uuid.bytes().filter(|byte| *byte != b'-').collect();
    let mut bytes = [0; 16];
    for (byte, pair) in bytes.iter_mut().zip(hex.chunks(2)) {
        let pair = std::str::from_utf8(pair).expect("ASCII");
        *byte = u8::from_str_radix(pair, 16).expect("hexadecimal digits");
    }
    let id = SubmissionId::from_random_bytes(bytes);
    assert_eq!(id.as_uuid(), uuid, "a UUID with the bits of a random one");
    id
}

fn codec(session: &str) -> ClaudeCodec {
    codec_with(session, None, None)
}

/// A codec for `session` in auto mode that asked for `effort` and `schema`.
fn codec_with(session: &str, effort: Option<Effort>, schema: Option<Value>) -> ClaudeCodec {
    ClaudeCodec::new(CodecConfig {
        effort,
        schema,
        ..CodecConfig::new(session.to_owned())
    })
}

/// The `initialize` request the codec starts with, carrying `schema` and the callback that refuses
/// a structured answer when there is one.
fn initialize_line(schema: Option<&Value>) -> Value {
    let mut request = json!({"subtype": "initialize", "hooks": null});
    if let Some(schema) = schema {
        request["hooks"] = json!({"PreToolUse": [{
            "matcher": "StructuredOutput",
            "hookCallbackIds": ["pandra-structured-output"],
        }]});
        request["jsonSchema"] = schema.clone();
    }
    json!({"type": "control_request", "request_id": "pandra-1", "request": request})
}

/// A codec for `session` that has written the prompt `id`.
fn submitted(session: &str, id: &SubmissionId) -> ClaudeCodec {
    let mut codec = codec(session);
    codec
        .submit(id, "Reply OK", &mut CodecIo::default())
        .expect("a prompt can be written");
    codec
}

/// Feeds one line of Claude Code's output to `codec` and returns the events it caused.
fn receive(codec: &mut ClaudeCodec, line: &str) -> Vec<CodecEvent> {
    let mut io = CodecIo::default();
    codec
        .receive(line.as_bytes(), &mut io)
        .unwrap_or_else(|error| panic!("{error}: {line}"));
    io.take_events()
}

/// What a codec did while a transcript was replayed.
#[derive(Debug, Default)]
struct Replay {
    events: Vec<CodecEvent>,
    written: Vec<Value>,
}

impl Replay {
    fn turn_ends(&self) -> Vec<&TurnEnd> {
        turn_ends(&self.events)
    }

    fn ready(&self) -> &HarnessReport {
        self.events
            .iter()
            .find_map(|event| match event {
                CodecEvent::Ready(report) => Some(report),
                _ => None,
            })
            .expect("the harness reported ready")
    }
}

fn turn_ends(events: &[CodecEvent]) -> Vec<&TurnEnd> {
    events
        .iter()
        .filter_map(|event| match event {
            CodecEvent::TurnEnded(end) => Some(end),
            _ => None,
        })
        .collect()
}

/// Replays `lines` against `codec`: every line Claude Code wrote goes to `receive`, and what the
/// probe wrote becomes the codec's own calls: a prompt is submitted as the next of `submissions`
/// (and skipped once they run out), an `initialize` or `interrupt` request becomes `start` or
/// `interrupt`, and a `get_settings` request is the codec's own, written by `start`. Each request
/// the probe sent is paired with the codec's of the same subtype, and the IDs the probe chose are
/// replaced by the codec's in later lines, so the recorded answers reach the codec.
fn replay(codec: &mut dyn Codec, lines: &[Recorded], submissions: &[SubmissionId]) -> Replay {
    replay_steering(codec, lines, submissions, &[])
}

/// Replays `lines` as [`replay`] does, except that a prompt whose submission is one of `steered`
/// is given with `steer` as a message, in the agent's voice when the probe marked it
/// `isSynthetic`.
fn replay_steering(
    codec: &mut dyn Codec,
    lines: &[Recorded],
    submissions: &[SubmissionId],
    steered: &[SubmissionId],
) -> Replay {
    let mut io = CodecIo::default();
    let mut replay = Replay::default();
    let mut submissions = submissions.iter();
    let mut request_ids: Vec<(String, String)> = Vec::new();
    for line in lines {
        match line.dir {
            Dir::In => {
                let Some(message) = line.json() else {
                    continue;
                };
                let subtype = message["request"]["subtype"].as_str();
                match (message["type"].as_str(), subtype) {
                    (Some("user"), _) => {
                        let Some(id) = submissions.next() else {
                            continue;
                        };
                        let prompt = message["message"]["content"]
                            .as_str()
                            .expect("the probe's prompts are text");
                        if steered.contains(id) {
                            let voice = if message["isSynthetic"] == true {
                                Voice::Agent
                            } else {
                                Voice::User
                            };
                            codec
                                .steer(id, prompt, voice, &mut io)
                                .expect("a message can be written");
                        } else {
                            codec
                                .submit(id, prompt, &mut io)
                                .expect("a prompt can be written");
                        }
                    }
                    (Some("control_request"), Some("initialize")) => codec.start(&mut io),
                    (Some("control_request"), Some("interrupt")) => {
                        codec.interrupt(&mut io).expect("a turn runs");
                    }
                    (Some("control_request"), Some("get_settings")) => {}
                    (Some("control_request"), Some("mcp_status")) => {
                        codec
                            .query_servers(&mut io)
                            .expect("the query can be written");
                    }
                    _ => continue,
                }
                let written: Vec<Value> = io
                    .take_lines()
                    .iter()
                    .map(|line| parse_json_line(line))
                    .collect();
                if let (Some(probe), Some(subtype)) = (message["request_id"].as_str(), subtype) {
                    let ours = written
                        .iter()
                        .chain(replay.written.iter().rev())
                        .filter(|line| line["request"]["subtype"] == subtype)
                        .filter_map(|line| line["request_id"].as_str())
                        .find(|id| !request_ids.iter().any(|(_, mapped)| mapped == id));
                    if let Some(ours) = ours {
                        request_ids.push((probe.to_owned(), ours.to_owned()));
                    }
                }
                replay.written.extend(written);
            }
            Dir::Out => {
                let text = request_ids
                    .iter()
                    .fold(line.text.clone(), |text, (probe, ours)| {
                        text.replace(&format!("\"{probe}\""), &format!("\"{ours}\""))
                    });
                codec
                    .receive(text.as_bytes(), &mut io)
                    .unwrap_or_else(|error| panic!("{error}: {text}"));
            }
        }
        replay.events.extend(io.take_events());
    }
    replay
}
