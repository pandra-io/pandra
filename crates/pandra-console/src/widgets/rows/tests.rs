use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use super::RowView;
use crate::style::{Coloring, Styles};
use crate::testing::{key, render};

/// 30 rows, each one line high but the last, whose height each case gives.
const ROWS: usize = 30;

/// `view` drawn on 12 lines, the last row `tall` lines high.
fn draw(view: &RowView, tall: usize) {
    let styles = Styles::new(Coloring::Off);
    render(40, 12, |frame| {
        let owners: Vec<usize> = (0..ROWS - 1)
            .chain(std::iter::repeat_n(ROWS - 1, tall))
            .collect();
        let lines: Vec<Line<'static>> = owners
            .iter()
            .map(|row| Line::raw(format!("row {row}")))
            .collect();
        view.draw(frame, frame.area(), lines, owners, ROWS, &styles);
    });
}

#[test]
fn keys_between_two_frames_move_as_single_keys() {
    let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    // Each row: the keys taken after a frame, with no frame between them, and the row selected.
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    // From row 11, the last of the 12 in sight: a page is 12 rows, and half a page 6. Each row
    // also gives the height of the last row.
    let rows: [(&str, Vec<KeyEvent>, usize, usize); 7] = [
        // Half a page lands as six `j` drawn one by one land.
        ("half_page_from_the_last_row_in_sight", vec![ctrl_d], 1, 17),
        ("six_downs", vec![key(KeyCode::Down); 6], 1, 17),
        ("a_page_down", vec![ctrl('f')], 1, 23),
        ("a_page_up", vec![ctrl('b')], 1, 0),
        ("half_a_page_up", vec![ctrl('u')], 1, 5),
        (
            "end_then_half_a_page",
            vec![key(KeyCode::End), ctrl_d],
            1,
            ROWS - 1,
        ),
        // End shows the tall row's last lines, so half a page up scrolls within it.
        (
            "end_then_half_a_page_up_in_a_tall_last_row",
            vec![key(KeyCode::End), ctrl('u')],
            24,
            ROWS - 1,
        ),
    ];
    for (row, keys, tall, selected) in rows {
        let view = RowView::default();
        view.select(11);
        draw(&view, tall);
        for pressed in keys {
            view.handle(pressed, ROWS, |_| false);
        }
        assert_eq!(view.selected(), selected, "{row}");
    }
}

#[test]
fn end_before_the_rows_are_drawn_selects_the_last_row_drawn() {
    let view = RowView::default();
    // Two rows while the pane loads, and 30 once it draws them.
    view.handle(key(KeyCode::End), 2, |_| false);
    draw(&view, 1);
    assert_eq!(view.selected(), ROWS - 1);
}
