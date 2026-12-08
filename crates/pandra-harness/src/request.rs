//! Questions a harness asks during a turn, and the answers it gets.

use serde_json::{Value, json};

/// The denial a headless run gives every permission request.
const HEADLESS_DENIAL: &str = "no one can answer in a headless run";

/// The harness's identifier of a request that waits for an answer.
///
/// The codec that reports a request chooses its text, such as the JSON of a JSON-RPC `id`, so that
/// a number and a string stay apart; nothing but that codec reads it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(String);

impl RequestId {
    /// Wraps the codec's text for a request.
    pub fn new(id: String) -> Self {
        Self(id)
    }

    /// Returns the codec's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A question the harness waits on before the turn goes on.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum HarnessRequest {
    /// The harness asks whether a tool call may run.
    Permission {
        /// The tool's name.
        tool: String,
        /// What the call does, for people; it comes from the model.
        title: String,
        /// The call's input, when the harness sends it.
        input: Option<Value>,
        /// The harness's ID of the tool call, when it names one.
        call: Option<String>,
        /// Whether the harness can allow such calls for the rest of the session, which
        /// [`AllowScope::Session`] asks for.
        session_scope: bool,
    },
    /// The harness, or an extension of it, asks the user questions.
    Input {
        /// The questions, in order.
        questions: Vec<InputQuestion>,
    },
    /// An MCP server asks for information through the harness.
    Elicitation {
        /// The server's message.
        message: String,
        /// The JSON Schema of the requested information, when the server gives one.
        schema: Option<Value>,
    },
}

/// One question of [`HarnessRequest::Input`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputQuestion {
    /// The harness's ID for the question, which the answer names.
    pub id: String,
    /// The question, for people.
    pub text: String,
    /// What kind of answer it takes.
    pub kind: InputKind,
}

/// The kind of answer an [`InputQuestion`] takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    /// Yes or no.
    Confirm,
    /// One or more of the options.
    Choice {
        /// The options, in order.
        options: Vec<String>,
        /// Whether more than one option may be chosen.
        multiple: bool,
    },
    /// A line of text.
    Text,
    /// Text written in an editor.
    Editor,
}

/// The answer to a [`HarnessRequest`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum RequestAnswer {
    /// The tool call may run.
    Allow {
        /// For this call only, or for such calls for the rest of the session.
        scope: AllowScope,
    },
    /// The tool call may not run.
    Deny {
        /// Why, for the model.
        message: String,
    },
    /// Answers to the questions of an input request.
    Input {
        /// Each answer with the ID of its question.
        answers: Vec<(String, InputAnswer)>,
    },
    /// The answer to an elicitation.
    Elicitation(ElicitationAnswer),
    /// The request is dismissed without an answer.
    Cancel,
}

/// How far a [`RequestAnswer::Allow`] reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowScope {
    /// This call.
    Once,
    /// Such calls for the rest of the session, where the harness offers it; this call only
    /// where it does not.
    Session,
}

/// The answer to one [`InputQuestion`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputAnswer {
    /// The answer to [`InputKind::Confirm`].
    Confirm(bool),
    /// The positions of the chosen options of [`InputKind::Choice`].
    Choice(Vec<usize>),
    /// The text of [`InputKind::Text`] or [`InputKind::Editor`].
    Text(String),
}

/// The answer to an elicitation, as MCP defines its actions.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationAnswer {
    /// The requested information.
    Accept(Value),
    /// The user declined to give it.
    Decline,
    /// The user dismissed the request.
    Cancel,
}

impl ElicitationAnswer {
    /// The result of an elicitation answered with `self`, as MCP defines it.
    #[must_use]
    pub fn to_mcp_result(&self) -> Value {
        match self {
            Self::Accept(content) => json!({ "action": "accept", "content": content }),
            Self::Decline => json!({ "action": "decline" }),
            Self::Cancel => json!({ "action": "cancel" }),
        }
    }
}

/// Returns the answer a headless run gives `request`, where no one can answer: permissions are
/// denied, input is cancelled, and elicitations are declined, so the turn goes on without waiting.
pub fn headless_answer(request: &HarnessRequest) -> RequestAnswer {
    match request {
        HarnessRequest::Permission { .. } => RequestAnswer::Deny {
            message: HEADLESS_DENIAL.to_owned(),
        },
        HarnessRequest::Input { .. } => RequestAnswer::Cancel,
        HarnessRequest::Elicitation { .. } => {
            RequestAnswer::Elicitation(ElicitationAnswer::Decline)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_runs_answer_without_waiting() {
        let rows = [
            (
                HarnessRequest::Permission {
                    tool: "Bash".to_owned(),
                    title: "ls".to_owned(),
                    input: None,
                    call: None,
                    session_scope: false,
                },
                RequestAnswer::Deny {
                    message: "no one can answer in a headless run".to_owned(),
                },
            ),
            (
                HarnessRequest::Input {
                    questions: vec![InputQuestion {
                        id: "q".to_owned(),
                        text: "continue?".to_owned(),
                        kind: InputKind::Confirm,
                    }],
                },
                RequestAnswer::Cancel,
            ),
            (
                HarnessRequest::Elicitation {
                    message: "your token".to_owned(),
                    schema: None,
                },
                RequestAnswer::Elicitation(ElicitationAnswer::Decline),
            ),
        ];
        for (request, want) in rows {
            assert_eq!(headless_answer(&request), want, "{request:?}");
        }
    }
}
