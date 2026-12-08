//! The save screen: what a list of changes would write, in the words of the parts, and the
//! commands that make the same change, shown before anything is written; Enter saves what it
//! showed, after an allowance's `Allow it?` only on `Allow`, and a file that changed meanwhile is
//! checked again instead.

use std::cell::RefCell;

use pandra_ops::{
    ApplyMode, ApplyOutcome, ApplyRequest, ChangeGroup, ConfigChange, ConfirmDefault, Context,
    OpError, Preview, Reviewed, SecretSetRequest, StoreChoice, absolute_path, config_apply,
};
use pandra_package::{Escaped, ShownCommand};
use pandra_protocol::{ErrorCode, Issue};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::jobs::{Job, JobOutput};
use crate::list::draw_error;
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::{Scroll, modal_body, modal_height, take_output};
use crate::style::Styles;
use crate::text::{ErrorView, Naming, cell, error_view, hanging, warning_view, width, wrap_words};
use crate::widgets::question::allowance_lines;
use crate::widgets::question::pair::{self, Labels, Pair};
use crate::widgets::question::zones::Checklist;

/// What the save screen says when the file changed between its preview and Enter.
pub(crate) const CHANGED: &str = "The configuration file changed; this is what the save writes now";

/// The result of a check of a list, for the screen that asked for it.
pub(crate) struct Checked(pub(crate) Result<ApplyOutcome, OpError>);

/// The result of a save of a list: the warnings of what it registered, or its error.
pub(crate) struct Saved(pub(crate) Result<Vec<Issue>, OpError>);

impl crate::jobs::Failure for Saved {
    fn failure(&self) -> Option<&OpError> {
        self.0.as_ref().err()
    }
}

/// The job that checks `changes`, giving [`Checked`].
pub(crate) fn check_job(changes: Vec<ConfigChange>) -> Job {
    Job::new(move |cx| async move {
        let checked = config_apply(
            &cx,
            ApplyRequest {
                changes: resolved(&cx, changes),
                mode: ApplyMode::Check,
                expected: None,
            },
        )
        .await;
        Ok(Checked(checked))
    })
}

/// The job that saves `changes` held to what their check showed, giving [`Saved`].
pub(crate) fn save_job(changes: Vec<ConfigChange>, reviewed: Reviewed) -> Job {
    Job::new(move |cx| async move {
        let saved = config_apply(
            &cx,
            ApplyRequest {
                changes: resolved(&cx, changes),
                mode: ApplyMode::Save,
                expected: Some(reviewed),
            },
        )
        .await;
        Ok(Saved(saved.map(|outcome| outcome.warnings)))
    })
    .failing::<Saved>()
}

/// `changes` with each File source's path as `config secret set --file` reads it: `~/` under
/// the home directory, and a relative path under the context's current directory.
fn resolved(cx: &Context, mut changes: Vec<ConfigChange>) -> Vec<ConfigChange> {
    for change in &mut changes {
        if let ConfigChange::SecretSet(SecretSetRequest {
            store: Some(StoreChoice::File { path }),
            ..
        }) = change
        {
            *path = absolute_path(cx, path);
        }
    }
    changes
}

/// What saves the list, as its preview decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Confirm {
    /// Enter, for a list that allows no MCP server.
    Enter,
    /// Enter on `Allow` at `Allow it?`, for a list that allows a server to receive its values: the
    /// allowance screen, whose default is no.
    Allow,
}

/// What a key did on the save screen.
pub(crate) enum SaveKey {
    None,
    /// Escape: back to what made the changes, writing nothing.
    Back,
    /// Save what the preview showed.
    Save(Reviewed),
}

/// How a save ended.
pub(crate) enum Ended {
    /// It was written, with what the console says: `Saved`, then each warning with its steps.
    Saved(Vec<ErrorView>),
    /// The file changed since the preview: it is checked again.
    Again,
    /// It was refused, with the lines that say why; nothing was written.
    Refused(ErrorView),
}

/// Where the save screen is.
enum State {
    /// The check runs.
    Checking,
    /// The preview is shown.
    Shown(Box<Preview>),
    /// The save runs.
    Saving(Box<Preview>),
}

