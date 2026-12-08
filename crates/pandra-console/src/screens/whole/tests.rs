use std::sync::Arc;

use ratatui::crossterm::event::KeyCode;

use super::{TextScreen, wrapped};
use crate::screen::Screen;
use crate::screens::package::Whole;
use crate::style::{Coloring, Styles};
use crate::testing::{key, lines, render_screen};

#[test]
fn a_line_wraps_as_it_is_drawn_escaped() {
    // Each row: the text, the columns, and where the first line's text ends and the next starts.
    let rows = [
        (
            "at the last space within the line",
            "one two three",
            9,
            (7, 8),
        ),
        ("a word wider than the line is cut", "abcdefgh", 3, (3, 3)),
        ("at a line feed", "ab\ncd", 10, (2, 3)),
        (
            "at a carriage return and a line feed",
            "ab\r\ncd",
            10,
            (2, 4),
        ),
        (
            "a control character takes its escape's cells",
            "\u{1b}abc",
            7,
            (2, 2),
        ),
        (
            "the spaces where it breaks are dropped",
            "ab  cd",
            3,
            (2, 4),
        ),
        (
            "a longer run of spaces starts the next line",
            "ab    cd",
            3,
            (2, 2),
        ),
        ("a line feed after the dropped space", "abc \nd", 3, (3, 5)),
        (
            "a longer run before a word that wraps starts the next line",
            "ab    cd",
            7,
            (2, 2),
        ),
        (
            "a grapheme is never split",
            "abc\u{1f1ef}\u{1f1f5}",
            4,
            (3, 3),
        ),
        (
            "characters that take no cell fill it by bytes",
            &format!("e{}", "\u{301}".repeat(20)),
            1,
            (15, 15),
        ),
        ("the end of the text", "ab", 10, (2, 2)),
    ];
    for (name, text, columns, line) in rows {
        assert_eq!(wrapped(text, 0, columns), line, "{name}");
    }
}

/// The pop-up of `text`.
fn screen(text: &str) -> TextScreen {
    let whole = Whole {
        title: "Instructions",
        text: Arc::from(text),
    };
    TextScreen::new(&whole, "notifier")
}

/// The lines `screen` draws on `width` by `height`.
fn shown(screen: &TextScreen, width: u16, height: u16) -> Vec<String> {
    lines(&render_screen(screen, width, height, Coloring::Off))
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .collect()
}

#[test]
fn the_text_scrolls_to_its_end() {
    let mut screen = screen("one two three\n\nfour\u{7}");
    let styles = Styles::new(Coloring::Off);
    assert_eq!(screen.height(8, &styles), 5);
    assert_eq!(shown(&screen, 8, 3), ["one two", "three", ""]);
    let _ = screen.handle(key(KeyCode::PageDown));
    let _ = screen.handle(key(KeyCode::PageDown));
    // The last page, the bell escaped on a line of its own.
    assert_eq!(shown(&screen, 8, 3), ["", "four", "\\u{7}"]);
    let _ = screen.handle(key(KeyCode::Up));
    assert_eq!(shown(&screen, 8, 3), ["three", "", "four"]);
}

#[test]
fn a_text_of_many_lines_keeps_only_the_starts_it_showed() {
    let screen = screen(&"a\n".repeat(100_000));
    let styles = Styles::new(Coloring::Off);
    let height = screen.height(20, &styles);
    assert_eq!(shown(&screen, 20, 10), vec!["a"; 10]);
    let kept = screen.starts.borrow().lines.len();
    assert!(
        height >= 100 && kept <= 1_000,
        "{height} lines tall, {kept} kept"
    );
}

#[test]
fn a_new_width_keeps_the_top_line_in_sight() {
    let mut screen = screen("aa bb cc dd");
    assert_eq!(shown(&screen, 5, 1), ["aa bb"]);
    let _ = screen.handle(key(KeyCode::Down));
    assert_eq!(shown(&screen, 5, 1), ["cc dd"]);
    assert_eq!(shown(&screen, 2, 1), ["cc"]);
}
