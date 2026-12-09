//! An agent's pane: the parts it uses as a tree, from what `agent list` and `config show
//! --agent` report, each row opening its part in its own panel or, for a part that is missing,
//! the picker or form that creates one, and `U` taking back the key a row's value comes from,
//! then under a rule its package, as one list.

pub(crate) mod lines;
#[cfg(test)]
mod tests;

use pandra_ops::{
    BuiltProject, ConfigChange, Context, McpUseRequest, OpError, Scope, agent_ls, built_readiness,
    config_show_agent, config_show_built, is_configuration_gap, proposed_mcp_names, source_name,
};
use pandra_protocol::{
    AgentServerStatus, Backend, ConfigShowAgentDocument, GrantStateDocument, HarnessKind,
    InputSourceKind, Issue, IssueCode, PlannedInput, PlannedMcpServer, PlannedVar, SecretName,
    TargetSelection, ValueOriginKind,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::HandoffCommand;
use crate::mouse::Click;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::forms::choice::ChoiceForm;
use crate::forms::mcp::{Assign, McpEdit, McpForm, key_segment};
use crate::forms::picker::{FitSource, McpPicker, TargetPicker};
use crate::forms::shared::Sharing;
use crate::forms::target::CredentialSecret;
use crate::forms::unset::{RowUnset, Taken, U_UNSET, said, unset};
use crate::forms::variable::{VariableForm, variable_hint};
use crate::forms::{Form, FormScreen};
use crate::item::{HarnessRow, Item, Known, Open};
use crate::jobs::{Job, JobOutput};
use crate::list::{draw_error, with_lines_above};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::agents::approval;
use crate::screens::approval::ApprovalScreen;
use crate::screens::blockers::{BlockersScreen, Check};
use crate::screens::fix::fix;
use crate::screens::package::{self, PackageRead, PackageRow};
use crate::screens::parts::{Opener, PartKind};
use crate::screens::whole::TextScreen;
use crate::style::{Styles, Tone};
use crate::text::{ErrorView, Naming, cell, error_view, key_cell};
use crate::used_by::{PartRef, reached_agents, read_lists, users_of};
use crate::widgets::rows::RowView;

/// The key of a row whose part Space changes in a picker, as lazygit's options bar names the keys
/// of the selected item.
pub(crate) const SPACE_CHANGE: KeyHint = KeyHint::new(
    "space",
    "change",
    "Change the part",
    "Opens the picker that chooses or creates the part the row names.",
);

/// What Enter on a row of the tree opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Link {
    /// The approval screen.
    Approval,
    /// The target the agent's runs use, or the picker when none is selected.
    Target(Option<String>),
    /// A harness.
    Harness(HarnessKind),
    /// The backend the agent's runs use now, which Enter chooses for the agent.
    Backend(Backend),
    /// A logical secret, or nothing for an input that names none, and the field that names it,
    /// which Space changes.
    Secret {
        name: Option<SecretName>,
        field: SecretField,
    },
    /// A server's MCP configuration, or its form when the server has none.
    McpConfiguration {
        server: String,
        name: Option<String>,
    },
    /// The allowance screen of a server whose configuration is not allowed.
    Allow { server: String },
    /// A variable the agent declares.
    Variable(String),
    /// The summary row of an agent that is not ready: the fix of what stops it.
    Fix,
    /// Nothing, such as the `Variables` heading.
    None,
}

impl Link {
    /// Whether Enter opens a part: a row whose value is a link.
    fn opens_a_part(&self) -> bool {
        matches!(
            self,
            Link::Target(Some(_))
                | Link::Harness(_)
                | Link::Secret { name: Some(_), .. }
                | Link::McpConfiguration { name: Some(_), .. }
        )
    }

    /// Whether Space opens a picker that changes the part the row names.
    fn changes_on_space(&self) -> bool {
        matches!(
            self,
            Link::Target(_) | Link::McpConfiguration { .. } | Link::Secret { .. }
        )
    }
}

/// The field of a secret's row: the target's credential, or an input of a server, so two inputs
/// that name one secret stay two fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SecretField {
    Credential,
    Input { server: String, input: String },
}

/// The row of the tree a screen that opens the agent for a problem selects first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Focus {
    /// A server's row.
    Server(String),
    /// An input's row, under its server.
    Input { server: String, input: String },
    /// A variable's row.
    Variable(String),
}

impl Focus {
    /// The index of its row in `rows`.
    fn row(&self, rows: &[TreeRow]) -> Option<usize> {
        let server_label = |server: &str| format!("MCP server {}", cell(server));
        let below = |heading: &str, label: &str| {
            let start = rows.iter().position(|row| row.label == heading)?;
            rows[start + 1..]
                .iter()
                .take_while(|row| row.label.starts_with(' '))
                .position(|row| row.label == label)
                .map(|at| start + 1 + at)
        };
        match self {
            Self::Server(server) => rows
                .iter()
                .position(|row| row.label == server_label(server)),
            Self::Input { server, input } => {
                below(&server_label(server), &format!("  {}", cell(input)))
            }
            Self::Variable(var) => below("Variables", &format!("  {}", cell(var))),
        }
    }
}

/// A row of the tree.
#[derive(Debug, Clone)]
pub(crate) struct TreeRow {
    /// What it is, indented under its parent.
    pub(crate) label: String,
    /// Its state, in `config show --agent`'s words, escaped.
    pub(crate) value: String,
    pub(crate) link: Link,
    /// Whether its state is one of the blockers of a run, which the `!` column marks.
    pub(crate) blocks: bool,
    /// What `U` takes back on it.
    pub(crate) unset: RowUnset,
}

