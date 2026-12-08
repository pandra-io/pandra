//! The styles of every screen, with color and without it.
//!
//! Without color, weight, reverse video, and indentation carry the hierarchy alone, so a screen
//! reads the same with `NO_COLOR`. The colors are lazygit's and lazydocker's: the focused border
//! green and bold, the selected row on blue, a state green, yellow, or red.

use ratatui::style::{Color, Modifier, Style};

/// Whether the screens use color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coloring {
    On,
    Off,
}

/// What a state says of its item, which its color shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Plain,
    /// It can run or runs, such as `approved` or a session's `active`.
    Ready,
    /// It waits for the user, such as `needs approval` or `1 missing`.
    Waiting,
    /// It failed, such as `error`.
    Failed,
    /// It stops a run, such as an agent's part that is missing, drawn over its whole row.
    Blocking,
    /// Not a state: a column of a list that matters less than the item's name, such as a
    /// harness or a model, dim.
    Dim,
    /// Not a state: a time in a list's column, such as `2m`, blue as lazygit colors a commit's
    /// date.
    Time,
}

/// The tones of a panel's row of `cells` cells: its item's name in the terminal's own color, the
/// columns after it dim, and its last cell, the state, in `state`.
pub(crate) fn row_tones(cells: usize, state: Tone) -> Vec<Tone> {
    let mut tones = vec![Tone::Dim; cells];
    if let Some(name) = tones.first_mut() {
        *name = Tone::Plain;
    }
    if cells > 1
        && let Some(last) = tones.last_mut()
    {
        *last = state;
    }
    tones
}

/// The tone of a run's outcome, as a state: `completed` can run again, `failed` and
/// `interrupted` failed, and a run still running has none.
pub(crate) fn outcome_tone(outcome: Option<pandra_protocol::Outcome>) -> Tone {
    use pandra_protocol::Outcome;
    match outcome {
        Some(Outcome::Completed) => Tone::Ready,
        Some(Outcome::Failed | Outcome::Interrupted) => Tone::Failed,
        None => Tone::Plain,
    }
}

/// The styles a screen draws with.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Styles {
    /// A heading, such as an item's name above its questions or a table's column names.
    pub(crate) heading: Style,
    /// The question being asked: cyan and bold, a color nothing else takes, as Codex draws the
    /// question being answered in its accent color; bold alone without color.
    pub(crate) question: Style,
    /// The mark of an answered step of a question pop-up's trail, green as @clack/prompts draws
    /// a submitted step; plain without color.
    pub(crate) step_done: Style,
    /// The gutter of the question being asked, cyan as its question; plain without color.
    pub(crate) gutter: Style,
    /// The selected row of a list, as what has the focus shows it.
    pub(crate) selected: Style,
    /// The current tab in the main pane's title, bold too while the main pane has the focus.
    pub(crate) current: Style,
    /// The border of what has the focus.
    pub(crate) focused: Style,
    /// An answer, set apart from its question.
    pub(crate) answer: Style,
    /// A problem, such as an error's message.
    pub(crate) problem: Style,
    /// A key in the bottom line's hints.
    pub(crate) key: Style,
    /// Text that matters less, such as a key's label in the bottom line.
    pub(crate) secondary: Style,
    /// A line an approval adds and one it removes, as lazygit colors a diff; without color, their
    /// marks alone.
    pub(crate) added: Style,
    pub(crate) removed: Style,
    /// The value of a row that is a link, underlined with color and without it, as a terminal
    /// underlines a hyperlink.
    pub(crate) link: Style,
    /// The selected row of the panel the main pane follows while the main pane or a pop-up has
    /// the focus, as lazygit draws the selected row of a view behind the focused one: bold on the
    /// 256-color palette's dark blue 24 (#005f87), of the same family as the focused row's blue;
    /// bold without color. The theme's bright black (`DarkGray`) is no background for it: a dark
    /// theme draws it nearly in the background's color.
    pub(crate) followed: Style,
    /// A time in a list's column; plain without color.
    time: Style,
    /// The states of [`Tone::Ready`], [`Tone::Waiting`], [`Tone::Failed`], and [`Tone::Blocking`].
    ready: Style,
    waiting: Style,
    failed: Style,
    blocking: Style,
}

impl Styles {
    /// The styles with color, or without any: the focus, the selected row, and the states are
    /// the only colored cells, as lazygit and lazydocker color theirs.
    pub(crate) fn new(coloring: Coloring) -> Self {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let underlined = Style::new().add_modifier(Modifier::UNDERLINED);
        if coloring == Coloring::On {
            Self {
                heading: bold,
                question: bold.fg(Color::Cyan),
                step_done: Style::new().fg(Color::Green),
                gutter: Style::new().fg(Color::Cyan),
                selected: bold.bg(Color::Blue),
                current: Style::new().fg(Color::Green),
                focused: bold.fg(Color::Green),
                answer: bold,
                problem: Style::new().fg(Color::Red),
                key: bold,
                secondary: Style::new().add_modifier(Modifier::DIM),
                added: Style::new().fg(Color::Green),
                removed: Style::new().fg(Color::Red),
                link: underlined,
                followed: bold.bg(Color::Indexed(24)),
                time: Style::new().fg(Color::Blue),
                ready: Style::new().fg(Color::Green),
                waiting: Style::new().fg(Color::Yellow),
                // An error's message is red too.
                failed: Style::new().fg(Color::Red),
                blocking: bold.fg(Color::Yellow),
            }
        } else {
            let reversed = Style::new().add_modifier(Modifier::REVERSED);
            Self {
                heading: bold,
                question: bold,
                step_done: Style::new(),
                gutter: Style::new(),
                selected: reversed,
                current: reversed,
                focused: Style::new(),
                answer: bold,
                problem: bold,
                key: bold,
                secondary: Style::new(),
                added: Style::new(),
                removed: Style::new(),
                link: underlined,
                followed: bold,
                time: Style::new(),
                ready: Style::new(),
                waiting: Style::new(),
                failed: Style::new(),
                blocking: bold,
            }
        }
    }

    /// The styles of a pane without the focus, whose selected row is drawn as `selected`, such as
    /// [`followed`](Self::followed), or as any other row with [`Style::new`].
    pub(crate) fn unfocused(self, selected: Style) -> Self {
        Self { selected, ..self }
    }

    /// The style of a state or a column of `tone`.
    pub(crate) fn tone(&self, tone: Tone) -> Style {
        match tone {
            Tone::Plain => Style::new(),
            Tone::Dim => self.secondary,
            Tone::Time => self.time,
            Tone::Ready => self.ready,
            Tone::Waiting => self.waiting,
            Tone::Failed => self.failed,
            Tone::Blocking => self.blocking,
        }
    }
}
