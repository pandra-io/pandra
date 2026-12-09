use pandra_test_support::Scenario;
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, choose, file, key, main_lines, notifier, open_main, row, wait_until,
};

mod fix;
mod pane;
mod save;
mod unset;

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

/// The cells of the tree's rows above the package's rule, split where two spaces part them, a
/// row that blocks a run with `! ` before its label, and a value wrapped onto the lines under it
/// joined again.
fn tree(app: &mut App) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in main_lines(app)
        .iter()
        .take_while(|line| !line.is_empty() && !line.starts_with('─'))
    {
        // A label is at most four columns in: a line further in goes on with a value.
        if line.starts_with("     ")
            && let Some(last) = rows.last_mut().and_then(|row| row.last_mut())
        {
            last.push(' ');
            last.push_str(line.trim());
            continue;
        }
        let (mark, rest) = line
            .strip_prefix('!')
            .map_or(("", line.as_str()), |rest| ("! ", rest));
        let mut cells: Vec<String> = rest
            .split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(first) = cells.first_mut() {
            *first = format!("{mark}{first}");
        }
        rows.push(cells);
    }
    rows
}

/// The console on the agent `notifier`, the only one, its tree in the main pane.
fn opened(sandbox: &Sandbox) -> App {
    sandbox.app(Coloring::On)
}

#[test]
fn the_tree_shows_every_linked_part() {
    let sandbox = notifier(SLACK);
    sandbox.harness_playing(&Scenario {
        version: "2.1.317 (Claude Code)".to_owned(),
        ..Scenario::answer("ok")
    });
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[mcp.cfg]\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\nmcp.slack = \"cfg\"\n",
    );
    let mut app = opened(&sandbox);
    assert_eq!(
        tree(&mut app),
        vec![
            row(&["Status", "not ready: 1 missing: tenant"]),
            row(&["Approval", "approved"]),
            row(&["Target", "work (this agent)"]),
            row(&["Harness", "claude-code 2.1.317 (PATH)"]),
            row(&["Credential", "anthropic api-key, secret tok"]),
            row(&["! MCP server slack", "not allowed"]),
            row(&["Configuration", "cfg"]),
            row(&["! tenant", "not set"]),
            row(&["token", "secret tok (env)"]),
            row(&["Variables"]),
            row(&["SLACK_CHANNEL", "not set (optional)"]),
        ]
    );
}

#[test]
fn enter_on_a_missing_part_opens_its_picker() {
    // Each row: the configuration, the tree's row Enter is typed on, and what then shows.
    let rows = [
        (
            "the target's picker",
            "[targets.work]\nharness = \"claude-code\"\n",
            "Target",
            ["┏Target of notifier━", "+ New target"],
        ),
        (
            "a server's new configuration",
            "",
            "Configuration",
            ["┏MCP server slack━", "tenant"],
        ),
        (
            "a variable's form",
            "",
            "SLACK_CHANNEL",
            // The header gives the variable's details, as the package declares them.
            [
                "┏Variable SLACK_CHANNEL━",
                "Variable  SLACK_CHANNEL  channel to post to · optional",
            ],
        ),
        (
            "a secret's screen",
            "[mcp.cfg]\ninputs.token = { secret = \"tok\" }\n\n[secrets.tok]\nenv = \"TOK\"\n\n[agents.notifier]\nmcp.slack = \"cfg\"\n",
            "token",
            // A link: the secret's main pane has the focus.
            ["┏Details━", "MCP configuration  cfg"],
        ),
        (
            "the allowance of a server not allowed",
            "[mcp.cfg]\ninputs.tenant = \"T0123\"\ninputs.token = { secret = \"tok\" }\n\n[secrets.tok]\nenv = \"TOK\"\n\n[agents.notifier]\nmcp.slack = \"cfg\"\n",
            "MCP server slack",
            ["┏Allow MCP server slack━", "● Don't allow"],
        ),
    ];
    for (name, config, label, expected) in rows {
        let sandbox = notifier(SLACK);
        sandbox.config(config);
        let mut app = opened(&sandbox);
        let at = tree(&mut app)
            .iter()
            .position(|cells| cells[0].trim_start_matches("! ") == label)
            .unwrap_or_else(|| panic!("{name}: no row {label}"));
        // The package's read, which the variable's details come from, has arrived.
        wait_until(&mut app, |shown| shown.contains("Environment variables"));
        open_main(&mut app);
        for _ in 0..at {
            app.key(key(KeyCode::Down));
        }
        app.key(key(KeyCode::Enter));
        for text in expected {
            wait_until(&mut app, |shown| shown.contains(text));
        }
        assert_eq!(file(&sandbox), config, "{name}: nothing written");
    }
}

