use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::panes::Focus;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, choose, cursor_line, drawn, focus_panel, key, lines, main_lines, main_lines_at,
    open_main, settle, shown, type_text, wait_until,
};

mod cells;
mod edit;
mod used_by_links;

/// A value the check reads, which no frame may show.
const CANARY: &str = "tok-7f3a";

/// The console on the Secrets panel, its list loaded.
fn secrets(sandbox: &Sandbox) -> App {
    sandbox.app_on(Section::Secrets)
}

#[test]
fn removing_a_used_part_removes_what_names_it() {
    // Each row: the panel, the file, the command the save pop-up shows, the row of a field that
    // names the part, which it shows removed, and the file after the save.
    let rows = [
        (
            "a secret",
            Section::Secrets,
            "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.slack]\ninputs.token = { secret = \"tok\" }\n",
            "pandra config secret remove tok --force",
            "  - token  secret tok",
            // The emptied `[mcp.slack]` stays.
            "[mcp.slack]\n",
        ),
        (
            "an MCP configuration",
            Section::Mcp,
            "[mcp.slack]\ninputs.tenant = \"T1\"\n\n[agents.notifier]\nmcp.slack = \"slack\"\n",
            "pandra config mcp remove slack --force",
            "  - MCP server slack  uses slack",
            "",
        ),
    ];
    for (row, section, config, command, removed, saved) in rows {
        let sandbox = Sandbox::new();
        let file = sandbox.config(config);
        let mut app = sandbox.app(Coloring::On);
        focus_panel(&mut app, section);
        app.key(key(KeyCode::Char('x')));
        wait_until(&mut app, |shown| shown.contains(command));
        let screen = shown(&mut app);
        assert!(screen.contains(removed), "{row}: {screen}");
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        // A removed first table leaves the blank line of the table after it.
        assert_eq!(
            std::fs::read_to_string(file).expect("read").trim_start(),
            saved,
            "{row}"
        );
    }
}

#[test]
fn a_failed_keychain_deletion_shows_the_command_that_deletes_the_item() {
    let mut sandbox = Sandbox::new();
    // The fake keychain refuses every deletion.
    let _keychain = sandbox.keychain();
    let file = sandbox.config(
        "[secrets.kc]\nkeychain = { service = \"pandra\", account = \"my  keychain  item\" }\n",
    );
    let mut app = secrets(&sandbox);
    app.key(key(KeyCode::Char('x')));
    wait_until(&mut app, |shown| {
        shown.contains("pandra config secret remove kc")
    });
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("security failed"));
    // The narrowest console, where the command does not fit one row: its rows, without the
    // pop-up's borders, from the step's description down.
    let screen = lines(&drawn(&mut app, 60, 30));
    let rows: Vec<&str> = screen
        .iter()
        .filter_map(|line| {
            line.split_once("┃ ")?
                .1
                .rsplit_once(" ┃")
                .map(|(row, _)| row)
        })
        .skip_while(|row| !row.starts_with("delete it from the keychain"))
        .skip(1)
        .collect();
    // The command's first row and each row it is cut into are two columns deep.
    let command: String = rows
        .iter()
        .map(|row| row.strip_prefix("  ").unwrap_or(row).trim_end())
        .collect();
    let expected = if cfg!(target_os = "macos") {
        "security delete-generic-password -s pandra -a 'my  keychain  item'"
    } else {
        "secret-tool clear service pandra account 'my  keychain  item'"
    };
    assert_eq!(command, expected, "{}", screen.join("\n"));
    assert_eq!(std::fs::read_to_string(file).expect("read"), "");
}

#[test]
fn checking_a_secret_shows_the_result_without_the_value() {
    let mut sandbox = Sandbox::new();
    sandbox.var("TOK", CANARY);
    sandbox.config("[secrets.tok]\nenv = \"TOK\"\n");
    let mut app = secrets(&sandbox);
    let mut frames = vec![shown(&mut app)];
    open_main(&mut app);
    frames.push(shown(&mut app));
    app.key(key(KeyCode::Char('c')));
    wait_until(&mut app, |shown| shown.contains("resolves"));
    frames.push(shown(&mut app));
    assert!(
        frames
            .last()
            .is_some_and(|frame| frame.contains("secret tok resolves (env TOK)")),
        "{frames:?}"
    );
    for frame in &frames {
        assert!(!frame.contains(CANARY), "{frame}");
    }
}

