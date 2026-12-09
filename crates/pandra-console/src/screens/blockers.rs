//! The check before a run or a resume: the dry run of what `r` or `R` would start, and, when it
//! finds problems, the list of them, each opening the screen that fixes it. With none, the console
//! hands the terminal to the run or the resume.

#[cfg(test)]
mod tests;

use pandra_ops::session::{
    ResumePrompt, ResumeRequest, ResumedAgent, SessionChoice, resumed_agent,
};
use pandra_ops::{
    LockfileMode, PromptChoice, RemoveOnExit, RunOptions, RunRequest, WorkspaceChoice, dry_run,
    dry_run_resume,
};
use pandra_package::ShownCommand;
use pandra_protocol::{InteractionMode, IssueCode, PlannedProblem, SessionId};
use std::cell::Cell;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};

use crate::HandoffCommand;
use crate::item::Open;
use crate::jobs::{Job, JobOutput, value};
use crate::list::{Table, draw_error};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::agent::Focus;
use crate::screens::approval::ApprovalScreen;
use crate::screens::common::Scroll;
use crate::style::{Styles, Tone};
use crate::text::{ErrorView, Naming, Step};
use crate::widgets::question::number_key;
use crate::widgets::typed::Typed;

/// What is checked, and handed over once nothing blocks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Check {
    /// `pandra run REFERENCE --tui`, in the console's directory.
    Run {
        /// The agent as a command names it.
        reference: String,
    },
    /// `pandra resume SESSION --tui`.
    Resume { session: SessionId },
}

impl Check {
    /// The command handed over once nothing blocks it.
    fn command(&self) -> HandoffCommand {
        match self {
            Self::Run { reference } => HandoffCommand::Run {
                reference: reference.clone(),
            },
            Self::Resume { session } => HandoffCommand::Resume { session: *session },
        }
    }

    /// The job of its dry run, which gives the problems it found.
    fn job(&self) -> Job {
        let check = self.clone();
        Job::new(move |cx| async move {
            let (document, agent) = match check {
                Self::Run { reference } => {
                    let document = dry_run(
                        &cx,
                        RunRequest {
                            reference: reference.clone(),
                            prompt: PromptChoice::Package,
                            prompt_append: Vec::new(),
                            workspace: WorkspaceChoice::Directory(".".into()),
                            name: None,
                            remove: RemoveOnExit::Keep,
                            target: None,
                            harness: None,
                            provider: None,
                            output_schema: None,
                            lockfile: LockfileMode::Frozen,
                            interaction: InteractionMode::Tui,
                            options: RunOptions::default(),
                        },
                    )
                    .await?;
                    let agent = ResumedAgent {
                        approve: reference.clone(),
                        configure: Some(reference),
                    };
                    (document, agent)
                }
                // The session's package, pinned, which is what the resume needs fixed and
                // approved, whatever its identity names now.
                Self::Resume { session } => {
                    let document = dry_run_resume(
                        &cx,
                        ResumeRequest {
                            session: SessionChoice::Named(session.to_string()),
                            prompt: ResumePrompt::Text(String::new()),
                            output_schema: None,
                            interaction: InteractionMode::Tui,
                            options: RunOptions::default(),
                        },
                    )
                    .await?;
                    (document, resumed_agent(&cx, &session)?)
                }
            };
            Ok(Problems {
                problems: document.problems,
                agent,
            })
        })
    }
}

/// What a check found, and the references the screens that fix it open the agent by.
struct Problems {
    problems: Vec<PlannedProblem>,
    agent: ResumedAgent,
}

/// Where a check stands.
enum State {
    /// Its dry run runs.
    Checking,
    /// It found these problems, of the agent these references name.
    Blocked {
        problems: Vec<PlannedProblem>,
        agent: ResumedAgent,
    },
    /// A later check found none, so Enter runs it.
    Clear,
    /// Its dry run failed, with these lines.
    Failed(ErrorView),
}

/// The steps that fix `problem`, as an error's steps: each description, escaped by the operation,
/// and its command as a shell reads it.
fn steps_of(problem: &PlannedProblem) -> ErrorView {
    ErrorView {
        message: String::new(),
        problems: Vec::new(),
        steps: problem
            .remediation
            .iter()
            .map(|step| Step {
                description: step.description.clone(),
                command: step
                    .command
                    .as_deref()
                    .map(|command| ShownCommand(command).to_string()),
            })
            .collect(),
        tone: Tone::Plain,
    }
}

/// What a blockers pop-up is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `r` and `R`: a first check that finds nothing hands the run or the resume over.
    Run,
    /// The agent pane's summary's fix: it lists what blocks the agent and hands nothing over, even when
    /// a check finds nothing; only `r` then runs it.
    Listing,
}