#[test]
fn the_pickers_titles_name_what_they_change() {
    // Each row: the tree's row, the key typed on it, and the pop-up's title.
    let rows = [("target", "Target", KeyCode::Char(' '), "Target of notifier")];
    for (name, label, pressed, title) in rows {
        let sandbox = notifier(SLACK);
        sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
        let mut app = opened(&sandbox);
        to_row(&mut app, label);
        app.key(key(pressed));
        crate::testing::settle(&mut app);
        assert_eq!(
            crate::testing::popup_title(&mut app, 160, 60),
            title,
            "{name}"
        );
    }
}

#[test]
fn the_harness_row_says_when_nothing_is_installed() {
    let sandbox = notifier("");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let mut app = opened(&sandbox);
    assert!(
        tree(&mut app).contains(&row(&["! Harness", "claude-code (not installed)"])),
        "{:?}",
        tree(&mut app)
    );
}

/// Moves the tree's selection to its row labelled `label`, the main pane focused.
fn to_row(app: &mut App, label: &str) {
    let at = tree(app)
        .iter()
        .position(|cells| cells[0].trim_start_matches("! ") == label)
        .unwrap_or_else(|| panic!("no row {label}: {:?}", tree(app)));
    open_main(app);
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

/// The pop-up's rows, each without its spaces at either end.
fn popup(app: &mut App) -> Vec<String> {
    crate::testing::popup_lines(app, 160, 60)
        .iter()
        .map(|line| line.trim().to_owned())
        .collect()
}

/// The rows of a picker, and any row that would take a choice back, each split into its words.
fn picker_rows(app: &mut App) -> Vec<Vec<String>> {
    popup(app)
        .iter()
        .map(|line| crate::testing::choice(line))
        .filter(|line| {
            line.contains("claude-code") || line.contains("+ New") || line.starts_with("Use ")
        })
        .map(|line| line.split_whitespace().map(str::to_owned).collect())
        .collect()
}

#[test]
fn space_on_a_set_target_opens_its_picker() {
    let sandbox = notifier(SLACK);
    sandbox.config(
        "[targets.claude]\nharness = \"claude-code\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[defaults]\ntarget = \"work\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let mut app = opened(&sandbox);
    to_row(&mut app, "Target");
    app.key(key(KeyCode::Char(' ')));
    crate::testing::settle(&mut app);
    let rows: Vec<Vec<String>> = picker_rows(&mut app);
    assert_eq!(
        rows,
        [
            row(&["claude", "claude-code"]),
            row(&["work", "claude-code"]),
            row(&["+", "New", "target"]),
        ]
    );
    let cursor = crate::testing::cursor_line(&mut app).expect("a selected row");
    assert!(cursor.contains("work"), "{cursor}");
    // `claude` is the row above.
    app.key(key(KeyCode::Up));
    let cursor = crate::testing::cursor_line(&mut app).expect("a selected row");
    assert!(cursor.trim_start().starts_with("claude "), "{cursor}");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| {
        shown.contains("pandra config target use claude --agent notifier")
    });
}

#[test]
fn a_servers_configuration_picker_offers_what_fits() {
    // A configuration of slack's inputs, saved for another agent, and one of another server's.
    let saved = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack-a]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n\n[mcp.other-cfg]\ninputs.region = \"eu\"\n\n[agents.someone]\nmcp.slack = \"slack-a\"\n";
    for (row, assigned, pressed) in [
        ("Enter on a missing configuration", "", KeyCode::Enter),
        (
            "Space on a set one",
            "\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n",
            KeyCode::Char(' '),
        ),
    ] {
        let sandbox = notifier(SLACK);
        sandbox.config(&format!("{saved}{assigned}"));
        let mut app = opened(&sandbox);
        to_row(&mut app, "Configuration");
        app.key(key(pressed));
        crate::testing::settle(&mut app);
        let shown = popup(&mut app);
        assert!(
            shown.iter().any(|line| line.ends_with("slack-a")),
            "{row}: {shown:#?}"
        );
        assert!(
            !shown.iter().any(|line| line.contains("other-cfg")),
            "{row}: {shown:#?}"
        );
        assert!(
            shown
                .iter()
                .any(|line| line.contains("+ New MCP configuration")),
            "{row}: {shown:#?}"
        );
        assert!(
            !shown.iter().any(|line| line.ends_with("Use none")),
            "{row}: {shown:#?}"
        );
        choose(&mut app, "slack-a");
        wait_until(&mut app, |shown| {
            shown.contains("config mcp use slack-a --agent notifier --server slack")
        });
    }
}