/// What a load of the screen gives.
struct Loaded {
    shown: ConfigShowAgentDocument,
    /// The `APPROVAL` cell of the agent list.
    approval: &'static str,
    /// The name a new MCP configuration of each server gets.
    proposed: Vec<(String, String)>,
    /// The package the tree shows, whose servers' declarations a configuration must fit; `None`
    /// for a local project the panel has not built yet.
    fit: Option<FitSource>,
    /// The stored agents a change of the target or of each MCP configuration reaches, which a
    /// change from the tree asks whether to share.
    users: Vec<(PartRef, Vec<String>)>,
    /// What stops the agent from running, as `agent list`'s check finds it; `None` for a local
    /// project whose build the panel has not given yet.
    blockers: Option<Vec<Issue>>,
    /// The read of the package the load made, when the pane asked for one.
    package: Option<package::Loaded>,
}

/// An agent's screen.
pub(crate) struct AgentScreen {
    /// The agent as a command names it.
    reference: String,
    title: String,
    /// The selection and the scroll of the parts' rows, the rule, and the package's rows.
    view: RowView,
    /// The area the rows were drawn in last, under a problem's lines, which a click reads.
    area: Cell<Rect>,
    loaded: Option<Loaded>,
    rows: Vec<TreeRow>,
    /// Each row's tone: the summary's, a blocker's, or none.
    tones: Vec<Tone>,
    /// The error of the last load, shown in place of the rows.
    failed: Option<ErrorView>,
    package: PackageRead,
    /// A refusal or an error, shown above the tree.
    problem: Option<ErrorView>,
    /// The row its first load selects.
    focus: Option<Focus>,
    /// The Harnesses tab's rows, which the `Harness` row names the installation of.
    harnesses: Vec<HarnessRow>,
    /// The local project as the Agents panel last built it, which the tree of `.` reads again
    /// without building it.
    project: Option<Arc<BuiltProject>>,
}

impl AgentScreen {
    /// The screen of the agent `reference` names, titled `title`, already escaped, whose Agents
    /// row has `mark`.
    pub(crate) fn new(reference: String, title: String, mark: String) -> Self {
        Self {
            reference,
            title,
            view: RowView::default(),
            area: Cell::new(Rect::default()),
            loaded: None,
            rows: Vec::new(),
            tones: Vec::new(),
            failed: None,
            package: PackageRead::new(mark),
            problem: None,
            focus: None,
            harnesses: Vec::new(),
            project: None,
        }
    }

    /// The screen, whose first load selects the row of `focus`.
    pub(crate) fn at(self, focus: Option<Focus>) -> Self {
        Self { focus, ..self }
    }

    /// The selected row, when it is one of the parts'.
    fn selected(&self) -> Option<&TreeRow> {
        self.rows.get(self.view.selected())
    }

    /// What Enter opens on the selected row.
    fn open(&self) -> Action {
        let (Some(loaded), Some(row)) = (&self.loaded, self.selected()) else {
            return Action::None;
        };
        let agent = self.reference.clone();
        let form = |title: Naming, form: Form| Action::Push(Box::new(FormScreen::new(title, form)));
        match &row.link {
            Link::Target(Some(name)) => Action::Open(Open::Part {
                kind: PartKind::Target,
                name: name.clone(),
                opener: Some(Opener {
                    reference: agent,
                    identity: loaded.shown.agent.clone(),
                    server: None,
                }),
            }),
            Link::Target(None) => form(
                Naming::new("Target of ", &self.title, ""),
                Form::new(TargetPicker {
                    agent: Some(agent),
                    current: None,
                }),
            ),
            // A missing configuration, and a secret field that names none yet, open their picker.
            Link::McpConfiguration { name: None, .. } | Link::Secret { name: None, .. } => {
                self.choose()
            }
            Link::Allow { server } => {
                let Some(name) = server_of(&loaded.shown, server)
                    .and_then(|planned| planned.configuration.clone())
                else {
                    return Action::None;
                };
                let server = server.clone();
                let title = format!("Allow MCP server {}", cell(&server));
                Action::Push(Box::new(crate::screens::save::SaveScreen::new(
                    title,
                    move || {
                        vec![ConfigChange::McpUse(McpUseRequest {
                            name: name.clone(),
                            agent: agent.clone(),
                            server: server.clone(),
                        })]
                    },
                )))
            }
            Link::Variable(var) => {
                let secret = loaded
                    .shown
                    .variables
                    .iter()
                    .any(|variable| variable.name == *var && variable.secret);
                form(
                    Naming::new("Variable ", &cell(var), ""),
                    Form::new(VariableForm {
                        agent,
                        identity: loaded.shown.agent.clone(),
                        var: var.clone(),
                        secret,
                        hint: self
                            .package
                            .environment()
                            .iter()
                            .find(|decl| decl.name == *var)
                            .map(variable_hint),
                    }),
                )
            }
            Link::Secret {
                name: Some(name), ..
            } => Action::Open(Open::Part {
                kind: PartKind::Secret,
                name: name.as_str().to_owned(),
                opener: None,
            }),
            Link::McpConfiguration {
                server,
                name: Some(name),
            } => Action::Open(Open::Part {
                kind: PartKind::Mcp,
                name: name.clone(),
                opener: Some(Opener {
                    reference: agent,
                    identity: loaded.shown.agent.clone(),
                    server: Some(server.clone()),
                }),
            }),
            Link::Approval if !is_project(&agent) => {
                Action::Push(Box::new(ApprovalScreen::new(agent)))
            }
            Link::Harness(kind) => Action::Open(Open::Harness(*kind)),
            Link::Backend(current) => form("Backend".into(), backend_choice(agent, *current)),
            Link::Fix => Action::Push(fix(
                agent,
                self.title.clone(),
                loaded.blockers.as_deref().unwrap_or_default(),
            )),
            Link::Approval | Link::None => Action::None,
        }
    }

