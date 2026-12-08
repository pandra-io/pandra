use std::sync::Arc;

use pandra_fs::CancelToken;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;

use crate::app::App;
use crate::item::{Item, ItemId};
use crate::jobs::{self, Jobs};
use crate::layout::arrange;
use crate::panes::Focus;
use crate::prompter::ConsolePrompter;
use crate::screen::Screen;
use crate::screens::parts::PartKind;
use crate::sections::{Panel, Section};
use crate::style::Coloring;
use crate::testing::{
    Probe, ProbeLog, Sandbox, drawn, focus_panel, idle, key, lines, main_lines, open_main,
    panel_lines, ready, select_row, type_text,
};

/// Two targets, and the agents `alpha` and `beta`, which select `work` and `home`.
const TWO_AGENTS: &str = "[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[agents.alpha]\ntarget = \"work\"\n\n[agents.beta]\ntarget = \"home\"\n";

/// A console of the stored agents `alpha` and `beta` with [`TWO_AGENTS`].
fn two_agents(sandbox: &Sandbox) -> App {
    sandbox.project("alpha", "");
    sandbox.project("beta", "");
    sandbox.config(TWO_AGENTS);
    sandbox.app(Coloring::On)
}

/// Whether the main pane's rows hold `text`.
fn main_shows(app: &mut App, text: &str) -> bool {
    main_lines(app).iter().any(|line| line.contains(text))
}

/// The console on `alpha`'s tree with its `Target` row selected, then Enter on it: the target
/// `work` opened in Targets.
fn opened_from_the_tree(sandbox: &Sandbox) -> App {
    let mut app = two_agents(sandbox);
    open_main(&mut app);
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    app
}

#[test]
fn keys_move_the_focus() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    let rows: [(&str, &[KeyCode], Section); 12] = [
        ("3", &[KeyCode::Char('3')], Section::Targets),
        ("0", &[KeyCode::Char('0')], Section::Settings),
        ("1", &[KeyCode::Char('1')], Section::Sessions),
        (
            "tab_wraps_to_settings",
            &[KeyCode::Char('5'), KeyCode::Tab],
            Section::Settings,
        ),
        ("tab from Settings", &[KeyCode::Tab], Section::Sessions),
        (
            "left_from_sessions",
            &[KeyCode::Char('1'), KeyCode::Left],
            Section::Settings,
        ),
        (
            "backtab from Settings",
            &[KeyCode::BackTab],
            Section::Secrets,
        ),
        (
            "right from Agents",
            &[KeyCode::Char('2'), KeyCode::Right],
            Section::Targets,
        ),
        ("left from Targets", &[KeyCode::Left], Section::Agents),
        (
            "tab from the main pane following Targets",
            &[KeyCode::Char('3'), KeyCode::Enter, KeyCode::Tab],
            Section::Mcp,
        ),
        (
            "left from the main pane goes up to Targets",
            &[KeyCode::Char('3'), KeyCode::Enter, KeyCode::Left],
            Section::Targets,
        ),
        (
            "right from Agents to the Harnesses tab last shown",
            &[
                KeyCode::Char('3'),
                KeyCode::Char(']'),
                KeyCode::Char('2'),
                KeyCode::Right,
            ],
            Section::Harnesses,
        ),
    ];
    for (row, pressed, focused) in rows {
        for &code in pressed {
            app.key(key(code));
            idle(&mut app);
        }
        assert_eq!(app.panes.focus(), Focus::Panel(focused), "{row}");
        let buffer = drawn(&mut app, 80, 24);
        let panels = arrange(Rect::new(0, 0, 80, 24), &app.panes.view(app.mode)).panels;
        for (each, panel) in Panel::ALL.into_iter().zip(panels) {
            let corner = if each == Panel::of(focused) {
                "┏"
            } else {
                "┌"
            };
            assert_eq!(
                buffer[(panel.x, panel.y)].symbol(),
                corner,
                "{row}: {each:?}"
            );
        }
    }
}

