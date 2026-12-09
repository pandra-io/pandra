//! `pandra add --mcp` with a value that is not a full MCP Registry name: the value is searched,
//! and the server is chosen from the matches on a terminal, or the matches are listed in an error
//! off one.

use pandra_package::Untrusted;
use pandra_protocol::{ErrorCode, Issue, IssueCode, McpSearchDocument};
use serde_json::json;

use crate::mcp_search::{MIN_TERM_CHARS, search, search_cells, search_step, short_methods};
use crate::net::Net;
use crate::remedy::pandra_command;
use crate::{Answer, Choice, Context, Interaction, OpError, Question, Remediation, Selection};

use super::mcp_add::{McpAdd, McpInput};

/// The most matches the error off a terminal lists, as `pandra search --mcp` does by default.
const LISTED: usize = 10;

/// The search term of a value without `/`. `None` for a registry name, which never searches,
/// and for the other forms.
///
/// # Errors
///
/// `usage_error` for a term with a version, because a version belongs to one server.
pub(super) fn term_of(input: &McpInput) -> Result<Option<&str>, OpError> {
    let McpInput::Registry { name, version } = input else {
        return Ok(None);
    };
    if name.contains('/') {
        return Ok(None);
    }
    if let Some(version) = version {
        return Err(OpError::new(
            ErrorCode::UsageError,
            format!(
                "\"{}@{}\" names a version; a version needs the full name, as in \
                 namespace/name@{}",
                Untrusted(name),
                Untrusted(version),
                Untrusted(version)
            ),
        ));
    }
    Ok(Some(name))
}

/// `error` of adding the registry name `request` gives, with the search for its part after the
/// last `/` as its step when the registry has no version of that name and the value gives none.
pub(super) fn with_search_step(request: &McpAdd, error: OpError) -> OpError {
    let McpInput::Registry {
        name,
        version: None,
    } = &request.input
    else {
        return error;
    };
    let missing = error.code() == ErrorCode::McpRegistryEntryNotFound
        && error
            .details()
            .and_then(|details| details.get("name"))
            .is_some_and(|missing| missing == name.as_str());
    let term = name.rsplit('/').next().unwrap_or(name);
    if missing && term.chars().count() >= MIN_TERM_CHARS {
        error.with_remediation(search_step(term, "search for a server by a similar name"))
    } else {
        error
    }
}

/// The server `request` means, chosen from the matches of `term`: on a terminal from a picker,
/// otherwise never, as an error that lists the matches. The search's warnings go to `warnings`.
///
/// # Errors
///
/// `mcp_registry_entry_not_found` when nothing matches; `mcp_server_not_named` off a terminal;
/// `interrupted` when the picker is cancelled; the search's errors.
pub(super) async fn choose(
    cx: &Context,
    net: &Net<'_>,
    term: &str,
    request: &McpAdd,
    warnings: &mut Vec<Issue>,
) -> Result<McpAdd, OpError> {
    let mut found = search(cx, net, term, usize::MAX).await?;
    warnings.extend(found.warnings.iter().cloned());
    if found.servers.is_empty() {
        return Err(OpError::new(
            ErrorCode::McpRegistryEntryNotFound,
            format!(
                "No MCP Registry server name contains \"{}\".",
                Untrusted(&found.term)
            ),
        )
        .with_details(json!({"term": found.term})));
    }
    if cx.interaction() != Interaction::Terminal {
        found.truncated |= found.servers.len() > LISTED;
        found.servers.truncate(LISTED);
        return Err(not_named(cx, &found, request));
    }
    let choices: Vec<Choice> = found
        .servers
        .iter()
        .map(|server| Choice {
            // The prompter escapes the cells.
            cells: search_cells(server).to_vec(),
        })
        .collect();
    let mut message = "Which MCP server do you want to add?".to_owned();
    if found.truncated {
        message
            .push_str("\nMore servers match than the registry listed; a longer term finds them.");
    }
    let answer = cx.prompter().ask(&Question::Select {
        message,
        header: ["NAME", "VERSION", "METHODS", "DESCRIPTION"]
            .map(str::to_owned)
            .to_vec(),
        choices,
        selection: Selection::Narrowed,
        // The name is never cut: its namespace is what shows who owns the server.
        cuttable: vec![3],
        checked: Vec::new(),
        kept: 0,
    })?;
    let index = match answer {
        Answer::Selected(indices) => indices.first().copied(),
        _ => None,
    };
    match index.and_then(|index| found.servers.get(index)) {
        Some(server) => Ok(McpAdd {
            input: McpInput::Registry {
                name: server.name.clone(),
                version: None,
            },
            method: request.method.clone(),
            name: request.name.clone(),
        }),
        None => Err(OpError::new(ErrorCode::Interrupted, "no server was chosen")),
    }
}

/// The error off a terminal: the matches, as the picker would show them, and the step that adds
/// the one match or searches for more.
fn not_named(cx: &Context, found: &McpSearchDocument, request: &McpAdd) -> OpError {
    let count = found.servers.len();
    let matches = match (found.truncated, count) {
        (true, _) => format!("more than {count} match"),
        (false, 1) => "1 server matches".to_owned(),
        (false, _) => format!("{count} servers match"),
    };
    let value = match &request.input {
        McpInput::Registry { name, .. } => name.as_str(),
        _ => found.term.as_str(),
    };
    let methods: Vec<String> = found.servers.iter().map(short_methods).collect();
    let width = |cells: Vec<&str>| cells.iter().map(|cell| cell.chars().count()).max();
    let name_width =
        width(found.servers.iter().map(|s| s.name.as_str()).collect()).unwrap_or_default();
    let methods_width = width(methods.iter().map(String::as_str).collect()).unwrap_or_default();
    let issues = found.servers.iter().zip(&methods).map(|(server, methods)| {
        let line = format!(
            "{:name_width$}  {methods:methods_width$}  {}",
            Untrusted(&server.name).to_string(),
            Untrusted(server.description.as_deref().unwrap_or_default())
        );
        Issue {
            code: IssueCode::McpRegistryMatch,
            message: line.trim_end().to_owned(),
            details: Some(json!({
                "name": server.name,
                "version": server.version,
                "methods": methods,
            })),
        }
    });
    let step = match found.servers.as_slice() {
        [server] if !found.truncated => {
            let mut args = vec!["add".to_owned(), "--mcp".to_owned(), server.name.clone()];
            if let Some(method) = &request.method {
                args.extend(["--method".to_owned(), method.clone()]);
            }
            if let Some(name) = &request.name {
                args.extend(["--name".to_owned(), name.to_string()]);
            }
            Remediation {
                command: pandra_command(cx, args),
                needs_user: false,
                description: "add it".to_owned(),
            }
        }
        _ => search_step(&found.term, "see every match"),
    };
    OpError::new(
        ErrorCode::McpServerNotNamed,
        format!(
            "\"{}\" is not a full MCP Registry name; {matches}",
            Untrusted(value)
        ),
    )
    .with_issues(issues)
    .with_details(json!({"term": found.term, "truncated": found.truncated}))
    .with_remediation(step)
}