    /// What Space opens on the selected row: the picker of the part its link names, set or not;
    /// nothing on a row that names no part a picker sets.
    fn choose(&self) -> Action {
        let (Some(loaded), Some(row)) = (&self.loaded, self.selected()) else {
            return Action::None;
        };
        let agent = self.reference.clone();
        let form = |title: Naming, form: Form| Action::Push(Box::new(FormScreen::new(title, form)));
        let sharing = |part: PartRef| self.sharing(loaded, &part);
        match &row.link {
            Link::Target(current) => form(
                Naming::new("Target of ", &self.title, ""),
                Form::new(TargetPicker {
                    agent: Some(agent),
                    current: current.clone(),
                }),
            ),
            Link::McpConfiguration { server, name } => {
                mcp_picker(loaded, &agent, server, name.as_ref()).map_or(Action::None, |picker| {
                    form(
                        Naming::new("MCP server ", &cell(server), ""),
                        Form::new(picker),
                    )
                })
            }
            // The credential's row is there only while the target has one: Space chooses its
            // secret, its login kept.
            Link::Secret {
                field: SecretField::Credential,
                ..
            } => {
                let Some(target) = &loaded.shown.target else {
                    return Action::None;
                };
                let Some(credential) = target.target.target.credential.clone() else {
                    return Action::None;
                };
                form(
                    Naming::new("target ", &cell(&target.name), ""),
                    Form::new(CredentialSecret {
                        name: target.name.clone(),
                        credential,
                        sharing: sharing(PartRef::Target(target.name.clone())),
                    }),
                )
            }
            Link::Secret {
                name,
                field: SecretField::Input { server, input },
            } => {
                let Some(planned) = server_of(&loaded.shown, server) else {
                    return Action::None;
                };
                let Some(configuration) = planned.configuration.clone() else {
                    return Action::None;
                };
                let format = planned
                    .inputs
                    .iter()
                    .find(|each| each.name == *input)
                    .and_then(|each| each.source.format.clone());
                form(
                    Naming::new("MCP configuration ", &cell(&configuration), ""),
                    Form::new(McpEdit {
                        secret: true,
                        current: name.as_ref().map(|name| name.as_str().to_owned()),
                        format,
                        ..self.input_edit(loaded, &configuration, server, input)
                    }),
                )
            }
            _ => Action::None,
        }
    }

    /// Who shares `part`, a part the agent uses, a change of which its tree makes.
    fn sharing(&self, loaded: &Loaded, part: &PartRef) -> Sharing {
        Sharing {
            agent: Some((self.reference.clone(), loaded.shown.agent.clone())),
            users: loaded
                .users
                .iter()
                .find(|(of, _)| of == part)
                .map_or_default(|(_, users)| users.clone()),
        }
    }

    /// The change of `input` of the MCP configuration `configuration` that the agent's server
    /// `server` uses, which assigns and allows it again; its value is left to the caller.
    fn input_edit(
        &self,
        loaded: &Loaded,
        configuration: &str,
        server: &str,
        input: &str,
    ) -> McpEdit {
        McpEdit {
            name: configuration.to_owned(),
            input: input.to_owned(),
            secret: false,
            current: None,
            format: None,
            assign: Some(Assign {
                agent: self.reference.clone(),
                identity: loaded.shown.agent.clone(),
                server: server.to_owned(),
            }),
            sharing: self.sharing(loaded, &PartRef::Mcp(configuration.to_owned())),
        }
    }

    /// What `U` takes back on the selected row, and the title of its pop-up, the one the row's
    /// Enter or Space opens; `None` on a row that holds no key the agent's pane takes back.
    fn taken(&self) -> Option<(String, Taken)> {
        let (loaded, row) = (self.loaded.as_ref()?, self.selected()?);
        Some(match &row.unset {
            RowUnset::Nothing | RowUnset::Elsewhere { .. } => return None,
            RowUnset::Agent(key) => {
                let title = match &row.link {
                    Link::McpConfiguration { server, .. } => format!("MCP server {}", cell(server)),
                    Link::Variable(var) => cell(var),
                    _ => row.label.trim().to_owned(),
                };
                let taken = Taken::Agent {
                    agent: self.reference.clone(),
                    key: key.clone(),
                };
                (title, taken)
            }
            RowUnset::Target { name, key } => (
                format!("target {}", cell(name)),
                Taken::Target {
                    name: name.clone(),
                    key: key.clone(),
                    sharing: self.sharing(loaded, &PartRef::Target(name.clone())),
                },
            ),
            RowUnset::McpInput { name, input } => {
                let (Link::Secret {
                    field: SecretField::Input { server, .. },
                    ..
                }
                | Link::McpConfiguration { server, .. }) = &row.link
                else {
                    return None;
                };
                (
                    format!("MCP configuration {}", cell(name)),
                    Taken::McpInput(self.input_edit(loaded, name, server, input)),
                )
            }
        })
    }

