use std::sync::Arc;

use pandra_ops::config_show;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Modifier;

use super::{Defaults, DefaultsRow, DefaultsTab, Setting, SettingsPanel, defaults_of};
use crate::app::{App, Outcome};
use crate::item::ItemId;
use crate::screen::Screen;
use crate::screens::parts::PartKind;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, answer_field, block_on, cursor_line, drawn, file, focus_panel, idle, key, lines,
    main_lines, open_main, panel_lines, popup_text, render_screen, settle, text, underlined,
    wait_until,
};

mod changes;

/// The target `work`, which `[defaults]` can name.
const WORK: &str = "[targets.work]\nharness = \"claude-code\"\n";

/// The keys of `[defaults]` as the Settings panel reads them from `config`, or without a file.
fn read(config: Option<&str>) -> Defaults {
    let sandbox = Sandbox::new();
    if let Some(config) = config {
        sandbox.config(config);
    }
    let document = block_on(config_show(&sandbox.context())).expect("config show");
    defaults_of(&document)
}

/// The lines of the `Defaults` tab of `defaults` drawn on `width` by `height`, each without its
/// trailing spaces.
fn tab_lines(defaults: Defaults, width: u16, height: u16) -> Vec<String> {
    let tab = DefaultsTab::new(Arc::new(defaults));
    lines(&render_screen(&tab, width, height, Coloring::On))
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .collect()
}

/// The first line of `buffer` as runs of text, each with whether it is dim, up to its last
/// character that is not a space.
fn runs(buffer: &Buffer) -> Vec<(String, bool)> {
    let line = &lines(buffer)[0];
    let end = line.trim_end().chars().count();
    let mut runs: Vec<(String, bool)> = Vec::new();
    for x in 0..u16::try_from(end).expect("a column") {
        let cell = &buffer[(x, 0)];
        let dim = cell.modifier.contains(Modifier::DIM);
        match runs.last_mut() {
            Some((text, last)) if *last == dim => text.push_str(cell.symbol()),
            _ => runs.push((cell.symbol().to_owned(), dim)),
        }
    }
    runs
}

/// The Settings panel's row read from `config`, drawn `width` columns wide.
fn panel_row(config: Option<&str>, width: u16) -> Vec<(String, bool)> {
    let mut panel = SettingsPanel::new();
    panel.loaded(Ok(Box::new(read(config))));
    runs(&render_screen(&panel, width, 1, Coloring::On))
}

/// `text` in a dim run of the row.
fn dim(text: &str) -> (String, bool) {
    (text.to_owned(), true)
}

/// `text` in a plain run of the row.
fn plain(text: &str) -> (String, bool) {
    (text.to_owned(), false)
}

#[test]
fn the_row_sums_up_the_defaults() {
    let set = format!(
        "{WORK}\n[defaults]\ntarget = \"work\"\nbackend = \"vm\"\n\n[defaults.env]\nA = \"1\"\nB = \"2\"\n"
    );
    let claude = "[targets.claude]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"claude\"\nbackend = \"host\"\n\n[defaults.env]\nA = \"1\"\n";
    let rows = [
        ("no_file", None, 80, vec![dim("target none · backend host")]),
        (
            "set",
            Some(claude),
            38,
            vec![
                dim("target "),
                plain("claude"),
                dim(" · backend "),
                plain("host"),
                dim(" · 1 env"),
            ],
        ),
        (
            "narrow",
            Some(set.as_str()),
            24,
            vec![
                dim("target "),
                plain("work"),
                dim(" · backend "),
                plain("v…"),
            ],
        ),
    ];
    for (row, config, width, expected) in rows {
        assert_eq!(panel_row(config, width), expected, "{row}");
    }
}

