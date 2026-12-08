//! Claude Code's replies and results read into Pandra's reports: MCP server status, the effort
//! and permission mode applied, the login, the kind of a tool, and a turn's outcome, failure, and
//! usage.

use pandra_harness::{
    CodecEvent, CodecIo, EffortReport, FailureKind, HarnessFailure, LoginReport, McpServerStatus,
    McpStatus, ModeReport, ProtocolError, cut,
};
use pandra_protocol::{Effort, Outcome, PermissionMode, Usage};

use crate::messages::{Account, ControlResponse, McpStatusResponse, SettingsResponse, TurnResult};

/// The most bytes of a server's error text that are kept; Claude Code's are one short sentence.
const MAX_SERVER_ERROR: usize = 200;

/// How Claude Code begins the error of a resume whose conversation does not exist.
const NO_CONVERSATION: &str = "No conversation found";

/// The answer to an `mcp_status` request: each server's name, status, and error, and nothing
/// else of the answer, which repeats the servers' configuration with its headers expanded.
pub(super) fn on_mcp_status(
    response: ControlResponse,
    io: &mut CodecIo,
) -> Result<(), ProtocolError> {
    if response.subtype != "success" {
        let error = response.error.unwrap_or_default();
        return Err(ProtocolError::bounded(&format!(
            "mcp_status failed: {error}"
        )));
    }
    let answer: McpStatusResponse = serde_json::from_value(response.response.unwrap_or_default())
        .map_err(|error| {
        ProtocolError::bounded(&format!("the mcp_status response does not read: {error}"))
    })?;
    let statuses = answer
        .mcp_servers
        .into_iter()
        .map(|server| McpServerStatus {
            status: match server.status.as_str() {
                "connected" => McpStatus::Connected,
                "pending" => McpStatus::Pending,
                "failed" => McpStatus::Failed,
                "needs-auth" => McpStatus::NeedsAuth,
                _ => McpStatus::Other(cut(&server.status, MAX_SERVER_ERROR)),
            },
            name: server.name,
            error: server.error.map(|error| cut(&error, MAX_SERVER_ERROR)),
        })
        .collect();
    io.emit(CodecEvent::McpServers(statuses));
    Ok(())
}

/// What a successful `get_settings` reply says about the effort `requested`: `applied.effort`
/// equal to it confirms the level; `null` (a model without effort levels) or another level is
/// the level applied instead. Claude Code lists no levels for a model, so none are reported.
pub(super) fn effort_report(
    response: ControlResponse,
    requested: Effort,
) -> Result<EffortReport, ProtocolError> {
    let settings: SettingsResponse = serde_json::from_value(response.response.unwrap_or_default())
        .map_err(|error| {
            ProtocolError::bounded(&format!("the settings response does not read: {error}"))
        })?;
    let applied = settings.applied.and_then(|applied| applied.effort);
    Ok(if applied.as_deref() == Some(requested.as_str()) {
        EffortReport::Applied(requested)
    } else {
        EffortReport::Adjusted {
            requested,
            applied,
            levels: Vec::new(),
        }
    })
}

/// Claude Code's names of the permission modes Pandra asks for.
pub(super) fn mode_report(name: &str) -> ModeReport {
    match name {
        "auto" => ModeReport::Effective(PermissionMode::Auto),
        "bypassPermissions" => ModeReport::Effective(PermissionMode::Bypass),
        "dontAsk" => ModeReport::Effective(PermissionMode::ReadOnly),
        other => ModeReport::Other(other.to_owned()),
    }
}

/// Reads whether credentials are configured. Claude Code has none when the account has no email
/// and no subscription (no Claude login), its provider is Anthropic's API (cloud providers sign
/// in their own way), no API key has a source, and the OAuth token's source is `none`. A
/// claude.ai login whose account Claude Code has not cached, as in a Claude Code cloud session,
/// shows only its subscription; a login from an Anthropic profile names no token source at all.
pub(super) fn login_report(account: Option<&Account>) -> LoginReport {
    let Some(account) = account else {
        return LoginReport::Unknown;
    };
    if account.email.as_deref().is_none_or(str::is_empty)
        && account
            .subscription_type
            .as_deref()
            .is_none_or(str::is_empty)
        && account.api_provider.as_deref() == Some("firstParty")
        && account
            .api_key_source
            .as_deref()
            .is_none_or(|source| source == "none")
        && account.token_source.as_deref() == Some("none")
    {
        LoginReport::Absent
    } else {
        LoginReport::Present
    }
}

pub(super) fn outcome(result: &TurnResult) -> Outcome {
    if !result.is_error {
        Outcome::Completed
    } else if matches!(
        result.terminal_reason.as_deref(),
        Some("aborted_streaming" | "aborted_tools")
    ) {
        Outcome::Interrupted
    } else {
        Outcome::Failed
    }
}

/// The failure a `result` reports. `made_error` is the error of the message Claude Code made
/// itself during the turn: a missing login and a rejected credential both carry
/// `authentication_failed`, and only the rejected credential comes from a model request, which
/// leaves an HTTP status.
pub(super) fn failure(result: &TurnResult, made_error: Option<&str>) -> HarnessFailure {
    let message = match &result.result {
        Some(text) if !text.is_empty() => text.clone(),
        _ => result.errors.as_deref().unwrap_or_default().join("\n"),
    };
    let kind = if result.subtype == "error_max_structured_output_retries" {
        FailureKind::StructuredOutput
    } else {
        match made_error {
            Some("authentication_failed") if result.api_error_status.is_some() => {
                FailureKind::AuthenticationFailed
            }
            Some("authentication_failed") => FailureKind::NotLoggedIn,
            Some("model_not_found") => FailureKind::ModelNotFound,
            Some(_) => FailureKind::Api,
            None if result.api_error_status.is_some() => FailureKind::Api,
            None if message.starts_with(NO_CONVERSATION) => FailureKind::ConversationNotFound,
            None => FailureKind::Other,
        }
    };
    HarnessFailure { kind, message }
}

/// The usage of a `result`: Pandra's input tokens include the tokens written to and read from
/// the cache, which Claude Code counts apart.
pub(super) fn usage(result: &TurnResult) -> Usage {
    let Some(tokens) = &result.usage else {
        return Usage {
            input_tokens: None,
            output_tokens: None,
            cached_input_tokens: None,
            cost_usd: result.total_cost_usd,
        };
    };
    let written = tokens.cache_written.unwrap_or(0);
    let read = tokens.cache_read.unwrap_or(0);
    Usage {
        input_tokens: tokens
            .input
            .map(|input| input.saturating_add(written).saturating_add(read)),
        output_tokens: tokens.output,
        cached_input_tokens: tokens.cache_read,
        cost_usd: result.total_cost_usd,
    }
}