    /// Shows the tree of what the last load read.
    fn show_tree(&mut self) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        self.rows = tree(loaded, &self.harnesses);
        // The summary row is the first, when the load read the agent's readiness: waiting while
        // it holds a fix, ready otherwise.
        let summarized = loaded.blockers.is_some();
        self.tones = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| match row.link {
                Link::Fix => Tone::Waiting,
                _ if index == 0 && summarized => Tone::Ready,
                _ if row.blocks => Tone::Blocking,
                _ => Tone::Plain,
            })
            .collect();
    }

    /// The lines of the parts, the rule, and the package within `width` columns, the row each
    /// line belongs to, and how many rows they are.
    fn lines(&self, width: u16, styles: &Styles) -> (Vec<Line<'static>>, Vec<usize>, usize) {
        let (mut lines, mut owners) =
            lines::parts_lines(&self.rows, &self.tones, usize::from(width), styles);
        let rule = self.rows.len();
        lines.push(Line::styled(
            "─".repeat(usize::from(width)),
            styles.secondary,
        ));
        owners.push(rule);
        let first = rule + 1;
        match self.package.rows() {
            None => lines.push(Line::styled("Loading...", styles.secondary)),
            Some(Err(error)) => lines.extend(error.rows(width, styles)),
            Some(Ok(rows)) => {
                let (package, of) = package::lines(rows, usize::from(width), styles);
                owners.extend(of.into_iter().map(|row| first + row));
                lines.extend(package);
            }
        }
        // The lines of a loading or failed read are one row.
        owners.resize(lines.len(), first);
        (lines, owners, self.count())
    }

    /// The package's row that is the pane's row `index`, under the parts and the rule.
    fn package_row(&self, index: usize) -> Option<&PackageRow> {
        let Some(Ok(rows)) = self.package.rows() else {
            return None;
        };
        rows.get(index.checked_sub(self.rows.len() + 1)?)
    }

    /// What Enter opens on a row of the package: the whole text of a row that says what it
    /// leaves out, nothing on another.
    fn open_whole(&self) -> Action {
        match self.package_row(self.view.selected()) {
            Some(PackageRow::Cut { whole, .. }) => {
                Action::Push(Box::new(TextScreen::new(whole, &self.title)))
            }
            _ => Action::None,
        }
    }

    /// How many rows the pane draws: the parts', the rule, and the package's, at least one.
    fn count(&self) -> usize {
        let package = match self.package.rows() {
            Some(Ok(rows)) => rows.len(),
            _ => 1,
        };
        self.rows.len() + 1 + package
    }

    /// Whether a step passes over the row `index`: the rule, or a blank row of the package.
    fn skipped(&self, index: usize) -> bool {
        index == self.rows.len() || matches!(self.package_row(index), Some(PackageRow::Blank))
    }
}

/// What `r` and `d` do for the agent `reference`: check it and run it, or hand the terminal to
/// its dry run.
pub(crate) fn run_key(key: KeyEvent, reference: &str) -> Action {
    let reference = reference.to_owned();
    match key.code {
        KeyCode::Char('r') => Action::Push(Box::new(BlockersScreen::new(Check::Run { reference }))),
        KeyCode::Char('d') => Action::Handoff(HandoffCommand::DryRun { reference }),
        _ => Action::None,
    }
}

/// The choice of `agent`'s backend, now `current`, which sets the backend on the agent even when
/// chosen as it is, since `current` can come from another table than the agent's.
fn backend_choice(agent: String, current: Backend) -> Form {
    Form::new(ChoiceForm {
        scope: Scope::Agent(agent),
        key: "backend".to_owned(),
        question: "Backend".to_owned(),
        words: Backend::ALL.map(Backend::as_str).to_vec(),
        current: Some(current.as_str().to_owned()),
        set: false,
    })
}

/// The server `name` of `shown`.
fn server_of<'a>(shown: &'a ConfigShowAgentDocument, name: &str) -> Option<&'a PlannedMcpServer> {
    shown
        .servers
        .iter()
        .map(|status| &status.server)
        .find(|server| server.name == name)
}

impl Screen for AgentScreen {
    fn title(&self) -> Naming {
        self.title.clone().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let link = self.selected().map(|row| &row.link);
        let fixes = matches!(link, Some(Link::Fix));
        let enter = if fixes {
            KeyHint::new(
                "enter",
                "fix",
                "Fix this agent",
                "Asks only about what stops the agent from running.",
            )
        } else {
            KeyHint::new(
                "enter",
                "open",
                "Open the selected part",
                "Opens the part the row names in its own panel, or what fixes a part that is missing.",
            )
        };
        let mut keys = vec![enter];
        if link.is_some_and(Link::changes_on_space) {
            keys.push(SPACE_CHANGE);
        }
        keys.push(U_UNSET);
        keys.extend([
            KeyHint::new(
                "s",
                "setup",
                "Set up this agent",
                "Asks every question of the agent's setup, then shows what the setup would write.",
            ),
            KeyHint::new(
                "r",
                "run",
                "Run this agent",
                "Checks what the run needs and lists what stops it, or hands the terminal to the agent's TUI.",
            ),
            KeyHint::new(
                "d",
                "dry run",
                "Show this agent's dry run",
                "Hands the terminal to the dry run, which shows what a run would do without starting it.",
            ),
        ]);
        keys
    }

