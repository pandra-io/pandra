use pandra_ops::{Answer, PromptError, Prompter, Question, config_setup};
use ratatui::crossterm::event::KeyCode;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::app::App;
use crate::style::Coloring;
use crate::testing::{
    Do, Sandbox, block_on, changes_heading, drawn, file, held, idle, key, lines, notifier,
    popup_lines, popup_text, shown, text, wait_until, walk,
};

/// A remote server whose token is a whole header value, and an optional variable.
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

[env.SLACK_CHANNEL]
description = "channel to post to"
"#;

/// The console on the agent `notifier`, the only one, selected in the Agents panel.
fn opened(sandbox: &Sandbox) -> App {
    sandbox.app(Coloring::On)
}

/// The setup's questions for `notifier` up to its save screen: new values, `T0123`, the token
/// from `TOK` under the proposed name, sent as it is, allowed, no channel, and no target.
const SETUP: &[(&str, Do)] = &[
    ("Which values does it use?", Do::Choose(0)),
    ("┃ ◆ Value  ", Do::Type("T0123")),
    (
        "How do you want to provide it?",
        Do::Pick("Give its source"),
    ),
    ("Where is the value?", Do::Pick("Environment variable")),
    (
        "Environment variable (e.g. ANTHROPIC_API_KEY)",
        Do::Type("TOK"),
    ),
    ("How is it sent?", Do::Choose(0)),
    ("Secret name", Do::Type("")),
    ("● Don't allow", Do::Yes),
    ("Value (empty keeps it)", Do::Type("")),
    ("Which target runs notifier?", Do::Choose(0)),
];

/// The same answers, for `config setup` itself.
fn setup_answers() -> Vec<Answer> {
    let select = |row| Answer::Selected(vec![row]);
    let text = |text: &str| Answer::Text(text.to_owned());
    vec![
        select(0),
        text("T0123"),
        select(0),
        select(4),
        text("TOK"),
        select(0),
        text(""),
        Answer::Yes,
        text(""),
        select(0),
    ]
}

/// A prompter that gives the answers it was made with, in order.
#[derive(Debug)]
struct Scripted(Mutex<VecDeque<Answer>>);

impl Prompter for Scripted {
    fn ask(&self, _question: &Question) -> Result<Answer, PromptError> {
        Ok(self
            .0
            .lock()
            .expect("the answers")
            .pop_front()
            .unwrap_or(Answer::Cancelled))
    }
}

#[test]
fn s_walks_the_setup_and_shows_the_save_screen() {
    let sandbox = notifier(SLACK);
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, SETUP);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    assert_eq!(file(&sandbox), "", "nothing before y");
    crate::testing::confirm(&mut app);
    idle(&mut app);
    let written = file(&sandbox);

    let twin = notifier(SLACK);
    let prompter = Arc::new(Scripted(Mutex::new(setup_answers().into())));
    block_on(config_setup(
        &twin.context().with_prompter(prompter),
        "notifier".to_owned(),
    ))
    .expect("the same setup on the command line");
    assert_eq!(written, file(&twin));
    assert!(written.contains("[allowed-servers."), "{written}");
}

#[test]
fn the_setup_allowance_needs_its_own_yes() {
    for (row, pressed) in [("Enter", KeyCode::Enter), ("Escape", KeyCode::Esc)] {
        let mut sandbox = notifier(SLACK);
        let keychain = sandbox.keychain();
        let mut app = opened(&sandbox);
        app.key(key(KeyCode::Char('s')));
        walk(&mut app, SETUP);
        wait_until(&mut app, |shown| shown.contains("● Don't allow"));
        app.key(key(pressed));
        idle(&mut app);
        assert_eq!(file(&sandbox), "", "{row}");
        assert_eq!(keychain.writes(), Vec::<String>::new(), "{row}");
        assert!(
            !shown(&mut app).contains("Allow it?"),
            "{row}: back to the tree"
        );
    }
}

