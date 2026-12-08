//! The change of a part's field, asked from what the configuration and the package give.

use pandra_ops::{AgentRemoveRequest, Force, agent_rm};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{SLACK, choose, first_part, open_row, press_on_row, select_field};
use crate::sections::Section;
use crate::testing::{Sandbox, block_on, cursor_line, idle, key, popup_lines, settle, wait_until};

/// An agent's server whose input takes one of two choices.
const CLOCK: &str = "\n[mcp-servers.clock]\nurl = \"https://clock.example/mcp\"\nheaders.X-Timezone = \"{timezone}\"\n\n[mcp-servers.clock.inputs.timezone]\nrequired = true\nchoices = [\"UTC\", \"UTC+4\"]\n";

#[test]
fn the_edit_form_keeps_the_current_choice() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", CLOCK);
    let file = sandbox.config(
        "[mcp.clock]\ninputs.timezone = \"UTC+4\"\n\n[agents.notifier]\nmcp.clock = \"clock\"\n",
    );
    let mut app = first_part(&sandbox, Section::Mcp);
    press_on_row(&mut app, "timezone", KeyCode::Enter);
    wait_until(&mut app, |shown| shown.contains("Choose a value:"));
    // The list starts on the value the configuration gives now.
    let cursor = cursor_line(&mut app).expect("a selected row");
    assert_eq!(cursor.trim(), "UTC+4");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = std::fs::read_to_string(file).expect("read");
    assert!(
        written.contains("[mcp.clock]\ninputs.timezone = \"UTC+4\"\n"),
        "{written}"
    );
}

#[test]
fn the_edit_form_reads_the_declaration_once() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", CLOCK);
    sandbox.config(
        "[mcp.clock]\ninputs.timezone = \"UTC\"\n\n[agents.notifier]\nmcp.clock = \"clock\"\n",
    );
    let mut app = first_part(&sandbox, Section::Mcp);
    press_on_row(&mut app, "timezone", KeyCode::Enter);
    wait_until(&mut app, |shown| shown.contains("UTC+4"));
    // The package goes while the form asks; a reload that read it again would fail.
    block_on(agent_rm(
        &sandbox.context(),
        AgentRemoveRequest {
            references: vec!["notifier".to_owned()],
            force: Force::No,
        },
    ))
    .expect("remove the agent");
    idle(&mut app);
    app.tick();
    idle(&mut app);
    let shown = popup_lines(&mut app, 160, 60).join("\n");
    assert!(!shown.contains("no stored package"), "{shown}");
    assert!(shown.contains("UTC+4"), "{shown}");
}

#[test]
fn an_emptied_model_is_unset() {
    // Each row: the field emptied, the file before, its `- KEY` row, and the file after.
    let rows = [
        (
            "Model",
            "[targets.work]\nharness = \"claude-code\"\nmodel = \"opus\"\n",
            "- model",
            "[targets.work]\nharness = \"claude-code\"\n",
        ),
        (
            "Provider",
            "[targets.work]\nharness = \"pi\"\nprovider = \"openrouter\"\nmodel = \"opus\"\n",
            "- provider",
            "[targets.work]\nharness = \"pi\"\nmodel = \"opus\"\n",
        ),
    ];
    for (field, before, row, after) in rows {
        let sandbox = Sandbox::new();
        let file = sandbox.config(before);
        let mut app = first_part(&sandbox, Section::Targets);
        open_row(&mut app, field);
        wait_until(&mut app, |shown| shown.contains(&format!("◆ {field}")));
        app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| shown.contains(row));
        crate::testing::confirm(&mut app);
        settle(&mut app);
        let written = std::fs::read_to_string(file).expect("read");
        assert_eq!(written, after, "{field}");
    }
}