#[test]
fn each_revisions_picker_offers_what_fits_its_own_server() {
    use crate::testing::{artifact, block_on, serving};
    let sandbox = Sandbox::new();
    let server = |input: &str| {
        format!(
            "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-A = \"{{{input}}}\"\n\n[mcp-servers.slack.inputs.{input}]\nrequired = true\n"
        )
    };
    let first = artifact(&sandbox, "plain", &server("alpha"));
    let second = artifact(&sandbox, "plain-2", &server("beta"));
    let (registry, _server, reference) = serving(&first);
    registry.put_package("acme/plain", Some("2.0.0"), &second);
    let newer = reference.replace(":1.0.0", ":2.0.0");
    sandbox
        .config("[mcp.fits-alpha]\ninputs.alpha = \"A\"\n\n[mcp.fits-beta]\ninputs.beta = \"B\"\n");
    // Each pull replaces the installed revision, so each is shown after its own pull.
    for (shown, fits, other) in [
        (&reference, "fits-alpha", "fits-beta"),
        (&newer, "fits-beta", "fits-alpha"),
    ] {
        block_on(pandra_ops::pull(
            &sandbox.context(),
            pandra_ops::PullRequest {
                reference: shown.clone(),
            },
        ))
        .expect("pull");
        let mut app = opened(&sandbox);
        crate::testing::select_row(&mut app, shown);
        to_row(&mut app, "Configuration");
        app.key(key(KeyCode::Enter));
        crate::testing::settle(&mut app);
        let rows = popup(&mut app);
        assert!(
            rows.iter().any(|line| line.ends_with(fits)),
            "{shown}: {rows:#?}"
        );
        assert!(
            !rows.iter().any(|line| line.ends_with(other)),
            "{shown}: {rows:#?}"
        );
    }
}

/// A remote server whose one required input, `token`, nobody has set.
const TOKEN_ONLY: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"

[mcp-servers.slack.inputs.token]
required = true
"#;

/// Two remote servers that each miss a required input `token`, and one that misses `region` too.
const TWO_TOKENS: &str = r#"
[mcp-servers.alpha]
url = "https://alpha.example/mcp"
headers.Authorization = "{token}"

[mcp-servers.alpha.inputs.token]
required = true

[mcp-servers.beta]
url = "https://beta.example/mcp"
headers.Authorization = "{token}"
headers.X-Region = "{region}"

[mcp-servers.beta.inputs.token]
required = true

[mcp-servers.beta.inputs.region]
required = true
"#;

/// The colors of the first cell of the tree's row whose label is `label`, and of its value.
fn colors(app: &mut App, label: &str) -> [ratatui::style::Color; 2] {
    [label_color(app, label), value_color(app, label)]
}

/// The color of the first cell of the tree's row whose label is `label`.
fn label_color(app: &mut App, label: &str) -> ratatui::style::Color {
    use ratatui::layout::Rect;
    let area = Rect::new(0, 0, 120, 40);
    let main = crate::layout::arrange(area, &app.panes.view(app.mode)).main;
    let buffer = crate::testing::drawn(app, area.width, area.height);
    let shown = crate::testing::lines(&buffer);
    let (y, x) = (main.y + 1..main.bottom() - 1)
        .find_map(|y| {
            let line: String = shown[usize::from(y)]
                .chars()
                .skip(usize::from(main.x) + 1)
                .collect();
            let at = line.find(label)?;
            line.trim_start_matches(['!', ' '])
                .starts_with(label)
                .then(|| (y, line[..at].chars().count()))
        })
        .unwrap_or_else(|| panic!("no row {label}"));
    buffer[(main.x + 1 + u16::try_from(x).expect("a column"), y)].fg
}