/// The save screen of a list of changes, which its owner checks and saves.
pub(crate) struct Save {
    confirm: Confirm,
    /// The choices of an allowance's `Allow it?`.
    pair: Pair,
    state: State,
    /// Shown above the preview: why it is shown again.
    note: Option<&'static str>,
    /// Shown above the preview: how far the change reaches.
    reach: Option<String>,
    /// Drawn on top, above a rule: the checklist of the fix whose step it saves.
    checklist: Option<Checklist>,
    /// How many lines the preview is scrolled down, clamped to its last line as it is drawn.
    scroll: Scroll,
    /// The lines last built and the width they were built for, so a redraw lays them out again
    /// only when the width or the state changed.
    built: RefCell<Option<(u16, Vec<Line<'static>>)>>,
}

impl Save {
    /// A save screen whose check is about to start, saved with Enter until its preview allows an
    /// MCP server, which `Allow it?` saves.
    pub(crate) fn new() -> Self {
        Self {
            confirm: Confirm::Enter,
            pair: Pair::new(Labels::Allow, ConfirmDefault::No),
            state: State::Checking,
            note: None,
            reach: None,
            checklist: None,
            scroll: Scroll::default(),
            built: RefCell::new(None),
        }
    }

    /// The save screen, saying `reach` above its preview, such as how many agents it reaches.
    pub(crate) fn reaching(self, reach: String) -> Self {
        Self {
            reach: Some(reach),
            ..self
        }
    }

    /// The save screen, as a step of a fix whose `checklist` it draws on top.
    pub(crate) fn with_checklist(self, checklist: Checklist) -> Self {
        Self {
            checklist: Some(checklist),
            ..self
        }
    }

    /// Whether its check runs, which its owner's load starts.
    pub(crate) fn checking(&self) -> bool {
        matches!(self.state, State::Checking)
    }

    /// Takes the check's result: the preview, or the lines of its refusal.
    pub(crate) fn checked(&mut self, checked: Checked) -> Result<(), ErrorView> {
        self.built.get_mut().take();
        let preview = checked
            .0
            .map_err(|error| error_view(&error))?
            .preview
            .ok_or_else(|| ErrorView::failed("the check gave no preview"))?;
        self.confirm = if preview.reviewed.servers.is_empty() {
            Confirm::Enter
        } else {
            Confirm::Allow
        };
        self.state = State::Shown(Box::new(preview));
        self.scroll.reset();
        // A preview shown again, such as after the file changed, is asked about anew, so an
        // `Allow` selected for the last one does not allow what this one shows.
        self.pair = Pair::new(Labels::Allow, ConfirmDefault::No);
        Ok(())
    }

    /// Takes the save's result.
    pub(crate) fn saved(&mut self, saved: Saved) -> Ended {
        self.built.get_mut().take();
        match saved.0 {
            // The warnings arrive escaped by the operation; each keeps its steps, so a command is
            // drawn as one, never wrapped as prose.
            Ok(warnings) => Ended::Saved(
                std::iter::once(ErrorView::notice("Saved"))
                    .chain(warnings.iter().map(warning_view))
                    .collect(),
            ),
            Err(error) if error.code() == ErrorCode::ConfigurationChanged => {
                self.changed_since();
                Ended::Again
            }
            Err(error) => {
                if let State::Saving(preview) = std::mem::replace(&mut self.state, State::Checking)
                {
                    self.state = State::Shown(preview);
                }
                Ended::Refused(error_view(&error))
            }
        }
    }

    /// Checks the list again, saying that the file changed since the preview it showed.
    pub(crate) fn changed_since(&mut self) {
        self.built.get_mut().take();
        self.state = State::Checking;
        self.note = Some(CHANGED);
    }

    /// Takes a key.
    pub(crate) fn handle(&mut self, key: KeyEvent) -> SaveKey {
        // A save that started is waited for: leaving would drop what it says.
        let saving = matches!(self.state, State::Saving(_));
        if self.scroll.handle_keys(key) {
            return SaveKey::None;
        }
        match key.code {
            KeyCode::Esc if !saving => SaveKey::Back,
            _ if saving => SaveKey::None,
            // Only Enter on `Allow` saves; a `y` or an arrow only selects it.
            _ if self.confirm == Confirm::Allow => match self.pair.handle(key) {
                Some(true) => self.start(),
                Some(false) => SaveKey::Back,
                None => SaveKey::None,
            },
            KeyCode::Enter => self.start(),
            _ => SaveKey::None,
        }
    }

