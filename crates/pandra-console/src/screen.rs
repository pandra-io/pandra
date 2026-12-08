//! What every screen of the console is: something that draws in an area, takes keys, and loads
//! what it shows through a job.

use ratatui::Frame;
use ratatui::crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::HandoffCommand;
use crate::frame::Placement;
use crate::item::{Item, ItemId, Known, Open};
use crate::jobs::{Job, JobOutput};
use crate::layout::ScreenMode;
use crate::mouse::{Click, Wheel};
use crate::style::Styles;
use crate::text::Naming;
use crate::widgets::typed::Typed;

/// A key and what it does, as the bottom line and the keys pop-up show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyHint {
    /// The key as it is typed, such as `enter` or `/`.
    pub(crate) key: &'static str,
    /// What it does in a word or two, for the bottom line, such as `setup`.
    pub(crate) label: &'static str,
    /// What it does in a few words, for the keys pop-up's row, such as `Set up this agent`.
    pub(crate) description: &'static str,
    /// What it does in a sentence or two, for the keys pop-up's box.
    pub(crate) explanation: &'static str,
}

impl KeyHint {
    pub(crate) const fn new(
        key: &'static str,
        label: &'static str,
        description: &'static str,
        explanation: &'static str,
    ) -> Self {
        Self {
            key,
            label,
            description,
            explanation,
        }
    }
}

/// What a screen asks the console to do after a key.
pub(crate) enum Action {
    /// Nothing more.
    None,
    /// Open `screen` over this one.
    Push(Box<dyn Screen>),
    /// Close this pop-up and open `screen` in its place, such as the approval a blockers pop-up
    /// opens, so that nothing is left under it.
    Replace(Box<dyn Screen>),
    /// Read this screen again now.
    Reload,
    /// Close this screen, as Escape at a form's first field does.
    Pop,
    /// Run a mutation, such as a save, for this screen.
    Run(Job),
    /// Hand the terminal to a command, such as a followed log.
    Handoff(HandoffCommand),
    /// Close this pop-up and give `key` to what is under it, as typed, as the keys pop-up runs
    /// its selected key.
    Press(KeyEvent),
    /// Open a part in its own panel, such as the target of an agent's `Target` row.
    Open(Open),
    /// Say `text` at once in the bottom line, such as why a key cannot act.
    Say(String),
    /// Nothing: the screen does not take the key, which the main pane passes on to the panel of
    /// the item it shows, so an item's keys work from both.
    Unhandled,
}

/// A screen of the console.
pub(crate) trait Screen {
    /// What it is about, such as `New target`, which a pop-up shows on its top border.
    fn title(&self) -> Naming;

    /// Its own keys, which the bottom line and the keys pop-up list before the console's.
    fn keys(&self) -> Vec<KeyHint>;

    /// Its keys that cannot act now, such as `x` on a session that is not running, which the
    /// bottom line leaves out and the keys pop-up still lists.
    fn unavailable(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// The arguments after `pandra` of the command that its key `key` runs or matches for the
    /// selected item, such as `config setup REF` for `s`, which the keys pop-up names.
    fn command(&self, key: &str) -> Option<Vec<String>> {
        let _ = key;
        None
    }

    /// Draws it inside `area`, and nowhere else.
    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles);

    /// Takes a key the console does not take itself.
    fn handle(&mut self, key: KeyEvent) -> Action;

    /// The change a pop-up starts as it opens, such as a setup's questions.
    fn start(&mut self) -> Option<Job> {
        None
    }

    /// Takes text the user pasted.
    fn paste(&mut self, text: &str) {
        let _ = text;
    }

    /// Takes a press of the mouse at `column` and `row` of the terminal, drawn last in `area`:
    /// selects the row under it, as a key that moves there would.
    fn click(&mut self, area: Rect, column: u16, row: u16) -> Click {
        let _ = (area, column, row);
        Click::Missed
    }

    /// Takes a turn of the wheel over it: a list moves its selection a row, as an arrow key does,
    /// and a text scrolls two lines.
    fn wheel(&mut self, wheel: Wheel) {
        // An arrow only moves.
        let _ = self.handle(wheel.key());
    }

    /// Takes a turn of the wheel at `column` and `row` of the terminal, drawn last in `area`:
    /// what is under the pointer moves, as [`Screen::wheel`] moves the screen.
    fn wheel_at(&mut self, area: Rect, column: u16, row: u16, wheel: Wheel) {
        let _ = (area, column, row);
        self.wheel(wheel);
    }

    /// Takes the result of its newest load, or of a mutation it ran.
    fn loaded(&mut self, output: JobOutput);

    /// The job that reads what it shows, run when it opens, every 2 seconds while it is shown,
    /// after a mutation it ran, and when the console comes back from a command.
    fn reload(&self) -> Option<Job>;