/// The color of the first cell of the tree's row whose label is `label`'s value.
fn value_color(app: &mut App, label: &str) -> ratatui::style::Color {
    use ratatui::layout::Rect;
    let area = Rect::new(0, 0, 120, 40);
    let main = crate::layout::arrange(area, &app.panes.view(app.mode)).main;
    let buffer = crate::testing::drawn(app, area.width, area.height);
    let shown = crate::testing::lines(&buffer);
    let y = (main.y + 1..main.bottom() - 1)
        .find(|&y| {
            let line: String = shown[usize::from(y)]
                .chars()
                .skip(usize::from(main.x) + 1)
                .collect();
            line.trim_start_matches(['!', ' ']).starts_with(label)
        })
        .unwrap_or_else(|| panic!("no row {label}"));
    let line: String = shown[usize::from(y)]
        .chars()
        .skip(usize::from(main.x) + 1)
        .collect();
    let start = line.find(label).expect("the label") + label.len();
    let value = start + line[start..].len() - line[start..].trim_start().len();
    let x = main.x + 1 + u16::try_from(line[..value].chars().count()).expect("a column");
    buffer[(x, y)].fg
}

#[test]
fn the_summary_row_says_what_is_left() {
    use ratatui::style::Color;

    // One input missing: what is left, by name, in yellow, and its row marked.
    let sandbox = notifier(TOKEN_ONLY);
    let _harness = sandbox.harness();
    let mut app = opened(&sandbox);
    let shown = tree(&mut app);
    assert_eq!(shown[0], row(&["Status", "not ready: 1 missing: token"]));
    assert_eq!(colors(&mut app, "Status"), [Color::Yellow; 2]);
    let marked: Vec<&str> = shown
        .iter()
        .filter(|cells| cells[0].starts_with('!'))
        .map(|cells| cells[0].as_str())
        .collect();
    assert_eq!(marked, ["! MCP server slack", "! token"]);
    let mut plain = sandbox.app(Coloring::Off);
    assert_eq!(tree(&mut plain), shown, "with color off");

    // Two servers that miss an input of one name: each named by its server.
    let sandbox = notifier(TWO_TOKENS);
    let _harness = sandbox.harness();
    let mut app = opened(&sandbox);
    assert_eq!(
        tree(&mut app)[0],
        row(&[
            "Status",
            "not ready: 3 missing: alpha.token, region, beta.token"
        ])
    );

    // Ready, in green, and no row marked.
    let sandbox = notifier("");
    let _harness = sandbox.harness();
    let mut app = opened(&sandbox);
    let shown = tree(&mut app);
    assert_eq!(shown[0], row(&["Status", "ready"]));
    assert_eq!(colors(&mut app, "Status"), [Color::Green; 2]);
    assert!(
        !shown.iter().any(|cells| cells[0].starts_with('!')),
        "{shown:?}"
    );
    assert_eq!(colors(&mut app, "Approval"), [Color::Reset; 2]);

    // Approved with no gap and no harness installed: the blocker's message.
    let sandbox = notifier("");
    let blocker = crate::testing::block_on(pandra_ops::agent_ls(
        &sandbox.context(),
        pandra_ops::ListScope::Held,
    ))
    .expect("the agents")
    .agents[0]
        .blockers[0]
        .message
        .clone();
    let mut app = opened(&sandbox);
    let summary = &tree(&mut app)[0];
    assert_eq!(summary[0], "Status");
    // The pane cuts a long message.
    let shown = summary[1].trim_end_matches('…');
    assert!(
        format!("not ready: {blocker}").starts_with(shown) && shown.len() > 20,
        "{summary:?}"
    );
}

