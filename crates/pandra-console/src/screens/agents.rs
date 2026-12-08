//! The Agents panel: one row per stored reference or local name, as `pandra agent list` has,
//! after a row for the local project of the console's directory, in two columns: the agent and its state, whether it needs
//! approval, how many gaps its configuration has, or that it is approved, with the columns the
//! screen mode adds. `s`, `r`, and `d` set up, run, and dry-run the selected agent, from the panel
//! and from its tree alike, and `x` removes it from the store.

#[cfg(test)]
mod tests;

mod choice;
mod removal;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use pandra_ops::{
    AgentRemoveRequest, BuiltProject, Context, Force, LockfileMode, OpError, agent_ls, agent_rm,
    build_project, built_readiness, force_overrides, is_configuration_gap, selected_package_digest,
};
use pandra_package::Digest;
use pandra_protocol::{
    AgentEntry, AgentReference, AgentRemoveDocument, HeldByKind, Issue, IssueCode, Reference,
    RemovedReference,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use crate::HandoffCommand;
use crate::item::{Item, ItemId, Known};
use crate::jobs::{Job, JobOutput, value};
use crate::layout::ScreenMode;
use crate::list::{Rows, Table, Warnings};
use crate::mouse::Click;
use crate::ready::AgentReady;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::agent::run_key;
use crate::screens::common::error_item;
use crate::screens::confirm::{Changed, ConfirmScreen, MakeJob, OnRefusal};
use crate::screens::message::NoticeScreen;
use crate::screens::pull::PullScreen;
use crate::screens::setup::SetupScreen;
use crate::sections::usable;
use crate::style::{Styles, Tone, row_tones};
use crate::text::{ErrorView, Naming, cell, error_view, warning_view};
use crate::widgets::typed::Typed;

/// The size and modification time of a project's `pandra.toml` and `pandra.lock`, which say
/// whether the project must be built again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    definition: Option<(SystemTime, u64)>,
    lockfile: Option<(SystemTime, u64)>,
}

impl Fingerprint {
    /// The project's in `dir`, or `None` when `dir` holds no `pandra.toml`.
    fn of(dir: &Path) -> Option<Self> {
        let stamp = |name: &str| {
            let metadata = fs::metadata(dir.join(name)).ok()?;
            Some((metadata.modified().ok()?, metadata.len()))
        };
        let definition = stamp("pandra.toml")?;
        Some(Self {
            definition: Some(definition),
            lockfile: stamp("pandra.lock"),
        })
    }
}

/// The local project as its last build left it, which a load reads the configuration against
/// again without building it, or `None` when it did not build.
type Build = (Fingerprint, Option<Arc<BuiltProject>>);

/// What Enter on a row opens.
#[derive(Debug, Clone)]
enum Opens {
    /// The agent's screen, by the reference a command takes.
    Agent(String),
    /// The lines of the error its build gave.
    Error(ErrorView),
}

/// A row of the list and what it opens.
#[derive(Debug, Clone)]
pub(crate) struct AgentRow {
    /// The agent and its state, escaped.
    cells: Vec<String>,
    /// The agent's identity, which a `Used by` row names it by; empty on the local project's.
    identity: String,
    /// Whether its revision is the one its identity alone selects, as `config show --agent
    /// IDENTITY` reads it.
    selects: bool,
    tone: Tone,
    opens: Opens,
    /// What changes when the agent's package or its state does: its state and its digest, or its
    /// project's files.
    mark: String,
    /// The harness a run would use, as `agent list` gives it, escaped; empty where it gives none.
    harness: String,
    /// The reference's `REF` label, blank for a local name, and the agent's origin, its identity
    /// without its last segment or `local` for a local name, each escaped; both blank on the
    /// local project's row.
    label: String,
    origin: String,
}

impl AgentRow {
    /// The row of `held`, a reference or local name of `entry`, named `name`; not the one its
    /// identity alone selects until the listing says so.
    fn stored(entry: &AgentEntry, held: &AgentReference, name: &str) -> Self {
        let state = state(&entry.blockers);
        let local = held.held_by == HeldByKind::LocalName;
        let origin = match entry.agent.trim_end_matches('/').rsplit_once('/') {
            _ if local => "local",
            Some((origin, _)) => origin.trim_end_matches('/'),
            None => "",
        };
        Self {
            cells: vec![cell(name), state.clone()],
            identity: entry.agent.clone(),
            selects: false,
            tone: tone(&state),
            opens: Opens::Agent(held.reference.clone()),
            mark: format!("{state} {}", entry.package_digest),
            harness: entry.harness.as_deref().map_or_else(String::new, cell),
            label: if local {
                String::new()
            } else {
                cell(&held.label)
            },
            origin: cell(origin),
        }
    }