#[test]
fn a_check_from_the_panel_is_said_whole() {
    let long = format!("tok-{}", "a".repeat(56));
    // Each row: the secret's name, a filter kept on the panel, the variable's value, the
    // terminal's width, and what is said, in the bottom line for a value and in the error pop-up
    // without one. At 24 rows the Secrets panel holds two rows.
    let rows = [
        ("tok", "", Some(CANARY), 80, "secret tok resolves (env TOK)"),
        ("tok", "", None, 80, "no value there"),
        (long.as_str(), "", Some(CANARY), 60, "resolves (env TOK)"),
        (
            long.as_str(),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            Some(CANARY),
            60,
            "resolves (env TOK)",
        ),
    ];
    for (name, filter, value, width, said) in rows {
        let row = format!("{name} {filter:?} {width}");
        let mut sandbox = Sandbox::new();
        if let Some(value) = value {
            sandbox.var("TOK", value);
        }
        sandbox.config(&format!("[secrets.{name}]\nenv = \"TOK\"\n"));
        let mut app = secrets(&sandbox);
        if !filter.is_empty() {
            app.key(key(KeyCode::Char('/')));
            type_text(&mut app, filter);
            app.key(key(KeyCode::Enter));
        }
        app.key(key(KeyCode::Char('c')));
        crate::testing::idle(&mut app);
        let frame = crate::testing::lines(&drawn(&mut app, width, 24));
        let shown = match value {
            Some(_) => frame[23].clone(),
            None => crate::testing::popup_text(&frame.join("\n")),
        };
        assert!(shown.contains(said), "{row}: {frame:#?}");
        assert!(!frame.join("\n").contains(CANARY), "{row}");
    }
}

/// A remote server whose token is a whole header value.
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

/// Moves down to the row of the shown screen's table, which has no headings, whose first cell is
/// `label`, and Enter.
fn open_row(app: &mut App, label: &str) {
    press_on_row(app, label, KeyCode::Enter);
}

/// Moves down to the row whose first cell is `label`, as [`open_row`] does, and types `pressed`.
fn press_on_row(app: &mut App, label: &str, pressed: KeyCode) {
    select_field(app, label);
    app.key(key(pressed));
}

