//! The keys pop-up: what can be done where the focus is, under the panel's name or the pop-up's
//! title, then the keys that work everywhere and those that move the focus, as lazygit's keys
//! menu lists its local, global, and navigation keys (`options_menu_action.go`); the box under
//! the rows explains the selected one and names its command, as lazygit's tooltip box sits under
//! its menu (`resizeMenu`).

#[cfg(test)]
mod tests;

use pandra_package::ShownCommand;
use pandra_protocol::CommandLine;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use crate::jobs::{Job, JobOutput};
use crate::list::paragraph_height;
use crate::mouse::{Click, Wheel};
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::Scroll;
use crate::style::Styles;
use crate::text::Naming;
use crate::widgets::viewport::{Keep, Viewport};

/// The pop-up's title.
pub(crate) const KEYS: &str = "Keys";

/// What a row under `Global` ends with: the words, then the command on the row under them.
const COMMANDS: (&str, &str) = ("The commands:", "pandra --help");

/// The keys that work everywhere.
pub(crate) const GLOBAL_KEYS: &[KeyHint] = &[
    KeyHint::new(
        "e",
        "edit the file",
        "Edit the configuration file",
        "Hands the terminal to your editor on the configuration file, and reads it again when the editor ends.",
    ),
    KeyHint::new(
        "?",
        "keys",
        "Show the keys",
        "Lists what can be done where the focus is.",
    ),
    KeyHint::new("q", "quit", "Quit", "Closes the console."),
    KeyHint::new(
        "+",
        "larger",
        "Enlarge what has the focus",
        "Gives what has the focus more of the terminal, from the normal screen mode to half and from half to full.",
    ),
    KeyHint::new(
        "_",
        "smaller",
        "Shrink what has the focus",
        "Gives what has the focus less of the terminal, from the full screen mode to half and from half to normal.",
    ),
    KeyHint::new(
        "y",
        "copy",
        "Copy the selected value",
        "Copies the selected row's value, whole and escaped as it is shown, with the system's clipboard program or through the terminal.",
    ),
    KeyHint::new(
        "ctrl+c",
        "quit",
        "Quit, or cancel a question",
        "Closes the console; at a question, cancels it.",
    ),
];

/// The keys that move the focus and the selection.
pub(crate) const NAVIGATION_KEYS: &[KeyHint] = &[
    KeyHint::new(
        "0-5",
        "focus a panel",
        "Focus a panel",
        "Focuses the panel of that number, from 0 for Settings to 5 for Secrets, on the tab it showed last.",
    ),
    KeyHint::new(
        "tab →",
        "next panel",
        "Focus the next panel",
        "Focuses the panel after the one that has the focus, wrapping around.",
    ),
    KeyHint::new(
        "shift+tab ←",
        "previous panel",
        "Focus the previous panel",
        "Focuses the panel before the one that has the focus, wrapping around. In the main pane, ← goes up to its own panel instead, and Escape still goes back from there.",
    ),
    KeyHint::new(
        "↑↓ j k",
        "move",
        "Move the selection",
        "Moves the selection a row; the main pane follows it.",
    ),
    KeyHint::new(
        "enter",
        "open",
        "Open or act on the row",
        "On a panel's row, focuses the main pane. In the main pane, opens the part a row names, or acts on the row.",
    ),
    KeyHint::new(
        "space",
        "choose",
        "Choose the part a row names",
        "Opens a picker of the parts that fit the row, ending with + New, whether the row names one now or not.",
    ),
    KeyHint::new(
        "esc",
        "back",
        "Go back",
        "Walks the trail of opened parts back one step, or gives the focus back to the panel.",
    ),
    KeyHint::new(
        "[ ]",
        "previous and next tab",
        "Show the previous or next tab",
        "Shows the focused panel's previous or next tab, such as Harnesses after Targets, or the main pane's for a panel without tabs or in the main pane, wrapping around.",
    ),
    KeyHint::new(
        "pgup pgdn",
        "scroll the main pane",
        "Scroll the main pane",
        "Scrolls the main pane a page, whatever has the focus.",
    ),
    KeyHint::new(
        "ctrl+f ctrl+b",
        "page down and up",
        "Scroll the main pane a page",
        "Scrolls the main pane a page down or up, as PgDn and PgUp do, whatever has the focus.",
    ),
    KeyHint::new(
        "ctrl+d ctrl+u",
        "half a page down and up",
        "Scroll the main pane half a page",
        "Scrolls the main pane half a page down or up, whatever has the focus. In a text field, Ctrl-U clears the text instead.",
    ),
    KeyHint::new(
        "home end",
        "start and end",
        "Go to the start or the end",
        "Goes to the start or the end of the main pane.",
    ),
    KeyHint::new(
        "/",
        "filter the panel",
        "Filter the panel",
        "Narrows the panel's list to the rows that hold every word typed; Enter keeps the filter and Escape clears it.",
    ),
];

