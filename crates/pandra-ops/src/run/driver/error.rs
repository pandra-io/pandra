//! How a drive fails: the error, its kind, and the steps that fix it.

use std::error::Error;
use std::fmt;
use std::time::Duration;

use pandra_backend::BackendError;
use pandra_fs::error_chain;
use pandra_harness::{
    FailureKind, HarnessFailure, LineTooLong, ModeReport, PandraSetting, ProtocolError, SignIn,
    TurnEnd,
};
use pandra_package::{ShellCommand, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, Origin, PermissionMode, ValueOrigin, ValueOriginKind,
};
use serde_json::json;

use super::{ProcessEnd, harness_exit_code};
use crate::run::login_steps::LoginSteps;
use crate::run::plan::PinnedCommand;
use crate::run::vm::start::GuestLoss;
use crate::{OpError, Remediation};

/// Why driving a harness failed.
///
/// When the failure stopped the harness, the error says how the harness ended; it becomes an
/// [`OpError`] with the tail of the harness's error output in its details
/// ([`into_op_error`](Self::into_op_error)).
#[derive(Debug)]
pub(crate) struct DriveError(pub(super) Box<Failure>);

/// What a [`DriveError`] holds, boxed since a turn's end and a process's end are large.
#[derive(Debug)]
pub(super) struct Failure {
    kind: DriveErrorKind,
    pub(super) turn: Option<TurnEnd>,
    end: Option<ProcessEnd>,
}

/// The failures of driving a harness.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DriveErrorKind {
    /// The harness did not report that it is ready in time.
    #[error("the harness did not report that it is ready within {0:?}")]
    NotReady(Duration),
    /// The harness wrote a line its protocol does not allow.
    #[error(transparent)]
    Protocol(ProtocolError),
    /// The harness wrote a line longer than the limit.
    #[error(transparent)]
    LineTooLong(LineTooLong),
    /// The harness's output ended before the turn did.
    #[error("the harness exited before it ended the turn")]
    Exited,
    /// The server of a harness whose interface attaches to it ended before the interface did.
    #[error("the harness's server exited before its interface did")]
    ServerExited,
    /// The harness reported a failure, or refused the prompt.
    #[error("{}{}", failed_cause(.0.kind), Reason(&.0.message))]
    Failed(HarnessFailure),
    /// The model's API refused the harness's credential, which the harness retries.
    #[error("{REJECTED}")]
    AuthenticationFailed,
    /// The run was cancelled.
    #[error("the run was interrupted")]
    Interrupted,
    /// A record could not be written.
    #[error(transparent)]
    Record(OpError),
    /// The answer tool's answers failed the run, or its answer file could not be read.
    #[error(transparent)]
    Answer(OpError),
    /// The harness could not be waited for, so how it ended is not known.
    #[error("lost track of the harness")]
    Wait(#[source] BackendError),
    /// The VM of the harness stopped, or the connection to it ended.
    #[error("{0}")]
    GuestLost(GuestLoss),
}

impl DriveError {
    /// A failure after which the harness ended as `end` says, when that is known.
    pub(crate) fn ended(kind: DriveErrorKind, end: Option<ProcessEnd>) -> Self {
        Self(Box::new(Failure {
            kind,
            turn: None,
            end,
        }))
    }

    /// The failure of a turn that the harness ended without completing it, as `turn` says,
    /// after which the harness ended as `end` says, when it did.
    pub(crate) fn failed_turn(turn: TurnEnd, end: Option<ProcessEnd>) -> Self {
        let failure = turn.failure.clone().unwrap_or_else(|| HarnessFailure {
            kind: FailureKind::Other,
            message: String::new(),
        });
        Self(Box::new(Failure {
            kind: DriveErrorKind::Failed(failure),
            turn: Some(turn),
            end,
        }))
    }