    fn unavailable(&self) -> Vec<&'static str> {
        if self.taken().is_none() {
            vec![U_UNSET.key]
        } else {
            Vec::new()
        }
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        if key == U_UNSET.key {
            return self.taken().map(|(_, taken)| taken.command());
        }
        crate::screens::agents::command_of(key, &self.reference)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        with_lines_above(frame, area, self.problem.as_ref(), styles, |frame, rest| {
            self.area.set(rest);
            if let Some(error) = &self.failed {
                draw_error(frame, rest, error, styles);
            } else if self.loaded.is_none() {
                frame.render_widget(Line::styled("Loading...", styles.secondary), rest);
            } else {
                let (lines, owners, count) = self.lines(rest.width, styles);
                self.view.draw(frame, rest, lines, owners, count, styles);
            }
        });
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        if self.loaded.is_none() {
            return Click::Missed;
        }
        match self.view.click(self.area.get(), column, row) {
            // Only a cut text opens on a click; another selected row stays selected.
            Click::OnSelected => match self.package_row(self.view.selected()) {
                Some(PackageRow::Cut { .. }) => Click::Opens,
                _ => Click::Selected,
            },
            click => click,
        }
    }

    fn copied(&self) -> Option<String> {
        let Some(row) = self.selected() else {
            // A row of the package copies its value.
            return self
                .package_row(self.view.selected())
                .and_then(package::copied);
        };
        // A row that names a part copies the part's name, others their value.
        let name = match &row.link {
            Link::Target(Some(name))
            | Link::Variable(name)
            | Link::McpConfiguration {
                name: Some(name), ..
            } => Some(cell(name)),
            Link::Harness(kind) => Some(kind.to_string()),
            Link::Secret {
                name: Some(name), ..
            } => Some(cell(name.as_str())),
            _ => None,
        };
        name.or_else(|| Some(row.value.trim_start().to_owned()).filter(|value| !value.is_empty()))
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self
            .view
            .handle(key, self.count(), |index| self.skipped(index))
        {
            return Action::None;
        }
        match key.code {
            KeyCode::Enter if self.selected().is_none() => self.open_whole(),
            KeyCode::Enter => self.open(),
            KeyCode::Char(' ') => self.choose(),
            KeyCode::Char('U') => match self.taken() {
                Some((title, taken)) => unset(title, taken),
                // A row of the package holds no key either.
                None => said(&self.selected().map_or_default(|row| row.unset.clone()))
                    .map_or(Action::None, Action::Say),
            },
            // The agent's keys act on the agent the tree shows, which the Agents panel may not
            // list, such as a project a resume names.
            _ => crate::screens::agents::keys_of(key, &self.reference, &self.title)
                .unwrap_or(Action::Unhandled),
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let value = match output {
            Ok(value) => value,
            Err(error) => {
                self.loaded = None;
                self.rows.clear();
                self.failed = Some(error_view(&error));
                return;
            }
        };
        if let Ok(mut loaded) = value.downcast::<Loaded>() {
            if let Some(read) = loaded.package.take() {
                self.package.loaded(read);
            }
            self.loaded = Some(*loaded);
            self.failed = None;
            self.show_tree();
            if let Some(index) = self.focus.take().and_then(|focus| focus.row(&self.rows)) {
                self.view.select(index);
            }
        }
    }

    fn reload(&self) -> Option<Job> {
        let reference = self.reference.clone();
        // The panel's build is of the console's own directory, which only `.` names.
        let built = self.project.clone().filter(|_| reference == ".");
        let read = self.package.wanted();
        Some(Job::new(move |cx| async move {
            let mut loaded = load(&cx, reference.clone(), built.clone()).await?;
            if let Some(read) = read {
                let read = package::read(&cx, reference, built.as_deref(), read).await;
                loaded.package = Some(read);
            }
            Ok(loaded)
        }))
    }

    fn position(&self) -> Option<(usize, usize)> {
        self.loaded.as_ref()?;
        let count = self.count();
        Some((self.view.selected().min(count - 1) + 1, count))
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        let Item::Agent { mark, .. } = item else {
            return false;
        };
        self.package.refreshed(mark)
    }

    fn handed_back(&mut self) {
        self.package.invalidate();
    }

    fn changed(&mut self) {
        self.package.invalidate();
    }

    fn learn(&mut self, known: &Known) {
        self.project.clone_from(&known.project);
        if self.harnesses != known.harnesses {
            self.harnesses.clone_from(&known.harnesses);
            self.show_tree();
        }
    }
}

/// The picker of the MCP configuration `agent`'s server `server` uses, `name` now: the saved
/// configurations that fit the server, then a new one under the name proposed for it.
fn mcp_picker(
    loaded: &Loaded,
    agent: &str,
    server: &str,
    name: Option<&String>,
) -> Option<McpPicker> {
    let planned = server_of(&loaded.shown, server)?;
    let proposed = loaded
        .proposed
        .iter()
        .find(|(of, _)| of == server)
        .map(|(_, name)| name.clone())?;
    Some(McpPicker {
        agent: agent.to_owned(),
        server: server.to_owned(),
        source: loaded.fit.clone(),
        current: name.cloned(),
        new: McpForm::new(
            proposed,
            agent.to_owned(),
            loaded.shown.agent.clone(),
            planned,
        ),
    })
}