    /// Shows the preview again after its save could not start, as when another change runs.
    pub(crate) fn not_started(&mut self) {
        self.built.get_mut().take();
        if matches!(self.state, State::Saving(_))
            && let State::Saving(preview) = std::mem::replace(&mut self.state, State::Checking)
        {
            self.state = State::Shown(preview);
        }
    }

    /// Starts the save of what the preview shows, once it shows one.
    fn start(&mut self) -> SaveKey {
        self.built.get_mut().take();
        match std::mem::replace(&mut self.state, State::Checking) {
            State::Shown(preview) => {
                let reviewed = preview.reviewed.clone();
                self.state = State::Saving(preview);
                SaveKey::Save(reviewed)
            }
            other => {
                self.state = other;
                SaveKey::None
            }
        }
    }

    /// Its keys.
    pub(crate) fn keys(&self) -> Vec<KeyHint> {
        match (&self.state, self.confirm) {
            (State::Shown(_), Confirm::Allow) => vec![
                pair::KEYS[0],
                KeyHint::new(
                    "enter",
                    "confirm",
                    "Confirm",
                    "On Allow, allows the MCP server the values shown and writes the configuration; on Don't allow, goes back without writing anything.",
                ),
                KeyHint::new(
                    "esc",
                    "back",
                    "Go back",
                    "Goes back without writing anything.",
                ),
                KeyHint::new(
                    "↑↓",
                    "scroll",
                    "Scroll",
                    "Moves the text a row, so every change and command can be read.",
                ),
            ],
            (State::Shown(_), Confirm::Enter) => vec![
                KeyHint::new(
                    "enter",
                    "save",
                    "Save",
                    "Writes what the pop-up shows to the configuration file.",
                ),
                KeyHint::new(
                    "esc",
                    "back",
                    "Go back",
                    "Goes back without writing anything.",
                ),
                KeyHint::new(
                    "↑↓",
                    "scroll",
                    "Scroll",
                    "Moves the text a row, so every change and command can be read.",
                ),
            ],
            (State::Checking | State::Saving(_), _) => Vec::new(),
        }
    }

    /// Its lines at `width` columns, above the question of an allowance, each within the width.
    fn text(&self, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        let columns = usize::from(width);
        let wrapped = |text: &str, style: Style| {
            wrap_words(
                Vec::new(),
                "",
                &[Span::styled(text.to_owned(), style)],
                columns,
            )
        };
        let preview = match &self.state {
            State::Checking => return wrapped("Checking...", styles.secondary),
            State::Shown(preview) | State::Saving(preview) => preview,
        };
        let mut lines: Vec<Line<'static>> = Vec::new();
        if let Some(note) = self.note {
            lines.extend(wrapped(note, styles.problem));
            lines.push(Line::from(""));
        }
        if let Some(reach) = &self.reach {
            lines.extend(wrapped(reach, styles.heading));
            lines.push(Line::from(""));
        }
        if self.confirm == Confirm::Allow {
            // The rows arrive escaped by the operation, as `config mcp set` prints them.
            for view in &preview.reviewed.servers {
                lines.extend(allowance_lines(view, columns, styles));
                lines.push(Line::from(""));
            }
        }
        lines.extend(wrapped(
            &format!("Changes to {}", cell(&preview.file)),
            styles.heading,
        ));
        lines.extend(change_lines(&preview.changes, columns, styles));
        lines.push(Line::from(""));
        lines.extend(wrapped("The same change from a shell", styles.heading));
        for command in &preview.commands {
            // A continuation goes deeper than a command, so a long one reads as one.
            let command = ShownCommand(command.render()).to_string();
            lines.extend(hanging("  ", "    ", &command, width, Style::default()));
        }
        if matches!(self.state, State::Saving(_)) {
            lines.push(Line::from(""));
            lines.extend(wrapped("Saving...", styles.secondary));
        }
        lines
    }