#[test]
fn a_tree_without_a_summary_colors_no_row_ready() {
    use ratatui::style::Color;

    // A project outside the console's directory, opened from a target's `Used by` row, whose
    // readiness the tree does not read.
    let sandbox = Sandbox::new();
    let project = sandbox.project("elsewhere", "");
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{}\"]\ntarget = \"work\"\n",
        project.display()
    ));
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Targets);
    open_main(&mut app);
    let at = main_lines(&mut app)
        .iter()
        .position(|line| line.contains("elsewhere"))
        .expect("the project's row");
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Approval"));
    crate::testing::idle(&mut app);
    let shown = tree(&mut app);
    assert_eq!(shown[0], row(&["Approval", "-"]), "{shown:?}");
    assert_eq!(colors(&mut app, "Approval"), [Color::Reset; 2]);
}

#[test]
fn the_summary_rows_fix_is_on_the_bottom_line() {
    let sandbox = notifier("");
    sandbox.harness();
    let dir = sandbox.root.path().join("notifier");
    sandbox.load(&dir, "loaded");
    let mut app = opened(&sandbox);
    crate::testing::select_row(&mut app, "loaded");
    let bottom = |app: &mut App| {
        crate::testing::lines(&crate::testing::drawn(app, 160, 40))
            .pop()
            .unwrap_or_default()
    };
    to_row(&mut app, "Target");
    let line = bottom(&mut app);
    assert!(
        line.contains(" · enter open · ") && !line.contains("enter fix"),
        "{line}"
    );
    // The summary row is the first.
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    let line = bottom(&mut app);
    assert!(
        line.contains(" · enter fix · ") && !line.contains("enter open"),
        "{line}"
    );
}

#[test]
fn a_summarys_fix_never_starts_a_run() {
    for row in ["cleared before Enter", "cleared by its approval"] {
        let sandbox = notifier("");
        let dir = sandbox.root.path().join("notifier");
        sandbox.load(&dir, "loaded");
        let cx = sandbox.context();
        let trust = pandra_ops::TrustRequest {
            reference: "loaded".to_owned(),
        };
        crate::testing::block_on(pandra_ops::agent_trust(&cx, trust)).expect("approve it");
        // Approved, with no harness: the summary's first blocker is the harness.
        let mut app = opened(&sandbox);
        crate::testing::select_row(&mut app, "loaded");
        to_row(&mut app, "Status");
        let harness = sandbox.harness();
        if row == "cleared by its approval" {
            let untrust = pandra_ops::UntrustRequest {
                reference: "loaded".to_owned(),
            };
            crate::testing::block_on(pandra_ops::agent_untrust(&cx, untrust))
                .expect("remove the approval");
        }
        app.key(key(KeyCode::Enter));
        if row == "cleared by its approval" {
            wait_until(&mut app, |shown| {
                shown.contains("approve this package only")
            });
            app.key(key(KeyCode::Enter));
            wait_until(&mut app, |shown| shown.contains("Approve this agent?"));
            crate::testing::confirm(&mut app);
        }
        wait_until(&mut app, |shown| {
            shown.contains("┏Fix loaded") && shown.contains("Nothing blocks it now")
        });
        crate::testing::idle(&mut app);
        assert_eq!(app.take_handoff(), None, "{row}");
        // The installation's version is read; no run starts it.
        let started: Vec<_> = harness
            .invocations()
            .into_iter()
            .filter(|invocation| !invocation.argv.iter().any(|arg| arg == "--version"))
            .collect();
        assert!(started.is_empty(), "{row}: {started:?}");
    }
}

#[test]
fn space_on_a_trees_secret_row_opens_its_fields_picker() {
    // Each row: the tree's row, and the field's question its picker asks.
    for (label, asks) in [("Credential", "Credential secret"), ("token", "token")] {
        let sandbox = notifier(SLACK);
        sandbox.config(
            "[secrets.tok]\nenv = \"TOK\"\n\n[secrets.other]\nenv = \"OTHER\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[mcp.cfg]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n\n[agents.notifier]\ntarget = \"work\"\nmcp.slack = \"cfg\"\n",
        );
        let mut app = opened(&sandbox);
        to_row(&mut app, label);
        app.key(key(KeyCode::Char(' ')));
        crate::testing::settle(&mut app);
        let shown = popup(&mut app);
        assert!(
            shown.iter().any(|line| line.contains(asks)),
            "{label}: {shown:#?}"
        );
    }
}