/// Reads the agent's tree, a local project's from `built`, its last build, when there is one.
async fn load(
    cx: &Context,
    reference: String,
    built: Option<Arc<BuiltProject>>,
) -> Result<Loaded, OpError> {
    let shown = match &built {
        Some(built) => config_show_built(cx, built)?,
        None => config_show_agent(cx, reference.clone()).await?,
    };
    // A local project is not in the store, and needs no approval.
    let entry = if is_project(&reference) {
        None
    } else {
        // The revision the tree shows, by its identity and digest, so a reference by the
        // identity alone, as a `Used by` row names an agent, finds its row too; with the pins,
        // since the selection can take the current directory's guild's pin.
        agent_ls(cx, pandra_ops::ListScope::All)
            .await?
            .agents
            .into_iter()
            .find(|entry| {
                entry.agent == shown.agent && entry.package_digest.to_string() == shown.package
            })
    };
    let approval = entry
        .as_ref()
        .map_or("-", |entry| approval(&entry.blockers));
    // The package the tree shows, whose servers' declarations the configurations must fit: the
    // stored revision of the agent list's row, or the panel's build of the local project.
    let package = match (&built, &entry) {
        (Some(built), _) => Some(FitSource::Built(Arc::clone(built))),
        (None, Some(entry)) => Some(FitSource::Stored(entry.package_digest)),
        (None, None) => None,
    };
    // What stops it, as `agent list` finds it: its row's for a stored agent, and the same check
    // on the panel's build for the local project.
    let blockers = match (&built, &entry) {
        (Some(built), _) => Some(built_readiness(cx, built)?.blockers),
        (None, Some(entry)) => Some(entry.blockers.clone()),
        (None, None) => None,
    };
    let lists = read_lists(cx).await?;
    let parts = shown
        .target
        .iter()
        .map(|target| PartRef::Target(target.name.clone()))
        .chain(
            shown
                .servers
                .iter()
                .filter_map(|status| status.server.configuration.clone())
                .map(PartRef::Mcp),
        );
    let users = parts
        .map(|part| {
            let reached = reached_agents(&users_of(&part, &lists))
                .into_iter()
                .collect();
            (part, reached)
        })
        .collect();
    // Every server gets a free name, so `+ New MCP configuration` on one that has a
    // configuration creates another instead of writing into the one other agents may share.
    let servers: Vec<&str> = shown
        .servers
        .iter()
        .map(|status| status.server.name.as_str())
        .collect();
    let names = proposed_mcp_names(cx, &shown.agent, &servers)?;
    let proposed = servers
        .iter()
        .map(|server| (*server).to_owned())
        .zip(names)
        .collect();
    Ok(Loaded {
        shown,
        approval,
        proposed,
        fit: package,
        users,
        blockers,
        package: None,
    })
}

/// `kind` with the version and the kind of the installation runs use, as `harness list` names
/// them in `harnesses`, the Harnesses tab's rows, such as `claude-code 2.1.317 (managed)`, or
/// `(not installed)` when it lists none.
fn harness_text(kind: HarnessKind, harnesses: &[HarnessRow]) -> String {
    let mut rows = harnesses.iter().filter(|row| row.kind == kind);
    if let Some(entry) = rows
        .clone()
        .find(|row| row.in_use())
        .and_then(|row| row.installed.as_ref())
    {
        // The version and the source, as `harness list` shows them.
        return format!(
            "{kind} {} ({})",
            entry
                .version
                .as_deref()
                .map_or_else(|| "unknown".to_owned(), cell),
            source_name(entry.source)
        );
    }
    // Before the panel's first load, the harness alone.
    if harnesses.is_empty() || rows.any(|row| row.installed.is_some()) {
        kind.to_string()
    } else {
        format!("{kind} (not installed)")
    }
}

/// Whether `reference` names a project by its path, as `.` does.
fn is_project(reference: &str) -> bool {
    reference.starts_with('.') || reference.starts_with('/')
}

/// The rows of the tree, in the spec's order: the approval, the target with its harness and
/// credential, each server with its configuration and inputs, and the variables.
fn tree(loaded: &Loaded, harnesses: &[HarnessRow]) -> Vec<TreeRow> {
    let shown = &loaded.shown;
    let blockers = loaded.blockers.as_deref().unwrap_or_default();
    let blocked = |test: &dyn Fn(&Issue) -> bool| blockers.iter().any(test);
    let mut rows: Vec<TreeRow> = loaded
        .blockers
        .as_deref()
        .map(summary)
        .into_iter()
        .collect();
    rows.push(TreeRow {
        blocks: blocked(&|issue| is_approval(issue.code)),
        ..row("Approval", loaded.approval.to_owned(), Link::Approval)
    });
    let harness = shown
        .target
        .as_ref()
        .map(|target| harness_text(target.target.target.harness, harnesses));
    for mut each in target_rows(shown, harness.as_deref()) {
        each.blocks =
            matches!(each.link, Link::Harness(_)) && blocked(&|issue| is_harness(issue.code));
        rows.push(each);
    }
    for status in &shown.servers {
        rows.extend(server_rows(status, blockers));
    }
    if !shown.variables.is_empty() {
        rows.push(row("Variables", String::new(), Link::None));
        for variable in &shown.variables {
            let value = match (
                variable.set,
                variable.configured.is_some(),
                variable.required,
            ) {
                (true, true, _) => "set",
                (true, false, _) => "set (shell)",
                (false, _, true) => "not set",
                (false, _, false) => "not set (optional)",
            };
            rows.push(TreeRow {
                label: format!("  {}", cell(&variable.name)),
                value: value.to_owned(),
                link: Link::Variable(variable.name.clone()),
                blocks: blocked(&|issue| {
                    issue.code == IssueCode::EnvMissing
                        && detail(issue, "name") == Some(variable.name.as_str())
                }),
                unset: variable
                    .configured
                    .as_ref()
                    .map_or(RowUnset::Nothing, variable_unset),
            });
        }
    }
    rows
}