/// A row of the pop-up.
#[derive(Debug)]
enum Row {
    Heading(String),
    Blank,
    Key {
        hint: KeyHint,
        /// The command it runs or matches, as a shell reads it.
        command: Option<String>,
        /// Whether it is under `Global`, which names the commands' help.
        global: bool,
    },
}

/// The keys pop-up.
#[derive(Debug)]
pub(crate) struct KeysScreen {
    rows: Vec<Row>,
    /// The selected row, always a key's.
    selected: usize,
    viewport: Viewport,
    /// The first row the last frame drew, for a click.
    top: std::cell::Cell<usize>,
    /// How far the box's text is scrolled, and where the last frame drew the box.
    box_scroll: Scroll,
    boxed: std::cell::Cell<Option<Rect>>,
}

impl KeysScreen {
    /// The keys of `focus`, under `heading`, each with the arguments of the command it runs or
    /// matches, then `Global` and the `navigation` keys; a command is shown after `words`,
    /// `pandra` and the console's global options.
    pub(crate) fn new(
        heading: &str,
        focus: Vec<(KeyHint, Option<Vec<String>>)>,
        navigation: &[KeyHint],
        words: &[String],
    ) -> Self {
        let mut rows = Vec::new();
        let shown = |args: Vec<String>| {
            let line = CommandLine::new(words.iter().cloned().chain(args));
            ShownCommand(line.render()).to_string()
        };
        let section = |rows: &mut Vec<Row>, title: &str, keys: Vec<Row>| {
            if keys.is_empty() {
                return;
            }
            if !rows.is_empty() {
                rows.push(Row::Blank);
            }
            rows.push(Row::Heading(title.to_owned()));
            rows.extend(keys);
        };
        let mut local: Vec<Row> = Vec::new();
        for (hint, args) in focus {
            // Each key once, the first that lists it.
            if local
                .iter()
                .any(|row| matches!(row, Row::Key { hint: seen, .. } if seen.key == hint.key))
            {
                continue;
            }
            local.push(Row::Key {
                hint,
                command: args.map(shown),
                global: false,
            });
        }
        section(&mut rows, heading, local);
        let global = GLOBAL_KEYS
            .iter()
            .map(|&hint| Row::Key {
                hint,
                command: (hint.key == "e")
                    .then(|| shown(vec!["config".to_owned(), "edit".to_owned()])),
                global: true,
            })
            .collect();
        section(&mut rows, "Global", global);
        let navigation = navigation
            .iter()
            .map(|&hint| Row::Key {
                hint,
                command: None,
                global: false,
            })
            .collect();
        section(&mut rows, "Navigation", navigation);
        let selected = rows
            .iter()
            .position(|row| matches!(row, Row::Key { .. }))
            .unwrap_or_default();
        Self {
            rows,
            selected,
            viewport: Viewport::default(),
            top: std::cell::Cell::new(0),
            box_scroll: Scroll::default(),
            boxed: std::cell::Cell::new(None),
        }
    }

