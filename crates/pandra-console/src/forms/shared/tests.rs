use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::style::Coloring;
use crate::testing::{Sandbox, choose, file, key, settle, shown, type_text, wait_until};

/// A remote server whose two inputs each fill a header.
const SERVER: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.X-A = "{a}"
headers.X-B = "{b}"

[mcp-servers.slack.inputs.a]
required = true

[mcp-servers.slack.inputs.b]
required = true
"#;

/// Target `work` with a model, the default, and agent `a`'s own target.
const TARGETS: &str = "[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\nmodel = \"m1\"\n\n[agents.a]\ntarget = \"work\"\n";

/// Moves down to the row of the shown screen's table, which has no headings, whose first cell is
/// `label`, and Enter.
fn open_row(app: &mut App, label: &str) {
    if app.panes.focus() != crate::panes::Focus::Main {
        crate::testing::open_main(app);
    }
    // A link's main pane may still be reading.
    crate::testing::idle(app);
    let at = crate::testing::main_lines(app)
        .iter()
        .position(|line| line.trim_start().split("  ").next() == Some(label))
        .unwrap_or_else(|| panic!("no row {label}: {}", shown(app)));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
}

/// Clears the field asked, types `text`, and Enter.
fn replace(app: &mut App, text: &str) {
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(app, text);
    app.key(key(KeyCode::Enter));
}

/// Types `model` at the `Model` list, through its type row, on which a model the list does not
/// hold, such as `m1`, puts the cursor.
fn retype_model(app: &mut App, model: &str) {
    wait_until(app, |shown| shown.contains("◆ Model"));
    app.key(key(KeyCode::Enter));
    wait_until(app, |shown| shown.contains("◆ Model name"));
    replace(app, model);
}

/// The console on agent `agent`, selected in the Agents panel.
fn agent(sandbox: &Sandbox, agent: &str) -> App {
    let mut app = sandbox.app(Coloring::On);
    crate::testing::select_row(&mut app, agent);
    app
}

#[test]
fn changing_a_shared_target_for_all() {
    let sandbox = Sandbox::new();
    sandbox.project("a", "");
    sandbox.project("b", "");
    sandbox.config(TARGETS);
    let mut app = agent(&sandbox, "a");
    open_row(&mut app, "Target");
    settle(&mut app);
    open_row(&mut app, "Model");
    retype_model(&mut app, "m2");
    wait_until(&mut app, |shown| {
        shown.contains("2 agents use work. Change it for all of them, or copy it for a?")
    });
    choose(&mut app, "Change it for all of them");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    let screen = crate::testing::popup_lines(&mut app, 160, 60);
    assert!(
        screen
            .windows(3)
            .any(|lines| lines == ["  Target work", "  - model  m1", "  + model  m2"]),
        "{screen:#?}"
    );
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert_eq!(file(&sandbox), TARGETS.replace("\"m1\"", "\"m2\""));
}

#[test]
fn copying_a_shared_mcp_configuration_keeps_its_other_inputs() {
    let sandbox = Sandbox::new();
    sandbox.project("n", SERVER);
    sandbox.project("p", SERVER);
    let slack = "[mcp.slack]\ninputs.a = \"A1\"\ninputs.b = \"B1\"\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.A = \"{a}\"\nenv.B = \"{b}\"\n";
    let before = format!(
        "{slack}\n[agents.n]\nmcp.slack = \"slack\"\n\n[agents.p]\nmcp.slack = \"slack\"\n"
    );
    sandbox.config(&before);
    let mut app = agent(&sandbox, "n");
    open_row(&mut app, "Configuration");
    settle(&mut app);
    open_row(&mut app, "a");
    settle(&mut app);
    replace(&mut app, "A2");
    wait_until(&mut app, |shown| shown.contains("2 agents use slack."));
    choose(&mut app, "Copy it as a new MCP configuration for n");
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = file(&sandbox);
    assert!(written.starts_with(slack), "slack is unchanged: {written}");
    assert!(
        written.contains("[mcp.slack-2]\ninputs.a = \"A2\"\ninputs.b = \"B1\"\npackage = \"npm\"\nname = \"@acme/slack-mcp\"\nversion = \"2.1.0\"\nenv.A = \"{a}\"\nenv.B = \"{b}\"\n"),
        "{written}"
    );
    assert!(
        written.contains("[agents.n]\nmcp.slack = \"slack-2\"\n"),
        "{written}"
    );
    assert!(
        written.contains("[agents.p]\nmcp.slack = \"slack\"\n"),
        "{written}"
    );
}

#[test]
fn a_shared_part_opened_from_its_section_is_changed_for_all() {
    let sandbox = Sandbox::new();
    sandbox.project("a", "");
    sandbox.project("b", "");
    sandbox.config(TARGETS);
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Targets);
    open_row(&mut app, "Model");
    retype_model(&mut app, "m2");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    let screen = shown(&mut app);
    assert!(screen.contains("This change reaches 2 agents"), "{screen}");
    assert!(!screen.contains("Change it for all of them"), "{screen}");
    app.key(key(KeyCode::Enter));
    crate::testing::idle(&mut app);
    assert_eq!(file(&sandbox), TARGETS.replace("\"m1\"", "\"m2\""));
}

#[test]
fn a_part_only_its_agent_uses_is_changed_without_asking() {
    let sandbox = Sandbox::new();
    sandbox.project("a", "");
    sandbox.project("b", "");
    let config = "[targets.work]\nharness = \"claude-code\"\nmodel = \"m1\"\n\n[agents.a]\ntarget = \"work\"\n";
    sandbox.config(config);
    let mut app = agent(&sandbox, "a");
    open_row(&mut app, "Target");
    settle(&mut app);
    open_row(&mut app, "Model");
    retype_model(&mut app, "m2");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    assert!(!shown(&mut app).contains("Change it for all of them"));
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(file(&sandbox), config.replace("\"m1\"", "\"m2\""));
}

#[test]
fn a_target_two_agents_select_is_shared() {
    let sandbox = Sandbox::new();
    sandbox.project("a", "");
    sandbox.project("b", "");
    let config = "[targets.work]\nharness = \"claude-code\"\nmodel = \"m1\"\n\n[targets.other]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"other\"\n\n[agents.a]\ntarget = \"work\"\n\n[agents.b]\ntarget = \"work\"\n";
    sandbox.config(config);
    let mut app = agent(&sandbox, "a");
    open_row(&mut app, "Target");
    settle(&mut app);
    open_row(&mut app, "Model");
    retype_model(&mut app, "m2");
    wait_until(&mut app, |shown| {
        shown.contains("2 agents use work. Change it for all of them, or copy it for a?")
    });
}

#[test]
fn an_agent_reached_twice_counts_once() {
    let sandbox = Sandbox::new();
    let second = SERVER.replace("mcp-servers.slack", "mcp-servers.slack2");
    sandbox.project("a", &format!("{SERVER}{second}"));
    sandbox.config(
        "[mcp.cfg]\ninputs.a = \"A1\"\ninputs.b = \"B1\"\n\n[agents.a]\nmcp.slack = \"cfg\"\nmcp.slack2 = \"cfg\"\n",
    );
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Mcp);
    open_row(&mut app, "a");
    settle(&mut app);
    replace(&mut app, "A2");
    wait_until(&mut app, |shown| shown.contains("This change reaches"));
    let screen = shown(&mut app);
    assert!(screen.contains("This change reaches 1 agent"), "{screen}");
}
