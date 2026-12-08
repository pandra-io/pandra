//! Whether an agent's MCP servers may receive their configured values (configuration.md,
//! Allowing servers): a server whose MCP configuration has no record is recorded at its first run,
//! and one whose record no longer matches is asked about on a terminal, with the answer recorded,
//! and fails the run otherwise, before any secret is read. Both records wait in the plan until
//! every question is answered and the run goes on ([`record_allowances`]).

use std::collections::BTreeMap;

use pandra_config::{AllowedInput, AllowedServer, Change, ChangedField, HeaderTemplate};
use pandra_package::{Escaped, ServerName, Untrusted};
use pandra_protocol::{ChangeValue, ErrorCode, Event, Identity, Issue, IssueCode};
use pandra_secrets::ValueSource;
use serde_json::{Map, Value, json};

use super::mcp::{GrantState, InputValueSource, McpPlan, PlannedInput, PlannedServer};
use super::secrets::store_word;
use crate::config::write::with_editor;
use crate::prompt::{Answer, ConfirmDefault, Question};
use crate::remedy::config_command;
use crate::server_block::{Columns, Row, RowLabel, ServerRows, server_lines};
use crate::session::ancestry::is_nested;
use crate::{Context, Interaction, OpError, Remediation};

/// Asks on a terminal about each assigned server that has changed since it was allowed, keeps
/// the records of those allowed for [`record_allowances`], and marks them allowed; without a
/// terminal, adds a problem for each server that needs a record to `plan` instead. A server not
/// allowed yet whose inputs lack a value is left to the questions for those values.
///
/// # Errors
///
/// `interrupted` with the server's issue when the answer is no.
pub(crate) fn check_grants(
    cx: &Context,
    plan: &mut McpPlan,
    agent: &Identity,
) -> Result<(), OpError> {
    if cx.interaction() != Interaction::Terminal {
        grant_problems(cx, plan, agent);
        return Ok(());
    }
    let asked: Vec<usize> = plan
        .servers
        .iter()
        .enumerate()
        .filter(|(_, server)| matches!(server.grant, GrantState::Changed { .. }))
        .map(|(index, _)| index)
        .collect();
    if asked.is_empty() {
        return Ok(());
    }
    for &index in &asked {
        let server = &plan.servers[index];
        let GrantState::Changed { current, changes } = &server.grant else {
            continue;
        };
        let question = Question::Confirm {
            message: format!("{}\nAllow it?", proposal(server, current, changes, agent)),
            default: ConfirmDefault::No,
        };
        if cx.prompter().ask(&question)? != Answer::Yes {
            let (issue, step) = grant_issue(cx, server, agent, &plan.config_reference);
            return Err(OpError::new(
                ErrorCode::Interrupted,
                format!(
                    "MCP server \"{}\" was not allowed; nothing was sent",
                    Untrusted(server.name.as_str())
                ),
            )
            .with_issues([issue])
            .with_remediation(step));
        }
    }
    for index in asked {
        allow(plan, index, None);
    }
    Ok(())
}

/// A record a run writes once it goes on ([`record_allowances`]).
#[derive(Debug, Clone)]
pub(crate) struct Allowance {
    server: ServerName,
    record: AllowedServer,
    /// What the run prints once it is written: only a first use says so.
    notice: Option<Vec<String>>,
}

impl Allowance {
    /// The server the record allows.
    pub(crate) fn server(&self) -> &ServerName {
        &self.server
    }
}

/// Keeps the record that allows the server of `plan` at `index`, with `notice`, and marks it
/// allowed.
fn allow(plan: &mut McpPlan, index: usize, notice: Option<Vec<String>>) {
    let server = &mut plan.servers[index];
    if let Some(record) = current_record(server) {
        plan.allowances.push(Allowance {
            server: server.name.clone(),
            record: record.clone(),
            notice,
        });
    }
    server.grant = GrantState::Allowed;
}

/// Writes the records the run kept for `agent` in one edit and prints the notices of first uses:
/// called once every question is answered and the run goes on, so a no, a cancel, or a problem
/// found before records nothing.
///
/// # Errors
///
/// The errors of writing the configuration.
pub(crate) async fn record_allowances(
    cx: &Context,
    plan: &mut McpPlan,
    agent: &Identity,
) -> Result<(), OpError> {
    let allowances = std::mem::take(&mut plan.allowances);
    if allowances.is_empty() {
        return Ok(());
    }
    let identity = agent.to_string();
    with_editor(cx, &[], |editor| {
        for allowance in &allowances {
            editor.set_allowed_server(&identity, allowance.server.as_str(), &allowance.record)?;
        }
        Ok(())
    })
    .await?;
    for notice in allowances
        .into_iter()
        .filter_map(|allowance| allowance.notice)
    {
        cx.emit(Event::Notice(notice));
    }
    Ok(())
}

