//! A form opened from a picker's `+ New` row: its own title, its `For` row, and its own trail.

use pandra_ops::config_show_agent;
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::forms::mcp::McpForm;
use crate::forms::picker::McpPicker;
use crate::forms::{Form, FormScreen};
use crate::style::Coloring;
use crate::testing::{
    Sandbox, answer_field as answer, block_on, choose, cursor_line, key, popup_lines, popup_title,
    settle, wait_until,
};

/// A remote server whose token is a whole header value and whose tenant is a header's.
const SLACK: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
"#;

#[test]
fn a_form_from_a_picker_has_its_own_title_and_trail() {
    // Each row: the pop-up opened, its title, the keys to the inner form's first question, the
    // inner form's title and header, its question, and a row the opener shows once Escape at that
    // question brings it back.
    type Row = (
        &'static str,
        &'static str,
        fn(McpForm) -> Form,
        fn(&mut App),
        &'static str,
        [&'static str; 2],
        &'static str,
        &'static str,
    );
    fn own_value(app: &mut App) {
        answer(app, "T0123");
        choose(app, "+ New secret");
    }
    fn as_it_is(form: McpForm) -> Form {
        Form::new(form)
    }
    fn picker_of(new: McpForm) -> Form {
        Form::new(McpPicker {
            agent: "notifier".to_owned(),
            server: "slack".to_owned(),
            source: None,
            current: None,
            new,
        })
    }
    fn new_configuration(app: &mut App) {
        choose(app, "+ New MCP configuration");
    }
    let rows: [Row; 2] = [
        (
            "secret_from_an_input",
            "MCP configuration own",
            as_it_is,
            own_value,
            "New secret",
            ["For  MCP configuration own", "Input  token"],
            "◆ Secret name  required",
            "◇ tenant  Value",
        ),
        (
            "mcp_from_a_server",
            "MCP server slack",
            picker_of,
            new_configuration,
            "New MCP configuration",
            ["For  MCP server slack", "Input  tenant"],
            "◆ Value  required",
            "+ New MCP configuration",
        ),
    ];
    for (label, title, opener, to_inner, inner_title, header, question, back) in rows {
        let sandbox = Sandbox::new();
        sandbox.project("notifier", SLACK);
        sandbox.config("[secrets.tok]\nenv = \"TOK\"\n");
        let server = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
            .expect("the agent's configuration")
            .servers[0]
            .server
            .clone();
        let form = McpForm::new(
            "notifier-slack".to_owned(),
            "notifier".to_owned(),
            "notifier".to_owned(),
            &server,
        );
        let mut app = sandbox.app(Coloring::Off);
        app.push(Box::new(FormScreen::new(title, opener(form))));
        settle(&mut app);
        to_inner(&mut app);
        wait_until(&mut app, |shown| shown.contains(question));
        assert_eq!(popup_title(&mut app, 100, 30), inner_title, "{label}");
        let rows = popup_lines(&mut app, 100, 30);
        for (at, start) in header.iter().enumerate() {
            assert!(
                rows[at].starts_with(start),
                "{label}: header row {at}: {rows:#?}"
            );
        }
        assert!(
            !rows.iter().any(|row| row.starts_with("◇")),
            "{label}: the trail starts again: {rows:#?}"
        );
        assert!(rows.iter().any(|row| row == question), "{label}: {rows:#?}");
        app.key(key(KeyCode::Esc));
        wait_until(&mut app, |shown| shown.contains(back));
        assert_eq!(popup_title(&mut app, 100, 30), title, "{label}");
        let rows = popup_lines(&mut app, 100, 30);
        assert!(
            !rows.iter().any(|row| row.starts_with("For")),
            "{label}: {rows:#?}"
        );
    }
}

#[test]
fn a_new_part_with_nothing_to_ask_comes_back_at_once() {
    // A server whose configuration has no input to set.
    let sandbox = Sandbox::new();
    sandbox.project(
        "notifier",
        "\n[mcp-servers.plain]\nurl = \"https://mcp.example.test/mcp\"\n",
    );
    let server = block_on(config_show_agent(&sandbox.context(), "notifier".to_owned()))
        .expect("the agent's configuration")
        .servers[0]
        .server
        .clone();
    let new = McpForm::new(
        "notifier-plain".to_owned(),
        "notifier".to_owned(),
        "notifier".to_owned(),
        &server,
    );
    let mut app = sandbox.app(Coloring::Off);
    let picker = Form::new(McpPicker {
        agent: "notifier".to_owned(),
        server: "plain".to_owned(),
        source: None,
        current: None,
        new,
    });
    app.push(Box::new(FormScreen::new("MCP server plain", picker)));
    settle(&mut app);
    choose(&mut app, "+ New MCP configuration");
    // The picker comes back with the new configuration selected, and Enter takes it.
    wait_until(&mut app, |shown| shown.contains("notifier-plain  (new)"));
    let cursor = cursor_line(&mut app).unwrap_or_default();
    assert!(cursor.contains("notifier-plain  (new)"), "{cursor}");
    assert_eq!(popup_title(&mut app, 100, 30), "MCP server plain");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Allow it?"));
}
