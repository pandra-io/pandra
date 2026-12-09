//! The console's state: the panels and the main pane, the pop-ups over them, the jobs, and what
//! the keys do before a screen gets them.

#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::ThreadId;
use std::time::Duration;

use pandra_protocol::{Event, Phase};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::HandoffCommand;
use crate::frame::{self, Back, Border, Bottom};
use crate::jobs::{Arrival, Finished, Job, Jobs, Kind, ScreenId};
use crate::layout::{self, ScreenMode};
use crate::mouse::{Areas, Mouse};
use crate::paging::paging;
use crate::panes::{Focus, Pane, Panes, Place, Step};
use crate::prompter::Prompt;
use crate::ready::ReadyWatch;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::keys::{KeysScreen, NAVIGATION_KEYS};
use crate::screens::message::NoticeScreen;
use crate::sections::{Panel, Section};
use crate::style::{Coloring, Styles, Tone};
use crate::text::{ErrorView, Naming, cell, error_view};
use crate::widgets::question::{Escape, QuestionBox, QuestionView, Reply};
use crate::widgets::typed::Typed;

/// What the console does after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It goes on drawing.
    Continue,
    /// It closes.
    Quit,
    /// It hands the terminal to a command.
    Handoff(HandoffCommand),
}

/// The console's own keys, which the bottom line ends with outside a pop-up and a filter being
/// typed, after `tab next panel` and the screen mode's zoom hint.
pub(crate) const CONSOLE_KEYS: &[KeyHint] = &[
    KeyHint::new(
        "?",
        "keys",
        "Show the keys",
        "Lists what can be done where the focus is.",
    ),
    KeyHint::new("q", "quit", "Quit", "Closes the console."),
];

/// The title of the operations' questions when the change that asks has none.
const QUESTION: &str = "Question";

/// The notice of a key that would start a second change.
pub(crate) const ANOTHER_CHANGE: &str = "Another change is running";

/// A question that waits to be shown: what it asks, what it is about, where its answer goes, and
/// the token of the job that asks it.
type Waiting = (
    crate::widgets::question::Asked,
    Option<Box<pandra_ops::Framing>>,
    Sender<Reply>,
    Option<pandra_fs::CancelToken>,
);

/// The console.
pub(crate) struct App {
    pub(crate) panes: Panes,
    /// The pop-ups, the one shown last; one opened from another takes its place until it closes.
    pub(crate) stack: Vec<Pane>,
    /// The screens whose load [`MAX_LOADS`](crate::jobs::MAX_LOADS) refused, read once a load
    /// ends.
    deferred: Vec<ScreenId>,
    jobs: Jobs,
    events: Receiver<(ThreadId, Event)>,
    /// Where the operations' questions arrive; dropped as the console closes, which cancels
    /// every question asked after.
    prompts: Option<Receiver<Prompt>>,
    /// The questions that wait to be shown, each with where its answer goes and the token of the
    /// job that asks it.
    waiting: VecDeque<Waiting>,
    /// Where the answer of the question shown goes.
    reply: Option<Sender<Reply>>,
    /// What Escape does at the questions asked now: it goes back in a sequence.
    escape: Escape,
    questions: QuestionBox,
    /// Whether a Ctrl-C or Ctrl-D came between two questions of a sequence, which cancels the
    /// question asked next.
    cancel_next: bool,
    /// The size of the last frame, which decides whether keys reach a screen it could not show.
    size: Cell<ratatui::layout::Rect>,
    /// `pandra` and the console's global options, which a command the keys pop-up names starts
    /// with.
    words: Vec<String>,
    /// The bottom line, such as a warning or what a finished change says.
    notice: Option<Naming>,
    /// What the running mutation, such as a pull or an installation, is doing, shown while no
    /// notice is; a load's progress is not shown, since its screen is already there.
    progress: Option<String>,
    styles: Styles,
    /// Whether the console is closing and waits for its jobs.
    stopping: bool,
    /// A command a screen's work asked to hand the terminal to.
    handoff: Option<HandoffCommand>,
    /// The agent the pop-ups are for, and the save that may have made it ready.
    ready: ReadyWatch,
    /// Whether the console reads the mouse.
    mouse: Mouse,
    /// Where the last frame drew what a press can land on.
    areas: RefCell<Areas>,
    /// Whether a key, a paste, or the mouse changed the console since the last frame, so that a
    /// press no longer lands where that frame drew.
    unseen: Cell<bool>,
    /// The screen mode, for the whole console.
    pub(crate) mode: ScreenMode,
    /// The set of columns each section's screen shows, in [`Section::ALL`]'s order, as the last
    /// [`App::fit`] gave it.
    columns: [ScreenMode; 7],
    /// The area and the arrangement's inputs the last [`App::fit`] fitted, which a fit of the
    /// same skips.
    fitted: Option<(Rect, layout::View)>,
    /// The owner of `y`'s copies among the jobs, and the text of the copy that runs or that waits
    /// for a load's place, and whether it started.
    clipboard: ScreenId,
    copying: Option<String>,
    copy_started: bool,
    /// What the drawing thread writes to the terminal after the next frame, such as an OSC 52
    /// sequence.
    terminal_output: Option<String>,
}