#[test]
fn a_local_projects_picker_offers_what_fits_its_build() {
    let sandbox = notifier(SLACK);
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack-a]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n",
    );
    let dir = sandbox.root.path().join("notifier");
    let mut app = crate::testing::app_in(sandbox.context_in(&dir), Coloring::On);
    crate::testing::idle(&mut app);
    to_row(&mut app, "Configuration");
    app.key(key(KeyCode::Enter));
    crate::testing::settle(&mut app);
    let shown = popup(&mut app);
    assert!(
        shown.iter().any(|line| line.ends_with("slack-a")),
        "{shown:#?}"
    );
}

#[test]
fn a_new_configuration_on_a_set_server_is_a_new_one() {
    let sandbox = notifier(SLACK);
    let shared = "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n";
    sandbox.config(shared);
    let mut app = opened(&sandbox);
    to_row(&mut app, "Configuration");
    app.key(key(KeyCode::Char(' ')));
    crate::testing::settle(&mut app);
    choose(&mut app, "+ New MCP configuration");
    wait_until(&mut app, |shown| shown.contains("Value"));
    crate::testing::type_text(&mut app, "T3");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Secret"));
    choose(&mut app, "tok");
    wait_until(&mut app, |shown| shown.contains("How is it sent?"));
    app.key(key(KeyCode::Enter));
    // The picker comes back with the new configuration selected, which Enter takes.
    wait_until(&mut app, |shown| shown.contains("notifier-slack  (new)"));
    let cursor = crate::testing::cursor_line(&mut app).unwrap_or_default();
    assert!(cursor.contains("notifier-slack  (new)"), "{cursor}");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    // The new configuration's own change assigns it; the picker adds no second one.
    let shown = crate::testing::popup_lines(&mut app, 160, 80).join("\n");
    assert!(shown.contains("config mcp set notifier-slack"), "{shown}");
    assert!(!shown.contains("config mcp use"), "{shown}");
    crate::testing::confirm(&mut app);
    crate::testing::idle(&mut app);
    // The shared configuration is unchanged, and the new one is assigned and allowed once.
    assert_eq!(
        file(&sandbox),
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[mcp.notifier-slack]\ninputs.tenant = \"T3\"\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\nmcp.slack = \"notifier-slack\"\n\n[allowed-servers.\"notifier\".slack]\ninputs = { tenant = { value = \"T3\" }, token = { secret = \"tok\" } }\nurl = \"https://mcp.slack.com/mcp\"\n"
    );
}

#[test]
fn an_unset_secret_input_opens_its_own_picker() {
    // An optional secret input that the assigned configuration leaves out.
    let sandbox = notifier(
        "\n[mcp-servers.slack]\nurl = \"https://mcp.slack.com/mcp\"\nheaders.X-Tenant = \"{tenant}\"\nheaders.X-Token = \"{token}\"\n\n[mcp-servers.slack.inputs.tenant]\nrequired = true\n\n[mcp-servers.slack.inputs.token]\nsecret = true\n",
    );
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.cfg]\ninputs.tenant = \"T1\"\n\n[agents.notifier]\nmcp.slack = \"cfg\"\n",
    );
    for pressed in [KeyCode::Enter, KeyCode::Char(' ')] {
        let mut app = opened(&sandbox);
        to_row(&mut app, "token");
        app.key(key(pressed));
        crate::testing::settle(&mut app);
        let shown = popup(&mut app);
        assert!(
            shown.iter().any(|line| line == "◆ Secret"),
            "{pressed:?}: {shown:#?}"
        );
        // The header gives the input's details, as the package declares them.
        assert!(
            shown
                .iter()
                .any(|line| line == "Input  token  optional · secret"),
            "{pressed:?}: {shown:#?}"
        );
    }
}