#[test]
fn an_input_of_a_configuration_only_a_removed_agent_uses_can_be_unset() {
    let sandbox = Sandbox::new();
    // `ghost` was removed with its settings kept: `agent list` does not list it.
    let file = sandbox.config(
        "[mcp.slack]\ninputs.tenant = \"T1\"\ninputs.team = \"core\"\n\n[agents.ghost]\nmcp.slack = \"slack\"\n",
    );
    let mut app = first_part(&sandbox, Section::Mcp);
    open_row(&mut app, "tenant");
    wait_until(&mut app, |shown| shown.contains("› T1"));
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("- tenant"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = std::fs::read_to_string(file).expect("read");
    assert_eq!(
        written,
        "[mcp.slack]\ninputs.team = \"core\"\n\n[agents.ghost]\nmcp.slack = \"slack\"\n"
    );
}

/// The bottom line of the console drawn on 160 by 60.
fn bottom(app: &mut crate::app::App) -> String {
    crate::testing::lines(&crate::testing::drawn(app, 160, 60))
        .pop()
        .expect("a bottom line")
}

/// The configuration file `file` holds now.
fn read(file: &std::path::Path) -> String {
    std::fs::read_to_string(file).expect("read")
}

#[test]
fn u_unsets_a_parts_field() {
    // Each row: its name, the panel, the file, the field, the save pop-up's `-` row, its command,
    // and the file after the save.
    let rows = [
        (
            "effort",
            Section::Targets,
            "[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n",
            "Effort",
            "- effort  max",
            "pandra config unset targets.opus.effort",
            "[targets.opus]\nharness = \"claude-code\"\n",
        ),
        (
            "model",
            Section::Targets,
            "[targets.opus]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5\"\n",
            "Model",
            "- model  claude-opus-5-5",
            "pandra config unset targets.opus.model",
            "[targets.opus]\nharness = \"claude-code\"\n",
        ),
        (
            "provider",
            Section::Targets,
            "[targets.opus]\nharness = \"pi\"\nprovider = \"openai\"\nmodel = \"gpt-6\"\n",
            "Provider",
            "- provider  openai",
            "pandra config unset targets.opus.provider",
            "[targets.opus]\nharness = \"pi\"\nmodel = \"gpt-6\"\n",
        ),
        (
            "gateway_credential",
            Section::Targets,
            "[secrets.tok]\nenv = \"TOK\"\n\n[targets.opus]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"tok\" }\nenv.ANTHROPIC_BASE_URL = \"https://gateway.example.test\"\n",
            "Credential",
            "- login  gateway, secret tok",
            "pandra config unset targets.opus.env.ANTHROPIC_AUTH_TOKEN",
            "[secrets.tok]\nenv = \"TOK\"\n\n[targets.opus]\nharness = \"claude-code\"\nenv.ANTHROPIC_BASE_URL = \"https://gateway.example.test\"\n",
        ),
        (
            "literal_input",
            Section::Mcp,
            "[mcp.own]\ninputs.tenant = \"T2\"\ninputs.zone = \"eu\"\n",
            "tenant",
            "- tenant  \"T2\"",
            "pandra config unset mcp.own.inputs.tenant",
            "[mcp.own]\ninputs.zone = \"eu\"\n",
        ),
        (
            "secret_input",
            Section::Mcp,
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\n",
            "token",
            "- token  secret tok",
            "pandra config unset mcp.own.inputs.token",
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\n",
        ),
        (
            "dotted_input",
            Section::Mcp,
            "[mcp.own]\ninputs.\"x.y\" = \"1\"\ninputs.z = \"2\"\n",
            "x.y",
            // The preview names an input whose name holds a dot by its key in the table.
            "- inputs.\\\"x.y\\\"  \"1\"",
            "pandra config unset 'mcp.own.inputs.\"x.y\"'",
            "[mcp.own]\ninputs.z = \"2\"\n",
        ),
    ];
    for (name, section, before, field, removed, command, after) in rows {
        let sandbox = Sandbox::new();
        let file = sandbox.config(before);
        let mut app = first_part(&sandbox, section);
        press_on_row(&mut app, field, KeyCode::Char('U'));
        wait_until(&mut app, |shown| shown.contains(command));
        let shown = popup_lines(&mut app, 160, 60);
        assert!(
            shown.iter().any(|line| line.trim() == removed),
            "{name}: {shown:#?}"
        );
        assert_eq!(read(&file), before, "{name}: written before Enter");
        app.key(key(KeyCode::Esc));
        assert!(app.stack.is_empty(), "{name}: the pop-up closed");
        assert_eq!(read(&file), before, "{name}: written after Escape");
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(command));
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        assert_eq!(read(&file), after, "{name}");
    }
}