impl App {
    /// A console of `panels`, one list per section in [`Section::ALL`]'s order, the focus on
    /// Agents, running its operations as `jobs`, showing the warnings and notices of `events`, and
    /// asking the questions of `prompts`, drawn with `coloring`; every panel is read at once.
    pub(crate) fn new(
        jobs: Jobs,
        events: Receiver<(ThreadId, Event)>,
        prompts: Receiver<Prompt>,
        coloring: Coloring,
        panels: Vec<Box<dyn Screen>>,
    ) -> Self {
        let mut app = Self {
            panes: Panes::new(panels),
            stack: Vec::new(),
            deferred: Vec::new(),
            jobs,
            events,
            prompts: Some(prompts),
            waiting: VecDeque::new(),
            reply: None,
            escape: Escape::Cancels,
            questions: QuestionBox::default(),
            cancel_next: false,
            // Until the first frame, the keys of tests that draw none reach the console.
            size: Cell::new(ratatui::layout::Rect::new(0, 0, u16::MAX, u16::MAX)),
            words: vec!["pandra".to_owned()],
            notice: None,
            progress: None,
            styles: Styles::new(coloring),
            stopping: false,
            handoff: None,
            ready: ReadyWatch::default(),
            mouse: Mouse::On,
            areas: RefCell::new(Areas::default()),
            unseen: Cell::new(false),
            mode: ScreenMode::Normal,
            columns: [ScreenMode::Normal; 7],
            fitted: None,
            clipboard: ScreenId::next(),
            copying: None,
            copy_started: false,
            terminal_output: None,
        };
        app.apply();
        app
    }

    /// Reads the mouse, or leaves it to the terminal, as `mouse` says.
    pub(crate) fn set_mouse(&mut self, mouse: Mouse) {
        self.mouse = mouse;
    }

    pub(crate) fn mouse_setting(&self) -> Mouse {
        self.mouse
    }

    /// The size of the last frame.
    pub(crate) fn last_size(&self) -> ratatui::layout::Rect {
        self.size.get()
    }

    /// Whether a key, a paste, or the mouse changed the console since the last frame.
    pub(crate) fn unseen(&self) -> bool {
        self.unseen.get()
    }

    /// Notes that the mouse changed the console since the last frame.
    pub(crate) fn mark_unseen(&self) {
        self.unseen.set(true);
    }

    /// Where the last frame drew what a press can land on.
    pub(crate) fn areas(&self) -> Areas {
        self.areas.borrow().clone()
    }

    /// Whether a pop-up is open: the operations' questions or a screen's.
    pub(crate) fn popup_open(&self) -> bool {
        self.questions.is_open() || !self.stack.is_empty()
    }

    /// The operations' questions while they show, over any pop-up, between two questions too.
    pub(crate) fn questions_open(&mut self) -> Option<&mut QuestionBox> {
        self.questions.is_open().then_some(&mut self.questions)
    }

    /// Acts on what the panes changed after a press or the wheel, as after a key.
    pub(crate) fn settle_panes(&mut self) {
        self.panes.sync();
        self.apply();
    }

    /// The context the operations run in.
    pub(crate) fn context(&self) -> &pandra_ops::Context {
        self.jobs.context()
    }

    /// Has the commands the keys pop-up names start with `words`, `pandra` and the console's
    /// global options.
    pub(crate) fn set_words(&mut self, words: Vec<String>) {
        self.words = words;
    }

    /// Opens the keys pop-up for what has the focus: the pop-up on top, else the main pane's view
    /// and then its panel, else the focused panel; each key with the command it names.
    fn open_keys(&mut self) {
        let listed = |screen: &dyn Screen| -> Vec<(KeyHint, Option<Vec<String>>)> {
            screen
                .keys()
                .into_iter()
                .map(|hint| (hint, screen.command(hint.key)))
                .collect()
        };
        let mut navigation = NAVIGATION_KEYS.to_vec();
        let (heading, keys) = if let Some(top) = self.stack.last() {
            (top.screen.title().to_string(), listed(top.screen.as_ref()))
        } else {
            let section = self.panes.followed();
            let mut keys = match self.panes.main() {
                Some(main) if self.panes.focus() == Focus::Main => listed(main.screen.as_ref()),
                _ => Vec::new(),
            };
            keys.extend(listed(self.panes.panel(section).screen.as_ref()));
            // The Settings panel holds one row, with nothing to filter.
            if section == Section::Settings {
                navigation.retain(|hint| hint.key != "/");
            }
            (section.name().to_owned(), keys)
        };
        let screen = KeysScreen::new(&heading, keys, &navigation, &self.words);
        self.push(Box::new(screen));
    }

