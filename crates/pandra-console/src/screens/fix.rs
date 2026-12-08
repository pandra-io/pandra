//! Enter on the agent pane's summary row: the fix, which asks only about what stops the agent from
//! running. Its steps are the approval pop-up, the setup
//! walk limited to the gaps with its save pop-up, then the blockers pop-up, each titled
//! `Fix AGENT`, the first two only when the agent has a blocker they fix and with the fix's
//! checklist on top.

use std::collections::{BTreeMap, BTreeSet};

use pandra_ops::{SetupScope, is_configuration_gap, setup_scope};
use pandra_protocol::{Issue, IssueCode};

use crate::screen::Screen;
use crate::screens::agent::{detail, is_approval};
use crate::screens::agents::approval;
use crate::screens::approval::ApprovalScreen;
use crate::screens::blockers::{BlockersScreen, Check};
use crate::screens::setup::SetupScreen;
use crate::text::{Naming, cell};
use crate::widgets::question::zones::{Checklist, ChecklistRow, Follow, Mark};

/// The fix of the agent `reference` names, titled by `title`, already escaped, from its
/// `blockers`: the first of its steps, each of which goes on to the next.
pub(crate) fn fix(reference: String, title: String, blockers: &[Issue]) -> Box<dyn Screen> {
    let named = Naming::new("Fix ", &title, "");
    let mut next: Box<dyn Screen> = Box::new(
        BlockersScreen::listing(Check::Run {
            reference: reference.clone(),
        })
        .titled(named),
    );
    let scope = setup_scope(blockers);
    if let SetupScope::Gaps { servers, variables } = &scope
        && !(servers.is_empty() && variables.is_empty())
    {
        next = Box::new(SetupScreen::fixing(
            reference.clone(),
            title.clone(),
            scope,
            checklist(blockers, Mark::Done),
            next,
        ));
    }
    if blockers.iter().any(|issue| is_approval(issue.code)) {
        next = Box::new(
            ApprovalScreen::new(reference)
                .fixing(title, checklist(blockers, Mark::Current))
                .then(next),
        );
    }
    next
}

/// A row's place among the checklist's rows: a server's, or a row of its own.
enum Place {
    Server(String),
    Row(ChecklistRow),
}

/// What a server's row says blocks it.
#[derive(Default)]
struct ServerRow {
    /// Its inputs without a value, escaped, in the order of their first blocker.
    missing: Vec<String>,
    /// The same inputs, so a repeated one is found without a scan.
    seen: BTreeSet<String>,
    /// `not allowed` or `changed`, when its allowance blocks it.
    allowance: Option<&'static str>,
}

/// The fix's checklist: a row for each blocker the summary row counts, in its words and order,
/// the approval's row marked `approval_mark` and every other row waiting.
fn checklist(blockers: &[Issue], approval_mark: Mark) -> Checklist {
    let mut rows = Vec::new();
    if blockers.iter().any(|issue| is_approval(issue.code)) {
        rows.push(ChecklistRow {
            label: "Approval".to_owned(),
            why: approval(blockers).to_owned(),
            mark: approval_mark,
            follow: Follow::Nothing,
        });
    }
    // The variables the walk asks, as the walk's own scope reads them from the blockers.
    let asked = match setup_scope(blockers) {
        SetupScope::Gaps { variables, .. } => variables,
        SetupScope::All => BTreeSet::new(),
    };
    // The servers in the order of their first blocker, each on one row.
    let mut of_server: BTreeMap<String, ServerRow> = BTreeMap::new();
    let mut places: Vec<Place> = Vec::new();
    let gaps = blockers
        .iter()
        .filter(|issue| is_configuration_gap(issue.code));
    let others = blockers
        .iter()
        .filter(|issue| !is_approval(issue.code) && !is_configuration_gap(issue.code));
    for issue in gaps.chain(others) {
        let server = detail(issue, "server");
        let allowance = match issue.code {
            IssueCode::McpServerNotAllowed => Some("not allowed"),
            IssueCode::McpServerChanged => Some("changed"),
            _ => None,
        };
        // An input's blocker that names no input, such as a value that fails to expand in the
        // server's URL, keeps its message on a row of its own.
        let about_input = matches!(
            issue.code,
            IssueCode::InputMissing | IssueCode::InputInvalid | IssueCode::InputNotSecret
        );
        let input = about_input && detail(issue, "input").is_some();
        match (server, input || allowance.is_some()) {
            (Some(server), true) => {
                if !of_server.contains_key(server) {
                    places.push(Place::Server(server.to_owned()));
                }
                let row = of_server.entry(server.to_owned()).or_default();
                if let Some(input) = detail(issue, "input").filter(|_| input) {
                    let input = cell(input);
                    if row.seen.insert(input.clone()) {
                        row.missing.push(input);
                    }
                }
                row.allowance = row.allowance.or(allowance);
            }
            _ => match detail(issue, "name")
                .filter(|name| issue.code == IssueCode::EnvMissing && asked.contains(*name))
            {
                Some(name) => places.push(Place::Row(ChecklistRow {
                    label: format!("Variable {}", cell(name)),
                    why: "not set".to_owned(),
                    mark: Mark::Waiting,
                    follow: Follow::Variable(name.to_owned()),
                })),
                // The operation escaped each message. An input's row follows its server's
                // questions, which fix it; another, such as a missing runner, follows none, so the
                // mark stays on the row the walk fixes.
                None => places.push(Place::Row(ChecklistRow {
                    label: issue.message.clone(),
                    why: String::new(),
                    mark: Mark::Waiting,
                    follow: match server {
                        Some(server) if about_input => Follow::Server(server.to_owned()),
                        _ => Follow::Nothing,
                    },
                })),
            },
        }
    }
    for place in places {
        rows.push(match place {
            Place::Server(name) => {
                let row = of_server.remove(&name).unwrap_or_default();
                let why = if row.missing.is_empty() {
                    row.allowance.unwrap_or_default().to_owned()
                } else {
                    format!("missing: {}", row.missing.join(", "))
                };
                ChecklistRow {
                    label: format!("MCP server {}", cell(&name)),
                    why,
                    mark: Mark::Waiting,
                    follow: Follow::Server(name),
                }
            }
            Place::Row(row) => row,
        });
    }
    Checklist::new(rows)
}