/// The check of a run or a resume, and the problems it found.
pub(crate) struct BlockersScreen {
    check: Check,
    mode: Mode,
    state: State,
    table: Table,
    /// Whether its first check is still to end: a first check that finds nothing hands over.
    first: bool,
    handoff: Option<HandoffCommand>,
    /// How far the selected problem's steps are scrolled, clamped as they are drawn.
    scroll: Scroll,
    /// The area and the styles of the last frame, which another problem's steps are clamped to
    /// as soon as it is selected.
    drawn: Cell<Option<(Rect, Styles)>>,
    /// Its title in place of `Blockers`, such as the fix's it ends.
    title: Option<Naming>,
}

impl BlockersScreen {
    pub(crate) fn new(check: Check) -> Self {
        let mut table = Table::new(&[], "Nothing blocks it.");
        table.numbered();
        // Each blocker's whole message, as an error pop-up shows its message.
        table.wrapped();
        Self {
            check,
            mode: Mode::Run,
            state: State::Checking,
            table,
            first: true,
            handoff: None,
            scroll: Scroll::default(),
            drawn: Cell::new(None),
            title: None,
        }
    }

    /// The selected problem's steps at `area`'s width, and the areas of the heading, the list,
    /// and the steps, which take at most half of what the heading leaves.
    fn layout(
        &self,
        problems: &[PlannedProblem],
        area: Rect,
        styles: &Styles,
    ) -> (Vec<Line<'static>>, [Rect; 3]) {
        let lines = self
            .table
            .selected()
            .and_then(|index| problems.get(index))
            .map_or_default(|problem| steps_of(problem).rows(area.width, styles));
        let share = u16::try_from(lines.len())
            .unwrap_or(u16::MAX)
            .min(area.height.saturating_sub(2) / 2);
        let areas = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(share),
        ])
        .areas(area);
        (lines, areas)
    }

    /// Scrolls another problem's steps to their top, within their last page at the last frame's
    /// size, so that keys taken before the next frame land as they land one frame at a time.
    fn steps_changed(&self) {
        self.scroll.reset();
        if let (Some((area, styles)), State::Blocked { problems, .. }) =
            (self.drawn.get(), &self.state)
        {
            let (lines, [_, _, steps]) = self.layout(problems, area, &styles);
            self.scroll.clamp(lines.len(), steps.height);
        }
    }

    /// The pop-up the agent pane's summary opens: the blockers of `check`, each routed to its fix as
    /// `r` routes it, and nothing handed over, in it or in the screens it opens.
    pub(crate) fn listing(check: Check) -> Self {
        Self {
            mode: Mode::Listing,
            ..Self::new(check)
        }
    }

    /// The pop-up, titled `title` in place of `Blockers`.
    pub(crate) fn titled(self, title: Naming) -> Self {
        Self {
            title: Some(title),
            ..self
        }
    }

    /// What fixes `problem`: the approval pop-up, or the agent's tree or the Harnesses tab; `None`
    /// for one only its steps fix.
    fn fixing(&self, agent: &ResumedAgent, problem: &PlannedProblem) -> Option<Action> {
        let detail = |key: &str| {
            problem
                .issue
                .details
                .as_ref()
                .and_then(|details| details.get(key))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        };
        // No tree shows a package file's settings: its blockers' steps fix them.
        let tree = |focus: Option<Focus>| -> Option<Action> {
            let reference = agent.configure.clone()?;
            Some(Action::Open(Open::Agent { reference, focus }))
        };
        match problem.issue.code {
            // The approval takes this pop-up's place, and goes on to a check in this pop-up's mode.
            IssueCode::PackageNotApproved | IssueCode::PackageChanged => {
                let next = Self {
                    mode: self.mode,
                    title: self.title.clone(),
                    ..Self::new(self.check.clone())
                };
                Some(Action::Replace(Box::new(
                    ApprovalScreen::new(agent.approve.clone()).then(Box::new(next)),
                )))
            }
            IssueCode::InputMissing => tree(match (detail("server"), detail("input")) {
                (Some(server), Some(input)) => Some(Focus::Input { server, input }),
                _ => None,
            }),
            IssueCode::McpServerNotAllowed | IssueCode::McpServerChanged => {
                tree(detail("server").map(Focus::Server))
            }
            IssueCode::EnvMissing => tree(detail("name").map(Focus::Variable)),
            IssueCode::HarnessNotFound
            | IssueCode::HarnessAmbiguous
            | IssueCode::HarnessVersionNotInstalled => Some(Action::Open(Open::Harnesses)),
            _ => None,
        }
    }
}

impl BlockersScreen {
    fn state_is_clear(&self) -> bool {
        matches!(self.state, State::Clear)
    }
}