    /// What the box says of the selected row: a sentence, and each command it names on the row
    /// under the words that name it, two columns deeper and without a period, so that it copies
    /// as it is, as the error pop-up lays out a step's command.
    fn explained(&self) -> Vec<Line<'static>> {
        self.explained_at(self.selected)
    }

    /// What the box says of the row `at`.
    fn explained_at(&self, at: usize) -> Vec<Line<'static>> {
        let Some(Row::Key {
            hint,
            command,
            global,
        }) = self.rows.get(at)
        else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        match command {
            Some(command) => {
                lines.push(Line::from(format!("{} Same as:", hint.explanation)));
                lines.push(Line::from(format!("  {command}")));
            }
            None => lines.push(Line::from(hint.explanation)),
        }
        if *global {
            let (words, command) = COMMANDS;
            lines.push(Line::from(words));
            lines.push(Line::from(format!("  {command}")));
        }
        lines
    }

    /// The box's height at `width` columns inside the pop-up, its border included.
    /// It is as tall as the explanation of the row that wraps to the most lines, so the pop-up
    /// keeps one height whichever row is selected.
    fn box_height(&self, width: u16) -> usize {
        (0..self.rows.len())
            .map(|at| paragraph_height(self.explained_at(at), width.saturating_sub(2)))
            .max()
            .unwrap_or_default()
            + 2
    }

    /// How far the box's text scrolls in `boxed`, at most until its last line shows.
    fn box_scroll(&self, boxed: Rect) -> u16 {
        self.boxed.set(Some(boxed));
        let lines = paragraph_height(self.explained(), boxed.width.saturating_sub(2));
        let scroll = self.box_scroll.clamp(lines, boxed.height.saturating_sub(2));
        u16::try_from(scroll).unwrap_or(u16::MAX)
    }

    /// Scrolls another row's box to its top, within its last page in the last frame's box, so
    /// that keys taken before the next frame land as they land one frame at a time.
    fn box_changed(&self) {
        self.box_scroll.reset();
        if let Some(boxed) = self.boxed.get() {
            self.box_scroll(boxed);
        }
    }

    /// The area of the rows inside `area`, above the box.
    fn rows_area(&self, area: Rect) -> Rect {
        // The selected row keeps one line, whatever the box's text needs.
        let boxed = u16::try_from(self.box_height(area.width))
            .unwrap_or(u16::MAX)
            .min(area.height.saturating_sub(1));
        Rect {
            height: area.height.saturating_sub(boxed),
            ..area
        }
    }

    /// Moves the selection to the next key's row the way `way` turns.
    fn step(&mut self, way: Wheel) {
        let mut at = self.selected;
        loop {
            at = match (way, at.checked_sub(1)) {
                (Wheel::Down, _) => at + 1,
                (Wheel::Up, Some(up)) => up,
                (Wheel::Up, None) => return,
            };
            match self.rows.get(at) {
                None => return,
                Some(Row::Key { .. }) => {
                    self.selected = at;
                    self.box_changed();
                    return;
                }
                Some(_) => {}
            }
        }
    }

    /// The selected row's key as typed, once the pop-up closes; none for a row of several keys.
    fn pressed(&self) -> Action {
        match self.rows.get(self.selected) {
            Some(Row::Key { hint, .. }) => typed(hint.key).map_or(Action::None, Action::Press),
            _ => Action::None,
        }
    }
}