#[test]
fn a_setup_without_servers_saves_on_enter() {
    let sandbox = notifier("\n[env.SLACK_CHANNEL]\ndescription = \"channel to post to\"\n");
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(
        &mut app,
        &[
            ("Value (empty keeps it)", Do::Type("alerts")),
            ("Which target runs notifier?", Do::Choose(0)),
        ],
    );
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    assert!(!shown(&mut app).contains("Allow it?"));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert!(
        file(&sandbox).contains("env.SLACK_CHANNEL = \"alerts\""),
        "{}",
        file(&sandbox)
    );
}

#[test]
fn a_setup_over_a_changed_file_is_checked_again() {
    let sandbox = notifier(SLACK);
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, SETUP);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    let edited = "[nested]\nmax-depth = 2\n";
    sandbox.config(edited);
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains("The configuration file changed; this is what the save writes now")
    });
    assert_eq!(file(&sandbox), edited, "nothing written over the change");
    // The preview shown again is asked about anew, `Don't allow` selected.
    assert!(
        shown(&mut app).contains("│ ○ Allow    ● Don't allow"),
        "{}",
        shown(&mut app)
    );
    crate::testing::confirm(&mut app);
    idle(&mut app);
    let written = file(&sandbox);
    assert!(
        written.starts_with(edited) && written.contains("[mcp.notifier-slack]"),
        "{written}"
    );
}

#[test]
fn a_walk_refused_while_another_change_runs_asks_nothing() {
    let sandbox = notifier(SLACK);
    let mut app = opened(&sandbox);
    let (save, holding) = held("saved");
    let panel = app.panes.panel(crate::sections::Section::Agents).id;
    app.act(panel, crate::screen::Action::Run(save));
    holding.started.recv().expect("the save starts");
    app.key(key(KeyCode::Char('s')));
    let frame = lines(&drawn(&mut app, 120, 40));
    assert!(
        frame[39].starts_with("Another change is running"),
        "{frame:?}"
    );
    assert!(!shown(&mut app).contains("Set up"), "no pop-up");
    app.receive(Duration::from_millis(100));
    assert!(!shown(&mut app).contains("┏Question"), "no question");
    holding.release.send(()).expect("the save waits");
}

#[test]
fn the_walk_that_completes_an_agent_says_it_is_ready() {
    let sandbox = notifier(SLACK);
    let _harness = sandbox.harness();
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, SETUP);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    idle(&mut app);
    let shown = lines(&drawn(&mut app, 160, 40));
    let bottom = shown.last().cloned().unwrap_or_default();
    assert!(
        bottom.starts_with("Saved: notifier is ready (r run)"),
        "{bottom}"
    );
    let row = crate::testing::panel_lines(&mut app, crate::sections::Section::Agents)[0].clone();
    assert_eq!(
        row.split_whitespace().collect::<Vec<_>>(),
        ["notifier", "ready"]
    );
}

#[test]
fn a_walk_that_fails_opens_the_error_pop_up() {
    let mut walk = crate::screens::setup::SetupScreen::new("n".to_owned(), "n".to_owned());
    let failed = pandra_ops::OpError::new(
        pandra_protocol::ErrorCode::SecretUnreadable,
        "secret \"tok\" (env TOK): no value there",
    );
    crate::screen::Screen::loaded(&mut walk, Ok(Box::new(super::Asked(Err(failed)))));
    let error = crate::screen::Screen::replaced(&mut walk).expect("the error pop-up");
    assert_eq!(error.title().as_str(), "Error");
    let keys: Vec<&str> = error.keys().iter().map(|hint| hint.key).collect();
    assert!(keys.contains(&"enter"), "a key closes it: {keys:?}");
}

#[test]
fn a_kept_filter_starts_the_bottom_line_over_a_question() {
    let sandbox = notifier(SLACK);
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    for c in "/zz".chars() {
        app.key(key(KeyCode::Char(c)));
    }
    app.key(key(KeyCode::Enter));
    let shown = lines(&drawn(&mut app, 160, 60));
    let bottom = shown.last().cloned().unwrap_or_default();
    // As a panel's kept filter, before the question's keys, its own `esc` left to the filter.
    assert!(
        bottom.starts_with("filter: zz · esc clear  ↑↓ move"),
        "{bottom}"
    );
    assert!(!bottom.contains("esc cancel"), "{bottom}");
    assert!(
        shown.iter().any(|line| line.contains("No matches.")),
        "{shown:#?}"
    );
}