    /// The end of the turn, when the harness reported it before the run stopped, as an
    /// interrupted turn does.
    pub(crate) fn turn(&self) -> Option<&TurnEnd> {
        self.0.turn.as_ref()
    }

    /// Whether the run was cancelled.
    pub(crate) fn is_interrupted(&self) -> bool {
        matches!(self.0.kind, DriveErrorKind::Interrupted)
    }

    /// How the harness ended, when the failure stopped it.
    pub(crate) fn end(&self) -> Option<&ProcessEnd> {
        self.0.end.as_ref()
    }

    /// What the harness reported, when the failure is one it reported.
    pub(crate) fn failure_kind(&self) -> Option<FailureKind> {
        match &self.0.kind {
            DriveErrorKind::Failed(failure) => Some(failure.kind),
            _ => None,
        }
    }

    /// The error a run reports: the code of the failure, the tail of the harness's error output
    /// (exact in `details.stderr_tail`, its last lines in the message, as [`shown_tail`] shows
    /// them), and for a harness that failed the exit code it passes on, with the steps `steps`
    /// builds: a missing login is fixed by the harness's own way of signing in, and a model the
    /// harness rejected by the run with another model.
    pub(crate) fn into_op_error(self, steps: &FailureSteps<'_>) -> OpError {
        let Failure { kind, end, .. } = *self.0;
        let kind = match kind {
            DriveErrorKind::Record(failure) | DriveErrorKind::Answer(failure) => return failure,
            kind => kind,
        };
        let (code, origin) = kind.code();
        let mut message = error_chain(&kind);
        if code == ErrorCode::HarnessModelNotFound {
            message = format!("{message}; {}", model_source(steps.model_origin.as_ref()));
        }
        if let Some(tail) = end.as_ref().and_then(|end| shown_tail(&end.stderr_tail)) {
            message = format!("{message}\nThe harness's error output ends with:\n{tail}");
        }
        let mut failure = OpError::new(code, message).with_origin(origin);
        failure = match code {
            ErrorCode::HarnessNotLoggedIn => failure.with_remediations(steps.sign_in_steps()),
            ErrorCode::HarnessModelNotFound => failure.with_remediation(Remediation {
                command: steps
                    .pinned
                    .after_start()
                    .with_setting(PandraSetting::Model),
                needs_user: false,
                description: "run it with another model".to_owned(),
            }),
            _ => failure,
        };
        // The console's lines, which the guest wrote, go only into the details, also when ssh
        // failed before the process's end was known.
        let console = match &kind {
            DriveErrorKind::GuestLost(GuestLoss::VmStopped(lines)) => Some(json!(lines)),
            _ => None,
        };
        if end.is_none()
            && let Some(console) = &console
        {
            failure = failure.with_details(json!({ "console": console }));
        }
        if let Some(end) = &end {
            let mut details = json!({"stderr_tail": end.stderr_tail});
            if let Some(console) = console {
                details["console"] = console;
            }
            failure = failure.with_details(details);
            if matches!(
                kind,
                DriveErrorKind::Exited
                    | DriveErrorKind::ServerExited
                    | DriveErrorKind::Failed(_)
                    | DriveErrorKind::AuthenticationFailed
            ) {
                failure = failure.with_exit_code(harness_exit_code(&end.exit));
            }
        }
        failure
    }
}

impl fmt::Display for DriveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.kind.fmt(f)
    }
}

impl Error for DriveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.kind.source()
    }
}

