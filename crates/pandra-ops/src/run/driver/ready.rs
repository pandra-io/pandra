//! The harness's readiness report: the verdict on its MCP servers, the checks that refuse a
//! harness that is not ready, and the warnings it gives.

use pandra_harness::{
    Adapter, EffortReport, HarnessReport, LiteralPrompts, LoginReport, McpServerStatus, McpStatus,
    ModeReport, leading_command, listed_command,
};
use pandra_package::Untrusted;
use pandra_protocol::{ErrorCode, Issue, IssueCode, McpDestinationKind, Origin, PermissionMode};
use serde_json::json;

use super::{FailureSteps, ModeName, bypass_step};
use crate::OpError;
use crate::run::mcp::PlannedServer;

/// What the statuses of a run's MCP servers mean for it: a warning for each server that is not
/// required and did not connect, and the run's failure when a required one did not.
#[derive(Debug)]
pub(crate) struct ServersVerdict {
    pub(crate) warnings: Vec<Issue>,
    pub(crate) failure: Option<OpError>,
}

/// Decides what `statuses` mean for the servers `expected` of the agent `agent`: a server that
/// did not connect is a warning, or part of the run's failure when it is required, so the prompt
/// is not handed over. A server the harness did not list reads `not reported`. The messages name
/// the harness of `adapter`, and a local server's says it gets only a baseline of environment
/// variables when the harness gives it one.
pub(crate) fn decide_servers(
    expected: &[PlannedServer],
    statuses: &[McpServerStatus],
    agent: &str,
    adapter: &dyn Adapter,
) -> ServersVerdict {
    let harness = adapter.display_name();
    let baseline = !adapter.rules().server_env_whole;
    let mut warnings = Vec::new();
    let mut required = Vec::new();
    for server in expected {
        let status = statuses
            .iter()
            .find(|status| status.name == server.name.as_str())
            .map(|status| &status.status);
        // The harness's own text goes into the details as it is, and into messages escaped.
        let raw = match status {
            Some(McpStatus::Connected) => continue,
            Some(McpStatus::Pending) => "pending",
            Some(McpStatus::Failed) => "failed",
            Some(McpStatus::NeedsAuth) => "needs-auth",
            Some(McpStatus::Other(text)) => text.as_str(),
            None => "not reported",
        };
        let reported = match status {
            None => format!("{harness} did not report it"),
            Some(_) => format!("{harness} reported: {}", Untrusted(raw)),
        };
        let clause =
            if baseline && server.display.destination.place.kind == McpDestinationKind::Local {
                "; a local server gets only a baseline of environment variables, not your shell's"
            } else {
                ""
            };
        let name = Untrusted(server.name.as_str());
        let agent = Untrusted(agent);
        let message = match (server.required, status) {
            (true, Some(McpStatus::NeedsAuth)) => format!(
                "required MCP server \"{name}\" of {agent} did not connect: it asks for a login (OAuth), which Pandra does not support yet; the prompt was not sent, so running again is safe."
            ),
            (true, _) => format!(
                "required MCP server \"{name}\" of {agent} did not connect ({reported}){clause}; the prompt was not sent, so running again is safe."
            ),
            (false, Some(McpStatus::NeedsAuth)) => format!(
                "MCP server \"{name}\" of {agent} did not connect: it asks for a login (OAuth), which Pandra does not support yet; continuing without it."
            ),
            (false, _) => format!(
                "MCP server \"{name}\" of {agent} did not connect ({reported}){clause}; continuing without it."
            ),
        };
        let issue = Issue {
            code: IssueCode::McpServerFailed,
            message,
            details: Some(json!({
                "server": server.name.as_str(),
                "status": raw,
                "identity": server.display.lines(),
                "required": server.required,
            })),
        };
        if server.required {
            required.push(issue);
        } else {
            warnings.push(issue);
        }
    }
    let failure = match required.as_slice() {
        [] => None,
        [one] => Some(one.message.clone()),
        many => Some(format!(
            "{} required MCP servers did not connect",
            many.len()
        )),
    }
    .map(|message| {
        OpError::new(ErrorCode::McpServerFailed, message)
            .with_origin(Origin::Harness)
            .with_issues(required)
    });
    ServersVerdict { warnings, failure }
}