    /// Its cells in `mode`, escaped: the agent, its harness in the half and full modes, its ref
    /// and its origin in the full mode, then its state.
    fn shown(&self, mode: ScreenMode) -> Vec<String> {
        let mut cells = vec![self.cells[0].clone()];
        if mode != ScreenMode::Normal {
            cells.push(self.harness.clone());
        }
        if mode == ScreenMode::Full {
            cells.push(self.label.clone());
            cells.push(self.origin.clone());
        }
        cells.extend(self.cells.get(1).cloned());
        cells
    }
}

/// The local project's row as its last build left it.
#[derive(Debug, Clone)]
struct Local {
    fingerprint: Fingerprint,
    built: Option<Arc<BuiltProject>>,
    row: AgentRow,
}

/// What a load of the list gives.
struct Listing {
    stored: Vec<AgentRow>,
    /// The warnings of `agent list`, such as a store record it left out.
    warnings: Vec<ErrorView>,
    /// The local project's row: `None` when the directory holds no `pandra.toml`, and the previous
    /// row when the project has not changed since it was built.
    local: LocalLoad,
}

enum LocalLoad {
    None,
    /// A project that did not build, unchanged since.
    Unchanged,
    /// The row read again, from a build of the project or from its last one.
    Read(Box<Local>),
}

/// The Agents section.
pub(crate) struct Agents {
    table: Table,
    local: Option<Local>,
    stored: Vec<AgentRow>,
    /// Whether the next load builds the local project whatever its files say, as after `g` or a
    /// command the console handed the terminal to.
    rebuild: bool,
    /// The screen mode whose set of columns a row shows, from the panel's width.
    mode: ScreenMode,
    warnings: Warnings,
}

impl Agents {
    pub(crate) fn new() -> Self {
        Self {
            table: Table::panel("No agents."),
            local: None,
            stored: Vec::new(),
            rebuild: false,
            mode: ScreenMode::Normal,
            warnings: Warnings::default(),
        }
    }

    /// Shows the rows with the columns of `mode`.
    fn show_rows(&mut self) {
        let rows: Rows = self.rows().map(|row| row.shown(self.mode)).collect();
        let tones = rows
            .iter()
            .zip(self.rows())
            .map(|(cells, row)| row_tones(cells.len(), row.tone))
            .collect();
        self.table.set_cells_toned(rows, tones);
        // The agent's name, and in the full mode its ref and its origin, keep their end.
        self.table.keep_ends(vec![0, 2, 3]);
    }

    /// The rows in the order shown: the local project's first.
    fn rows(&self) -> impl Iterator<Item = &AgentRow> {
        self.local
            .iter()
            .map(|local| &local.row)
            .chain(&self.stored)
    }
}

impl Screen for Agents {
    fn title(&self) -> Naming {
        "Agents".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        if self.table.typing() {
            return self.table.keys();
        }
        let mut keys = vec![
            KeyHint::new(
                "enter",
                "open",
                "Open the agent's parts",
                "Focuses the main pane on the agent's parts, where Enter opens a part.",
            ),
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
            KeyHint::new(
                "p",
                "pull",
                "Pull an agent",
                "Asks for a reference, pulls the agent, and asks to approve it.",
            ),
            KeyHint::new(
                "x",
                "remove",
                "Remove this agent",
                "Asks to confirm, then removes the reference or local name from the store; when nothing of the agent stays, it can remove the agent's settings too.",
            ),
        ];
        // An error in place of the rows hides the project's row, whose build is kept.
        if self.local.is_some() && !self.table.failed() {
            keys.push(KeyHint::new(
                "g",
                "build again",
                "Build the project again",
                "Builds the project of this directory again, as a run builds it.",
            ));
        }
        keys.extend(self.warnings.key());
        keys
    }

