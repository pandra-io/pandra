//! The colors that set a list's rows apart.

use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::sections::Panel;
use crate::style::Coloring;
use crate::testing::{Sandbox, drawn, idle, key};

#[test]
fn the_followed_panel_s_row_is_dark_blue() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    // The first row of each panel, its selected one: its background, and whether it is bold.
    let rows = [
        ("color", Coloring::On, (Color::Indexed(24), true)),
        ("no color", Coloring::Off, (Color::Reset, true)),
    ];
    for (row, coloring, agents) in rows {
        let mut app = sandbox.app(coloring);
        idle(&mut app);
        // Enter on the Agents panel's row gives the main pane the focus.
        app.key(key(KeyCode::Enter));
        idle(&mut app);
        let area = Rect::new(0, 0, 120, 40);
        let panels = crate::layout::arrange(area, &app.panes.view(app.mode)).panels;
        let buffer = drawn(&mut app, area.width, area.height);
        let first_row = |panel: Panel| {
            let rect = panels[panel.index()];
            let cell = &buffer[(rect.x + 1, rect.y + 1)];
            (cell.bg, cell.modifier.contains(Modifier::BOLD))
        };
        assert_eq!(first_row(Panel::Agents), agents, "{row}: Agents");
        assert_eq!(
            first_row(Panel::Sessions),
            (Color::Reset, false),
            "{row}: Sessions"
        );
    }
}