/// Checks what the harness reported when it became ready against what the run needs, before any
/// prompt is handed over: a login and the permission mode `requested`. The steps are made from
/// `steps`: the run's own command, and the ways to give the harness a login. An effort
/// level the model lacks is not a failure: the run goes on at the level the harness applied, and
/// the warning is returned.
///
/// # Errors
///
/// `harness_not_logged_in` when the harness has no credentials, with the steps that sign in or
/// use a target with an API key, and
/// `permission_mode_unavailable` when another permission mode than `requested` is in effect,
/// with the step that skips the harness's permission checks, except for `read-only`, whose
/// error gives no step that would let the agent write.
pub(crate) fn check_ready(
    report: &HarnessReport,
    steps: &FailureSteps<'_>,
) -> Result<Vec<Issue>, OpError> {
    let requested = steps.permission;
    if report.login == LoginReport::Absent {
        return Err(OpError::new(
            ErrorCode::HarnessNotLoggedIn,
            "the harness has no login to use",
        )
        .with_origin(Origin::Harness)
        .with_remediations(steps.sign_in_steps()));
    }
    let warnings = effort_warning(&report.effort).into_iter().collect();
    let wanted = ModeReport::Effective(requested);
    if matches!(report.permission_mode, ModeReport::NotApplicable)
        || report.permission_mode == wanted
    {
        return Ok(warnings);
    }
    let mut message = format!(
        "the harness runs in permission mode {}, not {}",
        ModeName(&report.permission_mode),
        ModeName(&wanted)
    );
    if requested == PermissionMode::Auto {
        message.push_str("; ");
        message.push_str(
            steps
                .auto_needs
                .unwrap_or("a model that supports auto mode also fixes this"),
        );
    }
    let error =
        OpError::new(ErrorCode::PermissionModeUnavailable, message).with_origin(Origin::Harness);
    if requested == PermissionMode::ReadOnly {
        return Err(error);
    }
    Err(error.with_remediation(bypass_step(&steps.pinned.bypass())))
}

/// Refuses `prompt` when the harness would read it as one of the `commands` it reported, or, on
/// a harness that may read any prompt starting with `/` as a command, when it starts with one,
/// which sessions.md requires of a harness that offers no way to send such a prompt as text.
///
/// # Errors
///
/// `prompt_is_command` naming the command; the prompt was not sent.
pub(crate) fn refuse_listed_command(
    commands: &[String],
    literal: LiteralPrompts,
    prompt: &str,
) -> Result<(), OpError> {
    let command = match literal {
        LiteralPrompts::Always => None,
        LiteralPrompts::RefuseLeadingSlash => leading_command(prompt),
        LiteralPrompts::RefuseListedCommands => listed_command(prompt, commands),
    };
    let Some(command) = command else {
        return Ok(());
    };
    Err(OpError::new(
        ErrorCode::PromptIsCommand,
        format!(
            "the harness would run the prompt as its command /{}; reword the prompt",
            Untrusted(command)
        ),
    )
    .with_details(json!({ "command": command })))
}

/// The warning of an effort level the harness did not apply as asked.
pub(crate) fn effort_warning(report: &EffortReport) -> Option<Issue> {
    let (requested, applied, levels) = match report {
        EffortReport::NotRequested | EffortReport::Applied(_) => return None,
        EffortReport::Adjusted {
            requested,
            applied,
            levels,
        } => (*requested, applied.as_deref(), levels.as_slice()),
        EffortReport::Unconfirmed { requested } => (*requested, None, [].as_slice()),
    };
    let mut message = match (report, applied) {
        (EffortReport::Unconfirmed { .. }, _) => {
            format!("the harness did not confirm effort {requested}; the run goes on")
        }
        (_, Some(applied)) => format!(
            "the model has no effort {requested}; it runs at {}",
            Untrusted(applied)
        ),
        (_, None) => format!("the model has no effort {requested}; it runs at its default"),
    };
    if !levels.is_empty() {
        let shown: Vec<String> = levels
            .iter()
            .map(|level| Untrusted(level).to_string())
            .collect();
        message.push_str("; the model has: ");
        message.push_str(&shown.join(", "));
    }
    Some(Issue {
        code: IssueCode::EffortAdjusted,
        message,
        details: Some(json!({ "effort": requested, "applied": applied, "levels": levels })),
    })
}