    /// The question an allowance asks under its rule within `width` columns, which stays at the
    /// bottom while the text above it scrolls; nothing before its preview shows.
    fn question(&self, width: u16, styles: &Styles) -> Option<Vec<Line<'static>>> {
        (self.confirm == Confirm::Allow && !matches!(self.state, State::Checking))
            .then(|| self.pair.lines("Allow it?", width, styles))
    }

    /// Runs `read` on its lines at `width` columns, built again only when the width or the state
    /// changed since they were last built.
    fn with_text<T>(
        &self,
        width: u16,
        styles: &Styles,
        read: impl FnOnce(&[Line<'static>]) -> T,
    ) -> T {
        let mut built = self.built.borrow_mut();
        if built.as_ref().is_none_or(|(built, _)| *built != width) {
            *built = Some((width, self.text(width, styles)));
        }
        let (_, lines) = built.as_ref().expect("built above");
        read(lines)
    }

    /// Takes a turn of the wheel: the preview scrolls two lines, as a text does.
    pub(crate) fn wheel(&mut self, wheel: Wheel) {
        self.scroll.wheel(wheel);
    }

    /// How many rows it draws at `width` columns.
    pub(crate) fn height(&self, width: u16, styles: &Styles) -> usize {
        let question = self.question(width, styles);
        modal_height(
            self.checklist.as_ref(),
            self.with_text(width, styles, <[Line<'_>]>::len),
            question.as_deref(),
        )
    }

    /// Draws it inside `area`, the area inside a pop-up's border and padding.
    pub(crate) fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let question = self.question(area.width, styles);
        let body = modal_body(frame, area, self.checklist.as_ref(), question, styles);
        self.with_text(area.width, styles, |lines| {
            self.scroll.draw_lines(frame, body, lines);
        });
    }
}

/// A field's value as a cell, escaped and whole, so that a change past any length shows: a
/// literal, which the check gives in double quotes, keeps its quotes and is escaped within them.
fn value_cell(value: &str) -> String {
    match value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        Some(literal) => format!("\"{}\"", Escaped(literal)),
        None => Escaped(value).to_string(),
    }
}

/// The name a group's mark says the part is a copy of, or the mark itself when it marks no copy.
fn copied_from(mark: &str) -> Result<&str, &str> {
    mark.strip_prefix("(copy of ")
        .and_then(|rest| rest.strip_suffix(')'))
        .ok_or(mark)
}

/// The lines of a save's changes at `columns` columns: each group's heading in bold on one row,
/// its name cut with `…` when the row is too narrow, keeping the name's end, its kind and its
/// mark, and a copy's source cut the same way within the room the name leaves; then each field's `-` row for its old value and `+` row for its new one, in the removed
/// and the added style, three columns deep: the mark, the field, and the value two columns after
/// the widest field of the group, that column taking at most half the width. A field wider than
/// its column, or a value wider than the rest, goes on in the rows under it, in its column.
fn change_lines(groups: &[ChangeGroup], columns: usize, styles: &Styles) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for group in groups {
        let kind = if group.name.is_empty() {
            group.kind.to_owned()
        } else {
            format!("{} ", group.kind)
        };
        let room = columns.saturating_sub(INDENT.len());
        let name = cell(&group.name);
        let mark = match group.mark.as_deref().map(copied_from) {
            // The copy's source is cut within what the name leaves, at most half the room after
            // the kind, so that `(copy of` and its `)` stay.
            Some(Ok(from)) => {
                let after_kind = room.saturating_sub(width(&kind));
                let room = after_kind.saturating_sub(width(&name).min(after_kind / 2));
                Naming::new(" (copy of ", &cell(from), ")").cut(room, 1)
            }
            Some(Err(mark)) => format!(" {}", cell(mark)),
            None => String::new(),
        };
        let heading = Naming::new(&kind, &name, &mark).cut(room, 1);
        lines.push(Line::from_iter([
            Span::raw(INDENT),
            Span::styled(heading, styles.heading),
        ]));
        let fields: Vec<(String, Option<String>, Option<String>)> = group
            .fields
            .iter()
            .map(|change| {
                (
                    cell(&change.field),
                    change.old.as_deref().map(value_cell),
                    change.new.as_deref().map(value_cell),
                )
            })
            .collect();
        let half = (columns / 2).saturating_sub(DEPTH).max(1);
        let column = fields
            .iter()
            .map(|(field, ..)| width(field))
            .max()
            .unwrap_or_default()
            .min(half);
        let value_columns = columns.saturating_sub(DEPTH + column + GAP.len()).max(1);
        for (field, old, new) in fields {
            let names = plain(wrap_words(Vec::new(), "", &[Span::raw(field)], column));
            for (sign, value, style) in [("-", old, styles.removed), ("+", new, styles.added)] {
                let Some(value) = value else {
                    continue;
                };
                let values = plain(wrap_words(
                    Vec::new(),
                    "",
                    &[Span::raw(value)],
                    value_columns,
                ));
                for index in 0..names.len().max(values.len()) {
                    let sign = if index == 0 { sign } else { " " };
                    let name = names.get(index).map_or("", String::as_str);
                    let value = values.get(index).map_or("", String::as_str);
                    let pad = " ".repeat(column.saturating_sub(width(name)));
                    let line = format!("{INDENT}{sign} {name}{pad}{GAP}{value}");
                    lines.push(Line::styled(line.trim_end().to_owned(), style));
                }
            }
        }
    }
    lines
}

/// The text of unstyled lines.
fn plain(lines: Vec<Line<'static>>) -> Vec<String> {
    lines
        .into_iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

/// How deep a save's heading starts.
const INDENT: &str = "  ";

/// How deep a field of a save's row starts: after the indent, the mark, and a space.
const DEPTH: usize = INDENT.len() + 2;

/// What stands between a row's field and its value.
const GAP: &str = "  ";

/// A save screen of its own, for changes that no form asked for, such as a removal.
pub(crate) struct SaveScreen {
    title: Naming,
    changes: Box<dyn Fn() -> Vec<ConfigChange>>,
    save: Save,
    refused: Option<ErrorView>,
    finished: Option<Vec<ErrorView>>,
}

impl SaveScreen {
    /// A save screen titled `title` of the list `changes` gives, each time it is asked.
    pub(crate) fn new(
        title: impl Into<Naming>,
        changes: impl Fn() -> Vec<ConfigChange> + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            save: Save::new(),
            changes: Box::new(changes),
            refused: None,
            finished: None,
        }
    }

    /// The save screen, saying `reach` above its preview, such as how many agents it reaches.
    pub(crate) fn reaching(self, reach: String) -> Self {
        Self {
            save: self.save.reaching(reach),
            ..self
        }
    }
}

impl Screen for SaveScreen {
    fn title(&self) -> Naming {
        self.title.clone()
    }