/// Allows each assigned server that has no record yet and whose values are all given, as its
/// first run does (configuration.md, Allowing servers): keeps its record and what to print for
/// [`record_allowances`], and notes for a dry run that the run allows it. A nested invocation
/// changes no configuration, so there each stays a problem with the step the user runs.
pub(crate) fn allow_first_use(cx: &Context, plan: &mut McpPlan, agent: &Identity) {
    if is_nested(cx) {
        return;
    }
    let first: Vec<usize> = plan
        .servers
        .iter()
        .enumerate()
        .filter(|(_, server)| {
            matches!(server.grant, GrantState::NotAllowed { .. }) && !has_problem(plan, server)
        })
        .map(|(index, _)| index)
        .collect();
    let identity = Untrusted(agent.to_string().as_str()).to_string();
    for index in first {
        let server = &plan.servers[index];
        let name = Untrusted(server.name.as_str()).to_string();
        // As `config mcp set` prints what it allowed.
        let mut notice = vec![format!(
            "Allowed MCP server \"{name}\" of {identity} to receive its inputs"
        )];
        notice.extend(receive_lines(server));
        plan.allowed_at_start
            .push(format!("records MCP server \"{name}\" as allowed at start"));
        allow(plan, index, Some(notice));
    }
}

/// Whether `server` has a problem of its own in `plan`, which is fixed first: its values cannot be
/// sent as configured. A missing runner is not such a problem, since installing it changes
/// nothing about where the values go, so a caller that cannot answer questions learns of both at
/// once.
fn has_problem(plan: &McpPlan, server: &PlannedServer) -> bool {
    plan.problems.iter().any(|(issue, _)| {
        issue.code != IssueCode::RunnerMissing
            && issue
                .details
                .as_ref()
                .is_some_and(|details| details["server"] == server.name.as_str())
    })
}

/// Adds a problem to `plan` for each assigned server that [`needs_grant`], as a run without a
/// terminal, a dry run, and the readiness checks report them.
pub(crate) fn grant_problems(cx: &Context, plan: &mut McpPlan, agent: &Identity) {
    let problems: Vec<(Issue, Vec<Remediation>)> = plan
        .servers
        .iter()
        .filter(|server| needs_grant(cx, server) && !has_problem(plan, server))
        .map(|server| {
            let (issue, step) = grant_issue(cx, server, agent, &plan.config_reference);
            (issue, vec![step])
        })
        .collect();
    plan.problems.extend(problems);
}

/// Whether `server` is not allowed as its run would find it: changed since it was allowed, or,
/// in a nested invocation, which records nothing, not allowed yet. Elsewhere its first run
/// records it ([`allow_first_use`]), so `agent list` and `config show --agent` count no gap.
fn needs_grant(cx: &Context, server: &PlannedServer) -> bool {
    match server.grant {
        GrantState::Changed { .. } => true,
        GrantState::NotAllowed { .. } => is_nested(cx),
        GrantState::NotAssigned | GrantState::Allowed => false,
    }
}

/// The record that allows `server` as the run would use it.
fn current_record(server: &PlannedServer) -> Option<&AllowedServer> {
    match &server.grant {
        GrantState::NotAllowed { current } | GrantState::Changed { current, .. } => Some(current),
        GrantState::NotAssigned | GrantState::Allowed => None,
    }
}