impl DriveErrorKind {
    /// The error code of the failure, and who failed.
    fn code(&self) -> (ErrorCode, Origin) {
        match self {
            Self::NotReady(_) => (ErrorCode::LaunchFailed, Origin::Harness),
            Self::Protocol(_) | Self::LineTooLong(_) => {
                (ErrorCode::HarnessProtocolError, Origin::Harness)
            }
            Self::Exited | Self::ServerExited => (ErrorCode::HarnessExited, Origin::Harness),
            Self::Failed(failure) => (failure_code(failure.kind), Origin::Harness),
            Self::AuthenticationFailed => (ErrorCode::HarnessAuthenticationFailed, Origin::Harness),
            Self::Interrupted => (ErrorCode::Interrupted, Origin::Pandra),
            Self::Record(failure) | Self::Answer(failure) => (failure.code(), Origin::Pandra),
            Self::Wait(_) => (ErrorCode::IoError, Origin::Pandra),
            Self::GuestLost(_) => (ErrorCode::HarnessExited, Origin::Pandra),
        }
    }
}

/// The cause of a rejected credential, whether the harness reported it or retried it.
const REJECTED: &str = "the model's API rejected the harness's credential";

/// What a failure the harness reported says before the harness's reason.
fn failed_cause(kind: FailureKind) -> &'static str {
    match kind {
        FailureKind::AuthenticationFailed => REJECTED,
        _ => "the harness failed",
    }
}

/// The error code of a failure the harness reported.
fn failure_code(kind: FailureKind) -> ErrorCode {
    match kind {
        FailureKind::NotLoggedIn => ErrorCode::HarnessNotLoggedIn,
        FailureKind::AuthenticationFailed => ErrorCode::HarnessAuthenticationFailed,
        FailureKind::ProviderMismatch => ErrorCode::HarnessProviderMismatch,
        FailureKind::ModelNotFound => ErrorCode::HarnessModelNotFound,
        FailureKind::HookTrust => ErrorCode::HookTrustFailed,
        _ => ErrorCode::HarnessFailed,
    }
}

/// The most lines of the harness's error output a message shows.
const SHOWN_TAIL_LINES: usize = 5;

/// The most characters of the harness's error output a message shows, the bound a detached
/// child's outcome quotes its error message within; the whole tail is in the error's details.
const SHOWN_TAIL_CHARS: usize = 2_000;

/// The end of a harness's error output as a message shows it: its last [`SHOWN_TAIL_LINES`]
/// lines that are not blank, at most their last [`SHOWN_TAIL_CHARS`] characters after `...`,
/// each line on its own and indented. Escape sequences, such as the colors a harness's logger
/// writes, are left out, and every other control character is escaped through [`ShellCommand`],
/// which keeps quotes and backslashes. `None` when nothing is left to show.
fn shown_tail(stderr: &str) -> Option<String> {
    let text = without_escapes(stderr);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let kept = lines[lines.len().saturating_sub(SHOWN_TAIL_LINES)..].join("\n");
    if kept.is_empty() {
        return None;
    }
    let over = kept.chars().count().saturating_sub(SHOWN_TAIL_CHARS);
    let kept = match kept.char_indices().nth(over) {
        Some((cut, _)) if over > 0 => format!("...{}", &kept[cut..]),
        _ => kept,
    };
    let shown: Vec<String> = kept
        .split('\n')
        .map(|line| format!("  {}", ShellCommand(line)))
        .collect();
    Some(shown.join("\n"))
}

/// `text` without its escape sequences, as ECMA-48 defines them in their 7-bit and their C1 forms:
/// a control sequence (CSI, `ESC [` or U+009B, its parameter and intermediate bytes, and its final
/// byte), a control string (OSC, DCS, SOS, PM, or APC, such as `ESC ]` or U+009D, up to BEL, ST
/// (`ESC \` or U+009C), or the end of its line, so that an unended one takes no later line), or any
/// other `ESC`, its intermediate bytes, and its final byte. A sequence cut short is left out as far
/// as it goes; an `ESC` that starts none stays.
fn without_escapes(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let introducer = match c {
            '\u{1b}' => chars.next_if(|c| matches!(c, ' '..='~')),
            '\u{9b}' => Some('['),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => Some(']'),
            _ => {
                kept.push(c);
                continue;
            }
        };
        match introducer {
            Some('[') => {
                while chars.next_if(|c| matches!(c, ' '..='?')).is_some() {}
                chars.next_if(|c| matches!(c, '@'..='~'));
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next_if(|&c| c != '\n') {
                    if matches!(c, '\u{7}' | '\u{9c}')
                        || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            }
            Some(' '..='/') => {
                while chars.next_if(|c| matches!(c, ' '..='/')).is_some() {}
                chars.next_if(|c| matches!(c, '0'..='~'));
            }
            Some(_) => {}
            None => kept.push(c),
        }
    }
    kept
}

