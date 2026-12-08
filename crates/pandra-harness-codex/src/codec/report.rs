//! The app server's answers and errors read into Pandra's reports: the login, the permission
//! mode, the effort level that applies, a turn's usage, and why a thread did not open.

use pandra_harness::{ConversationStart, FailureKind, HarnessFailure, LoginReport, ModeReport};
use pandra_protocol::{PermissionMode, Usage};
use serde_json::Value;

use crate::protocol::{AccountRead, RpcError, ThreadOpened, Tokens};

/// The login `account/read` reports: an account is a login, and no account is a missing one only
/// when the provider needs an OpenAI login; a provider of the user's own says nothing.
pub(super) fn login_report(account: &AccountRead) -> LoginReport {
    match (&account.account, account.requires_openai_auth) {
        (Some(_), _) => LoginReport::Present,
        (None, true) => LoginReport::Absent,
        (None, false) => LoginReport::Unknown,
    }
}

/// The permission mode a thread's answer reports: `auto` is approvals on request reviewed
/// automatically in a workspace-write sandbox, with network (a guest's) or without (the host's),
/// `bypass` no approvals and no sandbox, and `read-only` no approvals in a read-only sandbox
/// without network. Anything else is another mode, a read-only sandbox whose network is on or
/// unstated included, whose text says what differs.
pub(super) fn mode_report(opened: &ThreadOpened) -> ModeReport {
    let policy = opened.approval_policy.as_str();
    let reviewer = opened.approvals_reviewer.as_str();
    let sandbox = opened.sandbox.get("type").and_then(Value::as_str);
    let network = if sandbox == Some("readOnly") {
        match opened.sandbox.get("networkAccess") {
            Some(Value::Bool(false)) => "",
            Some(_) => " with network",
            None => " without a network setting",
        }
    } else {
        ""
    };
    match (policy, reviewer, sandbox) {
        (Some("on-request"), Some("auto_review"), Some("workspaceWrite")) => {
            ModeReport::Effective(PermissionMode::Auto)
        }
        (Some("never"), _, Some("dangerFullAccess")) => {
            ModeReport::Effective(PermissionMode::Bypass)
        }
        (Some("never"), _, Some("readOnly")) if network.is_empty() => {
            ModeReport::Effective(PermissionMode::ReadOnly)
        }
        _ => ModeReport::Other(format!(
            "approval policy {}, reviewer {}, sandbox {}{network}",
            opened.approval_policy,
            opened.approvals_reviewer,
            sandbox.unwrap_or("unknown")
        )),
    }
}

/// Whether Codex's error information says the credentials were refused: `unauthorized`, or an
/// HTTP status of 401 in any of its forms.
pub(super) fn is_unauthorized(info: &Value) -> bool {
    match info {
        Value::String(kind) => kind == "unauthorized",
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            (key == "httpStatusCode" && value.as_u64() == Some(UNAUTHORIZED))
                || is_unauthorized(value)
        }),
        _ => false,
    }
}

/// The HTTP status of refused credentials.
const UNAUTHORIZED: u64 = 401;

/// What a failed turn's error information says went wrong: refused credentials, a model Codex
/// does not have (`modelNotFound`), or any other failure of the model's API.
pub(super) fn turn_failure_kind(info: Option<&Value>) -> FailureKind {
    match info {
        Some(info) if is_unauthorized(info) => FailureKind::AuthenticationFailed,
        Some(Value::String(kind)) if kind == "modelNotFound" => FailureKind::ModelNotFound,
        _ => FailureKind::Api,
    }
}

/// What a turn used: the thread's totals after it minus those before it, or, when the totals
/// shrank (Codex compacted the thread), the turn's last model request; nothing when Codex
/// reported no tokens.
pub(super) fn turn_usage(
    before: Option<Tokens>,
    after: Option<Tokens>,
    last: Option<Tokens>,
) -> Usage {
    let before = before.unwrap_or_default();
    let tokens = after.and_then(|after| after.since(&before).or(last));
    Usage {
        input_tokens: tokens.map(|tokens| tokens.input),
        output_tokens: tokens.map(|tokens| tokens.output),
        cached_input_tokens: tokens.map(|tokens| tokens.cached_input),
        cost_usd: None,
    }
}

/// The failure of a request that opens the run's thread, or of `initialize`: a resumed thread
/// started with another model provider, a resumed thread Codex has no rollout of, or anything
/// else.
pub(super) fn thread_failure(error: &RpcError, conversation: &ConversationStart) -> HarnessFailure {
    let resuming = matches!(conversation, ConversationStart::Resume { .. });
    // A new thread's provider is the run's own, so a mismatch there is no older session's.
    let kind = if resuming && is_provider_mismatch(error) {
        FailureKind::ProviderMismatch
    } else if resuming && error.code == INVALID_REQUEST && error.message.starts_with(NO_ROLLOUT) {
        FailureKind::ConversationNotFound
    } else {
        FailureKind::Other
    };
    HarnessFailure {
        kind,
        message: error.message.clone(),
    }
}

/// The JSON-RPC code of a request Codex refuses, such as a resume of a thread it does not have.
const INVALID_REQUEST: i64 = -32600;

/// How Codex's refusal of a resume begins when it has no rollout of the thread.
const NO_ROLLOUT: &str = "no rollout found";

/// Codex's error types for a thread whose model provider is not the run's.
const PROVIDER_MISMATCHES: [&str; 3] = [
    "modelProviderMismatch",
    "modelProviderNotConfigured",
    "modelProviderPolicyConflict",
];

/// Whether Codex refused a request because the thread's model provider is not the run's.
pub(super) fn is_provider_mismatch(error: &RpcError) -> bool {
    let kind = error
        .data
        .as_ref()
        .and_then(|data| data.get("type"))
        .and_then(Value::as_str);
    kind.is_some_and(|kind| PROVIDER_MISMATCHES.contains(&kind))
}
