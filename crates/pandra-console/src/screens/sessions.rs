//! The Sessions section: the sessions as `pandra ps -a` lists them, each opening what
//! `pandra session inspect` shows; `l` follows a session's log, `x` stops its run after a
//! question that names it, and `P` removes what `pandra session prune` removes.

#[cfg(test)]
mod tests;

mod details;

use pandra_ops::OpError;
use pandra_ops::session::{
    InspectSessionsRequest, ListRequest, ListScope, PruneAnswer, PruneOutcome, StopSessionsRequest,
    session_inspect, session_ls, session_prune_outcome, session_stop, skipped_reason, state_name,
};
use pandra_protocol::{
    HarnessKind, Outcome, RemovedSession, SessionId, SessionState, SkippedSession, StoppedSession,
    Timestamp,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use crate::HandoffCommand;
use crate::forms::unset::{NOTHING_TO_UNSET, U_UNSET};
use crate::item::{Item, ItemId, Known, Open};
use crate::jobs::{Failure, Job, JobOutput, value};
use crate::layout::ScreenMode;
use crate::list::{Rows, Table, Warnings};
use crate::mouse::Click;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::blockers::{BlockersScreen, Check};
use crate::screens::common::{error_item, take_output};
use crate::screens::confirm::{Changed, ConfirmScreen};
use crate::screens::parts::PartKind;
use crate::sections::usable;
use crate::style::{Styles, Tone, outcome_tone};
use crate::text::{ErrorView, Naming, cell, error_view, warning_view};
use crate::widgets::typed::Typed;

use self::details::{Details, RowKind, SessionLink, session_rows};

/// A session as its panel's row names it, with what the stop question names of it.
#[derive(Debug, Clone)]
pub(crate) struct Named {
    pub(crate) id: SessionId,
    /// Its name, or its short ID without one, escaped.
    pub(crate) title: String,
    /// Its agent's identity, which its `Details` and the stop question name.
    pub(crate) agent: String,
    /// Its agent's short name among the panel's sessions, which its row shows.
    pub(crate) agent_name: String,
    pub(crate) workspace: String,
    /// Its `STATUS`, and when it was last active, which a `Log` tab follows the changes of.
    pub(crate) status: SessionState,
    pub(crate) updated: Timestamp,
    pub(crate) harness: HarnessKind,
    /// The outcome of its last run, `None` before its first ends.
    pub(crate) last_run: Option<Outcome>,
    /// When it was last active at the load, written short, such as `2m`.
    pub(crate) ago: String,
}

impl Named {
    /// Its panel row's cells in `mode`, each escaped, and the tone of each: the session, its agent
    /// in the half and full modes, its harness and its last run in the full mode, when it was
    /// updated in the half and full modes, and its status.
    fn cells(&self, mode: ScreenMode) -> (Vec<String>, Vec<Tone>) {
        let mut cells = vec![(self.title.clone(), Tone::Plain)];
        if mode != ScreenMode::Normal {
            cells.push((cell(&self.agent_name), Tone::Dim));
        }
        if mode == ScreenMode::Full {
            cells.push((self.harness.to_string(), Tone::Dim));
            cells.push((
                self.last_run
                    .map_or_else(String::new, |outcome| outcome.as_str().to_owned()),
                outcome_tone(self.last_run),
            ));
        }
        if mode != ScreenMode::Normal {
            cells.push((self.ago.clone(), Tone::Time));
        }
        let status = match self.status {
            SessionState::Active => Tone::Ready,
            _ => Tone::Plain,
        };
        cells.push((state_name(self.status).to_owned(), status));
        cells.into_iter().unzip()
    }

    fn running(&self) -> bool {
        self.status == SessionState::Active
    }
}

/// The keys every screen of a session has.
const SESSION_KEYS: [KeyHint; 4] = [
    KeyHint::new(
        "R",
        "resume",
        "Resume this session",
        "Checks the session as a resume does and lists what stops it, or hands the terminal to the harness's TUI.",
    ),
    KeyHint::new(
        "l",
        "follow the log",
        "Follow this session's log",
        "Hands the terminal to the session's log, followed as its run writes it.",
    ),
    KeyHint::new(
        "x",
        "stop the run",
        "Stop this session's run",
        "Asks to confirm, then stops the session's run.",
    ),
    KeyHint::new(
        "P",
        "prune",
        "Remove the sessions prune removes",
        "Asks to confirm, then removes the idle and unavailable sessions and the ended quests.",
    ),
];

/// The keys `session`'s screens leave out of the bottom line: `x` on a session the last read
/// found not running, whose `x` only says so.
fn unavailable(session: Option<&Named>) -> Vec<&'static str> {
    if session.is_some_and(|session| !session.running()) {
        vec!["x"]
    } else {
        Vec::new()
    }
}

