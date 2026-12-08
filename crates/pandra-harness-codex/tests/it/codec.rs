//! The Codex codec, fed with the output of the Codex app server as the transcripts in
//! `tests/transcripts/0.167.2/` record it.

mod handshake;
mod hook_trust;
mod messages;
mod requests;
mod titles;
mod turns;

use std::path::PathBuf;

use pandra_harness::testing::{Dir, Recorded, Transcript, parse_json_line};
use pandra_harness::{
    AllowScope, Codec, CodecError, CodecEvent, CodecIo, ConversationStart, EffortReport,
    FailureKind, FileRole, HarnessFailure, HarnessReport, HarnessRequest, InputKind, InputQuestion,
    LaunchPlace, LoginReport, McpServerStatus, McpStatus, ModeReport, RequestAnswer, RequestId,
    RetryCause, RoleRef, SkillDirOrigin, SkillDirs, SubmissionId, TurnEnd, Voice, headless_answer,
};
use pandra_harness_codex::{CodecStart, CodexCodec};
use pandra_protocol::{
    ConversationUpdate, Effort, Outcome, PermissionMode, PlanEntry, PlanPriority, PlanStatus,
    SessionId, ToolKind, ToolStatus, Usage,
};
use serde_json::{Value, json};

/// The transcripts' version directory.
const VERSION: &str = "0.167.2";

fn transcript(name: &str) -> Vec<Recorded> {
    Transcript::load(env!("CARGO_MANIFEST_DIR"), VERSION, name)
}

/// The thread ID of the transcript: the first `thread.id` Codex reported.
fn thread_id(lines: &[Recorded]) -> String {
    lines
        .iter()
        .filter(|line| line.dir == Dir::Out)
        .find_map(|line| {
            line.expect_json()["result"]["thread"]["id"]
                .as_str()
                .map(str::to_owned)
        })
        .expect("the transcript has a thread")
}

/// The lines the recorder wrote whose method is one of `methods`, as JSON, without Pandra's
/// version (see [`without_version`]).
fn written_by_recorder(lines: &[Recorded], methods: &[&str]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line.dir == Dir::In)
        .map(Recorded::expect_json)
        .filter(|message| {
            message["method"]
                .as_str()
                .is_some_and(|method| methods.contains(&method))
        })
        .map(without_version)
        .collect()
}

/// `message` without the version `initialize` names the client by, which is Pandra's own and
/// changes with every release.
fn without_version(mut message: Value) -> Value {
    if let Some(info) = message
        .pointer_mut("/params/clientInfo")
        .and_then(Value::as_object_mut)
    {
        info.remove("version");
    }
    message
}

fn session() -> SessionId {
    SessionId::from_random_bytes([0x11; 16])
}

fn new_conversation() -> ConversationStart {
    ConversationStart::New { session: session() }
}

fn codec(
    conversation: ConversationStart,
    model: Option<&str>,
    effort: Option<Effort>,
) -> CodexCodec {
    codec_in(PermissionMode::Auto, conversation, model, effort)
}

fn codec_in(
    permission: PermissionMode,
    conversation: ConversationStart,
    model: Option<&str>,
    effort: Option<Effort>,
) -> CodexCodec {
    CodexCodec::new(CodecStart {
        model: model.map(str::to_owned),
        effort,
        skill_dirs: skill_dirs(),
        ..CodecStart::new(conversation, permission)
    })
}

/// The directories of a run on Codex whose user's `~/.agents/skills` resolves to a directory that
/// only looks like Codex's plugin cache.
fn skill_dirs() -> SkillDirs {
    let home = |path: &str| {
        SkillDirOrigin::Role(RoleRef {
            role: FileRole::Home,
            path: path.to_owned(),
        })
    };
    SkillDirs::new([
        (PathBuf::from("/h/skills"), home("skills")),
        (PathBuf::from("/h/plugins/cache"), home("plugins/cache")),
        (
            PathBuf::from("/dotfiles/plugins/cache"),
            SkillDirOrigin::User,
        ),
    ])
}

/// What a codec wrote and emitted.
#[derive(Debug, Default)]
struct Seen {
    written: Vec<Value>,
    events: Vec<CodecEvent>,
}

impl Seen {
    fn take(&mut self, io: &mut CodecIo) {
        self.written.extend(
            io.take_lines()
                .iter()
                .map(|line| without_version(parse_json_line(line))),
        );
        self.events.extend(io.take_events());
    }
}

/// The submission every recorded turn was started with, the recorder's `clientUserMessageId` of
/// request `id`.
fn submission(id: u8) -> SubmissionId {
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&[0x5a; 4]);
    bytes[6] = 0x40;
    bytes[8] = 0x80;
    bytes[15] = id;
    let submission = SubmissionId::from_random_bytes(bytes);
    assert_eq!(
        submission.as_uuid(),
        format!("5a5a5a5a-0000-4000-8000-0000000000{id:02x}"),
        "the recorder's IDs count in decimal digits below ten"
    );
    submission
}