/// The issue of a server that is not allowed or has changed, and the command that allows it.
fn grant_issue(
    cx: &Context,
    server: &PlannedServer,
    agent: &Identity,
    config_reference: &str,
) -> (Issue, Remediation) {
    let name = Untrusted(server.name.as_str());
    let identity = agent.to_string();
    let command = config_command(
        cx,
        [
            "mcp".to_owned(),
            "use".to_owned(),
            server.configuration.clone().unwrap_or_default(),
            "--agent".to_owned(),
            config_reference.to_owned(),
            "--server".to_owned(),
            server.name.as_str().to_owned(),
        ],
    );
    let (issue, description) = if let GrantState::Changed { current, changes } = &server.grant {
        let mut lines = change_lines(changes);
        lines.push(format!(
            "{}    {}",
            RowLabel::Withheld.text(),
            withheld(current)
        ));
        let field_names: Vec<String> = changes.iter().map(field_name).collect();
        let texts = |side: fn(&Change) -> &Option<ChangeValue>| -> Map<String, Value> {
            changes
                .iter()
                .map(|change| (field_name(change), json!(side(change))))
                .collect()
        };
        let issue = Issue {
            code: IssueCode::McpServerChanged,
            message: changed_line(server, &Untrusted(&identity).to_string()),
            details: Some(json!({
                "server": server.name.as_str(),
                "changed": field_names,
                "allowed": texts(|change| &change.allowed),
                "current": texts(|change| &change.current),
                "identity": lines,
            })),
        };
        // When only the user's own values changed, the server is the same one.
        let description = if inputs_only(changes) {
            "allow it to receive them"
        } else {
            "allow the new server"
        };
        (issue, description)
    } else {
        let withheld = current_record(server)
            .map(|record| Row::one(RowLabel::Withheld, withheld(record)))
            .into_iter()
            .collect();
        let lines = server_lines(&server.display.rows(withheld, Vec::new()), 0);
        let issue = Issue {
            code: IssueCode::McpServerNotAllowed,
            message: format!(
                "MCP server \"{name}\" of {} is not allowed to receive its inputs yet",
                Untrusted(&identity)
            ),
            details: Some(json!({
                "server": server.name.as_str(),
                "identity": lines,
            })),
        };
        (issue, "allow it")
    };
    let step = Remediation {
        command,
        needs_user: true,
        description: description.to_owned(),
    };
    (issue, step)
}

/// What the run's question shows before `Allow it?`: the `changes` since `server` was allowed
/// as `current`.
fn proposal(
    server: &PlannedServer,
    current: &AllowedServer,
    changes: &[Change],
    agent: &Identity,
) -> String {
    let mut lines = vec![changed_line(
        server,
        &Untrusted(agent.to_string()).to_string(),
    )];
    // Under the question's first line, as an error's lines sit under its message.
    lines.extend(
        change_lines(changes)
            .into_iter()
            .chain([format!(
                "{}    {}",
                RowLabel::Withheld.text(),
                withheld(current)
            )])
            .map(|line| format!("  {line}")),
    );
    lines.join("\n")
}

/// Whether every change is of an input's source or value, which the user's configuration chose.
fn inputs_only(changes: &[Change]) -> bool {
    changes
        .iter()
        .all(|change| matches!(change.field, ChangedField::Input(_)))
}

/// The first line about a server that changed since it was allowed: that the values it receives
/// changed, when only they did.
fn changed_line(server: &PlannedServer, identity: &str) -> String {
    let name = Untrusted(server.name.as_str());
    match &server.grant {
        GrantState::Changed { changes, .. } if inputs_only(changes) => format!(
            "The values MCP server \"{name}\" of {identity} receives have changed since it was allowed."
        ),
        _ => format!("MCP server \"{name}\" of {identity} has changed since it was allowed."),
    }
}

/// Whether an assigned server is left changed only in its inputs' sources or values: rerunning
/// the checked package meets the same change, since the package is not what changed.
pub(crate) fn inputs_changed(plan: &McpPlan) -> bool {
    plan.servers.iter().any(|server| {
        matches!(&server.grant, GrantState::Changed { changes, .. } if inputs_only(changes))
    })
}

/// What a server is and what it receives, as the lines under a message's first line: the lines
/// of [`receive_rows`].
pub(crate) fn receive_lines(server: &PlannedServer) -> Vec<String> {
    server_lines(&receive_rows(server), 2)
}

/// What a server is and what it receives: its `Server:` and destination rows, then `Inputs:` with
/// each input that has a value.
pub(crate) fn receive_rows(server: &PlannedServer) -> ServerRows {
    let inputs = Row {
        label: RowLabel::Inputs,
        items: input_lines(&server.inputs),
    };
    server.display.rows(Vec::new(), vec![inputs])
}

/// `destination`, `arguments`, or `inputs.<name>`, as documents name a change.
pub(crate) fn field_name(change: &Change) -> String {
    match &change.field {
        ChangedField::Destination => "destination".to_owned(),
        ChangedField::Arguments => "arguments".to_owned(),
        ChangedField::Input(name) => format!("inputs.{name}"),
    }
}