#[test]
fn u_on_a_field_without_a_key_says_why() {
    // Each row: its name, the panel, the file, and the field.
    let rows = [
        (
            "harness",
            Section::Targets,
            "[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n",
            "Harness",
        ),
        (
            "unset_model",
            Section::Targets,
            "[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n",
            "Model",
        ),
        (
            "secret_store",
            Section::Secrets,
            "[secrets.tok]\nenv = \"TOK\"\n",
            "Store",
        ),
    ];
    for (name, section, before, field) in rows {
        let sandbox = Sandbox::new();
        let file = sandbox.config(before);
        let mut app = first_part(&sandbox, section);
        select_field(&mut app, field);
        let line = bottom(&mut app);
        assert!(line.contains("enter change or open"), "{name}: {line}");
        assert!(!line.contains("U unset"), "{name}: {line}");
        app.key(key(KeyCode::Char('U')));
        idle(&mut app);
        assert!(
            bottom(&mut app).starts_with("Nothing to unset"),
            "{name}: {}",
            bottom(&mut app)
        );
        assert!(app.stack.is_empty(), "{name}: a pop-up opened");
        assert_eq!(read(&file), before, "{name}");
    }
    let sandbox = Sandbox::new();
    sandbox.config("[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    select_field(&mut app, "Effort");
    let line = bottom(&mut app);
    assert!(line.contains("U unset"), "{line}");
}

#[test]
fn a_refused_unset_writes_nothing() {
    let sandbox = Sandbox::new();
    let before = "[targets.opus]\nharness = \"pi\"\nprovider = \"openai\"\nmodel = \"gpt-6\"\n";
    let file = sandbox.config(before);
    let mut app = first_part(&sandbox, Section::Targets);
    press_on_row(&mut app, "Model", KeyCode::Char('U'));
    crate::testing::wait_for_error(&mut app);
    let shown = crate::testing::popup_text(
        &crate::testing::lines(&crate::testing::drawn(&mut app, 160, 60)).join("\n"),
    );
    assert!(shown.contains("needs a model"), "{shown}");
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(read(&file), before);
}

/// A target `opus` with an effort that the agents `notifier` and `other` name, and an MCP
/// configuration `own` that both agents' server `slack` uses.
const SHARED: &str = "[secrets.tok]\nenv = \"TOK\"\n\n[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n\n[agents.notifier]\ntarget = \"opus\"\nmcp.slack = \"own\"\n\n[agents.other]\ntarget = \"opus\"\nmcp.slack = \"own\"\n";

#[test]
fn u_on_a_shared_part_asks_whether_to_copy() {
    // Each row: its name, the agent's row that opens the part, the part's field, the question's
    // part, the copy's row, and what the file holds after the copy, in its order.
    let rows = [
        (
            "shared_target",
            "Target",
            "Effort",
            "opus",
            "Copy it as a new target for notifier",
            [
                "[targets.opus]\nharness = \"claude-code\"\neffort = \"max\"\n",
                "[targets.opus-2]\nharness = \"claude-code\"\n",
                "[agents.notifier]\ntarget = \"opus-2\"\nmcp.slack = \"own\"\n",
            ],
        ),
        (
            "shared_input",
            "Configuration",
            "tenant",
            "own",
            "Copy it as a new MCP configuration for notifier",
            [
                "[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n",
                "[mcp.own-2]\ninputs.token = { secret = \"tok\" }\n",
                "[agents.notifier]\ntarget = \"opus\"\nmcp.slack = \"own-2\"\n",
            ],
        ),
    ];
    for (name, link, field, part, copy, held) in rows {
        let mut sandbox = Sandbox::new();
        sandbox.var("TOK", "dummy-tok");
        sandbox.project("notifier", SLACK);
        sandbox.project("other", SLACK);
        let file = sandbox.config(SHARED);
        let mut app = sandbox.app(crate::style::Coloring::On);
        crate::testing::select_row(&mut app, "notifier");
        crate::testing::open_main(&mut app);
        open_row(&mut app, link);
        idle(&mut app);
        press_on_row(&mut app, field, KeyCode::Char('U'));
        let question =
            format!("2 agents use {part}. Change it for all of them, or copy it for notifier?");
        wait_until(&mut app, |shown| shown.contains(&question));
        app.key(key(KeyCode::Esc));
        idle(&mut app);
        assert_eq!(read(&file), SHARED, "{name}: written after Escape");
        app.key(key(KeyCode::Char('U')));
        wait_until(&mut app, |shown| shown.contains(&question));
        choose(&mut app, copy);
        wait_until(&mut app, |shown| {
            shown.contains("The same change from a shell")
        });
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        let written = read(&file);
        for table in held {
            let header = table.lines().next().expect("a header");
            assert_eq!(
                crate::testing::table(&written, header).as_deref(),
                Some(table),
                "{name}\n{written}"
            );
        }
        assert!(
            written.contains("[agents.other]\ntarget = \"opus\"\nmcp.slack = \"own\"\n"),
            "{name}: {written}"
        );
    }
}

#[test]
fn u_from_the_panel_says_how_many_agents_it_reaches() {
    let mut sandbox = Sandbox::new();
    sandbox.var("TOK", "dummy-tok");
    sandbox.project("notifier", SLACK);
    sandbox.project("other", SLACK);
    sandbox.config(SHARED);
    let mut app = first_part(&sandbox, Section::Targets);
    press_on_row(&mut app, "Effort", KeyCode::Char('U'));
    wait_until(&mut app, |shown| {
        shown.contains("pandra config unset targets.opus.effort")
    });
    let shown = popup_lines(&mut app, 160, 60).join("\n");
    assert!(shown.contains("This change reaches 2 agents"), "{shown}");
}

#[test]
fn an_inputs_unset_allows_again_through_a_user_whose_package_is_there() {
    let sandbox = Sandbox::new();
    // A package file of the project, whose server takes an optional input `region`.
    let dir = sandbox.project("notifier", REGION);
    let package = dir.with_extension("agent.tar");
    crate::testing::package_of(&sandbox, &dir);
    let package = package.to_str().expect("UTF-8");
    // The directory of a project deleted with its settings kept.
    let gone = sandbox.root.path().join("gone");
    let gone = gone.to_str().expect("UTF-8");
    // Each row: its name, the agent using the configuration, and whether the save allows its
    // server again.
    let rows = [
        ("deleted_project", gone, false),
        ("package_file", package, true),
    ];
    for (name, agent, allows) in rows {
        let before = format!(
            "[mcp.own]\ninputs.region = \"eu\"\ninputs.zone = \"x\"\n\n[agents.\"{agent}\"]\nmcp.slack = \"own\"\n"
        );
        let file = sandbox.config(&before);
        let mut app = first_part(&sandbox, Section::Mcp);
        press_on_row(&mut app, "region", KeyCode::Char('U'));
        wait_until(&mut app, |shown| {
            shown.contains("pandra config unset mcp.own.inputs.region")
        });
        let shown = popup_lines(&mut app, 160, 60).join("\n");
        let again = shown.contains("pandra config set --agent");
        assert_eq!(again, allows, "{name}: {shown}");
        if !allows {
            app.key(key(KeyCode::Enter));
            settle(&mut app);
            assert_eq!(
                read(&file),
                before.replace("inputs.region = \"eu\"\n", ""),
                "{name}"
            );
        }
    }
}

/// A server with an optional input `region`.
const REGION: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.X-Region = "{region}"

[mcp-servers.slack.inputs.region]
required = false
"#;
