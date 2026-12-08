//! `pandra __tui-hook <harness> <event>`: the hook a TUI run's harness runs when a conversation
//! starts and before a turn reaches the model. It reports the conversation to the run's owner over
//! the control socket, or asks whether the turn may go on, and exits 0 to let it through or 2 to
//! block it with the reason on standard error, which the harness shows. It never prints on
//! standard output, which a harness may read as instructions, and never sends the prompt. It
//! blocks too when the owner has not answered [`OWNER_DEADLINE`] after the hook started.
//!
//! The input is a harness's hook input (`session_id`, `source`, `transcript_path`, `agent_id`, or
//! their camel-case forms `conversationId`, `transcriptPath`, `rootConversationId`, and
//! `hookEventName`) or the JSON Pandra's own extension writes (`sessionFile`, whose stem is the
//! conversation's ID, and `reason`); the hook reads whichever fields are there, so it decides
//! nothing by the harness's name.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use clap::ValueEnum;
use pandra_ops::{ControlClient, ControlError, RUN_VAR, TUI_SOCKET_VAR};
use pandra_package::Untrusted;
use pandra_protocol::{RunId, TuiSource, TuiTurn};
use serde::Deserialize;
use tokio::runtime::Runtime;
use tokio::time::Instant;

/// The most bytes of hook input read; more blocks the turn.
const MAX_INPUT_BYTES: u64 = 1024 * 1024;

/// The exit code that blocks the turn.
const BLOCK: u8 = 2;

/// How long after its start the hook waits for the run's owner before it blocks the turn: the
/// whole budget of the connect, the `hello`, and the request, each of which still waits no longer
/// than its own limit. It is longer than the 10 seconds the owner takes at most to answer a TUI
/// request, so an owner whose `hello` comes at once is heard however slowly it answers, and
/// shorter than the 15 seconds each generated hook is given, so the hook blocks with its own
/// reason before its harness stops it: a harness may count a hook it stopped as a failure and let
/// the turn go on.
const OWNER_DEADLINE: Duration = Duration::from_secs(12);

/// What the harness reports.
// The variants have no doc comments, which clap would show in `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum HookEvent {
    SessionStart,
    Prompt,
    Switch,
}

/// The fields the hook reads from its input; every other field, the prompt included, is skipped.
#[derive(Debug, Default, Deserialize)]
struct HookInput {
    #[serde(alias = "conversationId")]
    session_id: Option<String>,
    source: Option<String>,
    #[serde(default, alias = "transcriptPath")]
    transcript_path: Transcript,
    agent_id: Option<String>,
    /// The conversation a sub-agent's belongs to, which is the conversation itself for any other.
    #[serde(rename = "rootConversationId")]
    root_conversation_id: Option<String>,
    /// The event, for a harness that names no source: a `SessionStart` is a conversation's start.
    #[serde(rename = "hookEventName")]
    hook_event_name: Option<String>,
    #[serde(rename = "sessionFile")]
    session_file: Option<String>,
    reason: Option<String>,
}

/// The event that starts a conversation, for a harness that names no source, as Antigravity CLI
/// does; the run's owner takes a start beside the launch's conversation as a new one.
const SESSION_START_EVENT: &str = "SessionStart";

impl HookInput {
    /// Whether the input is a sub-agent's, whose turns belong to its parent's conversation.
    fn is_subagent(&self) -> bool {
        self.agent_id.is_some()
            || self
                .root_conversation_id
                .as_ref()
                .is_some_and(|root| self.session_id.as_ref() != Some(root))
    }

    /// The conversation's ID: the harness's `session_id`, or the stem of the session file.
    fn native_id(&self) -> Option<String> {
        self.session_id.clone().or_else(|| {
            let stem = Path::new(self.session_file.as_deref()?).file_stem()?;
            stem.to_str().map(str::to_owned)
        })
    }

    /// How the conversation began, by the name the harness or the extension gives it, or a
    /// startup for a conversation's start that names none.
    fn source_name(&self) -> Option<&str> {
        self.source
            .as_deref()
            .or(self.reason.as_deref())
            .or_else(|| {
                (self.hook_event_name.as_deref() == Some(SESSION_START_EVENT)).then_some("startup")
            })
    }

    /// Where the conversation is kept, as the input names it.
    fn transcript(&self) -> Option<&str> {
        match &self.transcript_path {
            Transcript::Path(path) => Some(path.as_str()),
            Transcript::Absent | Transcript::None => self.session_file.as_deref(),
        }
    }

    /// Whether the harness says it keeps no transcript of the conversation, as Codex's `/side`
    /// thread: nothing can resume such a conversation, so no other process can hold it.
    fn without_transcript(&self) -> bool {
        self.transcript_path == Transcript::None
    }
}

/// The input's `transcript_path`.
#[derive(Debug, Default, PartialEq, Eq)]
enum Transcript {
    /// The input has no such field, as Pi's extension's.
    #[default]
    Absent,
    /// `null`: the harness keeps no transcript of the conversation.
    None,
    /// Where the harness keeps it.
    Path(String),
}