    /// Takes a key.
    pub(crate) fn key(&mut self, key: KeyEvent) -> Outcome {
        self.unseen.set(true);
        let control =
            |c| key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(c);
        let cancels = control('c') || control('d');
        // Between two questions of a sequence its pop-up stays open and takes every key.
        if self.questions.current().is_none() && self.questions.is_open() {
            self.cancel_next |= cancels;
            return Outcome::Continue;
        }
        // A terminal too small for the console shows none of it, so it takes only the keys that
        // cancel or close.
        let hidden = !frame::fits(self.size.get());
        self.notice = None;
        self.ready.key();
        if self.questions.current().is_some() {
            if hidden && !cancels && key.code != KeyCode::Esc {
                return Outcome::Continue;
            }
            if let Some(reply) = self.questions.handle(key) {
                self.answer(reply);
            }
            return Outcome::Continue;
        }
        if let Some(top) = self.stack.last_mut()
            && top.screen.asking()
        {
            if !hidden || cancels || key.code == KeyCode::Esc {
                let (id, action) = (top.id, top.screen.handle(key));
                return self.act(id, action);
            }
            return Outcome::Continue;
        }
        if control('c') {
            return Outcome::Quit;
        }
        if hidden {
            return Outcome::Continue;
        }
        let typing = match self.stack.last() {
            Some(top) => top.screen.typing(),
            None => self
                .panes
                .focused()
                .is_some_and(|pane| pane.screen.typing()),
        };
        // A screen's keys are plain letters: Ctrl-D, which a closed standard input also sends, is
        // not `d`. The paging keys are the one exception, while nothing types.
        if key.modifiers.contains(KeyModifiers::CONTROL) && !typing && paging(key).is_none() {
            return Outcome::Continue;
        }
        // A pop-up takes every key; Escape closes one that does not take it itself, after it
        // clears a filter the pop-up keeps, and `?` opens the keys of one that types nothing.
        if let Some(top) = self.stack.last_mut() {
            if !typing && key.code == KeyCode::Esc && top.screen.kept().is_none() {
                let id = top.id;
                self.remove(id);
                return Outcome::Continue;
            }
            if !typing && key.code == KeyCode::Char('?') {
                self.open_keys();
                return Outcome::Continue;
            }
            let (id, action) = (top.id, top.screen.handle(key));
            return self.act(id, action);
        }
        let outcome = if typing {
            self.key_to_focused(key)
        } else {
            self.console_key(key)
        };
        // The main pane follows the selection at once.
        self.panes.sync();
        self.apply();
        outcome
    }

    /// A key outside a pop-up and a filter being typed.
    fn console_key(&mut self, key: KeyEvent) -> Outcome {
        let followed = Panel::of(self.panes.followed());
        // A panel is focused on the tab it showed last.
        let focus = |app: &mut Self, panel: Panel| app.panes.focus_panel(app.panes.shown(panel));
        match key.code {
            KeyCode::Char('q') => return Outcome::Quit,
            KeyCode::Char('e') => return Outcome::Handoff(HandoffCommand::Edit),
            KeyCode::Char('?') => self.open_keys(),
            KeyCode::Char(digit @ '0'..='5') => {
                let index = digit.to_digit(10);
                if let Some(&panel) =
                    index.and_then(|index| Panel::ALL.get(usize::try_from(index).ok()?))
                {
                    focus(self, panel);
                }
            }
            KeyCode::Tab | KeyCode::Right => focus(self, followed.next()),
            // ← in the main pane goes up to its panel and keeps the trail.
            KeyCode::Left if self.panes.focus() == Focus::Main => self.panes.up(),
            KeyCode::BackTab | KeyCode::Left => focus(self, followed.previous()),
            KeyCode::Char('y') => self.copy(),
            KeyCode::Char('+') => self.set_mode(self.mode.next(self.panes.focus())),
            KeyCode::Char('_') => self.set_mode(self.mode.previous(self.panes.focus())),
            KeyCode::Char('[') => self.panes.switch_tab(Step::Previous),
            KeyCode::Char(']') => self.panes.switch_tab(Step::Next),
            // The paging keys scroll the main pane from a panel too, so a panel's list takes none.
            _ if paging(key).is_some() || matches!(key.code, KeyCode::Home | KeyCode::End) => {
                if let Some(main) = self.panes.main_mut() {
                    let (id, action) = (main.id, main.screen.handle(key));
                    return self.act(id, action);
                }
            }
            KeyCode::Enter if self.panes.focus() != Focus::Main => self.panes.focus_main(),
            KeyCode::Esc => {
                // A kept filter is cleared before Escape goes back.
                let filtered = self
                    .panes
                    .focused()
                    .is_some_and(|pane| pane.screen.filter().is_some());
                if self.panes.focus() != Focus::Main && filtered {
                    return self.key_to_focused(key);
                }
                self.panes.back();
            }
            // The filter is the panels'.
            KeyCode::Char('/') if self.panes.focus() == Focus::Main => {}
            _ => return self.key_to_focused(key),
        }
        Outcome::Continue
    }

    /// `y`: copies what the focused screen gives of its selected row, with a clipboard program in
    /// a job, one copy at a time.
    fn copy(&mut self) {
        let Some(text) = self.panes.focused().and_then(|pane| pane.screen.copied()) else {
            self.notice = Some("Nothing to copy".into());
            return;
        };
        if self.copying.is_some() {
            return;
        }
        self.copying = Some(text);
        self.copy_started = false;
        self.start_copy();
    }