fn row(label: &str, value: String, link: Link) -> TreeRow {
    TreeRow {
        label: label.to_owned(),
        value,
        link,
        blocks: false,
        unset: RowUnset::Nothing,
    }
}

/// The summary row's label.
const STATUS: &str = "Status";

/// The pane's first row, from what stops the agent: `Status` with `ready`, or with
/// `not ready:` and what is left, the approval's words, the gaps by name after their count, and
/// each other blocker's message, as the operation escaped it; its link starts the fix of them.
pub(crate) fn summary(blockers: &[Issue]) -> TreeRow {
    if blockers.is_empty() {
        return row(STATUS, "ready".to_owned(), Link::None);
    }
    let mut parts: Vec<String> = Vec::new();
    if blockers.iter().any(|issue| is_approval(issue.code)) {
        parts.push(approval(blockers).to_owned());
    }
    let gaps: Vec<&Issue> = blockers
        .iter()
        .filter(|issue| is_configuration_gap(issue.code))
        .collect();
    if !gaps.is_empty() {
        // An input is named by its server only where another server misses one of its name:
        // the servers of each input name, gathered in one pass.
        let mut servers: HashMap<&str, HashSet<Option<&str>>> = HashMap::new();
        for gap in &gaps {
            if let Some(input) = detail(gap, "input") {
                servers
                    .entry(input)
                    .or_default()
                    .insert(detail(gap, "server"));
            }
        }
        let mut names: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for gap in &gaps {
            let server = detail(gap, "server");
            let name =
                match detail(gap, "input") {
                    Some(input) if servers.get(input).is_some_and(|of| of.len() > 1) => Some(
                        format!("{}.{}", cell(server.unwrap_or_default()), cell(input)),
                    ),
                    Some(input) => Some(cell(input)),
                    None => server.or_else(|| detail(gap, "name")).map(cell),
                };
            if let Some(name) = name.filter(|name| seen.insert(name.clone())) {
                names.push(name);
            }
        }
        let count = gaps.len();
        parts.push(if names.is_empty() {
            format!("{count} missing")
        } else {
            format!("{count} missing: {}", names.join(", "))
        });
    }
    // The operation escaped each message.
    parts.extend(
        blockers
            .iter()
            .filter(|issue| !is_approval(issue.code) && !is_configuration_gap(issue.code))
            .map(|issue| issue.message.clone()),
    );
    row(
        STATUS,
        format!("not ready: {}", parts.join(", ")),
        Link::Fix,
    )
}

/// Whether `code` is the package's approval, which a run waits for first.
pub(crate) fn is_approval(code: IssueCode) -> bool {
    matches!(
        code,
        IssueCode::PackageNotApproved | IssueCode::PackageChanged
    )
}

/// Whether `code` is a harness a run cannot find, choose, or use, which the `Harness` row names.
fn is_harness(code: IssueCode) -> bool {
    matches!(
        code,
        IssueCode::HarnessNotFound
            | IssueCode::HarnessAmbiguous
            | IssueCode::HarnessVersionNotInstalled
            | IssueCode::HarnessVersionUnsupported
    )
}

/// The text `issue`'s details hold under `key`, such as the server or the input it is about.
pub(crate) fn detail<'a>(issue: &'a Issue, key: &str) -> Option<&'a str> {
    issue.details.as_ref()?.get(key)?.as_str()
}

/// The target's row, with its harness, shown as `harness`, its credential, and the backend a
/// run would use under it while a key of the file selects one.
fn target_rows(shown: &ConfigShowAgentDocument, harness: Option<&str>) -> Vec<TreeRow> {
    let mut rows = target_and_credential(shown, harness);
    let backend = &shown.backend;
    let key = lines::backend_key(&backend.origin);
    let unset = match backend.origin.kind {
        ValueOriginKind::Agent => RowUnset::Agent("backend".to_owned()),
        ValueOriginKind::Defaults => RowUnset::Elsewhere {
            what: backend.value.to_string(),
            key: key.clone(),
        },
        // Pandra's default, which no key selects.
        _ => return rows,
    };
    rows.push(TreeRow {
        unset,
        ..row(
            "  Backend",
            format!("{} ({})", backend.value, key_cell(&key)),
            Link::Backend(backend.value),
        )
    });
    rows
}

/// The target's row, with its harness, shown as `harness`, and its credential under it.
fn target_and_credential(shown: &ConfigShowAgentDocument, harness: Option<&str>) -> Vec<TreeRow> {
    let Some(target) = &shown.target else {
        return vec![row("Target", "none".to_owned(), Link::Target(None))];
    };
    let (by, unset) = match target.selected_by {
        TargetSelection::Agent => ("this agent", RowUnset::Agent("target".to_owned())),
        TargetSelection::Default => (
            "default",
            RowUnset::Elsewhere {
                what: target.name.clone(),
                key: "defaults.target".to_owned(),
            },
        ),
    };
    let listed = &target.target.target;
    let mut rows = vec![
        TreeRow {
            unset,
            ..row(
                "Target",
                format!("{} ({by})", cell(&target.name)),
                Link::Target(Some(target.name.clone())),
            )
        },
        row(
            "  Harness",
            harness.map_or_else(|| listed.harness.to_string(), str::to_owned),
            Link::Harness(listed.harness),
        ),
    ];
    if let Some(credential) = &listed.credential {
        rows.push(TreeRow {
            // The credential's variable alone, as `config unset` takes it back.
            unset: RowUnset::Target {
                name: target.name.clone(),
                key: format!("env.{}", key_segment(&credential.variable)),
            },
            ..row(
                "  Credential",
                format!(
                    "{} {}, secret {}",
                    cell(&credential.provider),
                    credential.login,
                    cell(&credential.secret)
                ),
                Link::Secret {
                    name: SecretName::try_new(&credential.secret).ok(),
                    field: SecretField::Credential,
                },
            )
        });
    }
    rows
}

