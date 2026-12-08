//! Links from the main pane and the left arrow.

use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::item::ItemId;
use crate::panes::Focus;
use crate::screens::parts::PartKind;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{Sandbox, idle, key, type_text};

/// Two targets, and the stored agents `alpha` and `beta`, which select `work` and `home`.
fn two_agents(sandbox: &Sandbox) -> App {
    sandbox.project("alpha", "");
    sandbox.project("beta", "");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[agents.alpha]\ntarget = \"work\"\n\n[agents.beta]\ntarget = \"home\"\n",
    );
    sandbox.app(Coloring::On)
}

/// The item selected in the panel of `section`.
fn selected(app: &App, section: Section) -> Option<ItemId> {
    app.panes.panel(section).screen.item().map(|item| item.id())
}

#[test]
fn a_link_through_a_filtered_panel_goes_up_and_back() {
    use ItemId;
    let sandbox = Sandbox::new();
    let mut app = two_agents(&sandbox);
    idle(&mut app);
    // The Agents panel keeps a filter that hides `beta`.
    type_text(&mut app, "/al");
    app.key(key(KeyCode::Enter));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main);
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    let work = Some(ItemId::Part(PartKind::Target, "work".to_owned()));
    assert_eq!(app.panes.focus(), Focus::Main, "the link");
    assert_eq!(app.panes.followed(), Section::Targets, "the link");
    assert_eq!(selected(&app, Section::Targets), work, "the link");
    assert_eq!(
        app.panes
            .panel(Section::Agents)
            .screen
            .filter()
            .map(crate::widgets::typed::Typed::text),
        None
    );

    app.key(key(KeyCode::Left));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Targets), "left");
    assert_eq!(selected(&app, Section::Targets), work, "left");

    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.focus(), Focus::Main, "escape");
    assert_eq!(app.panes.followed(), Section::Agents, "escape");
    let main = app.panes.main().expect("the tree");
    assert_eq!(main.screen.position().map(|(at, _)| at), Some(3), "escape");
    assert_eq!(
        app.panes.panel(Section::Agents).screen.position(),
        Some((1, 2)),
        "both agents listed, alpha selected"
    );
}

#[test]
fn a_link_to_a_project_the_panel_does_not_list_keeps_the_panel() {
    let sandbox = Sandbox::new();
    // A local project's identity is its directory, which the Agents panel does not list.
    let project = sandbox.root.path().join("elsewhere");
    std::fs::create_dir(&project).expect("create the project directory");
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"work\"\n",
        project.display()
    ));
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, Section::Targets);
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    let at = crate::testing::main_lines(&mut app)
        .iter()
        .position(|line| line.contains("elsewhere"))
        .expect("the project's row");
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Agents);
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
}

#[test]
fn a_link_to_a_row_the_next_load_brings_focuses_the_main_pane() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, Section::Harnesses);
    crate::testing::select_row(&mut app, "claude-code");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    // Another shell adds a target, which the main pane reads before the Targets panel does.
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.zeta]\nharness = \"claude-code\"\n",
    );
    app.tick();
    idle(&mut app);
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    let at = crate::testing::main_lines(&mut app)
        .iter()
        .position(|line| line.contains("zeta"))
        .expect("the new target's row");
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Targets);
    assert_eq!(
        selected(&app, Section::Targets),
        Some(ItemId::Part(PartKind::Target, "zeta".to_owned()))
    );
    assert_eq!(app.panes.focus(), Focus::Main);
}