/// The arguments of the command that `key`, `R`, `l`, or `x`, runs or matches for the session
/// `session`: the resume a check that finds nothing hands over to, the followed log, or the stop.
fn session_command(key: &str, session: SessionId) -> Option<Vec<String>> {
    match key {
        "R" => Some(HandoffCommand::Resume { session }.args()),
        "l" => Some(HandoffCommand::Logs { session }.args()),
        "x" => Some(vec![
            "session".to_owned(),
            "stop".to_owned(),
            session.to_string(),
        ]),
        "P" => Some(vec!["session".to_owned(), "prune".to_owned()]),
        _ => None,
    }
}

/// What `R`, `l`, and `x` do for `session`, or `None` for another key.
fn session_key(key: KeyEvent, session: &Named) -> Option<Action> {
    match key.code {
        KeyCode::Char('l') => Some(Action::Handoff(HandoffCommand::Logs {
            session: session.id,
        })),
        // A session the last read found not running is said so at once; one that ended since is
        // stopped as `session stop` stops it, which says so after the question.
        KeyCode::Char('x') if !session.running() => Some(Action::Say(format!(
            "Session {} is not running",
            session.title
        ))),
        KeyCode::Char('x') => Some(Action::Push(Box::new(stop_screen(session)))),
        KeyCode::Char('R') => Some(Action::Push(Box::new(BlockersScreen::new(Check::Resume {
            session: session.id,
        })))),
        _ => None,
    }
}

/// The question before `session`'s run is stopped, as `pandra session stop` stops it.
fn stop_screen(session: &Named) -> ConfirmScreen {
    let id = session.id;
    let question = format!(
        "Stop the run of {} ({}, {})?",
        id.short(),
        cell(&session.agent),
        cell(&session.workspace)
    );
    ConfirmScreen::new(
        "Stop".to_owned(),
        question,
        Box::new(move || {
            Job::new(move |cx| async move {
                let stopped = session_stop(
                    &cx,
                    StopSessionsRequest {
                        sessions: vec![id.to_string()],
                    },
                )
                .await;
                Ok(Changed(stopped.map(|document| {
                    document
                        .stopped
                        .iter()
                        .map(stopped_line)
                        .collect::<Vec<_>>()
                        .join("\n")
                })))
            })
        }),
    )
}

/// What `pandra session stop` says of a session it handled.
fn stopped_line(stopped: &StoppedSession) -> String {
    match stopped.run_id {
        Some(_) => format!("Stopped session {}", stopped.session_id),
        None => format!("Session {} is not running", stopped.session_id),
    }
}

/// What a prune gave: its outcome, or its error.
struct Pruned(Result<PruneOutcome, OpError>);