impl<'de> Deserialize<'de> for Transcript {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<String>::deserialize(deserializer).map(|path| path.map_or(Self::None, Self::Path))
    }
}

/// What the hook decided.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The turn goes on.
    Allow,
    /// The turn is blocked, for this reason.
    Block(String),
}

/// Runs the hook for `event` and returns its exit code. The harness that runs it is named on the
/// command line for people reading its configuration; the input's fields decide what it reads.
pub(crate) fn tui_hook(runtime: &Runtime, event: HookEvent) -> ExitCode {
    let deadline = Instant::now() + OWNER_DEADLINE;
    let verdict = match read_input() {
        Ok(input) => runtime.block_on(decide(event, &input, deadline)),
        Err(reason) => Verdict::Block(reason),
    };
    match verdict {
        Verdict::Allow => ExitCode::SUCCESS,
        Verdict::Block(reason) => {
            // Nothing else can be done when standard error is gone; the exit code still blocks.
            let _ = writeln!(io::stderr(), "{reason}");
            ExitCode::from(BLOCK)
        }
    }
}

/// Reads at most [`MAX_INPUT_BYTES`] of standard input as the hook's input.
fn read_input() -> Result<HookInput, String> {
    let bytes = pandra_fs::read_capped(io::stdin(), MAX_INPUT_BYTES)
        .map_err(|error| format!("Pandra could not read the hook input: {error}"))?
        .ok_or_else(|| "the hook input is too large".to_owned())?;
    // The error's position only: its message can quote the input, which may hold the prompt.
    serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "the hook input is not a JSON object of the expected form (line {}, column {})",
            error.line(),
            error.column()
        )
    })
}

/// Decides on `event` with `input`: a sub-agent's turn, a conversation the harness keeps no
/// transcript of, a source the owner keeps no session for, and a switch that names no target go
/// on without asking; everything else asks the owner, and an owner that cannot be asked, or that
/// has not answered by `deadline`, blocks.
async fn decide(event: HookEvent, input: &HookInput, deadline: Instant) -> Verdict {
    if input.is_subagent() || input.without_transcript() {
        return Verdict::Allow;
    }
    let native_id = input.native_id();
    let source = match event {
        HookEvent::SessionStart => match input.source_name().and_then(source_of) {
            Some(source) => Some(source),
            // A compaction keeps the conversation, and a reload starts none; a source this
            // Pandra does not know gets no session, so the turn check blocks its turns.
            None => return Verdict::Allow,
        },
        HookEvent::Switch if native_id.is_none() => return Verdict::Allow,
        HookEvent::Prompt | HookEvent::Switch => None,
    };
    let Some(native_id) = native_id else {
        return Verdict::Block("the hook input names no conversation".to_owned());
    };
    match ask(&native_id, source, input.transcript(), deadline).await {
        Ok(verdict) => verdict,
        Err(error) => Verdict::Block(format!("Pandra could not check this conversation: {error}")),
    }
}

/// The source the owner knows by `name`; `None` for a compaction, a reload, and any other name.
fn source_of(name: &str) -> Option<TuiSource> {
    match name {
        "startup" => Some(TuiSource::Startup),
        "new" => Some(TuiSource::New),
        "clear" => Some(TuiSource::Clear),
        "fork" => Some(TuiSource::Fork),
        "resume" => Some(TuiSource::Resume),
        _ => None,
    }
}

/// Reports the conversation `native_id` when it began as `source`, otherwise asks whether its
/// turn may go on, giving up at `deadline`.
async fn ask(
    native_id: &str,
    source: Option<TuiSource>,
    transcript: Option<&str>,
    deadline: Instant,
) -> Result<Verdict, String> {
    let socket =
        std::env::var_os(TUI_SOCKET_VAR).ok_or_else(|| format!("{TUI_SOCKET_VAR} is not set"))?;
    let run: RunId = std::env::var(RUN_VAR)
        .map_err(|_| format!("{RUN_VAR} is not set"))?
        .parse()
        .map_err(|_| format!("{RUN_VAR} is not a run ID"))?;
    let mut client = ControlClient::connect_until(Path::new(&socket), deadline)
        .await
        .map_err(|error| reason_of(&error))?;
    match source {
        Some(source) => client
            .tui_session_start(&run, native_id, source, transcript)
            .await
            .map(|_| Verdict::Allow),
        None => client
            .tui_turn_check(&run, native_id)
            .await
            .map(|turn| match turn {
                TuiTurn::Allowed => Verdict::Allow,
                TuiTurn::Blocked { reason } => Verdict::Block(Untrusted(&reason).to_string()),
            }),
    }
    .map_err(|error| reason_of(&error))
}

/// The error's text with its cause, for the harness to show.
fn reason_of(error: &ControlError) -> String {
    match std::error::Error::source(error) {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}