/// Moves down to the row whose first cell is `label`, from the main pane's first row.
fn select_field(app: &mut App, label: &str) {
    let at = main_lines(app)
        .iter()
        // A field by its label, or a row of `Used by` by its words, its kind's padding aside.
        .position(|line| {
            line.trim_start().split("  ").next() == Some(label)
                || line.split_whitespace().collect::<Vec<_>>().join(" ") == label
        })
        .unwrap_or_else(|| panic!("no row {label}: {}", shown(app)));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

/// The console on the first part of the panel of `section`, its `Details` focused.
fn first_part(sandbox: &Sandbox, section: Section) -> App {
    let mut app = sandbox.app_on(section);
    open_main(&mut app);
    app
}

#[test]
fn editing_a_secret_input_keeps_its_secret_and_template() {
    let sandbox = Sandbox::new();
    sandbox.project("notifier", SLACK);
    let file = sandbox.config(
        "[secrets.a]\nenv = \"A\"\n\n[secrets.b]\nenv = \"B\"\n\n[mcp.slack]\ninputs.tenant = \"T1\"\ninputs.token = { secret = \"b\", format = \"Bearer {}\" }\n\n[agents.notifier]\nmcp.slack = \"slack\"\n",
    );
    let mut app = first_part(&sandbox, Section::Mcp);
    press_on_row(&mut app, "token", KeyCode::Char(' '));
    settle(&mut app);
    // Enter keeps the secret the input names now.
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("● Don't allow"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    let written = std::fs::read_to_string(file).expect("read");
    assert!(
        written.contains("inputs.token = { secret = \"b\", format = \"Bearer {}\" }"),
        "{written}"
    );
}

/// Clears the field asked, types `A2`, and Enter.
fn retype_a2(app: &mut App) {
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    type_text(app, "A2");
    app.key(key(KeyCode::Enter));
}

#[test]
fn each_field_of_a_part_opens_its_change() {
    // Each row: the configuration, the section, the field, how it is answered, and the line saved.
    struct Row {
        name: &'static str,
        config: &'static str,
        section: Section,
        field: &'static str,
        /// Enter on a field, Space on a link, whose Enter opens the part it names.
        opens: KeyCode,
        answer: fn(&mut App),
        saved: &'static str,
    }
    let rows = [
        Row {
            name: "a target's harness",
            config: "[targets.work]\nharness = \"claude-code\"\n",
            section: Section::Targets,
            field: "Harness",
            opens: KeyCode::Char(' '),
            answer: |app| choose(app, "codex"),
            saved: "harness = \"codex\"",
        },
        Row {
            name: "a secret's source",
            config: "[secrets.tok]\nenv = \"TOK\"\n",
            section: Section::Secrets,
            field: "Reference",
            opens: KeyCode::Enter,
            answer: |app| {
                choose(app, "Give its source");
                choose(app, "Environment variable");
                type_text(app, "TOK2");
                app.key(key(KeyCode::Enter));
            },
            saved: "env = \"TOK2\"",
        },
        Row {
            name: "a secret input with a template, of an MCP configuration no agent uses",
            config: "[secrets.s1]\nenv = \"S1\"\n\n[secrets.s2]\nenv = \"S2\"\n\n[mcp.unused]\ninputs.token = { secret = \"s1\", format = \"Bearer {}\" }\n",
            section: Section::Mcp,
            field: "token",
            opens: KeyCode::Char(' '),
            answer: |app| choose(app, "s2"),
            saved: "inputs.token = { secret = \"s2\", format = \"Bearer {}\" }",
        },
        Row {
            name: "an input whose name holds a dot",
            config: "[mcp.unused]\ninputs.\"a.b\" = \"A1\"\n",
            section: Section::Mcp,
            field: "a.b",
            opens: KeyCode::Enter,
            answer: retype_a2,
            saved: "inputs.\"a.b\" = \"A2\"",
        },
        Row {
            name: "an input whose name holds a newline",
            config: "[mcp.unused]\ninputs.\"a\\nb\" = \"A1\"\n",
            section: Section::Mcp,
            field: "a\\nb",
            opens: KeyCode::Enter,
            answer: retype_a2,
            saved: "inputs.\"a\\nb\" = \"A2\"",
        },
        Row {
            name: "an input of an MCP configuration no agent uses",
            config: "[mcp.unused]\ninputs.a = \"A1\"\n",
            section: Section::Mcp,
            field: "a",
            opens: KeyCode::Enter,
            answer: retype_a2,
            saved: "inputs.a = \"A2\"",
        },
    ];
    for row in rows {
        let sandbox = Sandbox::new();
        let file = sandbox.config(row.config);
        let mut app = first_part(&sandbox, row.section);
        press_on_row(&mut app, row.field, row.opens);
        settle(&mut app);
        (row.answer)(&mut app);
        wait_until(&mut app, |shown| {
            shown.contains("The same change from a shell")
        });
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        let written = std::fs::read_to_string(file).expect("read");
        assert!(written.contains(row.saved), "{}: {written}", row.name);
    }
}

#[test]
fn a_secret_moved_to_the_keychain_never_replaces_another_item() {
    for (row, source) in [
        ("from a variable", "env = \"API\""),
        (
            "from another keychain item",
            "keychain = { service = \"pandra\", account = \"other\" }",
        ),
    ] {
        let mut sandbox = Sandbox::new();
        let keychain = sandbox.keychain();
        // The keychain holds an item `pandra/api`, which the file's `api` does not read.
        keychain.holding_item("api");
        let config = format!("[secrets.api]\n{source}\n");
        let file = sandbox.config(&config);
        let mut app = first_part(&sandbox, Section::Secrets);
        open_row(&mut app, "Store");
        settle(&mut app);
        choose(&mut app, "Type or paste the value");
        type_text(&mut app, "v1");
        app.key(key(KeyCode::Enter));
        crate::testing::wait_for_error(&mut app);
        assert_eq!(keychain.writes(), Vec::<String>::new(), "{row}");
        assert_eq!(
            std::fs::read_to_string(file).expect("read"),
            config,
            "{row}"
        );
    }
}

#[test]
fn a_long_user_leaves_the_fields_where_they_are() {
    let sandbox = Sandbox::new();
    sandbox.project(
        "a-notifier-whose-local-name-is-longer-than-the-screen-is-wide",
        "",
    );
    sandbox.config("[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    let screen = main_lines_at(&mut app, 123, 30);
    let harness = screen
        .iter()
        .position(|line| line.starts_with("Harness"))
        .unwrap_or_else(|| panic!("no harness: {screen:#?}"));
    let used = screen
        .iter()
        .position(|line| line.starts_with("Used by"))
        .unwrap_or_else(|| panic!("no users: {screen:#?}"));
    assert_eq!(
        [
            screen[harness].as_str(),
            screen[used + 1].trim_end(),
            screen[used + 2].trim_end()
        ],
        [
            "Harness     claude-code",
            "  Default",
            "    Agent  …-whose-local-name-is-longer-than-the-screen-is-wide (default target)",
        ]
    );
}

#[test]
fn a_long_user_leaves_long_fields_as_they_were() {
    let agent = "a-notifier-whose-local-name-is-longer-than-the-screen-is-wide";
    let input = "[mcp.cfg]\ninputs.an-input-whose-name-is-long-enough-to-take-most-of-the-row-width = \"a-value-of-twenty-five-ch\"\n";
    let mut shown = Vec::new();
    for (row, assigned) in [
        ("used by no agent", String::new()),
        (
            "used by a long agent",
            format!("\n[agents.{agent}]\nmcp.slack = \"cfg\"\n"),
        ),
    ] {
        let sandbox = Sandbox::new();
        sandbox.project(agent, SLACK);
        sandbox.config(&format!("{input}{assigned}"));
        let mut app = first_part(&sandbox, Section::Mcp);
        let screen = main_lines_at(&mut app, 123, 30);
        let field = screen
            .iter()
            .find(|line| line.starts_with("an-input"))
            .unwrap_or_else(|| panic!("{row}: no field: {screen:#?}"))
            .clone();
        shown.push(field);
    }
    assert_eq!(
        shown,
        [
            "an-input-whose-name-is-long-enough-to-take-most-of…  \"a-value-of-twenty-five-ch\"",
            "an-input-whose-name-is-long-enough-to-take-most-of…  \"a-value-of-twenty-five-ch\"",
        ]
    );
}

#[test]
fn users_stay_apart_however_narrow_the_value_column() {
    let sandbox = Sandbox::new();
    sandbox.project("alice", SLACK);
    sandbox.project("alpha", SLACK);
    sandbox.config("[mcp.cfg]\ninputs.an-input-whose-name-is-long-enough-to-take-most-of-the-row-widt = \"\"\n\n[agents.alice]\nmcp.slack = \"cfg\"\n\n[agents.alpha]\nmcp.slack = \"cfg\"\n");
    let mut app = first_part(&sandbox, Section::Mcp);
    let screen = main_lines_at(&mut app, 93, 30);
    let used = screen
        .iter()
        .position(|line| line.starts_with("Used by"))
        .unwrap_or_else(|| panic!("no users: {screen:#?}"));
    assert_eq!(
        screen[used + 1..used + 3],
        ["  Agent  alice", "  Agent  alpha",]
    );
}

#[test]
fn users_scrolled_into_view_are_drawn_on_their_own_rows() {
    use std::fmt::Write as _;

    let sandbox = Sandbox::new();
    let agents = [
        "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi", "ivan", "judy",
        "mallory", "niaj",
    ];
    let mut config = "[mcp.cfg]\ninputs.channel = \"general\"\n".to_owned();
    for agent in agents {
        sandbox.project(agent, SLACK);
        writeln!(config, "\n[agents.{agent}]\nmcp.slack = \"cfg\"").expect("a string");
    }
    sandbox.config(&config);
    let mut app = first_part(&sandbox, Section::Mcp);
    for _ in 0..20 {
        app.key(key(KeyCode::Down));
    }
    // The selection on the last user moves the table's offset past the field and `Used by`.
    let screen = main_lines_at(&mut app, 93, 15);
    assert_eq!(
        screen,
        [
            "  Agent  alice",
            "  Agent  bob",
            "  Agent  carol",
            "  Agent  dave",
            "  Agent  erin",
            "  Agent  frank",
            "  Agent  grace",
            "  Agent  heidi",
            "  Agent  ivan",
            "  Agent  judy",
            "  Agent  mallory",
            "  Agent  niaj",
        ]
    );
}

#[test]
fn a_panel_shows_each_part_and_its_state() {
    let rows = [
        (
            "a target and its harness",
            Section::Targets,
            "[targets.work]\nharness = \"codex\"\n",
            ["work", "codex"].as_slice(),
        ),
        (
            "a secret and its store",
            Section::Secrets,
            "[secrets.tok]\nenv = \"TOK\"\n",
            ["tok", "env"].as_slice(),
        ),
        (
            "an MCP configuration by its name",
            Section::Mcp,
            "[mcp.cfg]\ninputs.a = \"x\"\n",
            ["cfg"].as_slice(),
        ),
    ];
    for (row, section, config, cells) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(config);
        let mut app = sandbox.app(Coloring::On);
        focus_panel(&mut app, section);
        let lines = crate::testing::panel_lines(&mut app, section);
        let shown: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(shown, cells, "{row}");
    }
}

/// Moves the main pane's selection to its first row, then to the row whose first cell is
/// `label`, and Enter.
fn open_row_again(app: &mut App, label: &str) {
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    open_row(app, label);
    crate::testing::idle(app);
}

/// The selected item of the panel of `section`.
fn selected(app: &App, section: Section) -> Option<crate::item::Item> {
    app.panes.panel(section).screen.item()
}

#[test]
fn a_parts_details_link_its_parts() {
    let sandbox = Sandbox::new();
    sandbox.project("n", SLACK);
    sandbox.config(
        "[secrets.anthropic-work]\nenv = \"AK\"\n\n[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"anthropic-work\" }\n\n[mcp.slack]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T1\"\n\n[agents.n]\nmcp.slack = \"slack\"\n",
    );
    let part = |app: &App, section| match selected(app, section) {
        Some(crate::item::Item::Part { name, .. }) => name,
        other => panic!("{other:?}"),
    };
    let mut app = first_part(&sandbox, Section::Targets);
    open_row_again(&mut app, "Harness");
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Harnesses);
    assert!(
        matches!(
            selected(&app, Section::Harnesses),
            Some(crate::item::Item::Harness(row)) if row.kind.as_str() == "claude-code"
        ),
        "{:?}",
        selected(&app, Section::Harnesses)
    );
    app.key(key(KeyCode::Esc));
    crate::testing::idle(&mut app);
    open_row_again(&mut app, "Credential");
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Secrets);
    assert_eq!(part(&app, Section::Secrets), "anthropic-work");

    // A secret's users: its MCP configuration, and the agent under it.
    app.key(key(KeyCode::Left));
    crate::testing::select_row(&mut app, "tok");
    open_main(&mut app);
    open_row_again(&mut app, "MCP configuration slack");
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Mcp);
    assert_eq!(part(&app, Section::Mcp), "slack");
    app.key(key(KeyCode::Esc));
    crate::testing::idle(&mut app);
    open_row_again(&mut app, "Agent n");
    assert_eq!(app.panes.focus(), Focus::Main);
    assert_eq!(app.panes.followed(), Section::Agents);
    assert!(
        matches!(
            selected(&app, Section::Agents),
            Some(crate::item::Item::Agent { reference, .. }) if reference == "n"
        ),
        "{:?}",
        selected(&app, Section::Agents)
    );
}