/// The agent `notifier`, whose server `slack` is an entry of a fake MCP Registry, and that
/// registry, which serves while it is kept.
fn registry_notifier() -> (Sandbox, pandra_test_support::PlainServer) {
    let scenario = pandra_test_support::RegistryScenario {
        entries: vec![pandra_test_support::ScenarioEntry {
            name: "com.slack/slack-mcp".to_owned(),
            version: "1.0.0".to_owned(),
            status: "active",
            is_latest: true,
            server: pandra_test_support::slack_server("1.0.0"),
        }],
        page_size: 0,
    };
    let registry = pandra_test_support::PlainServer::start(move |request| {
        pandra_test_support::FakeRegistry::new(scenario.clone()).handler()(request)
    });
    let sandbox = notifier(&format!(
        "\n[mcp-servers.slack]\nregistry = \"com.slack/slack-mcp\"\nregistry-url = \"{}\"\n",
        registry.url("")
    ));
    (sandbox, registry)
}

#[test]
fn the_walk_header_reads_the_server_and_its_input() {
    let (sandbox, _registry) = registry_notifier();
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, &SETUP[..1]);
    wait_until(&mut app, |shown| shown.contains("┃ ◆ Value"));
    let shown = popup_lines(&mut app, 160, 60);
    // One server, so no count.
    assert_eq!(
        shown[..2],
        [
            "MCP server  slack  com.slack/slack-mcp 1.0.0 · https://mcp.slack.com/mcp",
            "Input       tenant-id  Slack workspace ID · required",
        ]
    );
}

#[test]
fn allow_it_shows_the_servers_rows() {
    let (sandbox, registry) = registry_notifier();
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, &SETUP[..7]);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    let shown = popup_lines(&mut app, 160, 60);
    let host = registry.url("").replace("http://", "");
    let at = shown
        .iter()
        .position(|line| line == "◆ Allow it?")
        .unwrap_or_else(|| panic!("the question: {shown:#?}"));
    assert_eq!(
        shown[at + 1..],
        [
            "│ MCP server \"slack\" of notifier would receive:".to_owned(),
            "│   Server    com.slack/slack-mcp 1.0.0".to_owned(),
            format!("│   Registry  MCP Registry, {host}"),
            "│   URL       https://mcp.slack.com/mcp".to_owned(),
            "│   Inputs    tenant-id  <- \"T0123\"".to_owned(),
            "│             token      <- secret notifier-slack-token".to_owned(),
            "│ ○ Allow    ● Don't allow".to_owned(),
            "└".to_owned(),
        ]
    );
}

#[test]
fn an_allowance_save_shows_the_servers_rows() {
    let (sandbox, registry) = registry_notifier();
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    // The agent has no variable to ask, and its secret's name is too long for its row.
    walk(&mut app, &SETUP[..6]);
    walk(
        &mut app,
        &[
            ("Secret name", Do::Type("notifier-slack-token-of-the-team")),
            ("● Don't allow", Do::Yes),
            ("Which target runs notifier?", Do::Choose(0)),
        ],
    );
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    // The narrowest console, whose pop-up leaves 54 columns inside its border and padding.
    let shown = popup_lines(&mut app, 60, 40);
    let host = registry.url("").replace("http://", "");
    let at = shown
        .iter()
        .position(|line| line.starts_with("  Server"))
        .unwrap_or_else(|| panic!("the server's rows: {shown:#?}"));
    assert_eq!(
        shown[at..at + 6],
        [
            "  Server    com.slack/slack-mcp 1.0.0".to_owned(),
            format!("  Registry  MCP Registry, {host}"),
            "  URL       https://mcp.slack.com/mcp".to_owned(),
            "  Inputs    tenant-id  <- \"T0123\"".to_owned(),
            "            token      <- secret".to_owned(),
            "            notifier-slack-token-of-the-team (env TOK)".to_owned(),
        ]
    );
}