/// `Allowed <field>:` and `Current <field>:` for each change, indented; the field is `URL` when
/// both sides are remote, `server` for another change of where the values go, `arguments`, and
/// `input <name>`. Each argument is escaped and quoted on its own, so a long one cannot hide the
/// next.
fn change_lines(changes: &[Change]) -> Vec<String> {
    let mut lines = Vec::new();
    for change in changes {
        let label = match &change.field {
            ChangedField::Destination
                if [&change.allowed, &change.current]
                    .iter()
                    .all(|side| matches!(side, Some(ChangeValue::Text(text)) if is_url(text))) =>
            {
                "URL".to_owned()
            }
            ChangedField::Destination => "server".to_owned(),
            ChangedField::Arguments => "arguments".to_owned(),
            ChangedField::Input(name) => format!("input {}", Untrusted(name)),
        };
        // A destination and its arguments are never cut.
        let text = |side: &Option<ChangeValue>| match side {
            Some(ChangeValue::Text(text)) => Escaped(text).to_string(),
            Some(ChangeValue::Arguments(arguments)) => quoted_arguments(arguments),
            None => "none".to_owned(),
        };
        lines.push(format!("Allowed {label}: {}", text(&change.allowed)));
        lines.push(format!("Current {label}: {}", text(&change.current)));
    }
    lines
}

/// `arguments` each quoted and escaped on its own and never cut, so a long argument cannot hide
/// the next, joined by spaces; `none` for no arguments.
pub(crate) fn quoted_arguments(arguments: &[String]) -> String {
    if arguments.is_empty() {
        return "none".to_owned();
    }
    arguments
        .iter()
        .map(|argument| format!("\"{}\"", Escaped(argument)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a destination's text is a URL rather than a method id.
fn is_url(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("http://")
}

/// `token <- secret slack-token; tenant-id <- "T0123"`, the text of the `Withheld:` line: the
/// values a run would send, by input, never a secret value.
fn withheld(record: &AllowedServer) -> String {
    let inputs: Vec<String> = record
        .inputs
        .iter()
        .map(|(name, input)| {
            let source = match input {
                AllowedInput::Secret { name, .. } => format!("secret {}", name.as_str()),
                AllowedInput::Value(value) => format!("\"{}\"", Untrusted(value)),
            };
            format!("{} <- {source}", Untrusted(name))
        })
        .collect();
    if inputs.is_empty() {
        "nothing".to_owned()
    } else {
        inputs.join("; ")
    }
}

/// The items of an `Inputs:` row, one per input with a value, as `config mcp set` and the run's
/// question show them: the name in a column, then `<- secret <name> (<store> <reference>)`,
/// `<- "<value>"`, or `<- default "<value>"`; a secret's value is never shown.
pub(crate) fn input_lines(inputs: &BTreeMap<String, PlannedInput>) -> Vec<String> {
    let shown: Vec<Vec<String>> = inputs
        .iter()
        .filter_map(|(name, input)| {
            let source = match &input.source {
                InputValueSource::Secret {
                    name,
                    source,
                    format,
                    ..
                } => format!(
                    "secret {} ({}){}",
                    name.as_str(),
                    source_text(source),
                    template_text(format.as_ref())
                ),
                InputValueSource::Provided { name, format } => {
                    format!("secret {}{}", name.as_str(), template_text(format.as_ref()))
                }
                InputValueSource::Literal { value, .. } => format!("\"{}\"", Untrusted(value)),
                InputValueSource::Default if !input.decl.is_secret => format!(
                    "default \"{}\"",
                    Untrusted(input.decl.default.as_deref().unwrap_or_default())
                ),
                InputValueSource::Default | InputValueSource::Fixed | InputValueSource::Missing => {
                    return None;
                }
            };
            Some(vec![Untrusted(name).to_string(), format!("<- {source}")])
        })
        .collect();
    let columns = Columns::over(shown.iter().map(Vec::as_slice));
    shown.iter().map(|cells| columns.line(cells)).collect()
}

/// The template a whole header value is sent with, as ` as "<template>"`, since it is part of
/// what the user allows; nothing for a value sent as it is.
fn template_text(format: Option<&HeaderTemplate>) -> String {
    format.map_or_else(String::new, |template| {
        format!(" as \"{}\"", Untrusted(template.as_str()))
    })
}

/// A secret's source as messages show it, `<store> <reference>`, such as
/// `1Password op://Work/Slack/token` or `command gh auth token`.
pub(crate) fn source_text(source: &ValueSource) -> String {
    format!(
        "{} {}",
        store_word(source.kind()),
        Untrusted(source.reference())
    )
}