#[test]
fn enter_on_a_plain_field_still_changes_it() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    settle(&mut app);
    let shown = shown(&mut app);
    assert!(shown.contains("┏Target work"), "{shown}");
    assert_eq!(app.panes.focus(), Focus::Main);
}

#[test]
fn a_parts_form_names_it_in_its_title_alone() {
    let sandbox = Sandbox::new();
    sandbox.config("[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\n");
    let rows = [
        ("a target", Section::Targets, "Model", "┏Target work"),
        ("a secret", Section::Secrets, "Store", "┏Secret tok"),
    ];
    for (row, section, field, title) in rows {
        let mut app = first_part(&sandbox, section);
        open_row(&mut app, field);
        settle(&mut app);
        assert!(
            shown(&mut app).contains(title),
            "{row}: {}",
            shown(&mut app)
        );
        // The pop-up's first line is the question, not the title again.
        let first = crate::testing::popup_lines(&mut app, 160, 60)
            .into_iter()
            .find(|line| !line.is_empty());
        assert!(
            first.is_some_and(|line| !title.ends_with(&line)),
            "{row}: {title}"
        );
    }
}

#[test]
fn space_on_a_targets_secret_opens_the_secret_picker() {
    let sandbox = Sandbox::new();
    sandbox.config(
        "[secrets.k1]\nenv = \"K1\"\n\n[secrets.k2]\nenv = \"K2\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"k1\" }\n",
    );
    let mut app = first_part(&sandbox, Section::Targets);
    press_on_row(&mut app, "Credential", KeyCode::Char(' '));
    settle(&mut app);
    let shown = crate::testing::popup_lines(&mut app, 160, 60);
    let rows: Vec<Vec<&str>> = shown
        .iter()
        .map(|line| crate::testing::choice(line))
        .filter(|line| line.starts_with('k') || line.starts_with("+ New"))
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec!["k1", "env"],
            vec!["k2", "env"],
            vec!["+", "New", "secret"]
        ],
        "{shown:#?}"
    );
    let cursor = cursor_line(&mut app).expect("a selected row");
    assert!(cursor.contains("k1"), "{cursor}");
}