#[test]
fn an_allowance_heading_too_wide_for_the_pop_up_wraps_whole() {
    let mut sandbox = Sandbox::new();
    sandbox.var("TOK", "dummy-tok");
    sandbox.project("a-notifier-with-a-long-local-name", SLACK);
    sandbox.config("");
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    // The last question names the agent.
    walk(&mut app, &SETUP[..SETUP.len() - 1]);
    walk(&mut app, &[("Which target runs", Do::Choose(0))]);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));

    // At 60 columns the 70 columns of the heading take two of the 54 inside the pop-up.
    let shown = text(&drawn(&mut app, 60, 40));

    assert!(
        popup_text(&shown).starts_with(
            "MCP server \"slack\" of a-notifier-with-a-long-local-name would receive:"
        ),
        "{shown}"
    );
}

#[test]
fn the_allowance_shows_the_changes_and_asks_under_a_rule() {
    let sandbox = notifier(SLACK);
    let mut app = opened(&sandbox);
    app.key(key(KeyCode::Char('s')));
    walk(&mut app, SETUP);
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));

    let popup = |app: &mut App, height: u16| -> Vec<String> {
        lines(&drawn(app, 80, height))
            .iter()
            .filter(|line| line.contains('┃') || line.contains('┠'))
            .map(|line| {
                let inside: Vec<char> = line.chars().collect();
                inside[1..inside.len() - 1].iter().collect()
            })
            .collect()
    };

    let rows = popup(&mut app, 60);

    let file = sandbox.root.path().join("config/pandra/config.toml");
    let heading = changes_heading(&popup_lines(&mut app, 80, 60), &file);
    assert_eq!(
        [&rows[..heading.start], &rows[heading.end..]].concat(),
        [
            "┃ MCP server \"slack\" of notifier would receive:                              ┃",
            "┃   Server  remote (defined by the package)                                  ┃",
            "┃   URL     https://mcp.slack.com/mcp                                        ┃",
            "┃   Inputs  tenant  <- \"T0123\"                                               ┃",
            "┃           token   <- secret notifier-slack-token (env TOK)                 ┃",
            "┃                                                                            ┃",
            "┃   Secret notifier-slack-token (new)                                        ┃",
            "┃   + store  env TOK                                                         ┃",
            "┃   MCP configuration notifier-slack (new)                                   ┃",
            "┃   + tenant  \"T0123\"                                                        ┃",
            "┃   + token   secret notifier-slack-token                                    ┃",
            "┃   Agent notifier                                                           ┃",
            "┃   + MCP server slack  uses notifier-slack, allowed                         ┃",
            "┃                                                                            ┃",
            "┃ The same change from a shell                                               ┃",
            "┃   pandra config secret set notifier-slack-token --env TOK                  ┃",
            "┃   pandra config mcp set notifier-slack --agent notifier --server slack --s ┃",
            "┃     ecret token=notifier-slack-token --value tenant=T0123                  ┃",
            "┃   pandra config unset --agent notifier target                              ┃",
            "┠────────────────────────────────────────────────────────────────────────────┨",
            "┃ ◆ Allow it?                                                                ┃",
            "┃ │ ○ Allow    ● Don't allow                                                 ┃",
            "┃ └                                                                          ┃",
        ],
        "{rows:#?}"
    );
    // On a short terminal the text scrolls above the rule, which stays with its question.
    let rows = popup(&mut app, 20);
    assert_eq!(
        rows[rows.len() - 4..],
        [
            "┠────────────────────────────────────────────────────────────────────────────┨",
            "┃ ◆ Allow it?                                                                ┃",
            "┃ │ ○ Allow    ● Don't allow                                                 ┃",
            "┃ └                                                                          ┃",
        ],
        "{rows:#?}"
    );
    assert_eq!(rows.len(), 13, "{rows:#?}");
}