impl Screen for BlockersScreen {
    fn title(&self) -> Naming {
        self.title.clone().unwrap_or_else(|| "Blockers".into())
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        keys.push(match (self.state_is_clear(), self.mode) {
            (true, Mode::Listing) => KeyHint::new(
                "r",
                "run",
                "Run the agent",
                "Runs the agent once nothing stops it.",
            ),
            (true, Mode::Run) => KeyHint::new(
                "enter",
                "run",
                "Run the agent",
                "Runs the agent once nothing stops it.",
            ),
            (false, _) => KeyHint::new(
                "enter",
                "fix",
                "Fix the selected blocker",
                "Opens what fixes the selected blocker.",
            ),
        });
        keys
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        match &self.state {
            State::Checking => frame.render_widget(
                Span::styled("Checking what the run needs...", styles.secondary),
                area,
            ),
            State::Failed(lines) => draw_error(frame, area, lines, styles),
            State::Clear => {
                let key = match self.mode {
                    Mode::Run => "enter",
                    Mode::Listing => "r",
                };
                frame.render_widget(
                    Line::from(format!("Nothing blocks it now; {key} runs it.")),
                    area,
                );
            }
            State::Blocked { problems, .. } => {
                self.drawn.set(Some((area, *styles)));
                // The steps of the selected problem, as the error pop-up lays them out, under the
                // list; a problem without steps leaves the list the whole pop-up.
                let (lines, [top, rest, steps]) = self.layout(problems, area, styles);
                frame.render_widget(
                    Line::styled("These keep it from running:", styles.heading),
                    top,
                );
                self.table.draw(frame, rest, styles);
                // Steps taller than their share of the pop-up are read by scrolling.
                self.scroll.draw_paragraph(frame, steps, lines);
            }
        }
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        match &self.state {
            State::Checking | State::Clear => 1,
            State::Failed(lines) => crate::list::error_height(lines, width, styles),
            // The heading, then each blocker's lines and the most steps of any of them, at least
            // twice the steps, since the steps take at most half of what the heading leaves.
            State::Blocked { problems, .. } => {
                let steps = problems
                    .iter()
                    .map(|problem| steps_of(problem).rows(width, styles).len())
                    .max()
                    .unwrap_or_default();
                2 + (self.table.wrapped_lines(width, styles) + steps).max(2 * steps)
            }
        }
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        let before = self.table.selected();
        let click = self.table.click(column, row);
        if self.table.selected() != before {
            self.steps_changed();
        }
        click
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.scroll.handle_page(key) {
            return Action::None;
        }
        // The steps scroll with PgUp and PgDn alone, and the other paging keys page nothing here,
        // not the list of problems, while a filter typed takes Ctrl-U to clear it.
        if !self.table.typing() && crate::paging::paging(key).is_some() {
            return Action::None;
        }
        let before = self.table.selected();
        if self.table.handle(key) {
            // Another problem's steps start at their top.
            if self.table.selected() != before {
                self.steps_changed();
            }
            return Action::None;
        }
        if self.mode == Mode::Listing && key.code == KeyCode::Char('r') && self.state_is_clear() {
            return Action::Handoff(self.check.command());
        }
        // A blocker's number opens its fix at once, as Enter on it does; with no blocker shown,
        // no row is numbered.
        if let Some(number) = number_key(key.code) {
            if !matches!(self.state, State::Blocked { .. }) {
                return Action::None;
            }
            match self.table.numbered_row(number) {
                Some(index) => self.table.select(index),
                None => return Action::None,
            }
        } else if key.code != KeyCode::Enter {
            return Action::None;
        }
        match &self.state {
            State::Clear if self.mode == Mode::Listing => Action::None,
            State::Clear => Action::Handoff(self.check.command()),
            State::Blocked { problems, agent } => self
                .table
                .selected()
                .and_then(|index| problems.get(index))
                .and_then(|problem| self.fixing(agent, problem))
                .unwrap_or(Action::None),
            State::Checking | State::Failed(_) => Action::None,
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let first = std::mem::replace(&mut self.first, false);
        self.state = match value::<Problems>(output) {
            Ok(Problems { problems, .. }) if problems.is_empty() => {
                if first && self.mode == Mode::Run {
                    self.handoff = Some(self.check.command());
                }
                State::Clear
            }
            Ok(Problems { problems, agent }) => {
                // The operation escaped each message.
                self.table.set_rows(
                    problems
                        .iter()
                        .map(|problem| vec![problem.issue.message.clone()])
                        .collect(),
                );
                State::Blocked { problems, agent }
            }
            Err(lines) => State::Failed(lines),
        };
    }

    fn reload(&self) -> Option<Job> {
        // Read again as every view is; only the first check hands the terminal over.
        Some(self.check.job())
    }

    fn handoff(&mut self) -> Option<HandoffCommand> {
        self.handoff.take()
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }

    fn filter(&self) -> Option<&Typed> {
        self.table.filter().filter(|_| self.table.typing())
    }

    fn kept(&self) -> Option<&str> {
        self.table
            .filter()
            .filter(|_| !self.table.typing())
            .map(Typed::text)
    }

    fn paste(&mut self, text: &str) {
        let before = self.table.selected();
        self.table.paste(text);
        if self.table.selected() != before {
            self.steps_changed();
        }
    }
}
