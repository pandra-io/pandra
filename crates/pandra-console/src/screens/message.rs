//! A screen of lines the console already holds, such as an error it could not show elsewhere.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;

use crate::item::Item;
use crate::jobs::{Job, JobOutput};
use crate::list::{draw_error_from, error_height};
use crate::mouse::Wheel;
use crate::screen::{Action, KeyHint, Screen};
use crate::screens::common::Scroll;
use crate::style::Styles;
use crate::text::{ErrorView, Naming};

/// An error the main pane shows in place of an item's view, such as a local project that does not
/// build, laid out as the error pop-up lays it out, titled `Error`.
pub(crate) struct ErrorScreen {
    error: ErrorView,
    scroll: Scroll,
}

impl ErrorScreen {
    pub(crate) fn new(error: ErrorView) -> Self {
        Self {
            error,
            scroll: Scroll::default(),
        }
    }
}

impl Screen for ErrorScreen {
    fn title(&self) -> Naming {
        "Error".into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        Vec::new()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        let rows = error_height(&self.error, area.width, styles);
        let scroll = u16::try_from(self.scroll.clamp(rows, area.height)).unwrap_or(u16::MAX);
        draw_error_from(frame, area, &self.error, styles, scroll);
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        error_height(&self.error, width, styles)
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.scroll.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.scroll.handle_keys(key) {
            Action::None
        } else {
            // In the main pane, its panel's keys work.
            Action::Unhandled
        }
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }

    fn refreshed(&mut self, item: &Item) -> bool {
        if let Item::Error { error, .. } = item {
            self.error.clone_from(error);
        }
        false
    }
}

/// What a finished change said in more lines than the bottom line holds, such as a save's
/// warnings, or an error: each laid out as the error pop-up lays it out, read by scrolling, closed
/// with Escape or Enter.
pub(crate) struct NoticeScreen {
    title: String,
    views: Vec<ErrorView>,
    scroll: Scroll,
}

impl NoticeScreen {
    fn text(&self, width: u16, styles: &Styles) -> Vec<Line<'static>> {
        self.views
            .iter()
            .flat_map(|view| view.rows(width, styles))
            .collect()
    }

    /// The error pop-up of `error`, titled `Error`.
    pub(crate) fn error(error: ErrorView) -> Self {
        Self::of("Error", vec![error])
    }

    /// A pop-up titled `title` of each of `views`, one under the other.
    pub(crate) fn of(title: &str, views: Vec<ErrorView>) -> Self {
        Self {
            title: title.to_owned(),
            views,
            scroll: Scroll::default(),
        }
    }
}

impl Screen for NoticeScreen {
    fn title(&self) -> Naming {
        self.title.clone().into()
    }

    fn keys(&self) -> Vec<KeyHint> {
        vec![
            KeyHint::new("↑↓", "scroll", "Scroll", "Moves the text a line."),
            KeyHint::new("enter", "close", "Close", "Closes the pop-up."),
        ]
    }

    fn height(&self, width: u16, styles: &Styles) -> usize {
        self.text(width, styles).len()
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, styles: &Styles) {
        self.scroll
            .draw_paragraph(frame, area, self.text(area.width, styles));
    }

    fn wheel(&mut self, wheel: Wheel) {
        self.scroll.wheel(wheel);
    }

    fn handle(&mut self, key: KeyEvent) -> Action {
        if self.scroll.handle_keys(key) {
            return Action::None;
        }
        if key.code == KeyCode::Enter {
            Action::Pop
        } else {
            Action::None
        }
    }

    fn loaded(&mut self, _output: JobOutput) {}

    fn reload(&self) -> Option<Job> {
        None
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::layout::Rect;

    use super::NoticeScreen;
    use crate::screen::Screen;
    use crate::style::{Coloring, Styles};
    use crate::testing::{key, lines};
    use crate::text::ErrorView;

    /// `screen` drawn in an area of 40 by 5.
    fn drawn(screen: &NoticeScreen) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(40, 5)).expect("a test terminal");
        let styles = Styles::new(Coloring::Off);
        terminal
            .draw(|frame| screen.draw(frame, Rect::new(0, 0, 40, 5), &styles))
            .expect("draw");
        lines(terminal.backend().buffer())
    }

    #[test]
    fn scrolling_stops_at_the_last_line() {
        let long = (1..=8).map(|n| format!("line {n}")).collect::<Vec<_>>();
        let rows = [
            // A message shorter than the pop-up does not scroll away.
            (
                "one line",
                vec!["no value there".to_owned()],
                "no value there",
                "no value there",
            ),
            // A longer one scrolls until its last line shows at the bottom, and no further.
            ("eight lines", long, "line 4", "line 8"),
        ];
        for (row, text, first, last) in rows {
            let mut screen = NoticeScreen::error(ErrorView::notice(&text.join("\n")));
            for _ in 0..20 {
                screen.handle(key(KeyCode::Down));
            }
            let shown = drawn(&screen);
            let shown: Vec<&str> = shown
                .iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty())
                .collect();
            assert_eq!(shown.first().copied(), Some(first), "{row}: {shown:?}");
            assert_eq!(shown.last().copied(), Some(last), "{row}: {shown:?}");
        }
    }
}