#[test]
fn space_changes_only_its_own_field() {
    let sandbox = Sandbox::new();
    let file = sandbox.config(
        "[secrets.tok]\nenv = \"TOK\"\n\n[secrets.other]\nenv = \"OTHER\"\n\n[mcp.cfg]\ninputs.a = { secret = \"tok\" }\ninputs.b = { secret = \"tok\" }\n",
    );
    let mut app = first_part(&sandbox, Section::Mcp);
    press_on_row(&mut app, "b", KeyCode::Char(' '));
    settle(&mut app);
    // The secret `b` names now is selected first, below `other`.
    app.key(key(KeyCode::Up));
    choose(&mut app, "other");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    let written = std::fs::read_to_string(file).expect("read");
    assert!(
        written.contains("inputs.a = { secret = \"tok\" }\ninputs.b = { secret = \"other\" }"),
        "{written}"
    );
}

#[test]
fn every_used_by_row_names_its_kind() {
    let sandbox = Sandbox::new();
    sandbox.project("own", "");
    sandbox.project("p", "");
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[agents.own]\ntarget = \"work\"\n",
    );
    let mut app = first_part(&sandbox, Section::Secrets);
    let shown: Vec<String> = main_lines(&mut app)
        .iter()
        .map(|line| line.trim_end().to_owned())
        .skip_while(|line| !line.starts_with("Used by"))
        .take_while(|line| !line.is_empty())
        .collect();
    // Each row names its kind, the agents under a target included, in a column of the rows' own.
    assert_eq!(
        shown,
        [
            "Used by",
            "  Target   work",
            "    Agent  own",
            "    Agent  p (default target)"
        ]
    );
}