/// A server's row, with its configuration and its inputs under it.
fn server_rows(status: &AgentServerStatus, blockers: &[Issue]) -> Vec<TreeRow> {
    let server = &status.server;
    // A blocker about the server marks its row, and one about an input that input's row too.
    let of_server = |issue: &&Issue| detail(issue, "server") == Some(server.name.as_str());
    let name = server.name.clone();
    let configuration = Link::McpConfiguration {
        server: name.clone(),
        name: server.configuration.clone(),
    };
    let (state, link) = match status.state {
        GrantStateDocument::Allowed => ("allowed", configuration.clone()),
        GrantStateDocument::NotAllowed => (
            "not allowed",
            Link::Allow {
                server: name.clone(),
            },
        ),
        GrantStateDocument::Changed => (
            "changed since it was allowed",
            Link::Allow {
                server: name.clone(),
            },
        ),
        GrantStateDocument::NotAssigned => ("", configuration.clone()),
    };
    let mut rows = vec![
        TreeRow {
            blocks: blockers.iter().any(|issue| of_server(&issue)),
            ..row(
                &format!("MCP server {}", cell(&name)),
                state.to_owned(),
                link,
            )
        },
        TreeRow {
            unset: if server.configuration.is_some() {
                RowUnset::Agent(format!("mcp.{}", key_segment(&name)))
            } else {
                RowUnset::Nothing
            },
            ..row(
                "  Configuration",
                server
                    .configuration
                    .as_deref()
                    .map_or_else(|| "none".to_owned(), cell),
                configuration.clone(),
            )
        },
    ];
    for input in &server.inputs {
        let blocks = blockers
            .iter()
            .filter(of_server)
            .any(|issue| detail(issue, "input") == Some(input.name.as_str()));
        // A value or a secret the configuration gives; a default or a fixed value is the
        // package's.
        let given = matches!(
            input.source.kind,
            InputSourceKind::Literal | InputSourceKind::Secret
        );
        rows.push(TreeRow {
            blocks,
            unset: match &server.configuration {
                Some(configuration) if given => RowUnset::McpInput {
                    name: configuration.clone(),
                    input: input.name.clone(),
                },
                _ => RowUnset::Nothing,
            },
            label: format!("  {}", cell(&input.name)),
            value: input_value(input),
            // A secret input is its own field once the server has a configuration to hold it,
            // set or not; any other input is the configuration's.
            link: match (&input.source.secret, input.secret, &server.configuration) {
                (Some(_), _, _) | (None, true, Some(_)) => Link::Secret {
                    name: input
                        .source
                        .secret
                        .as_deref()
                        .and_then(|secret| SecretName::try_new(secret).ok()),
                    field: SecretField::Input {
                        server: name.clone(),
                        input: input.name.clone(),
                    },
                },
                _ => configuration.clone(),
            },
        });
    }
    rows
}

/// What `U` takes back on a variable's row, by where the configuration sets it: the agent's own
/// table's key, or the key of another table, which the pane names and keeps.
fn variable_unset(configured: &PlannedVar) -> RowUnset {
    let (name, origin) = match configured {
        PlannedVar::Literal { name, origin, .. } | PlannedVar::Secret { name, origin, .. } => {
            (name, origin)
        }
        PlannedVar::Inherited { .. } => return RowUnset::Nothing,
    };
    let var = key_segment(name);
    let table = match (origin.kind, origin.key.as_deref()) {
        (ValueOriginKind::Agent, _) => return RowUnset::Agent(format!("env.{var}")),
        (ValueOriginKind::Defaults, _) => "defaults".to_owned(),
        (ValueOriginKind::Harness, Some(kind)) => format!("harnesses.{}", key_segment(kind)),
        (ValueOriginKind::Target, Some(target)) => format!("targets.{}", key_segment(target)),
        _ => return RowUnset::Nothing,
    };
    RowUnset::Elsewhere {
        what: name.clone(),
        key: format!("{table}.env.{var}"),
    }
}

/// Where an input's value comes from, as `config show --agent` says it.
fn input_value(input: &PlannedInput) -> String {
    let source = &input.source;
    let quoted = || format!("\"{}\"", cell(source.value.as_deref().unwrap_or_default()));
    match source.kind {
        InputSourceKind::Literal => quoted(),
        InputSourceKind::Default => format!("{} (default)", quoted()),
        InputSourceKind::Fixed => format!("{} (fixed)", quoted()),
        InputSourceKind::Secret => {
            let name = cell(source.secret.as_deref().unwrap_or_default());
            match &source.store {
                Some(store) => format!("secret {name} ({})", cell(store)),
                None => format!("secret {name} (not defined)"),
            }
        }
        InputSourceKind::Missing if input.required => "not set".to_owned(),
        InputSourceKind::Missing => "not set (optional)".to_owned(),
    }
}