#[test]
fn the_main_pane_follows_the_selection() {
    let sandbox = Sandbox::new();
    let mut app = two_agents(&sandbox);
    assert!(
        main_shows(&mut app, "work (this agent)"),
        "{:?}",
        main_lines(&mut app)
    );
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    idle(&mut app);
    assert!(
        main_shows(&mut app, "home (this agent)"),
        "{:?}",
        main_lines(&mut app)
    );
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
}

#[test]
fn enter_focuses_the_main_pane_and_escape_gives_it_back() {
    let sandbox = Sandbox::new();
    let mut app = two_agents(&sandbox);
    app.key(key(KeyCode::Enter));
    assert_eq!(app.panes.focus(), Focus::Main);
    let main = arrange(Rect::new(0, 0, 80, 24), &app.panes.view(app.mode)).main;
    assert_eq!(drawn(&mut app, 80, 24)[(main.x, main.y)].symbol(), "┏");
    app.key(key(KeyCode::Esc));
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert_eq!(drawn(&mut app, 80, 24)[(main.x, main.y)].symbol(), "┌");
}

#[test]
fn escape_goes_back_to_the_row_a_part_was_opened_from() {
    let sandbox = Sandbox::new();
    let mut app = opened_from_the_tree(&sandbox);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Targets);
    assert_eq!(
        app.panes
            .panel(Section::Targets)
            .screen
            .item()
            .map(|item| item.id()),
        Some(ItemId::Part(PartKind::Target, "work".to_owned()))
    );
    assert!(
        main_shows(&mut app, "Used by"),
        "{:?}",
        main_lines(&mut app)
    );
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    let main = app.panes.main().expect("the tree");
    assert_eq!(main.screen.position().map(|(at, _)| at), Some(3));
    assert!(
        main_shows(&mut app, "work (this agent)"),
        "{:?}",
        main_lines(&mut app)
    );
}

#[test]
fn left_goes_up_to_the_list_and_keeps_the_trail() {
    let sandbox = Sandbox::new();
    let mut app = opened_from_the_tree(&sandbox);
    app.key(key(KeyCode::Left));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets));
    assert_eq!(
        app.panes
            .panel(Section::Targets)
            .screen
            .item()
            .map(|item| item.id()),
        Some(ItemId::Part(PartKind::Target, "work".to_owned()))
    );
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    let main = app.panes.main().expect("the tree");
    assert_eq!(main.screen.position().map(|(at, _)| at), Some(3));
}

#[test]
fn left_in_a_panel_clears_the_trail() {
    let sandbox = Sandbox::new();
    let mut app = opened_from_the_tree(&sandbox);
    app.key(key(KeyCode::Left));
    app.key(key(KeyCode::Left));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert!(!app.panes.back(), "Escape goes nowhere");
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
}

#[test]
fn the_opener_is_given_only_to_the_part_opened() {
    let sandbox = Sandbox::new();
    sandbox.project("alpha", "");
    sandbox.project("beta", "");
    sandbox.project("gamma", "");
    sandbox.config(
        "[defaults]\ntarget = \"home\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[agents.alpha]\ntarget = \"work\"\n\n[agents.beta]\ntarget = \"work\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    open_main(&mut app);
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    // A target opened from its panel, which gamma uses as the default: no question of sharing.
    app.key(key(KeyCode::Left));
    select_row(&mut app, "home");
    open_main(&mut app);
    app.key(key(KeyCode::Char(' ')));
    idle(&mut app);
    // The harness kept; a change for every agent goes on to its save pop-up.
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    let shown = lines(&drawn(&mut app, 120, 40)).join("\n");
    assert!(shown.contains("Harness"), "{shown}");
    assert!(!shown.contains("agents use"), "{shown}");
    // The save and the form closed, Escape walks the trail back to alpha's `Target` row.
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Agents);
    // The jump's part, again: opened for alpha.
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    app.key(key(KeyCode::Char(' ')));
    idle(&mut app);
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    let shown = lines(&drawn(&mut app, 120, 40)).join("\n");
    assert!(shown.contains("2 agents use work"), "{shown}");
}