    fn command(&self, key: &str) -> Option<Vec<String>> {
        if key == "p" {
            return Some(vec!["pull".to_owned(), "AGENT".to_owned()]);
        }
        let row = self
            .table
            .selected()
            .and_then(|index| self.rows().nth(index))?;
        let Opens::Agent(reference) = &row.opens else {
            return None;
        };
        if key == "x" {
            return Some(vec![
                "agent".to_owned(),
                "remove".to_owned(),
                reference.clone(),
            ]);
        }
        command_of(key, reference)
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
        match key.code {
            KeyCode::Char('p') => Action::Push(Box::new(PullScreen::new())),
            KeyCode::Char('g') => {
                self.rebuild = true;
                Action::Reload
            }
            KeyCode::Char('x') => {
                let index = self.table.selected();
                // The local project's row, the first, whether it built or not.
                if self.local.is_some() && index == Some(0) {
                    return Action::Say("The local project is not in the store".to_owned());
                }
                match index.and_then(|index| self.rows().nth(index)) {
                    Some(AgentRow {
                        opens: Opens::Agent(reference),
                        identity,
                        ..
                    }) => Action::Push(Box::new(removal::Probe::new(reference, identity))),
                    _ => Action::None,
                }
            }
            _ => match self
                .table
                .selected()
                .and_then(|index| self.rows().nth(index))
            {
                Some(row) => agent_key(key, row),
                None => Action::None,
            },
        }
    }

    fn paste(&mut self, text: &str) {
        self.table.paste(text);
    }

    fn loaded(&mut self, output: JobOutput) {
        let listing = match value::<Listing>(output) {
            Ok(listing) => listing,
            Err(lines) => {
                self.table.set_failed(lines);
                return;
            }
        };
        self.stored = listing.stored;
        self.warnings.set(listing.warnings);
        match listing.local {
            LocalLoad::None => self.local = None,
            LocalLoad::Unchanged => {}
            LocalLoad::Read(local) => {
                self.local = Some(*local);
                self.rebuild = false;
            }
        }
        self.show_rows();
    }

    fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
        // A load's error stays in place of the rows it replaced.
        if !self.table.failed() {
            self.show_rows();
        }
    }

    fn said(&mut self) -> Option<ErrorView> {
        self.warnings.said()
    }

    fn reload(&self) -> Option<Job> {
        let previous: Option<Build> = (!self.rebuild)
            .then(|| {
                self.local
                    .as_ref()
                    .map(|local| (local.fingerprint, local.built.clone()))
            })
            .flatten();
        Some(Job::new(
            move |cx| async move { listing(&cx, previous).await },
        ))
    }

    fn handed_back(&mut self) {
        self.rebuild = true;
    }

    fn typing(&self) -> bool {
        self.table.typing()
    }

    fn item(&self) -> Option<Item> {
        if let Some(error) = error_item(&self.table) {
            return Some(error);
        }
        let row = self
            .table
            .selected()
            .and_then(|index| self.rows().nth(index))?;
        let title = row.cells[0].clone();
        Some(match &row.opens {
            Opens::Agent(reference) => Item::Agent {
                reference: reference.clone(),
                title,
                mark: row.mark.clone(),
            },
            Opens::Error(error) => Item::Error {
                title,
                error: error.clone(),
            },
        })
    }

    fn copied(&self) -> Option<String> {
        let row = self
            .table
            .selected()
            .and_then(|index| self.rows().nth(index))?;
        match &row.opens {
            Opens::Agent(reference) => Some(cell(reference)),
            Opens::Error(_) => None,
        }
    }

    fn select_item(&mut self, id: &ItemId) -> bool {
        let rows: Vec<&AgentRow> = self.rows().collect();
        let held = |wanted: &String| {
            rows.iter().position(
                |row| matches!(&row.opens, Opens::Agent(reference) if reference == wanted),
            )
        };
        let index = match id {
            // A row the user selected stays selected, even where its reference is spelled as an
            // identity whose selector chooses another revision, such as a Git default branch's.
            ItemId::Agent(wanted) => held(wanted),
            // An identity selects only the revision its selector chooses; a name that no stored
            // agent has, such as a local project's directory, is the reference a row holds.
            ItemId::Identity(wanted) => {
                if rows.iter().any(|row| row.identity == *wanted) {
                    rows.iter()
                        .position(|row| row.identity == *wanted && row.selects)
                } else {
                    held(wanted)
                }
            }
            _ => return false,
        };
        let Some(index) = index else {
            return false;
        };
        self.table.select(index);
        true
    }

    fn position(&self) -> Option<(usize, usize)> {
        self.table.position()
    }

    fn rows(&self) -> usize {
        self.table.rows()
    }

    fn known(&self, known: &mut Known) {
        known.project = self.local.as_ref().and_then(|local| local.built.clone());
        known.agents = self
            .rows()
            .filter_map(|row| match &row.opens {
                Opens::Agent(reference) => Some(AgentReady {
                    reference: reference.clone(),
                    identity: row.identity.clone(),
                    title: row.cells[0].clone(),
                    ready: row.cells[1] == "ready",
                }),
                Opens::Error(_) => None,
            })
            .collect();
    }

    fn filter(&self) -> Option<&Typed> {
        self.table.filter()
    }
}