#[test]
fn an_unsupported_harness_version_marks_the_harness_row() {
    let sandbox = notifier("");
    // A managed version this Pandra does not run, and nothing on `PATH`.
    let managed = sandbox
        .root
        .path()
        .join("data/pandra/harnesses/claude-code/2.1.284");
    std::fs::create_dir_all(&managed).expect("create the version directory");
    let _harness = pandra_test_support::HarnessFixture::install_managed(
        &managed,
        &Scenario {
            version: "2.1.284 (Claude Code)".to_owned(),
            ..Scenario::answer("ok")
        },
    );
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let codes: Vec<pandra_protocol::IssueCode> = crate::testing::block_on(pandra_ops::agent_ls(
        &sandbox.context(),
        pandra_ops::ListScope::Held,
    ))
    .expect("the agents")
    .agents[0]
        .blockers
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert!(
        codes.contains(&pandra_protocol::IssueCode::HarnessVersionUnsupported),
        "{codes:?}"
    );
    let mut app = opened(&sandbox);
    let harness = tree(&mut app)
        .into_iter()
        .find(|cells| cells[0].ends_with("Harness"))
        .expect("the Harness row");
    assert_eq!(harness[0], "! Harness");
    assert_eq!(
        value_color(&mut app, "Harness"),
        ratatui::style::Color::Yellow
    );
}

#[test]
fn a_picker_of_many_candidates_lists_each_that_fits() {
    use std::fmt::Write as _;
    let sandbox = notifier(SLACK);
    let mut config = "[secrets.tok]\nenv = \"TOK\"\n".to_owned();
    // Of each kind, five: the default method and the remote method named fit, a method the
    // server lacks and an input it does not declare do not.
    for (kind, extra) in [
        ("fit-d", ""),
        ("fit-r", "method = \"remote\"\n"),
        ("no-m", "method = \"npm\"\n"),
        ("no-x", "inputs.region = \"eu\"\n"),
    ] {
        for index in 0..5 {
            let _ = write!(
                config,
                "\n[mcp.{kind}-{index}]\n{extra}inputs.token = {{ secret = \"tok\" }}\ninputs.tenant = \"T\"\n"
            );
        }
    }
    sandbox.config(&config);
    let mut app = opened(&sandbox);
    to_row(&mut app, "Configuration");
    app.key(key(KeyCode::Enter));
    crate::testing::settle(&mut app);
    let popup = popup(&mut app);
    let listed: Vec<&str> = popup
        .iter()
        .map(|line| crate::testing::choice(line))
        .filter(|line| line.starts_with("fit-") || line.starts_with("no-"))
        .collect();
    assert_eq!(
        listed,
        [
            "fit-d-0", "fit-d-1", "fit-d-2", "fit-d-3", "fit-d-4", "fit-r-0", "fit-r-1", "fit-r-2",
            "fit-r-3", "fit-r-4",
        ]
    );
}

#[test]
fn a_blocking_row_is_yellow_and_bold_whole() {
    use ratatui::style::{Color, Modifier};
    let sandbox = notifier(SLACK);
    sandbox.harness();
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[mcp.cfg]\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\nmcp.slack = \"cfg\"\n",
    );
    for (coloring, color) in [(Coloring::On, Color::Yellow), (Coloring::Off, Color::Reset)] {
        let mut app = sandbox.app(coloring);
        let area = ratatui::layout::Rect::new(0, 0, 120, 40);
        let main = crate::layout::arrange(area, &app.panes.view(app.mode)).main;
        let buffer = crate::testing::drawn(&mut app, area.width, area.height);
        let shown = crate::testing::lines(&buffer);
        // The style of the cell where `text` starts on the main pane's row that holds it.
        let style_at = |text: &str| {
            let y = (main.y + 1..main.bottom() - 1)
                .find(|&y| shown[usize::from(y)].contains(text))
                .unwrap_or_else(|| panic!("no row {text}"));
            let line = &shown[usize::from(y)];
            let x = u16::try_from(line[..line.find(text).expect("the text")].chars().count())
                .expect("a column");
            let cell = &buffer[(x, y)];
            (cell.fg, cell.modifier.contains(Modifier::BOLD))
        };
        // The mark, the label, and the state of a row that blocks a run.
        for text in ["! MCP server", "MCP server slack", "not allowed"] {
            assert_eq!(style_at(text), (color, true), "{coloring:?} {text}");
        }
        // A row that is set is not colored.
        assert_eq!(
            style_at("Configuration"),
            (Color::Reset, false),
            "{coloring:?}"
        );
    }
}