#[test]
fn used_by_marks_an_agent_not_installed() {
    let sandbox = Sandbox::new();
    sandbox.project("p", "");
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.gone]\ntarget = \"work\"\n\n[agents.p]\ntarget = \"work\"\n",
    );
    let mut app = first_part(&sandbox, Section::Targets);
    let shown: Vec<String> = main_lines(&mut app)
        .iter()
        .map(|line| line.trim_end().to_owned())
        .skip_while(|line| !line.starts_with("Used by"))
        .take_while(|line| !line.is_empty())
        .collect();
    assert_eq!(
        shown,
        ["Used by", "  Agent  gone not installed", "  Agent  p"]
    );
    // No pane shows it, so it is no link, and it is dim.
    assert!(!crate::testing::underlined(&mut app, "Agent  gone", "gone"));
    assert!(crate::testing::underlined(&mut app, "Agent  p", "p"));
    assert!(crate::testing::dim(
        &mut app,
        "Agent  gone",
        "not installed"
    ));
}

#[test]
fn space_on_a_set_credential_changes_only_its_secret() {
    let sandbox = Sandbox::new();
    // A gateway whose base URL is a secret too, and no provider of its own.
    let config = "[secrets.k1]\nenv = \"K1\"\n\n[secrets.k2]\nenv = \"K2\"\n\n[secrets.gw-url]\nenv = \"GW\"\n\n[targets.gw]\nharness = \"claude-code\"\nenv.ANTHROPIC_AUTH_TOKEN = { secret = \"k1\" }\nenv.ANTHROPIC_BASE_URL = { secret = \"gw-url\" }\n";
    let file = sandbox.config(config);
    let mut app = first_part(&sandbox, Section::Targets);
    press_on_row(&mut app, "Credential", KeyCode::Char(' '));
    settle(&mut app);
    // The secret is asked at once, and nothing else.
    choose(&mut app, "k2");
    wait_until(&mut app, |shown| {
        shown.contains("The same change from a shell")
    });
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    assert_eq!(
        std::fs::read_to_string(file).expect("read"),
        config.replace(
            "env.ANTHROPIC_AUTH_TOKEN = { secret = \"k1\" }",
            "env.ANTHROPIC_AUTH_TOKEN = { secret = \"k2\" }"
        )
    );
}

