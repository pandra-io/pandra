//! What a part's cells and fields say: blank cells and words for what a target leaves unset.

use super::first_part;
use crate::app::App;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{Sandbox, main_lines};

/// The lines of the panel of `kind` over the sandbox's configuration, in the full mode at 78
/// columns.
fn full_panel(sandbox: &Sandbox, kind: super::super::PartKind) -> Vec<String> {
    use crate::screen::Screen as _;
    let lists = crate::testing::block_on(crate::used_by::read_lists(&sandbox.context()))
        .expect("the lists");
    let mut screen = super::super::PartsScreen::new(kind);
    screen.loaded(Ok(Box::new(lists)));
    screen.set_mode(crate::layout::ScreenMode::Full);
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(78, 3)).expect("a test terminal");
    let styles = crate::style::Styles::new(Coloring::Off);
    terminal
        .draw(|frame| screen.draw(frame, ratatui::layout::Rect::new(0, 0, 78, 3), &styles))
        .expect("draw");
    crate::testing::lines(terminal.backend().buffer())
}

/// The value of the field `label` on the main pane's `Details`.
fn field(app: &mut App, label: &str) -> String {
    let lines = main_lines(app);
    let line = lines
        .iter()
        .find(|line| line.trim_start().split("  ").next() == Some(label))
        .unwrap_or_else(|| panic!("no row {label}: {lines:?}"));
    line.trim_start()[label.len()..].trim().to_owned()
}

#[test]
fn a_target_says_what_it_leaves_unset() {
    // Each row: the configuration, the target's cells in the full set, and its `Provider`,
    // `Model`, `Effort`, and `Credential` on its `Details`.
    let rows = [
        (
            "unset",
            "[targets.work]\nharness = \"claude-code\"\n",
            ["work", "claude-code"].as_slice(),
            [
                "claude-code's default",
                "claude-code's default",
                "claude-code's default",
                "none: claude-code's own login",
            ],
        ),
        (
            "unset on pi",
            "[targets.work]\nharness = \"pi\"\n",
            ["work", "pi"].as_slice(),
            [
                "pi's default",
                "pi's default",
                "pi's default",
                "none: pi's own login",
            ],
        ),
        (
            "set",
            "[secrets.work-key]\nenv = \"WK\"\n\n[targets.work]\nharness = \"pi\"\nprovider = \"openrouter\"\nmodel = \"opus\"\neffort = \"high\"\nenv.OPENROUTER_API_KEY = { secret = \"work-key\" }\n",
            ["work", "opus", "work-key", "pi"].as_slice(),
            [
                "openrouter",
                "opus",
                "high",
                "openrouter api-key, secret work-key",
            ],
        ),
    ];
    for (row, config, cells, fields) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(config);
        let lines = full_panel(&sandbox, super::super::PartKind::Target);
        let shown: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(shown, cells, "{row}");
        let mut app = first_part(&sandbox, Section::Targets);
        let shown =
            ["Provider", "Model", "Effort", "Credential"].map(|label| field(&mut app, label));
        assert_eq!(shown, fields, "{row}");
    }
}

#[test]
fn a_secret_s_reference_is_shown_as_written() {
    let sandbox = Sandbox::new();
    sandbox.config("[secrets.api-key]\ncommand = \"pass  show api-key\"\n");
    let lines = full_panel(&sandbox, super::super::PartKind::Secret);
    // The reference keeps both of its spaces, between the name and the store.
    assert_eq!(
        lines[0].trim_end(),
        "api-key pass  show api-key                                             command"
    );
}