#[test]
fn a_link_rows_value_is_underlined() {
    let sandbox = notifier(SLACK);
    sandbox.harness();
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[mcp.cfg]\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\nmcp.slack = \"cfg\"\n",
    );
    let mut app = sandbox.app(Coloring::Off);
    // Each row: its label, its value, and whether Enter on it opens a part.
    let rows = [
        ("Target", "work", true),
        ("Configuration", "cfg", true),
        ("token", "secret tok", true),
        // An input that is not a secret opens its server's configuration.
        ("tenant", "not set", true),
        ("Approval", "approved", false),
        ("SLACK_CHANNEL", "not set", false),
    ];
    for (label, value, link) in rows {
        assert_eq!(
            crate::testing::underlined(&mut app, label, value),
            link,
            "{label}"
        );
    }
    // A link that blocks a run is drawn whole in its tone and stays underlined.
    let sandbox = notifier("");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.notifier]\ntarget = \"work\"\n",
    );
    let mut app = sandbox.app(Coloring::Off);
    assert!(crate::testing::underlined(
        &mut app,
        "Harness",
        "claude-code"
    ));
}

#[test]
fn space_change_shows_where_space_acts() {
    let sandbox = notifier(SLACK);
    sandbox.harness();
    sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[mcp.cfg]\ninputs.token = { secret = \"tok\" }\n\n[agents.notifier]\ntarget = \"work\"\nmcp.slack = \"cfg\"\n",
    );
    // Each row: its label, and whether Space on it opens a picker.
    let rows = [
        ("Target", true),
        ("Configuration", true),
        ("token", true),
        ("Approval", false),
        ("Harness", false),
    ];
    for (label, change) in rows {
        let mut app = sandbox.app(Coloring::Off);
        to_row(&mut app, label);
        let line = crate::testing::lines(&crate::testing::drawn(&mut app, 200, 40))
            .pop()
            .unwrap_or_default();
        assert_eq!(
            line.contains(" · space change · "),
            change,
            "{label}: {line}"
        );
    }
}

#[test]
fn enter_on_backend_chooses_for_the_agent() {
    let sandbox = notifier(SLACK);
    sandbox.config("[defaults]\nbackend = \"vm\"\n");
    let mut app = opened(&sandbox);
    let backend = |app: &mut App| {
        tree(app)
            .into_iter()
            .find(|cells| cells[0] == "Backend")
            .map(|cells| cells[1..].join("  "))
    };
    to_row(&mut app, "Backend");
    app.key(key(KeyCode::Enter));
    crate::testing::settle(&mut app);
    let rows: Vec<String> = popup(&mut app)
        .iter()
        .map(|line| crate::testing::choice(line).trim().to_owned())
        .filter(|line| ["host", "vm"].contains(&line.as_str()))
        .collect();
    assert_eq!(rows, ["host", "vm"]);
    let cursor = crate::testing::cursor_line(&mut app).expect("a selected row");
    assert_eq!(crate::testing::choice(&cursor).trim(), "vm");
    // `host` is the row above.
    app.key(key(KeyCode::Up));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| {
        shown.contains("pandra config set --agent notifier backend host")
    });
    app.key(key(KeyCode::Enter));
    crate::testing::settle(&mut app);
    crate::testing::idle(&mut app);
    assert_eq!(
        file(&sandbox),
        // As `config set --agent` writes the agent's table.
        "[defaults]\nbackend = \"vm\"\n\n[agents.\"notifier\"]\nbackend = \"host\"\n"
    );
    assert_eq!(
        backend(&mut app).as_deref(),
        Some("host (agents.notifier.backend)")
    );
    // The row stays selected after the save.
    app.key(key(KeyCode::Char('U')));
    wait_until(&mut app, |shown| {
        shown.contains("pandra config unset --agent notifier backend")
    });
    app.key(key(KeyCode::Enter));
    crate::testing::settle(&mut app);
    crate::testing::idle(&mut app);
    assert_eq!(file(&sandbox), "[defaults]\nbackend = \"vm\"\n");
    assert_eq!(backend(&mut app).as_deref(), Some("vm (defaults.backend)"));
}
