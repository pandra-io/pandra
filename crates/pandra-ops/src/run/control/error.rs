//! Why talking to a run's owner over its control socket failed, and the error each failure
//! becomes.

use std::io;

use pandra_fs::error_chain;
use pandra_package::{Escaped, Untrusted};
use pandra_protocol::{CONTROL_PROTOCOL, ErrorCode, ErrorObject, Issue, ProtocolRange};
use serde_json::Value;

use crate::OpError;

/// Why talking to a run's owner over its control socket failed.
#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// The socket cannot be connected to, or the connection failed or was closed before the
    /// answer came, as when the owner exited or serves too many connections.
    #[error("cannot reach the run's owner")]
    Unreachable {
        /// The failure.
        source: io::Error,
    },
    /// The owner speaks no protocol version this Pandra speaks.
    #[error(
        "the run's owner speaks control protocol {} to {}, and this pandra speaks {CONTROL_PROTOCOL}",
        server.min,
        server.max
    )]
    ProtocolUnsupported {
        /// The versions the owner speaks.
        server: ProtocolRange,
    },
    /// The owner has no run with the ID asked about, or, for a message, the run is stopping or
    /// ended before it began handing the message to its harness.
    #[error("the owner has no such run")]
    RunNotFound,
    /// The run is a TUI run or an ACP endpoint, which takes no message.
    #[error("the run is not headless")]
    NotHeadless,
    /// The harness refused the message; the text is the harness's reason, which is untrusted.
    #[error("the harness refused the message")]
    HarnessRefused(String),
    /// The harness would read the message as one of its commands; the text, from the owner, is
    /// untrusted.
    #[error("the harness would read the message as its command")]
    PromptIsCommand(String),
    /// The run did not begin handing the message to its harness in time, and dropped it.
    #[error("the run did not begin handing the message to its harness in time")]
    NotTaken,
    /// The run began handing the message to its harness, or the request was written, and no
    /// answer came: the harness may hold the message.
    #[error("the harness's answer to the message did not come")]
    Unconfirmed,
    /// The run has the most detached children it can have.
    #[error("the run has the most detached children it can have")]
    LimitReached,
    /// The connection did not open, or an answer did not come, in the time allowed.
    #[error("the run's owner did not answer in time")]
    Timeout,
    /// The owner sent something this protocol does not allow, or refused a request as invalid.
    /// The text shows what the owner sent only through [`Untrusted`].
    #[error("{0}")]
    Protocol(String),
    /// The owner could not carry the request out: the operation's error, whose text is untrusted.
    #[error("{}", Untrusted(&.0.message))]
    Failed(Box<ErrorObject>),
}

/// `value` with each string in it, at any depth, written as [`Escaped`] writes it.
fn escaped_strings(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(Escaped(text).to_string()),
        Value::Array(items) => Value::Array(items.iter().map(escaped_strings).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), escaped_strings(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

impl From<ControlError> for OpError {
    fn from(error: ControlError) -> Self {
        let code = match &error {
            // The owner's error keeps its code, its message shown escaped.
            ControlError::Failed(object) => {
                // Every text of the owner's, the strings of its details too, which the command
                // line prints as some codes give them, such as an identity's lines.
                let issues = object.issues.iter().map(|issue| Issue {
                    code: issue.code,
                    message: Untrusted(&issue.message).to_string(),
                    details: issue.details.as_ref().map(escaped_strings),
                });
                let mut kept = Self::new(object.code, error.to_string()).with_issues(issues);
                if let Some(details) = &object.details {
                    kept = kept.with_details(escaped_strings(details));
                }
                return kept;
            }
            ControlError::ProtocolUnsupported { .. } => ErrorCode::ProtocolUnsupported,
            ControlError::RunNotFound => ErrorCode::RunNotFound,
            ControlError::NotHeadless => ErrorCode::SessionNotHeadless,
            ControlError::HarnessRefused(_) => ErrorCode::HarnessFailed,
            ControlError::PromptIsCommand(_) => ErrorCode::PromptIsCommand,
            ControlError::NotTaken => ErrorCode::SendTimeout,
            ControlError::Unconfirmed => ErrorCode::SendUnconfirmed,
            ControlError::LimitReached => ErrorCode::DetachedChildrenExceeded,
            // Talking to the owner failed, whether the socket, the owner, or its answer did.
            ControlError::Unreachable { .. }
            | ControlError::Timeout
            | ControlError::Protocol(_) => ErrorCode::IoError,
        };
        Self::new(code, error_chain(&error))
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use pandra_protocol::{ErrorCode, ErrorObject, Issue, IssueCode, Origin, ProtocolRange};
    use serde_json::json;

    use super::ControlError;
    use crate::OpError;

    #[test]
    fn control_errors_map_to_codes() {
        let rows: Vec<(ControlError, ErrorCode)> = vec![
            (
                ControlError::Unreachable {
                    source: io::Error::other("refused"),
                },
                ErrorCode::IoError,
            ),
            (
                ControlError::ProtocolUnsupported {
                    server: ProtocolRange { min: 2, max: 3 },
                },
                ErrorCode::ProtocolUnsupported,
            ),
            (ControlError::RunNotFound, ErrorCode::RunNotFound),
        ];
        for (index, (error, code)) in rows.into_iter().enumerate() {
            let error = OpError::from(error);
            assert_eq!(error.code(), code, "row {index}: {error}");
        }
    }

    /// An owner's error keeps its code, so its exit code, its message, and its issues, each message
    /// shown escaped.
    #[test]
    fn an_owners_error_keeps_its_code() {
        let issue = Issue {
            code: IssueCode::ValueInvalid,
            message: "too\u{1b}[2J many".to_owned(),
            details: None,
        };
        let object = ErrorObject {
            code: ErrorCode::UsageError,
            origin: Origin::Pandra,
            message: "session 9f2c keeps at most 1000 \u{1b}".to_owned(),
            issues: vec![issue.clone()],
            details: Some(json!({ "identity": ["a\u{1b}]0;title\u{7}b"] })),
            remediation: Vec::new(),
        };

        let error = OpError::from(ControlError::Failed(Box::new(object)));

        assert_eq!(
            (error.code(), error.exit_code()),
            (ErrorCode::UsageError, 2)
        );
        assert_eq!(error.message(), r"session 9f2c keeps at most 1000 \u{1b}");
        assert_eq!(
            error.to_error_object().issues,
            [Issue {
                message: r"too\u{1b}[2J many".to_owned(),
                ..issue
            }]
        );
        assert_eq!(
            error.to_error_object().details,
            Some(json!({ "identity": [r"a\u{1b}]0;title\u{7}b"] }))
        );
    }
}