    /// Starts the copy that waits, once a load's place is free, as a load the console reads again
    /// waits for one.
    fn start_copy(&mut self) {
        let Some(text) = self.copying.as_ref().filter(|_| !self.copy_started) else {
            return;
        };
        let given = text.clone();
        let job = Job::new(move |cx| async move {
            Ok(crate::clipboard::copy_with_program(&given, cx.env_vars(), cx.cancel()).await)
        });
        self.copy_started = self.jobs.load(self.clipboard, job);
    }

    /// Sends `text`, which no program took, to the terminal in an OSC 52 sequence, which the next
    /// frame writes, unless it is too long for one, and says so.
    fn send_to_terminal(&mut self, text: &str) {
        self.notice = Some(match crate::clipboard::osc52(text) {
            Some(sequence) => {
                self.terminal_output = Some(sequence);
                Naming::new("Sent ", text, " to the terminal's clipboard")
            }
            None => "Too long to copy".into(),
        });
    }

    /// What the drawing thread writes to the terminal after the frame it drew, taken once.
    pub(crate) fn take_terminal_output(&mut self) -> Option<String> {
        self.terminal_output.take()
    }

    /// Changes the screen mode, which the panels' columns follow from the next [`App::fit`].
    fn set_mode(&mut self, mode: ScreenMode) {
        self.mode = mode;
    }

    /// Gives each panel the richest set of columns that fits it when the console is drawn on
    /// `area`, since a panel's width is known only from the arrangement; a screen hears only of a
    /// set that changed. A changed set can change what a kept filter keeps: the selected item
    /// stays selected while the filter keeps it, and the main pane follows the selection. A fit of
    /// the area and the arrangement's inputs fitted last does nothing.
    pub(crate) fn fit(&mut self, area: Rect) {
        let view = self.panes.view(self.mode);
        if self.fitted == Some((area, view)) {
            return;
        }
        self.fitted = Some((area, view));
        let arrangement = layout::arrange(area, &view);
        let mut changed = false;
        for (panel, rect) in Panel::ALL.into_iter().zip(arrangement.panels) {
            // A panel the screen mode hides keeps its set until it shows again, so that hiding it
            // never changes what its kept filter keeps.
            if rect.width == 0 {
                continue;
            }
            let set = layout::columns(self.mode, rect.width.saturating_sub(2));
            for &section in panel.sections() {
                let index = section.index();
                if self.columns[index] == set {
                    continue;
                }
                self.columns[index] = set;
                let screen = &mut self.panes.panel_mut(section).screen;
                let selected = screen.item().map(|item| item.id());
                screen.set_mode(set);
                if let Some(id) = selected {
                    let _ = screen.select_item(&id);
                }
                changed = true;
            }
        }
        if changed {
            self.panes.sync();
            self.apply();
        }
    }

    /// Gives `key` to what has the focus; a key of an item the main pane does not take goes to
    /// that item's panel.
    fn key_to_focused(&mut self, key: KeyEvent) -> Outcome {
        if self.panes.focus() != Focus::Main {
            self.panes.release();
        }
        let Some(pane) = self.panes.focused_mut() else {
            return Outcome::Continue;
        };
        let (id, action) = (pane.id, pane.screen.handle(key));
        // Only to the panel whose item the main pane shows, so a key never acts on another item.
        if matches!(action, Action::Unhandled)
            && self.panes.focus() == Focus::Main
            && self.panes.shows_the_selection()
        {
            let panel = self.panes.panel_mut(self.panes.followed());
            let (id, action) = (panel.id, panel.screen.handle(key));
            return self.act(id, action);
        }
        self.act(id, action)
    }

    /// Takes text the user pasted.
    pub(crate) fn paste(&mut self, text: &str) {
        self.unseen.set(true);
        if !frame::fits(self.size.get()) {
            return;
        }
        if self.questions.is_open() {
            self.questions.paste(text);
        } else if let Some(top) = self.stack.last_mut() {
            top.screen.paste(text);
        } else if let Some(pane) = self.panes.focused_mut() {
            pane.screen.paste(text);
            self.panes.sync();
            self.apply();
        }
    }

    /// Reads again what every 2 seconds reads: the pop-up on top, the panel the main pane
    /// follows, the main pane, and Sessions, each unless its last load still runs.
    pub(crate) fn tick(&mut self) {
        let mut due: Vec<ScreenId> = self.stack.last().map(|top| top.id).into_iter().collect();
        due.extend(self.panes.due());
        for id in due {
            if !self.jobs.loading(id) {
                self.load(id);
            }
        }
    }

    /// Tells every screen that the console came back from a command it handed the terminal to,
    /// and reads every pop-up, the main pane, and every panel again.
    pub(crate) fn handed_back(&mut self) {
        for pane in self.panes.every().chain(&mut self.stack) {
            pane.screen.handed_back();
        }
        self.reload_all();
    }