#[test]
fn the_filter_is_typed_in_the_bottom_line() {
    let sandbox = Sandbox::new();
    sandbox.config(TWO_AGENTS);
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Targets);
    app.key(key(KeyCode::Char('/')));
    type_text(&mut app, "wo");
    let frame = lines(&drawn(&mut app, 120, 40));
    assert_eq!(frame[39], "filter: wo");
    let panel = panel_lines(&mut app, Section::Targets).join("\n");
    assert!(panel.contains("work"), "{panel}");
    assert!(!panel.contains("home"), "{panel}");
    app.key(key(KeyCode::Enter));
    // Kept, it goes on starting the line, with the key that clears it.
    let frame = lines(&drawn(&mut app, 120, 40));
    assert!(
        frame[39].starts_with("filter: wo · esc clear  "),
        "{}",
        frame[39]
    );
    assert!(!frame[39].contains("esc back"), "{}", frame[39]);
    focus_panel(&mut app, Section::Mcp);
    focus_panel(&mut app, Section::Targets);
    let panel = panel_lines(&mut app, Section::Targets).join("\n");
    assert!(panel.contains("work") && panel.contains("home"), "{panel}");
}

#[test]
fn escape_clears_a_kept_filter_before_going_back() {
    let sandbox = Sandbox::new();
    let mut app = opened_from_the_tree(&sandbox);
    app.key(key(KeyCode::Left));
    app.key(key(KeyCode::Char('/')));
    type_text(&mut app, "wo");
    app.key(key(KeyCode::Enter));
    assert!(
        !panel_lines(&mut app, Section::Targets)
            .join("\n")
            .contains("home")
    );
    app.key(key(KeyCode::Esc));
    let panel = panel_lines(&mut app, Section::Targets).join("\n");
    assert!(panel.contains("work") && panel.contains("home"), "{panel}");
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets));
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(
        app.panes
            .main()
            .and_then(|main| main.screen.position())
            .map(|(at, _)| at),
        Some(3)
    );
}

#[test]
fn the_panels_are_settings_sessions_agents_targets_mcp_secrets() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::Off);
    let buffer = drawn(&mut app, 80, 24);
    let panels = arrange(Rect::new(0, 0, 80, 24), &app.panes.view(app.mode)).panels;
    let titles: Vec<String> = panels
        .iter()
        .map(|panel| {
            let row: String = (panel.x..panel.right())
                .map(|x| buffer[(x, panel.y)].symbol())
                .collect();
            row.trim_matches(|c| "─━┌┐┏┓".contains(c)).to_owned()
        })
        .collect();
    assert_eq!(
        titles,
        [
            "[0] Settings",
            "[1] Sessions",
            "[2] Agents",
            "[3] Targets - Harnesses",
            "[4] MCP configurations",
            "[5] Secrets"
        ]
    );
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert_eq!(buffer[(panels[2].x, panels[2].y)].symbol(), "┏");
    // The Settings panel's one row has no place among others to give on its border.
    let settings = panels[0];
    let bottom: String = (settings.x..settings.right())
        .map(|x| buffer[(x, settings.bottom() - 1)].symbol())
        .collect();
    assert_eq!(bottom.trim_matches(|c| "─└┘".contains(c)), "", "{bottom}");
}