/// The harness's reason for a failure, after a colon, escaped and bounded; nothing when it gave
/// none.
struct Reason<'a>(pub(super) &'a str);

impl fmt::Display for Reason<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            Ok(())
        } else {
            write!(f, ": {}", Untrusted(self.0))
        }
    }
}

/// A permission mode as people read it: Pandra's name for its own modes, the harness's escaped
/// name for any other.
pub(super) struct ModeName<'a>(pub(super) &'a ModeReport);

impl fmt::Display for ModeName<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            ModeReport::Effective(mode) => f.write_str(mode.as_str()),
            ModeReport::Other(name) => write!(f, "\"{}\"", Untrusted(name)),
            ModeReport::NotApplicable => f.write_str("none"),
        }
    }
}

/// What the steps of a failed run are built from.
pub(crate) struct FailureSteps<'a> {
    /// The run's own command.
    pub(crate) pinned: &'a PinnedCommand,
    /// The permission mode the run asked for.
    pub(crate) permission: PermissionMode,
    /// The harness's own way of signing in, whose stored login is the one runs reuse.
    pub(crate) sign_in: SignIn,
    /// The steps that give the harness a login.
    pub(crate) login: &'a LoginSteps,
    /// Where the run's model came from; `None` for the harness's default.
    pub(crate) model_origin: Option<ValueOrigin>,
    /// What the harness's `auto` mode needs beyond the model, which a refused `auto` says in place
    /// of the model; `None` when a model that supports it is all it needs.
    pub(crate) auto_needs: Option<&'static str>,
}

/// Where a run's model came from, as a clause: `origin` as the dry run names it, `None` for the
/// harness's default.
fn model_source(origin: Option<&ValueOrigin>) -> String {
    let Some(origin) = origin else {
        return "the model is the harness's default".to_owned();
    };
    match origin.kind {
        ValueOriginKind::Agent => "the model came from the agent's settings".to_owned(),
        ValueOriginKind::Harness => "the model came from the harness's settings".to_owned(),
        ValueOriginKind::Defaults => "the model came from the configuration's defaults".to_owned(),
        ValueOriginKind::Package => "the model came from the package".to_owned(),
        ValueOriginKind::Session => "the model was kept from the session".to_owned(),
        ValueOriginKind::HarnessDefault | ValueOriginKind::Default => match origin.word() {
            word if word.is_empty() => "the model is the harness's default".to_owned(),
            word => format!("the model is the {word}"),
        },
        ValueOriginKind::Flag
        | ValueOriginKind::Target
        | ValueOriginKind::File
        | ValueOriginKind::Shell
        | ValueOriginKind::Profile
        | ValueOriginKind::Member => {
            format!("the model came from {}", origin.word())
        }
    }
}

impl FailureSteps<'_> {
    /// The steps that fix a missing login: signing in, or a target with an API key and the run
    /// on it, which the session the run started already holds.
    pub(super) fn sign_in_steps(&self) -> Vec<Remediation> {
        self.login
            .steps(self.sign_in.description, None, &self.pinned.after_start())
    }
}

/// The step that runs without the permission mode the harness could not keep: `command`, the
/// run's own command with the harness's permission checks skipped.
pub(super) fn bypass_step(command: &CommandLine) -> Remediation {
    Remediation {
        command: command.clone(),
        needs_user: true,
        description: "run the agent again without the harness's permission checks".to_owned(),
    }
}