#[test]
fn defaults_read_both_table_forms() {
    let tables = read(Some(&format!(
        "{WORK}\n[defaults]\ntarget = \"work\"\n\n[defaults.env]\nA = \"1\"\nB = \"2\"\n"
    )));
    let inline = read(Some(&format!(
        "defaults = {{ target = \"work\", env = {{ A = \"1\", B = \"2\" }} }}\n\n{WORK}"
    )));
    let built_in = |value: &str| Setting {
        value: value.to_owned(),
        set: false,
    };
    let expected = Defaults {
        target: Some("work".to_owned()),
        backend: built_in("host"),
        permission_mode: built_in("auto"),
        env: [("A", "1"), ("B", "2")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into(),
        env_count: 2,
        hooks: Setting {
            value: true,
            set: false,
        },
        instruction_sources: Setting::default(),
        skill_sources: Setting::default(),
        preload_skills: Setting::default(),
    };
    assert_eq!((&tables, &inline), (&expected, &expected));
}

#[test]
fn both_table_forms_keep_the_first_variables_by_name() {
    // `Z_FIRST` first in the file, then 100 names that sort before it.
    let inline: Vec<String> = (0..100).map(|n| format!("A{n:03} = \"x\"")).collect();
    let rows = [
        (
            "tables",
            format!("[defaults.env]\nZ_FIRST = \"z\"\n{}\n", inline.join("\n")),
        ),
        (
            "inline",
            format!(
                "defaults = {{ env = {{ Z_FIRST = \"z\", {} }} }}\n",
                inline.join(", ")
            ),
        ),
    ];
    let expected: Vec<String> = (0..100).map(|n| format!("A{n:03}")).collect();
    for (label, file) in rows {
        let defaults = read(Some(&file));
        let kept: Vec<&String> = defaults.env.keys().collect();
        assert_eq!(kept, expected.iter().collect::<Vec<_>>(), "{label}");
        assert_eq!(defaults.env_count, 101, "{label}");
    }
}

#[test]
fn the_tab_has_a_row_for_every_key() {
    let every = format!(
        "{WORK}\n[defaults]\ntarget = \"work\"\nbackend = \"vm\"\npermission-mode = \"bypass\"\nhooks = false\ninstruction-sources = [\"home\", \"pandra\"]\nskill-sources = [\"pandra\"]\npreload-skills = [\"decide\"]\n\n[defaults.env]\nHTTPS_PROXY = \"http://proxy.corp.example:8080\"\nNO_PROXY = \"localhost\"\n"
    );
    let rows: [(&str, Option<&str>, &[&str], bool); 2] = [
        (
            "empty_file",
            None,
            &[
                "target               none (Pandra picks the harness)",
                "backend              host (built-in)",
                "permission-mode      auto (built-in)",
                "env                  none",
                "hooks                true (built-in)",
                "instruction-sources  [] (built-in)",
                "skill-sources        [] (built-in)",
                "preload-skills       [] (built-in)",
            ],
            true,
        ),
        (
            "every_key_set",
            Some(&every),
            &[
                "target               work",
                "backend              vm",
                "permission-mode      bypass",
                "env                  2 variables",
                "  HTTPS_PROXY        \"http://proxy.corp.example:8080\"",
                "  NO_PROXY           \"localhost\"",
                "hooks                false",
                "instruction-sources  [\"home\", \"pandra\"]",
                "skill-sources        [\"pandra\"]",
                "preload-skills       [\"decide\"]",
            ],
            false,
        ),
    ];
    for (row, config, expected, dim) in rows {
        let tab = DefaultsTab::new(Arc::new(read(config)));
        let buffer = render_screen(&tab, 80, 12, Coloring::On);
        let shown: Vec<String> = lines(&buffer)
            .iter()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(shown, expected, "{row}");
        for y in 0..u16::try_from(expected.len()).expect("a row") {
            // A row's label and its value.
            for x in [0, 21] {
                assert_eq!(
                    buffer[(x, y)].modifier.contains(Modifier::DIM),
                    dim,
                    "{row}: {}, column {x}",
                    expected[usize::from(y)]
                );
            }
        }
    }
}

/// A value of 250 characters, which ends with a mark.
fn long_value() -> String {
    format!("https://proxy.example/{}END-OF-VALUE", "a".repeat(216))
}

/// The lines of `name`'s row in `shown`, joined: the first whole and each later one after
/// `column`, which holds only its indent.
fn joined(shown: &[String], name: &str, column: usize) -> String {
    let start = shown
        .iter()
        .position(|line| line.starts_with(&format!("  {}", &name[..10])))
        .unwrap_or_else(|| panic!("no row of {name}: {shown:#?}"));
    let end = shown
        .iter()
        .position(|line| line.starts_with("hooks"))
        .expect("the hooks row");
    let mut joined = shown[start].clone();
    for line in &shown[start + 1..end] {
        let (indent, rest) = line.split_at(column);
        assert_eq!(
            indent.trim(),
            "",
            "a line before the values' column: {line}"
        );
        joined.push_str(rest);
    }
    joined
}

#[test]
fn a_long_value_shows_whole() {
    let name_of_forty = "A_VARIABLE_NAME_OF_FORTY_CHARACTERS_LONG";
    // The main pane's inside at 80 by 24 and at 60 by 15, and the values' column: after
    // `instruction-sources`, or at half the narrow pane's width.
    let rows = [
        ("wide", "HTTPS_PROXY", 52, 21, "  HTTPS_PROXY        "),
        (
            "narrow_long_name",
            name_of_forty,
            38,
            19,
            "  A_VARIABLE_NAME_OF_FORTY_CHARACTERS_LONG  ",
        ),
    ];
    for (row, name, width, column, label) in rows {
        let defaults = read(Some(&format!(
            "[defaults.env]\n{name} = \"{}\"\n",
            long_value()
        )));
        let shown = tab_lines(defaults, width, 40);
        assert_eq!(
            joined(&shown, name, column),
            format!("{label}\"{}\"", long_value()),
            "{row}: {shown:#?}"
        );
    }
}

/// A file whose one variable `V` holds `value`, written as a literal string.
fn one_variable(value: &str) -> Defaults {
    read(Some(&format!("[defaults.env]\nV = '{value}'\n")))
}

/// The line of the tab of `defaults` that starts with `start`.
fn line_of(defaults: Defaults, start: &str) -> String {
    tab_lines(defaults, 2_000, 120)
        .into_iter()
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line {start}"))
}

#[test]
fn the_tab_bounds_what_it_shows() {
    let rows = [
        (
            "long_value",
            "a".repeat(1_200),
            format!(
                "  V                  \"{} … 200 more characters",
                "a".repeat(1_000)
            ),
        ),
        (
            "escaped_at_the_limit",
            format!("{}{}", "\\".repeat(600), "a".repeat(400)),
            format!(
                "  V                  \"{}{}\"",
                "\\\\".repeat(600),
                "a".repeat(400)
            ),
        ),
        (
            "escaped_past_the_limit",
            format!("{}{}", "\\".repeat(600), "a".repeat(401)),
            format!(
                "  V                  \"{}{} … 1 more character",
                "\\\\".repeat(600),
                "a".repeat(400)
            ),
        ),
    ];
    for (row, value, expected) in rows {
        assert_eq!(line_of(one_variable(&value), "  V"), expected, "{row}");
    }
    // Eighteen skills of 60 characters: the first sixteen whole, 40 characters of the
    // seventeenth, and the 20 characters left of it and the 60 of the last left out.
    let skills = (0..18)
        .map(|at| format!("\"s{at:02}-{}\"", "a".repeat(56)))
        .collect::<Vec<_>>()
        .join(", ");
    let shown = line_of(
        read(Some(&format!("[defaults]\npreload-skills = [{skills}]\n"))),
        "preload-skills",
    );
    assert!(
        shown.starts_with("preload-skills       [\"s00-")
            && shown.ends_with(&format!("\"s16-{} … 80 more characters", "a".repeat(36)))
            && shown.matches("\", \"").count() == 16,
        "long_list: {shown}"
    );
    let many = (0..=100)
        .map(|at| format!("V{at:03} = \"x\"\n"))
        .collect::<Vec<_>>()
        .concat();
    let defaults = read(Some(&format!("[defaults.env]\n{many}")));
    let summary: String = super::summary(&defaults)
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    let shown = tab_lines(defaults, 80, 120);
    let variables: Vec<&String> = shown
        .iter()
        .filter(|line| line.starts_with("  V"))
        .collect();
    assert_eq!(
        (
            variables.first().map(|line| line.as_str()),
            variables.last().map(|line| line.as_str()),
            variables.len(),
        ),
        (
            Some("  V000               \"x\""),
            Some("  V099               \"x\""),
            100
        ),
        "many_variables"
    );
    assert!(
        shown.iter().any(|line| line == "… 1 more variable"),
        "many_variables: {shown:#?}"
    );
    assert!(
        shown
            .iter()
            .any(|line| line == "env                  101 variables"),
        "many_variables: {shown:#?}"
    );
    assert_eq!(summary, "target none · backend host · 101 env");
}

#[test]
fn y_copies_the_whole_value() {
    let value = format!("{}LAST", "a".repeat(1_196));
    let mut tab = DefaultsTab::new(Arc::new(one_variable(&value)));
    // Past `target`, `backend`, `permission-mode`, and `env` to the variable.
    for _ in 0..4 {
        tab.handle(key(KeyCode::Down));
    }
    assert_eq!(tab.copied(), Some(format!("\"{}LAST\"", "a".repeat(1_196))));
}

#[test]
fn the_tab_follows_the_panels_read() {
    let sandbox = Sandbox::new();
    sandbox.config("[defaults]\npermission-mode = \"bypass\"\n");
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Settings);
    let main = app.panes.main().expect("the main pane");
    assert!(main.screen.reload().is_none(), "the tab reads nothing");
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.contains("backend              host (built-in)")),
        "{:#?}",
        main_lines(&mut app)
    );
    sandbox.config("[defaults]\nbackend = \"vm\"\n");
    app.tick();
    idle(&mut app);
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.trim_end().ends_with("backend              vm")),
        "{:#?}",
        main_lines(&mut app)
    );
}

#[test]
fn a_broken_file_shows_its_error() {
    let sandbox = Sandbox::new();
    sandbox.config("[defaults]\nbackend = 3\n");
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Settings);
    assert_eq!(panel_lines(&mut app, Section::Settings)[0].trim(), "error");
    let shown = main_lines(&mut app).join("\n");
    assert!(shown.contains("defaults.backend"), "{shown}");
}

#[test]
fn the_panel_copies_and_filters_nothing() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    focus_panel(&mut app, Section::Settings);
    app.key(key(KeyCode::Char('y')));
    let shown = text(&crate::testing::drawn(&mut app, 120, 40));
    assert!(shown.contains("Nothing to copy"), "{shown}");
    app.key(key(KeyCode::Char('/')));
    assert!(
        matches!(app.key(key(KeyCode::Char('q'))), Outcome::Quit),
        "`q` after `/` quits"
    );
}