/// Whether `identity`, as `agent list` names an agent, is an OCI or Git identity, whose packages
/// `--agent` selects among.
fn is_remote(identity: &str) -> bool {
    matches!(
        Reference::parse(identity),
        Ok(Reference::Oci(_) | Reference::Git(_))
    )
}

/// Reads the list: `agent list` and the selected targets of its agents once each, and the local
/// project's row from the configuration as it is now, building the project only when its files
/// changed since `previous`, its last build.
async fn listing(cx: &Context, previous: Option<Build>) -> Result<Listing, OpError> {
    // A file that cannot be used is shown as every panel shows it.
    usable(cx)?;
    let document = agent_ls(cx, pandra_ops::ListScope::Held).await?;
    // The revision each remote identity selects, as `config show --agent IDENTITY` reads it;
    // `None` when the selector refuses, as for an installed version beside a pin of the current
    // directory's guild or a package only another directory pins, so that no row stands for the
    // identity and the tree of a link by the identity shows the selector's error. A local name
    // holds one package, the one its row lists, so it is not looked up again.
    let mut selected: BTreeMap<&str, Option<Digest>> = BTreeMap::new();
    for entry in &document.agents {
        let identity = entry.agent.as_str();
        if is_remote(identity) {
            selected
                .entry(identity)
                .or_insert_with(|| selected_package_digest(cx, identity).ok());
        }
    }
    // Each row's short name among the panel's rows and the local project's mark, which stays, so
    // that a stored row never reads as the local project.
    let fingerprint = Fingerprint::of(cx.current_dir());
    let mark = fingerprint.as_ref().map(|_| local_name(cx));
    let names: Vec<(&str, &str)> = document
        .agents
        .iter()
        .flat_map(|entry| {
            entry
                .references
                .iter()
                .map(|_| (entry.name.as_str(), entry.agent.as_str()))
        })
        .chain(mark.as_deref().map(|mark| (mark, mark)))
        .collect();
    let mut names = crate::names::short_names(&names).into_iter();
    let mut stored = Vec::new();
    for entry in &document.agents {
        let selects = selected
            .get(entry.agent.as_str())
            .is_none_or(|chosen| *chosen == Some(entry.package_digest));
        for held in &entry.references {
            let mut name = names.next().unwrap_or_default();
            // A name shaped as the mark is cut as the mark is, so it shows the whole identity,
            // whose end-kept cut starts with `…`.
            if name.starts_with(crate::list::LOCAL.0) {
                name.clone_from(&entry.agent);
            }
            let mut row = AgentRow::stored(entry, held, &name);
            row.selects = selects;
            stored.push(row);
        }
    }
    let local = match (fingerprint, previous) {
        (None, _) => LocalLoad::None,
        // The configuration may have changed: the row is read again, from the last build.
        (Some(fingerprint), Some((last, Some(built)))) if fingerprint == last => {
            let row = local_row(cx, Ok(&built));
            LocalLoad::Read(Box::new(Local {
                fingerprint,
                built: Some(built),
                row,
            }))
        }
        (Some(fingerprint), Some((last, None))) if fingerprint == last => LocalLoad::Unchanged,
        (Some(fingerprint), _) => {
            let built = build_project(cx, cx.current_dir(), LockfileMode::Frozen)
                .await
                .map(Arc::new);
            let row = local_row(cx, built.as_ref());
            LocalLoad::Read(Box::new(Local {
                fingerprint,
                built: built.ok(),
                row,
            }))
        }
    };
    // Escaped by the operation.
    let warnings = document.warnings.iter().map(warning_view).collect();
    Ok(Listing {
        stored,
        warnings,
        local,
    })
}