#[test]
fn brackets_show_the_focused_panels_tabs() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    // Each key, the section that has the focus, and the Targets panel's tab.
    let rows = [
        ("3 from Agents", '3', Section::Targets, Section::Targets),
        (
            "3 again keeps the tab",
            '3',
            Section::Targets,
            Section::Targets,
        ),
        ("]", ']', Section::Harnesses, Section::Harnesses),
        ("] wraps", ']', Section::Targets, Section::Targets),
        ("[ wraps", '[', Section::Harnesses, Section::Harnesses),
        ("2 keeps the tab", '2', Section::Agents, Section::Harnesses),
        (
            "3 shows the tab last shown",
            '3',
            Section::Harnesses,
            Section::Harnesses,
        ),
    ];
    for (row, pressed, focused, tab) in rows {
        app.key(key(KeyCode::Char(pressed)));
        idle(&mut app);
        assert_eq!(app.panes.focus(), Focus::Panel(focused), "{row}");
        assert_eq!(app.panes.shown(Panel::Targets), tab, "{row}");
    }
    assert!(
        panel_lines(&mut app, Section::Harnesses)
            .iter()
            .any(|line| line.starts_with("claude-code")),
        "{:?}",
        panel_lines(&mut app, Section::Harnesses)
    );
    // In the main pane, `]` is the main pane's: the panel keeps its tab.
    app.key(key(KeyCode::Enter));
    app.key(key(KeyCode::Char(']')));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.shown(Panel::Targets), Section::Harnesses);
}

#[test]
fn a_harness_link_opens_the_harnesses_tab() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    sandbox.project("alpha", "");
    sandbox.config("[targets.cx]\nharness = \"codex\"\n\n[agents.alpha]\ntarget = \"cx\"\n");
    let mut app = sandbox.app(Coloring::On);
    let harness = |app: &App| match app.panes.panel(Section::Harnesses).screen.item() {
        Some(Item::Harness(row)) => Some(row.kind.to_string()),
        _ => None,
    };
    assert_eq!(harness(&app).as_deref(), Some("claude-code"));
    open_main(&mut app);
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Harnesses);
    assert_eq!(app.panes.shown(Panel::Targets), Section::Harnesses);
    assert_eq!(harness(&app).as_deref(), Some("codex"));
    // Up to the panel, then switching its tab, keeps the way back.
    app.key(key(KeyCode::Left));
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Harnesses));
    app.key(key(KeyCode::Char(']')));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets));
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
}

#[test]
fn harness_details_follow_the_panels_reload() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Harnesses);
    select_row(&mut app, "claude-code");
    assert!(main_shows(&mut app, "work"), "{:?}", main_lines(&mut app));
    let view = app.panes.main().map(|main| main.id);
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n",
    );
    app.tick();
    idle(&mut app);
    assert!(main_shows(&mut app, "home"), "{:?}", main_lines(&mut app));
    assert_eq!(app.panes.main().map(|main| main.id), view);
}

#[test]
fn the_cadence_reads_the_focused_panel_the_main_pane_and_sessions() {
    let sandbox = Sandbox::new();
    let logs: Vec<ProbeLog> = Section::ALL.iter().map(|_| ProbeLog::default()).collect();
    for log in &logs {
        for _ in 0..10 {
            log.queue_load(ready("read"));
        }
    }
    let panels: Vec<Box<dyn Screen>> = logs
        .iter()
        .map(|log| -> Box<dyn Screen> { Box::new(Probe::new("panel", log)) })
        .collect();
    let (sink, events) = jobs::events();
    let (prompter, prompts) = ConsolePrompter::new();
    let cx = sandbox
        .context()
        .with_events(sink)
        .with_prompter(Arc::new(prompter));
    let jobs = Jobs::new(cx, CancelToken::new());
    let mut app = App::new(jobs, events, prompts, Coloring::On, panels);
    idle(&mut app);
    focus_panel(&mut app, Section::Targets);
    for _ in 0..3 {
        app.tick();
        idle(&mut app);
    }
    let reads: Vec<usize> = logs.iter().map(|log| log.seen().len()).collect();
    // Each panel once as the console opens, Targets once as it got the focus.
    assert_eq!(reads, [1, 4, 1, 5, 1, 1, 1]);
    // The main pane is read with them.
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Targets);
    let due = app.panes.due();
    let main = app.panes.main().expect("the target's details").id;
    assert_eq!(
        due,
        [
            app.panes.panel(Section::Targets).id,
            main,
            app.panes.panel(Section::Sessions).id
        ]
    );
}