    /// Learns that the console came back from a command it handed the terminal to, which may have
    /// changed what it shows, before it is read again.
    fn handed_back(&mut self) {}

    /// Learns that a change ended, such as a save, which may have changed what it shows, before
    /// it is read again.
    fn changed(&mut self) {}

    /// Once what it was opened for has ended, such as a form whose save was written, what the
    /// bottom line says as the console closes it, which may be nothing, one view after another.
    fn finished(&self) -> Option<Vec<crate::text::ErrorView>> {
        None
    }

    /// Once its work hands over to another screen, such as a pull to its approval, that screen,
    /// which takes its place.
    fn replaced(&mut self) -> Option<Box<dyn Screen>> {
        None
    }

    /// Once its work ended in a command to hand the terminal to, such as a run whose check found
    /// nothing, that command; the console closes the screen and hands the terminal over.
    fn handoff(&mut self) -> Option<HandoffCommand> {
        None
    }

    /// Learns that the change its last key asked for did not start, since another change runs,
    /// so it can take keys again.
    fn not_started(&mut self) {}

    /// Whether it shows a question of its own, such as a form's field, which takes Ctrl-C, Ctrl-D,
    /// and Escape as the operations' questions take them, also on a terminal too small to show it.
    fn asking(&self) -> bool {
        false
    }

    /// What it says in the bottom line once its work ended, the part's name it holds cut first
    /// where the line is too narrow, so its words stay; taken once.
    fn noticed(&mut self) -> Option<Naming> {
        None
    }

    /// What it says once its work ended, without closing, such as an installation's result or
    /// error; taken once.
    fn said(&mut self) -> Option<crate::text::ErrorView> {
        None
    }

    /// Whether it takes typed characters itself, as a field or a filter being typed does, so
    /// that the console's own keys, such as `q` and `1`, are typed instead.
    fn typing(&self) -> bool {
        false
    }

    /// What `y` copies of the selected row, escaped as the screen shows it and whole where the
    /// screen cuts it: in the main pane its value, or the name of the part it names; in a panel
    /// what the section's commands take for the item. `None` for a row that holds no value, such
    /// as a heading.
    fn copied(&self) -> Option<String> {
        None
    }

    /// A panel's selected item, which the main pane shows.
    fn item(&self) -> Option<Item> {
        None
    }

    /// Selects the row of `id` in a panel; false when the panel has no such row yet.
    fn select_item(&mut self, id: &ItemId) -> bool {
        let _ = id;
        false
    }

    /// The selected row's place among the rows the filter keeps, from 1, and how many it keeps.
    fn position(&self) -> Option<(usize, usize)> {
        None
    }

    /// The rows a panel's list has before its filter, at least one for the line that says it has
    /// none, which the panel's height follows.
    fn rows(&self) -> usize {
        1
    }

    /// Learns the set of columns its panel shows: the set of the screen mode `mode` names, which
    /// the console chooses from the panel's width.
    fn set_mode(&mut self, mode: ScreenMode) {
        let _ = mode;
    }

    /// A list's filter with its cursor: a panel's while it is typed or kept, or a pop-up list's
    /// while it is typed.
    fn filter(&self) -> Option<&Typed> {
        None
    }

    /// A pop-up list's filter that Enter kept, which the bottom line starts with and Escape clears
    /// before it closes the pop-up.
    fn kept(&self) -> Option<&str> {
        None
    }

    /// How many lines a pop-up wants at `width` columns inside its border.
    fn height(&self, width: u16, styles: &Styles) -> usize {
        let _ = (width, styles);
        usize::MAX
    }

    /// Where its pop-up stands while it asks a sequence of questions, which keeps it in place;
    /// `None` for a pop-up placed afresh at each frame.
    fn placement(&self) -> Option<&Placement> {
        None
    }

    /// Once its work ended on a part, such as the agent a pull approved, what to open, which takes
    /// the place of every pop-up.
    fn opens(&mut self) -> Option<Open> {
        None
    }

    /// Learns that a load of its panel gave its item with other content, such as a harness's new
    /// `USED BY`, so the main pane shows it without opening it again; returns whether that calls
    /// for reading it again, as a session's new status does for its log.
    fn refreshed(&mut self, item: &Item) -> bool {
        let _ = item;
        false
    }

    /// Takes what a stream it started sent, such as a log's entries; returns whether anything
    /// arrived, which the next frame shows.
    fn drain(&mut self) -> bool {
        false
    }

    /// Adds to `known` what a panel's last load read that views of other items show.
    fn known(&self, known: &mut Known) {
        let _ = known;
    }

    /// Learns what the panels' last loads read, such as the harnesses the tree's `Harness` row
    /// names.
    fn learn(&mut self, known: &Known) {
        let _ = known;
    }
}