/// The local project's name, `. (DIR)` with the last segment of its directory, unescaped.
fn local_name(cx: &Context) -> String {
    let dir = cx.current_dir();
    let last = dir.file_name().map_or_else(|| dir.as_os_str(), |last| last);
    format!(". ({})", last.to_string_lossy())
}

/// The local project's row from `built`, its build, as `config show --agent .` shows it, named
/// `. (DIR)` with the last segment of its directory.
fn local_row(cx: &Context, built: Result<&Arc<BuiltProject>, &OpError>) -> AgentRow {
    let name = cell(&local_name(cx));
    let failed = |name: String, error: &OpError| AgentRow {
        cells: vec![name, "error".to_owned()],
        identity: String::new(),
        selects: false,
        tone: Tone::Failed,
        opens: Opens::Error(error_view(error)),
        mark: String::new(),
        harness: String::new(),
        label: String::new(),
        origin: String::new(),
    };
    // A local project needs no approval; the rest is `agent list`'s check, run on its build.
    let readiness = match built.map(|built| built_readiness(cx, built)) {
        Ok(Ok(readiness)) => readiness,
        Ok(Err(error)) => return failed(name, &error),
        Err(error) => return failed(name, error),
    };
    let state = state(&readiness.blockers);
    // Its build's digest, which `g` can change while its files keep their size and time.
    let digest = built.map_or_default(|built| built.artifact.digest().to_string());
    AgentRow {
        tone: tone(&state),
        mark: format!("{state} {digest}"),
        cells: vec![name, state],
        identity: String::new(),
        selects: false,
        opens: Opens::Agent(".".to_owned()),
        harness: readiness.harness.as_deref().map_or_else(String::new, cell),
        label: String::new(),
        origin: String::new(),
    }
}

/// What `s`, `r`, and `d` do for the agent of `row`: its setup, its run after the check, and
/// its dry run.
pub(crate) fn agent_key(key: KeyEvent, row: &AgentRow) -> Action {
    let Opens::Agent(reference) = &row.opens else {
        return Action::None;
    };
    keys_of(key, reference, &row.cells[0]).unwrap_or(Action::None)
}

/// The yes or no question of removing the stored agent `reference` as `pandra agent remove`
/// does, for a removal that leaves no settings to ask about.
fn confirm_removal(reference: &str) -> Box<dyn crate::screen::Screen> {
    let input = reference.to_owned();
    let asked = input.clone();
    Box::new(
        ConfirmScreen::new(
            "Remove",
            format!("Remove {}?", cell(reference)),
            Box::new(move || remove_job(input.clone(), Force::No, None)),
        )
        .on_refusal(Box::new(move |error| {
            let input = asked.clone();
            refused(
                error,
                Box::new(move || remove_job(input.clone(), Force::Yes, None)),
                Box::new(|error| removal_error(error, &removed_before(error))),
            )
        })),
    )
}

/// The pop-up a refusal `error` of a removal opens: for one that `--force` overrides, the refusal
/// and its step, then whether to remove it anyway, which runs the job `forced` makes, whose own
/// refusal opens what `on_refusal` makes; for any other, the error pop-up.
fn refused(
    error: &OpError,
    forced: MakeJob,
    on_refusal: OnRefusal,
) -> Box<dyn crate::screen::Screen> {
    let removed = removed_before(error);
    // A refusal after other removals is no question: those are reported.
    if !force_overrides(error) || !removed.is_empty() {
        return removal_error(error, &removed);
    }
    let view = error_view(error);
    let context = ErrorView {
        message: view.message,
        problems: view
            .steps
            .first()
            .map(|step| step.description.clone())
            .into_iter()
            .collect(),
        steps: Vec::new(),
        tone: Tone::Plain,
    };
    Box::new(choice::ChoiceScreen::force(&context, forced, on_refusal))
}

/// The references and local names a removal that failed had removed, which its error carries in
/// its details, as `agent remove` reports them.
fn removed_before(error: &OpError) -> Vec<RemovedReference> {
    use serde::Deserialize as _;
    error
        .to_error_object()
        .details
        .and_then(|details| details.get("removed").cloned())
        .and_then(|removed| Vec::deserialize(removed).ok())
        .unwrap_or_default()
}

/// The error pop-up of a removal that failed, with each of `removed`, what it removed before.
fn removal_error(error: &OpError, removed: &[RemovedReference]) -> Box<dyn crate::screen::Screen> {
    let mut view = error_view(error);
    view.problems.extend(removed_lines(removed));
    Box::new(NoticeScreen::error(view))
}