#[test]
fn tabs_change_with_brackets_and_each_panel_keeps_its_own() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = sandbox.app(Coloring::On);
    let tab = |app: &App| {
        let (tabs, at) = app.panes.tabs();
        tabs[at].name()
    };
    focus_panel(&mut app, Section::Sessions);
    app.key(key(KeyCode::Char(']')));
    idle(&mut app);
    assert_eq!(tab(&app), "Log");
    focus_panel(&mut app, Section::Agents);
    assert_eq!(tab(&app), "Agent", "an agent's one tab");
    app.key(key(KeyCode::Char(']')));
    assert_eq!(tab(&app), "Agent", "no other tab");
    focus_panel(&mut app, Section::Sessions);
    assert_eq!(tab(&app), "Log", "the tab it kept");
    app.key(key(KeyCode::Char('[')));
    assert_eq!(tab(&app), "Details");
    app.key(key(KeyCode::Char(']')));
    app.key(key(KeyCode::Char(']')));
    assert_eq!(tab(&app), "Details", "wrapping");
}

#[test]
fn the_harness_row_opens_the_installation_runs_use() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    // A second installation of Claude Code, pinned, which runs use over the one on `PATH`.
    let pinned = sandbox.root.path().join("pinned");
    std::fs::create_dir_all(&pinned).expect("create the pinned directory");
    let other = pandra_test_support::HarnessFixture::install(
        &pinned,
        &pandra_test_support::Scenario::answer("ok"),
    );
    let program = other.path_dir().join("claude");
    sandbox.project("alpha", "");
    sandbox.config(&format!(
        "[harnesses.claude-code]\npath = \"{}\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[agents.alpha]\ntarget = \"work\"\n",
        program.display()
    ));
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Harnesses);
    let listed = panel_lines(&mut app, Section::Harnesses)
        .iter()
        .filter(|line| line.starts_with("claude-code"))
        .count();
    assert_eq!(listed, 2, "both installations listed");
    focus_panel(&mut app, Section::Agents);
    open_main(&mut app);
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    match app.panes.panel(Section::Harnesses).screen.item() {
        Some(Item::Harness(row)) => {
            assert!(row.in_use(), "{row:?}");
            assert_eq!(row.path(), Some(program.to_str().expect("UTF-8")));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_package_follows_its_agents_row() {
    use pandra_ops::{TrustRequest, agent_trust};

    use crate::testing::{app_in, block_on};

    // An approval from a shell changes the stored agent's row.
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    sandbox.load(&dir, "copy");
    let mut app = sandbox.app(Coloring::On);
    select_row(&mut app, "copy");
    // The pane opens after the panels' last loads, as a key that moves to the row opens it.
    app.panes.close_views();
    app.panes.sync();
    app.receive(std::time::Duration::ZERO);
    idle(&mut app);
    let approval = |app: &mut App| {
        main_lines(app)
            .into_iter()
            .find(|line| line.starts_with("Approval"))
            .expect("the approval")
    };
    assert!(
        approval(&mut app).contains("not approved"),
        "{:?}",
        main_lines(&mut app)
    );
    block_on(agent_trust(
        &sandbox.context(),
        TrustRequest {
            reference: "copy".to_owned(),
        },
    ))
    .expect("approve it");
    // The Agents panel's load is the first to arrive since the pane opened, as it is when the
    // 2-second reload's load of Sessions ends after it.
    let agents = app.panes.panel(Section::Agents).id;
    app.panes.stale.push(agents);
    app.receive(std::time::Duration::ZERO);
    idle(&mut app);
    assert!(
        !approval(&mut app).contains("not approved"),
        "{:?}",
        main_lines(&mut app)
    );
    // `g` builds the local project again after a file its definition includes changed.
    let digest = |app: &mut App| {
        main_lines(app)
            .into_iter()
            .find(|line| line.starts_with("Digest"))
            .expect("the digest")
    };
    let mut app = app_in(sandbox.context_in(&dir), Coloring::On);
    idle(&mut app);
    let before = digest(&mut app);
    std::fs::write(dir.join("instructions.md"), "Something else to do.\n")
        .expect("change the instructions");
    app.key(key(KeyCode::Char('g')));
    idle(&mut app);
    assert_ne!(digest(&mut app), before);
}

/// Moves the main pane's selection to its row whose first cell is `label`, from its first row.
fn to_main_row(app: &mut App, label: &str) {
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    let at = main_lines(app)
        .iter()
        // A field by its label, or a row of `Used by` by its words, its kind's padding aside.
        .position(|line| {
            line.trim_start().split("  ").next() == Some(label)
                || line.split_whitespace().collect::<Vec<_>>().join(" ") == label
        })
        .unwrap_or_else(|| panic!("no row {label}: {:#?}", main_lines(app)));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

/// The bottom line of the console drawn on 160 by 40.
fn bottom_line(app: &mut App) -> String {
    crate::testing::bottom_line_at(app, 160, 40)
}

/// The first cell of the main pane's selected row, the row drawn on a blue background.
fn selected_label(app: &mut App) -> String {
    let area = Rect::new(0, 0, 160, 40);
    let main = arrange(area, &app.panes.view(app.mode)).main;
    let buffer = drawn(app, area.width, area.height);
    let row = (main.y + 1..main.bottom() - 1)
        .find(|&y| buffer[(main.x + 1, y)].bg == ratatui::style::Color::Blue)
        .expect("a selected row");
    let shown = lines(&buffer);
    let line: String = shown[usize::from(row)]
        .chars()
        .skip(usize::from(main.x) + 1)
        .collect();
    line.trim_start()
        .split("  ")
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn escape_walks_the_trail_back() {
    let sandbox = Sandbox::new();
    sandbox.project("n", "");
    sandbox.project("p", "");
    sandbox.config(
        "[secrets.anthropic-work]\nenv = \"AK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"anthropic-work\" }\n\n[agents.n]\ntarget = \"work\"\n\n[agents.p]\ntarget = \"work\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    select_row(&mut app, "n");
    open_main(&mut app);
    to_main_row(&mut app, "Target");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Targets);
    to_main_row(&mut app, "Credential");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Secrets);
    to_main_row(&mut app, "Agent p");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    // ← goes up to the Agents panel, Escape back to the secret's row.
    assert!(
        bottom_line(&mut app).starts_with("← Agents · esc back to anthropic-work · "),
        "{}",
        bottom_line(&mut app)
    );

    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Secrets);
    assert_eq!(selected_label(&mut app), "Agent");
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Targets);
    assert_eq!(selected_label(&mut app), "Credential");
    assert!(
        bottom_line(&mut app).contains("esc back to n"),
        "{}",
        bottom_line(&mut app)
    );
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Agents);
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(selected_label(&mut app), "Target");
    // No jump is left: Escape gives the focus back to the panel, where ← goes too.
    let line = bottom_line(&mut app);
    assert!(line.starts_with("esc back to Agents · "), "{line}");
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert!(
        !bottom_line(&mut app).contains("esc back"),
        "{}",
        bottom_line(&mut app)
    );
}

#[test]
fn the_first_question_of_a_sequence_says_escape_cancels() {
    let sandbox = crate::testing::notifier(
        "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n",
    );
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('s')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("? "));
    let line = bottom_line(&mut app);
    assert!(line.contains("esc cancel"), "{line}");
    assert!(!line.contains("esc back"), "{line}");
    // Once one is answered, Escape goes back to it.
    app.key(key(KeyCode::Enter));
    crate::testing::wait_until(&mut app, |shown| {
        shown
            .lines()
            .last()
            .is_some_and(|line| line.contains("esc back"))
    });
}