impl Failure for Pruned {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// The job of `P`: `session prune`, whose question the question pop-up asks.
fn prune_job() -> Job {
    Job::new(|cx| async move { Ok(Pruned(session_prune_outcome(&cx).await)) })
        .failing::<Pruned>()
        .titled("Prune")
}

/// What the bottom line says once a prune ended, by what it asked and removed.
fn pruned_line(outcome: &PruneOutcome) -> String {
    let quests = match outcome.answer {
        PruneAnswer::Nothing => return "Nothing to remove".to_owned(),
        PruneAnswer::Declined => return "Nothing removed".to_owned(),
        PruneAnswer::Accepted { quests } => quests,
    };
    let counted = |n: usize, noun: &str| {
        (n > 0).then(|| format!("{n} {noun}{}", if n == 1 { "" } else { "s" }))
    };
    let removed: Vec<String> = [
        counted(outcome.document.removed.len(), "session"),
        counted(quests, "quest"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if removed.is_empty() {
        "Nothing removed".to_owned()
    } else {
        format!("Removed {}", removed.join(" and "))
    }
}

/// A session a prune or a removal skipped, and why, in the words of `session prune`.
fn skipped_line(skipped: &SkippedSession) -> String {
    format!(
        "skipped {}: {}",
        skipped.session_id.short(),
        skipped_reason(skipped.reason)
    )
}

/// The warning pop-up of a prune: each session it skipped, then each warning; none without
/// either.
fn pruned_warnings(outcome: &PruneOutcome) -> Option<ErrorView> {
    let document = &outcome.document;
    let problems: Vec<String> = document
        .skipped
        .iter()
        .map(skipped_line)
        .chain(
            document
                .warnings
                .iter()
                .flat_map(|warning| warning_view(warning).lines()),
        )
        .collect();
    // No message, so that even one row opens in a pop-up of its own.
    (!problems.is_empty()).then(|| ErrorView {
        message: String::new(),
        problems,
        steps: Vec::new(),
        tone: Tone::Plain,
    })
}

/// The error pop-up of a prune that failed: the error, then each session it removed and each it
/// skipped before the failure, as `session prune` reports them.
fn prune_error(error: &OpError) -> ErrorView {
    use serde::Deserialize as _;
    let mut view = error_view(error);
    let details = error.to_error_object().details;
    let listed = |key: &str| {
        details
            .as_ref()
            .and_then(|details| details.get(key))
            .cloned()
    };
    let removed: Vec<RemovedSession> = listed("removed")
        .and_then(|removed| Vec::deserialize(removed).ok())
        .unwrap_or_default();
    let skipped: Vec<SkippedSession> = listed("skipped")
        .and_then(|skipped| Vec::deserialize(skipped).ok())
        .unwrap_or_default();
    view.problems.extend(
        removed
            .iter()
            .map(|session| match &session.name {
                Some(name) => format!(
                    "Removed session {} ({})",
                    session.session_id,
                    cell(name.as_str())
                ),
                None => format!("Removed session {}", session.session_id),
            })
            .chain(skipped.iter().map(skipped_line)),
    );
    view
}

/// What a load of the list gives: what each row names.
struct Listing {
    named: Vec<Named>,
    /// The warnings of the listing, such as a record that cannot be read, each its lines.
    warnings: Vec<ErrorView>,
}

/// The Sessions section.
pub(crate) struct Sessions {
    table: Table,
    named: Vec<Named>,
    warnings: Warnings,
    /// The screen mode whose set of columns a row shows, from the panel's width.
    mode: ScreenMode,
    /// What the bottom line says of a prune's skipped sessions, warnings, or error; taken once.
    said: Option<ErrorView>,
    /// What the bottom line says of what a prune removed; taken once.
    pruned: Option<Naming>,
}

impl Sessions {
    pub(crate) fn new() -> Self {
        Self {
            table: Table::panel("No sessions."),
            named: Vec::new(),
            warnings: Warnings::default(),
            mode: ScreenMode::Normal,
            said: None,
            pruned: None,
        }
    }

    /// Shows the sessions with the columns of `mode`.
    fn show_rows(&mut self) {
        let (rows, tones): (Rows, Vec<Vec<Tone>>) = self
            .named
            .iter()
            .map(|named| named.cells(self.mode))
            .unzip();
        self.table.set_cells_toned(rows, tones);
        // The session's agent, after the session in the half and full modes, keeps its end.
        self.table.keep_ends(vec![1]);
    }

    fn selected(&self) -> Option<&Named> {
        self.table
            .selected()
            .and_then(|index| self.named.get(index))
    }
}

impl Screen for Sessions {
    fn title(&self) -> Naming {
        "Sessions".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        if !self.table.typing() {
            keys.extend(SESSION_KEYS);
            keys.extend(
                self.warnings
                    .key_with("Shows the records the listing could not read."),
            );
        }
        keys
    }

    fn unavailable(&self) -> Vec<&'static str> {
        unavailable(self.selected())
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        match self.selected() {
            Some(session) => session_command(key, session.id),
            None => (key == "P").then(|| vec!["session".to_owned(), "prune".to_owned()]),
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.table.draw(frame, area, styles);
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        self.table.click(column, row)
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.table.handle(key) {
            return Action::None;
        }
        if let Some(screen) = self.warnings.opened(key) {
            return Action::Push(screen);
        }
        if key.code == KeyCode::Char('P') {
            return Action::Run(prune_job());
        }
        let Some(session) = self.selected() else {
            return Action::None;
        };
        session_key(key, session).unwrap_or(Action::None)
    }

    fn paste(&mut self, text: &str) {
        self.table.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<Pruned>(output) {
            Ok(pruned) => {
                match pruned.0 {
                    Ok(outcome) => {
                        self.pruned = Some(pruned_line(&outcome).into());
                        self.said = pruned_warnings(&outcome);
                    }
                    Err(error) => self.said = Some(prune_error(&error)),
                }
                return;
            }
            Err(output) => output,
        };
        match value::<Listing>(output) {
            Ok(listing) => {
                self.named = listing.named;
                self.warnings.set(listing.warnings);
                self.show_rows();
            }
            Err(lines) => self.table.set_failed(lines),
        }
    }

    fn said(&mut self) -> Option<ErrorView> {
        self.said.take().or_else(|| self.warnings.said())
    }

    fn noticed(&mut self) -> Option<Naming> {
        self.pruned.take()
    }

    fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
        // A load's error stays in place of the rows it replaced.
        if !self.table.failed() {
            self.show_rows();
        }
    }

    fn reload(&self) -> Option<Job> {
        Some(Job::new(|cx| async move {
            usable(&cx)?;
            let document = session_ls(
                &cx,
                ListRequest {
                    all: ListScope::All,
                },
            )
            .await?;
            let now = cx.clock().now();
            // Each agent by its identity's last segment, with more where two meet.
            let shortened: Vec<(&str, &str)> = document
                .sessions
                .iter()
                .map(|session| {
                    let agent = session.agent.as_str();
                    let last = agent.rsplit('/').find(|segment| !segment.is_empty());
                    (last.unwrap_or(agent), agent)
                })
                .collect();
            let agent_names = crate::names::short_names(&shortened);
            let named = document
                .sessions
                .into_iter()
                .zip(agent_names)
                .map(|(session, agent_name)| Named {
                    agent_name,
                    ago: pandra_ops::short_time(&session.updated_at, now),
                    harness: session.harness,
                    last_run: session.last_run_outcome,
                    title: session
                        .name
                        .as_ref()
                        .map_or_else(|| session.session_id.short(), |name| cell(name.as_str())),
                    id: session.session_id,
                    agent: session.agent,
                    workspace: session.workspace,
                    status: session.state,
                    updated: session.updated_at,
                })
                .collect();
            let warnings = document.warnings.iter().map(warning_view).collect();
            Ok(Listing { named, warnings })
        }))
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }

    fn item(&self) -> Option<Item> {
        if let Some(error) = error_item(&self.table) {
            return Some(error);
        }
        self.selected().cloned().map(Item::Session)
    }

    fn copied(&self) -> Option<String> {
        self.selected().map(|session| session.id.to_string())
    }

    fn select_item(&mut self, id: &ItemId) -> bool {
        let ItemId::Session(session) = id else {
            return false;
        };
        match self.named.iter().position(|named| named.id == *session) {
            Some(index) => {
                self.table.select(index);
                true
            }
            None => false,
        }
    }

    fn position(&self) -> Option<(usize, usize)> {
        self.table.position()
    }

    fn rows(&self) -> usize {
        self.table.rows()
    }

    fn filter(&self) -> Option<&Typed> {
        self.table.filter()
    }
}

/// A session's screen: the fields `pandra session inspect` shows, its `Agent`, `Target`, and
/// `Harness` rows links to the parts the panels list.
pub(crate) struct SessionScreen {
    session: Named,
    table: Table,
    /// What each row holds: a value, a part it names, or a heading.
    kinds: Vec<RowKind>,
    /// What the panels' last loads listed, which decides whether a row's part can be opened.
    known: Known,
}

impl SessionScreen {
    pub(crate) fn new(session: Named) -> Self {
        Self {
            session,
            table: Table::new(&[], "Loading..."),
            kinds: Vec::new(),
            known: Known::default(),
        }
    }

    /// What Enter on the selected row opens: the part it names, when a panel lists it.
    fn link(&self) -> Option<Open> {
        self.link_at(self.table.selected()?)
    }

    /// Underlines the rows whose part a panel lists, which Enter opens.
    fn mark_links(&mut self) {
        let links = (0..self.kinds.len())
            .map(|index| self.link_at(index).is_some())
            .collect();
        self.table.set_links(links);
    }

    /// What Enter on the row `index` opens.
    fn link_at(&self, index: usize) -> Option<Open> {
        let known = &self.known;
        let RowKind::Link(link) = self.kinds.get(index)? else {
            return None;
        };
        match link {
            SessionLink::Agent(identity) => known
                .agents
                .iter()
                .any(|agent| agent.identity == *identity)
                .then(|| Open::Identity(identity.clone())),
            SessionLink::Target(name) => known.targets.contains(name).then(|| Open::Part {
                kind: PartKind::Target,
                name: name.clone(),
                opener: None,
            }),
            SessionLink::Harness(kind) => known
                .harnesses
                .iter()
                .any(|row| row.kind == *kind)
                .then_some(Open::Harness(*kind)),
        }
    }
}

impl Screen for SessionScreen {
    fn title(&self) -> Naming {
        self.session.id.short().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        let mut keys = self.table.keys();
        keys.extend(SESSION_KEYS);
        keys.push(U_UNSET);
        keys
    }

    fn unavailable(&self) -> Vec<&'static str> {
        let mut keys = unavailable(Some(&self.session));
        keys.push(U_UNSET.key);
        keys
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        session_command(key, self.session.id)
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.table.draw(frame, area, styles);
    }

    fn click(&mut self, _area: Rect, column: u16, row: u16) -> Click {
        self.table.click(column, row)
    }

    fn copied(&self) -> Option<String> {
        match self.kinds.get(self.table.selected()?)? {
            RowKind::Link(SessionLink::Agent(name) | SessionLink::Target(name)) => Some(cell(name)),
            RowKind::Link(SessionLink::Harness(kind)) => Some(kind.to_string()),
            RowKind::Heading => None,
            RowKind::Value => self.table.selected_value(),
        }
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.table.handle(key) {
            return Action::None;
        }
        match key.code {
            KeyCode::Enter => self.link().map_or(Action::None, Action::Open),
            // A session's fields hold no key of the file.
            KeyCode::Char('U') => Action::Say(NOTHING_TO_UNSET.to_owned()),
            _ => session_key(key, &self.session).unwrap_or(Action::Unhandled),
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        match value::<Details>(output) {
            Ok(details) => {
                self.kinds = details.kinds;
                self.table.set_toned(details.rows, details.tones);
                self.mark_links();
            }
            Err(lines) => self.table.set_failed(lines),
        }
    }

    fn reload(&self) -> Option<Job> {
        let id = self.session.id;
        Some(Job::new(move |cx| async move {
            usable(&cx)?;
            let document = session_inspect(
                &cx,
                InspectSessionsRequest {
                    sessions: vec![id.to_string()],
                    run: None,
                },
            )
            .await?;
            // The listing's warnings, such as a record that cannot be read, come first.
            let rows: Rows = document
                .warnings
                .iter()
                .flat_map(|warning| warning_view(warning).lines())
                .map(|line| vec!["Warning".to_owned(), line])
                .collect();
            let mut details = Details {
                tones: vec![Tone::Plain; rows.len()],
                kinds: vec![RowKind::Value; rows.len()],
                rows,
            };
            for session in &document.sessions {
                let shown = session_rows(session);
                details.rows.extend(shown.rows);
                details.tones.extend(shown.tones);
                details.kinds.extend(shown.kinds);
            }
            Ok(details)
        }))
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        // The status the panel read last decides what `x` does.
        if let Item::Session(named) = item
            && named.id == self.session.id
        {
            self.session = named.clone();
        }
        false
    }

    fn learn(&mut self, known: &Known) {
        self.known.clone_from(known);
        self.mark_links();
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }
}