/// The job of `agent remove REFERENCE`, forced or not, which says what it removed, and, when its
/// settings stay in the file `stay`, that they stay.
fn remove_job(reference: String, force: Force, stay: Option<String>) -> Job {
    Job::new(move |cx| async move {
        let removed = agent_rm(
            &cx,
            AgentRemoveRequest {
                references: vec![reference],
                force,
            },
        )
        .await;
        Ok(Changed(removed.map(|document| {
            let text = removed_text(&document);
            match stay {
                Some(file) => format!("{text}\nIts settings stay in {}.", cell(&file)),
                None => text,
            }
        })))
    })
}

/// What `agent remove` reports: each reference or local name it removed, with its version, and
/// whether its package and its approval went with it, then each warning.
fn removed_text(document: &AgentRemoveDocument) -> String {
    let mut lines = removed_lines(&document.removed);
    lines.extend(
        document
            .warnings
            .iter()
            .flat_map(|warning| warning_view(warning).lines()),
    );
    lines.join("\n")
}

/// A line for each reference or local name in `removed`, with its version and whether its
/// package went with it, and `Removed the approval` under it when its approval went too.
fn removed_lines(removed: &[RemovedReference]) -> Vec<String> {
    let mut lines = Vec::new();
    for removed in removed {
        let version = removed
            .version
            .as_deref()
            .map_or_else(String::new, |version| format!(" {}", cell(version)));
        let deleted = if removed.package_deleted {
            " (package deleted)"
        } else {
            ""
        };
        lines.push(format!(
            "Removed {}{version}{deleted}",
            cell(&removed.reference)
        ));
        if removed.approval_removed.is_some() {
            lines.push("Removed the approval".to_owned());
        }
    }
    lines
}

/// The arguments of the command that `key`, `s`, `r`, or `d`, runs or matches for the agent
/// `reference`: `config setup`, the run a check that finds nothing hands over to, or the dry run.
pub(crate) fn command_of(key: &str, reference: &str) -> Option<Vec<String>> {
    let reference = reference.to_owned();
    match key {
        "s" => Some(vec!["config".to_owned(), "setup".to_owned(), reference]),
        "r" => Some(HandoffCommand::Run { reference }.args()),
        "d" => Some(HandoffCommand::DryRun { reference }.args()),
        _ => None,
    }
}

/// What `s`, `r`, and `d` do for the agent `reference` names, titled `title`, already escaped;
/// `None` for another key. The Agents panel and an agent's tree both act through it, each for the
/// agent it shows.
pub(crate) fn keys_of(key: KeyEvent, reference: &str, title: &str) -> Option<Action> {
    match key.code {
        KeyCode::Char('s') => Some(Action::Push(Box::new(SetupScreen::new(
            reference.to_owned(),
            title.to_owned(),
        )))),
        KeyCode::Char('r' | 'd') => Some(run_key(key, reference)),
        _ => None,
    }
}

/// An agent's state in the panel, from the blockers of `agent list`'s readiness check: `ready`
/// when nothing blocks it, else the first thing to do: its approval, then `N missing` for the gaps in its
/// configuration, then `not ready` for any other blocker.
fn state(blockers: &[Issue]) -> String {
    if blockers.is_empty() {
        return "ready".to_owned();
    }
    match approval(blockers) {
        "approved" => {
            let gaps = blockers
                .iter()
                .filter(|issue| is_configuration_gap(issue.code))
                .count();
            if gaps > 0 {
                format!("{gaps} missing")
            } else {
                "not ready".to_owned()
            }
        }
        waiting => waiting.to_owned(),
    }
}

/// What a state of the panel says, which its color shows: green when the agent can run, red for
/// a project that does not build, and yellow for what waits for the user.
fn tone(state: &str) -> Tone {
    match state {
        "ready" => Tone::Ready,
        "error" => Tone::Failed,
        _ => Tone::Waiting,
    }
}

/// The `APPROVAL` cell of an agent with `blockers`.
pub(crate) fn approval(blockers: &[Issue]) -> &'static str {
    let has = |code| blockers.iter().any(|issue| issue.code == code);
    if has(IssueCode::PackageNotApproved) {
        "needs approval"
    } else if has(IssueCode::PackageChanged) {
        "changed"
    } else {
        "approved"
    }
}