    fn keys(&self) -> Vec<KeyHint> {
        self.save.keys()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        match &self.refused {
            Some(lines) => draw_error(frame, area, lines, styles),
            None => self.save.draw(frame, area, styles),
        }
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        match &self.refused {
            Some(lines) => crate::list::error_height(lines, width, styles),
            None => self.save.height(width, styles),
        }
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.save.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.refused.is_some() {
            return Action::None;
        }
        match self.save.handle(key) {
            SaveKey::None => Action::None,
            SaveKey::Back => Action::Pop,
            SaveKey::Save(reviewed) => Action::Run(save_job((self.changes)(), reviewed)),
        }
    }

    fn loaded(&mut self, output: JobOutput) {
        let output = match take_output::<Checked>(output) {
            Ok(checked) => {
                if let Err(lines) = self.save.checked(checked) {
                    self.refused = Some(lines);
                }
                return;
            }
            Err(output) => output,
        };
        match take_output::<Saved>(output) {
            Ok(saved) => match self.save.saved(saved) {
                Ended::Again => {}
                Ended::Saved(notice) => self.finished = Some(notice),
                Ended::Refused(lines) => self.refused = Some(lines),
            },
            Err(Err(error)) => self.refused = Some(error_view(&error)),
            Err(Ok(_)) => {}
        }
    }

    fn reload(&self) -> Option<Job> {
        (self.refused.is_none() && self.save.checking()).then(|| check_job((self.changes)()))
    }

    fn not_started(&mut self) {
        self.save.not_started();
    }

    fn finished(&self) -> Option<Vec<ErrorView>> {
        self.finished.clone()
    }
}