/// A codec driven through a transcript: Codex's lines are fed in order, from where the last call
/// stopped.
struct Replay {
    lines: Vec<Recorded>,
    next: usize,
    codec: CodexCodec,
    seen: Seen,
}

impl Replay {
    /// Starts `codec` on the transcript `name` and feeds it up to `Ready`.
    fn ready(name: &str, codec: CodexCodec) -> Self {
        let mut replay = Replay {
            lines: transcript(name),
            next: 0,
            codec,
            seen: Seen::default(),
        };
        let mut io = CodecIo::default();
        replay.codec.start(&mut io);
        replay.seen.take(&mut io);
        replay.feed_until(|event| matches!(event, CodecEvent::Ready(_)));
        replay.seen = Seen::default();
        replay
    }

    /// Feeds Codex's lines until an event matches `stop`, or the transcript ends.
    fn feed_until(&mut self, stop: impl Fn(&CodecEvent) -> bool) {
        let mut io = CodecIo::default();
        while let Some(line) = self.lines.get(self.next) {
            self.next += 1;
            if line.dir == Dir::In {
                continue;
            }
            self.codec
                .receive(line.text.as_bytes(), &mut io)
                .expect("Codex's line is read");
            let events = io.take_events();
            let stopped = events.iter().any(&stop);
            self.seen.events.extend(events);
            self.seen
                .written
                .extend(io.take_lines().iter().map(|line| parse_json_line(line)));
            if stopped {
                return;
            }
        }
    }

    /// Submits `prompt` as `submission`, returning what the codec answered.
    fn submit(&mut self, submission: &SubmissionId, prompt: &str) -> Result<(), CodecError> {
        let mut io = CodecIo::default();
        let result = self.codec.submit(submission, prompt, &mut io);
        self.seen.take(&mut io);
        result
    }

    /// Steers `text` as the message `submission`, returning what the codec answered.
    fn steer(&mut self, submission: &SubmissionId, text: &str) -> Result<(), CodecError> {
        let mut io = CodecIo::default();
        let result = self.codec.steer(submission, text, Voice::User, &mut io);
        self.seen.take(&mut io);
        result
    }

    /// Feeds `message` to the codec as a line of Codex's.
    fn receive(&mut self, message: &Value) {
        let mut io = CodecIo::default();
        self.codec
            .receive(message.to_string().as_bytes(), &mut io)
            .expect("the line is read");
        self.seen.take(&mut io);
    }

    /// Asks the codec to interrupt the turn.
    fn interrupt(&mut self) -> Result<(), CodecError> {
        let mut io = CodecIo::default();
        let result = self.codec.interrupt(&mut io);
        self.seen.take(&mut io);
        result
    }

    /// The recorder's lines of method `method`.
    fn recorded(&self, method: &str) -> Vec<Value> {
        written_by_recorder(&self.lines, &[method])
    }

    /// The turn's end, which must be the one `TurnEnded` emitted.
    fn turn_end(&self) -> TurnEnd {
        let ends: Vec<&TurnEnd> = self
            .seen
            .events
            .iter()
            .filter_map(|event| match event {
                CodecEvent::TurnEnded(end) => Some(end),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1, "one turn ends: {:?}", self.seen.events);
        ends[0].clone()
    }

    /// The activity the codec emitted, in order.
    fn activity(&self) -> Vec<ConversationUpdate> {
        self.seen
            .events
            .iter()
            .filter_map(|event| match event {
                CodecEvent::Activity(update) => Some(update.clone()),
                _ => None,
            })
            .collect()
    }
}

fn is_turn_end(event: &CodecEvent) -> bool {
    matches!(event, CodecEvent::TurnEnded(_))
}

#[test]
fn a_protocol_error_cuts_the_output_it_quotes() {
    let quoted = format!("{}TAIL", "x".repeat(600));
    let rows = [
        (
            "a line that is no message",
            json!({"id": 1, "error": quoted}),
        ),
        (
            "a message whose fields do not read",
            json!({"method": "mcpServer/startupStatus/updated", "params": quoted}),
        ),
    ];
    for (name, line) in rows {
        let mut codec = codec(new_conversation(), None, None);
        let error = codec
            .receive(line.to_string().as_bytes(), &mut CodecIo::default())
            .expect_err(name);
        // 512 bytes and the `...` that marks the cut, which falls inside the quoted input.
        assert_eq!(
            (error.reason.len(), error.reason.ends_with("xx...")),
            (515, true),
            "{name}: {}",
            error.reason
        );
    }
}