/// The local names' record that cannot be used leaves each panel's parts listed; the bottom line
/// says the panel left something out, and `w` gives the step that deletes the record.
#[test]
fn an_unusable_store_record_leaves_the_targets_listed() {
    let rows = [
        (
            "a target",
            Section::Targets,
            "[targets.work]\nharness = \"codex\"\n",
            "work",
        ),
        (
            "an MCP configuration",
            Section::Mcp,
            "[mcp.cfg]\ninputs.a = \"x\"\n",
            "cfg",
        ),
        (
            "a secret",
            Section::Secrets,
            "[secrets.tok]\nenv = \"TOK\"\n",
            "tok",
        ),
        // The Harnesses tab shows them beside its own.
        ("the harnesses", Section::Harnesses, "", "claude-code"),
    ];
    for (row, section, config, part) in rows {
        let sandbox = Sandbox::new();
        sandbox.project("a", "");
        sandbox.config(config);
        let names = sandbox.root.path().join("data/pandra/store/names.json");
        std::fs::write(&names, "not json").expect("damage the names");
        let mut app = sandbox.app(Coloring::On);
        wait_until(&mut app, |shown| shown.contains("1 warning: w shows it"));
        focus_panel(&mut app, section);
        let lines = crate::testing::panel_lines(&mut app, section);
        assert_eq!(lines[0].split_whitespace().next(), Some(part), "{row}");
        wait_until(&mut app, |shown| shown.contains("w show the warnings"));
        app.key(key(KeyCode::Char('w')));
        // A long path wraps in the pop-up, so the words are compared without the spaces.
        let step: String = format!("rm -- {}", names.display())
            .split_whitespace()
            .collect();
        wait_until(&mut app, |shown| {
            let popup: String = crate::testing::popup_text(shown)
                .split_whitespace()
                .collect();
            popup.contains(&step)
        });
    }
}

#[test]
fn space_change_shows_on_a_link_space_changes() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    // Each row: the field, and whether Space on it opens a picker.
    let rows = [("Harness", true), ("Model", false)];
    for (label, change) in rows {
        for _ in 0..30 {
            app.key(key(KeyCode::Up));
        }
        press_on_row(&mut app, label, KeyCode::Null);
        let line = crate::testing::lines(&drawn(&mut app, 200, 40))
            .pop()
            .unwrap_or_default();
        assert_eq!(
            line.contains(" · space change · "),
            change,
            "{label}: {line}"
        );
    }
}