    /// Reads every pop-up, the top one first, the main pane, and every panel again, the followed
    /// one first, in the order a load the cap keeps waiting starts in. A pop-up under another is
    /// read too, so a picker whose choice a save under an error pop-up wrote closes.
    fn reload_all(&mut self) {
        let mut ids: Vec<ScreenId> = self.stack.iter().rev().map(|pane| pane.id).collect();
        ids.extend(self.panes.main().map(|main| main.id));
        ids.push(self.panes.panel(self.panes.followed()).id);
        for section in Section::ALL {
            let id = self.panes.panel(section).id;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        for id in ids {
            self.load(id);
        }
    }

    /// Starts the load of the screen `id`, or keeps it for when a load ends when
    /// [`MAX_LOADS`](crate::jobs::MAX_LOADS) loads run.
    fn load(&mut self, id: ScreenId) {
        let pane = match self.stack.iter().find(|pane| pane.id == id) {
            Some(pane) => Some(pane),
            None => self.panes.place(id).and_then(|place| match place {
                Place::Main => self.panes.main(),
                Place::Panel(section) => Some(self.panes.panel(section)),
                Place::Popup => None,
            }),
        };
        let Some(job) = pane.and_then(|pane| pane.screen.reload()) else {
            return;
        };
        if !self.jobs.load(id, job) && !self.deferred.contains(&id) {
            self.deferred.push(id);
        }
    }

    /// Starts the loads that waited for one to end, in the order they waited.
    fn retry(&mut self) {
        for id in std::mem::take(&mut self.deferred) {
            self.load(id);
        }
    }

    /// Acts on what the panes changed: forgets the loads of the views they closed and reads the
    /// screens they opened or focused.
    fn apply(&mut self) {
        let (stale, forgotten) = self.panes.take_changes();
        for id in forgotten {
            self.jobs.forget(id);
            self.deferred.retain(|&waiting| waiting != id);
        }
        for id in stale {
            self.load(id);
        }
    }

    /// Waits at most `wait` for a job to finish and gives its result to its screen, and takes
    /// the questions and the events that arrived meanwhile; returns whether anything arrived,
    /// which the next frame shows.
    pub(crate) fn receive(&mut self, wait: Duration) -> bool {
        let arrived = self.jobs.receive(wait);
        // What the main pane's stream sent, such as a log's entries.
        let drained = self
            .panes
            .main_mut()
            .is_some_and(|main| main.screen.drain());
        // The questions first: progress read once a question waits for its answer is over,
        // however the operation's events and questions arrived.
        let mut changed = self.take_prompts();
        while let Ok((thread, event)) = self.events.try_recv() {
            match event {
                Event::Warning(issue) => self.notice = Some(issue.message.into()),
                Event::Notice(lines) => self.notice = Some(lines.join(" ").into()),
                // What a pull or an installation is doing, as the command line's progress says.
                Event::Progress { phase, subject }
                    // While a question waits for its answer, what the operation was doing is over.
                    if self.jobs.mutation(thread) && self.reply.is_none() =>
                {
                    let doing = match phase {
                        Phase::Fetching => "Fetching",
                        Phase::Building => "Building",
                        Phase::Preparing => "Preparing",
                        Phase::Starting => "Starting",
                        Phase::Running => "Running",
                        // A phase a later protocol adds says only that work goes on.
                        _ => "Working",
                    };
                    self.progress = Some(match subject {
                        Some(subject) => format!("{doing} {}...", cell(&subject)),
                        None => format!("{doing}..."),
                    });
                }
                _ => continue,
            }
            changed = true;
        }
        let freed = arrived.is_some();
        let changed = match arrived {
            None => changed || drained,
            Some(Arrival::Stale) => {
                self.retry();
                true
            }
            Some(Arrival::Cancelled) => {
                self.progress = None;
                self.retry();
                true
            }
            Some(Arrival::Result(finished)) => {
                let load = finished.kind != Kind::Mutation;
                if !load {
                    self.progress = None;
                }
                self.deliver(finished);
                if load {
                    self.retry();
                } else {
                    // What it changed is read again everywhere, the pop-up that ran it included.
                    for pane in self.panes.every().chain(&mut self.stack) {
                        pane.screen.changed();
                    }
                    self.reload_all();
                }
                true
            }
        };
        // A job that ended freed a load's place.
        if freed {
            self.start_copy();
        }
        self.apply();
        changed
    }

    /// The command a screen's work asked to hand the terminal to, taken once.
    pub(crate) fn take_handoff(&mut self) -> Option<HandoffCommand> {
        self.handoff.take()
    }

    /// Cancels the jobs and waits at most `wait` for them, as the console closes.
    pub(crate) fn close(&mut self, wait: Duration) {
        // Every question waiting, and every one asked from now on, is cancelled.
        self.prompts = None;
        self.waiting.clear();
        self.reply = None;
        // A stream that waits to send, such as a log's, ends once its screen, and the receiver,
        // are gone.
        self.close_popups();
        self.panes.close_views();
        self.apply();
        self.jobs.close(wait);
    }

    /// Whether a job runs, so that closing shows that it waits.
    pub(crate) fn busy(&self) -> bool {
        self.jobs.running()
    }

    /// Marks the console as closing, for the frame that says so.
    pub(crate) fn stopping(&mut self) {
        self.stopping = true;
    }

    /// Draws the console on the whole frame.
    pub(crate) fn draw(&self, frame: &mut Frame<'_>) {
        self.unseen.set(false);
        let area = frame.area();
        self.size.set(area);
        if !frame::fits(area) {
            frame::too_small(frame);
            return;
        }
        let styles = &self.styles;
        let arrangement = layout::arrange(area, &self.panes.view(self.mode));
        // While a pop-up is open, it has the focus.
        let popup = self.questions.is_open() || !self.stack.is_empty();
        let mut areas = self.draw_panes(frame, &arrangement);
        // One pop-up shows at a time: the questions over the pop-up that asked them.
        if self.questions.is_open() {
            // Titled by the change that asks, such as a setup's walk.
            let question = Naming::from(QUESTION);
            areas.popup = Some(frame::popup(
                frame,
                self.jobs.title().unwrap_or(&question),
                |width| self.questions.height(width, styles),
                Some(self.questions.placement()),
                styles,
                |frame, inner| self.questions.draw(frame, inner, styles),
            ));
        } else if let Some(top) = self.stack.last() {
            areas.popup = Some(frame::popup(
                frame,
                &top.screen.title(),
                |width| top.screen.height(width, styles),
                top.screen.placement(),
                styles,
                |frame, inner| top.screen.draw(frame, inner, styles),
            ));
        }
        *self.areas.borrow_mut() = areas;
        let focused = self.panes.focused();
        let keys = match (self.questions.current(), self.stack.last(), focused) {
            (Some(_), _, _) => self.questions.keys(),
            (None, Some(top), _) => top.screen.keys(),
            (None, None, Some(pane)) => {
                let unavailable = pane.screen.unavailable();
                let mut keys = pane.screen.keys();
                keys.retain(|hint| !unavailable.contains(&hint.key));
                keys
            }
            (None, None, None) => Vec::new(),
        };
        let typing = focused.is_some_and(|pane| pane.screen.typing());
        // A filter kept with Enter, which Escape clears before it goes back: a pop-up list's,
        // else the focused panel's.
        let kept = match (self.questions.current(), self.stack.last()) {
            (Some(question), _) => question.kept_filter(),
            (None, Some(top)) => top.screen.kept(),
            (None, None) => focused
                .filter(|_| !typing && self.panes.focus() != Focus::Main)
                .and_then(|pane| pane.screen.filter())
                .map(Typed::text),
        };
        // A list's filter in the operations' question or the top pop-up, else the focused
        // panel's while it is typed.
        let filter = match (self.questions.current(), self.stack.last()) {
            (Some(question), _) => question.filter(),
            (None, Some(top)) => top.screen.filter(),
            (None, None) => focused
                .filter(|pane| pane.screen.typing())
                .and_then(|pane| pane.screen.filter()),
        };
        let stopping = Naming::from("Stopping...");
        let progress = self.progress.as_deref().map(Naming::from);
        let notice = if self.stopping {
            Some(&stopping)
        } else {
            self.notice.as_ref().or(progress.as_ref())
        };
        frame::bottom(
            frame,
            arrangement.bottom,
            &Bottom {
                notice,
                filter,
                kept,
                keys: &keys,
                console: !popup && !typing,
                back: if kept.is_some() {
                    Back::No
                } else {
                    self.panes.back_to()
                },
                up: self.panes.up_to().filter(|_| kept.is_none()),
                zoom: layout::zoom(self.mode, self.panes.focus()),
            },
            styles,
        );
    }

    /// Draws the panels and the main pane in `arrangement`, the focus marked unless a pop-up has it;
    /// returns where it drew them.
    fn draw_panes(&self, frame: &mut Frame<'_>, arrangement: &layout::Arrangement) -> Areas {
        let mut areas = Areas::default();
        let styles = &self.styles;
        let popup = self.questions.is_open() || !self.stack.is_empty();
        let border = |focused: bool| {
            if focused && !popup {
                Border::Focused
            } else {
                Border::Plain
            }
        };
        for (index, (panel, rect)) in Panel::ALL.into_iter().zip(arrangement.panels).enumerate() {
            // A panel the screen mode hides is not drawn and takes no press.
            if rect.is_empty() {
                continue;
            }
            let section = self.panes.shown(panel);
            let pane = self.panes.panel(section);
            let names = panel
                .sections()
                .iter()
                .map(|each| each.name())
                .collect::<Vec<_>>();
            // A panel of one section has no tab to mark.
            let current = panel
                .sections()
                .iter()
                .position(|&each| each == section)
                .filter(|_| names.len() > 1);
            let focused = self.panes.focus() == Focus::Panel(section);
            let (inner, tabs) = frame::panel(
                frame,
                rect,
                index,
                frame::Tabs {
                    names: &names,
                    current,
                },
                pane.screen.position(),
                border(focused),
                styles,
            );
            areas.panels[index] = (rect, inner);
            areas.panel_tabs[index] = tabs;
            // Behind the main pane or a pop-up, the panel the main pane follows marks its selected
            // row, so it reads at a glance, and the other panels show none, as lazydocker's
            // panels without the focus show none.
            let shown = if focused && !popup {
                *styles
            } else if Panel::of(self.panes.followed()) == panel {
                styles.unfocused(styles.followed)
            } else {
                styles.unfocused(Style::new())
            };
            pane.screen.draw(frame, inner, &shown);
        }
        if arrangement.main.is_empty() {
            return areas;
        }
        let (tabs, current) = self.panes.tabs();
        let names = tabs.iter().map(|tab| tab.name()).collect::<Vec<_>>();
        let (inner, columns) = frame::main(
            frame,
            arrangement.main,
            frame::Tabs {
                names: &names,
                current: Some(current),
            },
            border(self.panes.focus() == Focus::Main),
            styles,
        );
        areas.main = (arrangement.main, inner);
        areas.tabs = columns;
        if let Some(main) = self.panes.main() {
            // The main pane's selected row is marked only while it has the focus.
            let shown = if self.panes.focus() == Focus::Main && !popup {
                *styles
            } else {
                styles.unfocused(Style::new())
            };
            main.screen.draw(frame, inner, &shown);
        }
        areas
    }

    /// Opens the pop-up `screen` over what is shown, starts the change it opens with, and reads
    /// what it shows; a pop-up whose change another change keeps from starting closes at once,
    /// having asked nothing.
    pub(crate) fn push(&mut self, mut screen: Box<dyn Screen>) {
        let id = ScreenId::next();
        if let Some(job) = screen.start()
            && !self.jobs.open(id, job)
        {
            self.notice = Some(ANOTHER_CHANGE.into());
            return;
        }
        self.stack.push(Pane { id, screen });
        self.load(id);
    }

    /// Closes the pop-up `owner`, wherever it is on the stack.
    fn remove(&mut self, owner: ScreenId) {
        self.stack.retain(|pane| pane.id != owner);
        self.jobs.forget(owner);
    }

    /// Closes every pop-up.
    fn close_popups(&mut self) {
        for pane in std::mem::take(&mut self.stack) {
            self.jobs.forget(pane.id);
        }
    }

    /// The screen `id`, a pop-up or a pane.
    fn screen_mut(&mut self, id: ScreenId) -> Option<&mut Pane> {
        match self.stack.iter_mut().position(|pane| pane.id == id) {
            Some(at) => self.stack.get_mut(at),
            None => self.panes.screen_mut(id),
        }
    }

    pub(crate) fn act(&mut self, id: ScreenId, action: Action) -> Outcome {
        match action {
            Action::Push(screen) => {
                // A pop-up opened over the panes is for the agent they show, if any.
                if self.stack.is_empty() {
                    self.ready
                        .opened(self.panes.agent_shown(), &self.panes.known().agents);
                }
                self.push(screen);
            }
            Action::Replace(screen) => {
                if self.stack.iter().any(|pane| pane.id == id) {
                    self.remove(id);
                }
                self.push(screen);
            }
            Action::Reload => self.load(id),
            Action::Pop => {
                if self.stack.iter().any(|pane| pane.id == id) {
                    self.remove(id);
                }
            }
            Action::None | Action::Unhandled => {}
            Action::Run(job) => {
                if !self.jobs.mutate(id, job) {
                    self.notice = Some(ANOTHER_CHANGE.into());
                    if let Some(pane) = self.screen_mut(id) {
                        pane.screen.not_started();
                    }
                }
            }
            Action::Handoff(command) => return Outcome::Handoff(command),
            Action::Say(text) => self.show(vec![ErrorView::notice(&text)]),
            Action::Press(key) => {
                if self.stack.iter().any(|pane| pane.id == id) {
                    self.remove(id);
                }
                return self.key(key);
            }
            Action::Open(open) => {
                let from = if self.stack.iter().any(|pane| pane.id == id) {
                    self.close_popups();
                    None
                } else {
                    self.panes.place(id)
                };
                self.panes.open(open, from.unwrap_or(Place::Popup));
            }
        }
        self.apply();
        Outcome::Continue
    }

    /// Shows `notice` in the bottom line, or, when it has several lines, such as a save's
    /// warnings, in a pop-up of its own that scrolls.
    fn show(&mut self, notice: Vec<ErrorView>) {
        // A save's notice, which the agent it was made for may turn into its ready notice once
        // the Agents panel reads it again.
        if notice
            .first()
            .is_some_and(|first| first.message.starts_with("Saved"))
        {
            self.ready.saved();
        }
        match <[ErrorView; 1]>::try_from(notice) {
            Ok([one]) => self.say(one),
            Err(views) => self.push(Box::new(NoticeScreen::of("Notice", views))),
        }
    }

    /// Shows `said`: an error in the error pop-up, a notice of one line in the bottom line, its
    /// message alone, and a longer one in a pop-up of its own that scrolls.
    fn say(&mut self, said: ErrorView) {
        if said.tone == Tone::Failed {
            self.push(Box::new(NoticeScreen::error(said)));
        } else if said.is_one_line() {
            self.notice = Some(said.message.into());
        } else {
            self.push(Box::new(NoticeScreen::of("Notice", vec![said])));
        }
    }

    fn deliver(&mut self, finished: Finished) {
        if finished.owner == self.clipboard {
            let by_program = matches!(
                &finished.output,
                Ok(value) if value.downcast_ref::<bool>() == Some(&true)
            );
            self.copy_started = false;
            if let Some(text) = self.copying.take() {
                if by_program {
                    self.notice = Some(Naming::new("Copied ", &text, ""));
                } else {
                    self.send_to_terminal(&text);
                }
            }
            return;
        }
        let Finished {
            owner,
            kind,
            output,
            failure,
            ..
        } = finished;
        if let Some(place) = self.panes.place(owner) {
            let Some(pane) = self.panes.screen_mut(owner) else {
                return;
            };
            pane.screen.loaded(output);
            let said = pane.screen.said();
            if let Some(noticed) = pane.screen.noticed() {
                self.notice = Some(noticed);
            }
            if let Place::Panel(section) = place {
                self.panes.loaded(section);
                if section == Section::Agents
                    && let Some(ready) = self.ready.read(&self.panes.known().agents)
                {
                    self.notice = Some(ready);
                }
            }
            if let Some(said) = said {
                self.say(said);
            }
            return;
        }
        let Some(pane) = self.stack.iter_mut().find(|pane| pane.id == owner) else {
            // A change is never dropped: its screen is gone, so the bottom line says how it ended,
            // and a failure opens the error pop-up with the steps that fix it.
            if kind == Kind::Mutation {
                match (&output, failure) {
                    (Ok(_), None) => self.notice = Some("Done".into()),
                    (Ok(_), Some(failure)) => self.say(*failure),
                    (Err(error), _) => self.say(error_view(error)),
                }
            }
            return;
        };
        pane.screen.loaded(output);
        if let Some(command) = pane.screen.handoff() {
            // Its work ends in the command; the console comes back on what was under it.
            self.remove(owner);
            self.handoff = Some(command);
            return;
        }
        let notice = pane.screen.finished();
        let said = pane.screen.said();
        if let Some(next) = pane.screen.replaced() {
            // Its work hands over to the next pop-up, with what it says, such as a warning.
            self.remove(owner);
            self.push(next);
            if let Some(notice) = notice {
                self.show(notice);
            }
            return;
        }
        if let Some(open) = pane.screen.opens() {
            // Its work ended on a part, which takes the place of every pop-up.
            self.close_popups();
            self.panes.open(open, Place::Popup);
            if let Some(notice) = notice {
                self.show(notice);
            }
            return;
        }
        if let Some(notice) = notice {
            // Closed with what it says, which may be nothing, as after a cancelled question; what
            // it changed is read again.
            self.remove(owner);
            if let Some(top) = self.stack.last() {
                let id = top.id;
                self.load(id);
            }
            if !notice.is_empty() {
                self.show(notice);
            }
            return;
        }
        if let Some(said) = said {
            self.say(said);
        }
    }

    /// Takes the questions and sequence marks that arrived, and shows the next question when
    /// none is shown; returns whether any arrived.
    fn take_prompts(&mut self) -> bool {
        let mut arrived = false;
        while let Some(prompt) = self
            .prompts
            .as_ref()
            .and_then(|prompts| prompts.try_recv().ok())
        {
            arrived = true;
            match prompt {
                Prompt::Begin => {
                    self.escape = Escape::GoesBack;
                    self.questions.clear();
                }
                Prompt::End => {
                    self.escape = Escape::Cancels;
                    self.cancel_next = false;
                    self.questions.clear();
                }
                Prompt::TakeBack => self.questions.take_back(),
                Prompt::Ask {
                    asked,
                    framing,
                    reply,
                    cancel,
                } => self.waiting.push_back((asked, framing, reply, cancel)),
            }
        }
        self.show_next();
        arrived
    }

    fn show_next(&mut self) {
        // A question of a job cancelled meanwhile, as by closing its pop-up, is dropped, which
        // cancels it.
        while self.waiting.front().is_some_and(|(.., cancel)| {
            cancel
                .as_ref()
                .is_some_and(pandra_fs::CancelToken::is_cancelled)
        }) {
            self.waiting.pop_front();
        }
        if self.questions.current().is_none()
            && let Some((asked, framing, reply, _)) = self.waiting.pop_front()
        {
            // The operation waits for the answer, so what it was doing is over.
            self.progress = None;
            // A fix's checklist goes on top of the first question of its step, and its marks then
            // follow the questions asked.
            if !self.questions.has_checklist() {
                self.questions.set_checklist(self.jobs.checklist().cloned());
            }
            // A walk a picker opened names the picker above each of its questions.
            self.questions
                .set_opener(self.jobs.opener().map(str::to_owned));
            self.questions
                .ask(QuestionView::new(asked, self.escape).framed(framing.map(|framing| *framing)));
            self.reply = Some(reply);
            let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
            if std::mem::take(&mut self.cancel_next)
                && let Some(cancelled) = self.questions.handle(ctrl_c)
            {
                self.answer(cancelled);
            }
        }
    }

    /// Sends `reply` to the operation that asked, and shows the next question.
    fn answer(&mut self, reply: Reply) {
        if let Some(sender) = self.reply.take() {
            // An operation that ended meanwhile needs no answer.
            let _ = sender.send(reply);
        }
        if self.escape == Escape::Cancels {
            self.questions.clear();
        }
        self.show_next();
    }
}