/// The key `key` names, as typed: one character, `enter`, `esc`, `space`, `tab`, or `ctrl+` and a
/// character; none for a name of several keys, such as `0-5` or `pgup pgdn`.
fn typed(key: &str) -> Option<KeyEvent> {
    let one = |text: &str| {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    };
    if let Some(c) = key.strip_prefix("ctrl+").and_then(one) {
        return Some(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    }
    let code = match key {
        "enter" => KeyCode::Enter,
        "esc" => KeyCode::Esc,
        "space" => KeyCode::Char(' '),
        "tab" => KeyCode::Tab,
        _ => KeyCode::Char(one(key)?),
    };
    Some(KeyEvent::new(code, KeyModifiers::NONE))
}

impl Screen for KeysScreen {
    fn title(&self) -> Naming {
        KEYS.into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        vec![
            KeyHint::new("↑↓", "move", "Move", "Moves to the previous or next key."),
            KeyHint::new(
                "enter",
                "run",
                "Run the key",
                "Closes the keys and does what the selected key does.",
            ),
            KeyHint::new("esc", "close", "Close", "Closes the keys."),
        ]
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let width = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Key { hint, .. } => Some(crate::text::width(hint.key)),
                _ => None,
            })
            .max()
            .unwrap_or_default();
        let lines: Vec<Line<'static>> = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| match row {
                Row::Heading(title) => Line::styled(title.clone(), styles.heading),
                Row::Blank => Line::from(""),
                Row::Key { hint, .. } => {
                    // The key column is right-aligned, as lazygit's menu aligns it.
                    let pad = " ".repeat(width.saturating_sub(crate::text::width(hint.key)));
                    // The selected row is marked `›`, as a pop-up's list marks it; the keys are
                    // not numbered, since each row shows its own.
                    let mark = if index == self.selected { "› " } else { "  " };
                    let line = Line::from(vec![
                        Span::raw(mark),
                        Span::styled(format!("{pad}{}", hint.key), styles.key),
                        Span::raw(format!("  {}", hint.description)),
                    ]);
                    if index == self.selected {
                        line.style(styles.selected)
                    } else {
                        line
                    }
                }
            })
            .collect();
        let rows = self.rows_area(area);
        let top = self.viewport.follow(
            lines.len(),
            usize::from(rows.height),
            self.selected..=self.selected,
            Keep::Start,
        );
        self.top.set(top);
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(top).collect::<Vec<_>>()),
            rows,
        );
        let boxed = Rect {
            y: rows.bottom(),
            height: area.height.saturating_sub(rows.height),
            ..area
        };
        frame.render_widget(
            Paragraph::new(self.explained())
                .wrap(Wrap { trim: false })
                .block(Block::bordered())
                .scroll((self.box_scroll(boxed), 0)),
            boxed,
        );
    }

    fn click(&mut self, area: Rect, column: u16, row: u16) -> Click {
        let rows = self.rows_area(area);
        if !rows.contains(ratatui::layout::Position::new(column, row)) {
            return Click::Missed;
        }
        let at = self.top.get() + usize::from(row - rows.y);
        match self.rows.get(at) {
            Some(Row::Key { .. }) if at == self.selected => Click::OnSelected,
            Some(Row::Key { .. }) => {
                self.selected = at;
                self.box_changed();
                Click::Selected
            }
            _ => Click::Missed,
        }
    }

    fn wheel_at(&mut self, area: Rect, column: u16, row: u16, wheel: Wheel) {
        let _ = column;
        if row < self.rows_area(area).bottom() {
            self.step(wheel);
            return;
        }
        // Under the rows, the box's text scrolls two lines, as a text does.
        self.box_scroll.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.step(Wheel::Up),
            KeyCode::Down | KeyCode::Char('j') => self.step(Wheel::Down),
            KeyCode::Enter => return self.pressed(),
            // As lazydocker's menu closes on `q` as on Escape.
            KeyCode::Char('q') => return Action::Pop,
            // A box taller than the pop-up leaves, such as one naming a long command, scrolls.
            _ => {
                self.box_scroll.handle_keys(key);
            }
        }
        Action::None
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }

    fn height(&self, width: u16, _styles: &Styles) -> usize {
        self.rows.len() + self.box_height(width)
    }
}
