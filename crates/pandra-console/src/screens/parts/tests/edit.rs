//! The change of a part's field, asked from what the configuration and the package give.

use pandra_ops::{AgentRemoveRequest, Force, agent_rm};
use pandra_test_support::{HarnessFixture, Scenario, Step};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use super::{SLACK, choose, first_part, open_row, press_on_row, select_field};
use crate::sections::Section;
use crate::testing::{
    Sandbox, block_on, choice, cursor_line, idle, key, popup_lines, settle, wait_until,
};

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
fn an_emptied_provider_is_unset() {
    let sandbox = Sandbox::new();
    let file = sandbox
        .config("[targets.work]\nharness = \"pi\"\nprovider = \"openrouter\"\nmodel = \"opus\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Provider");
    wait_until(&mut app, |shown| shown.contains("◆ Provider"));
    app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("- provider"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    assert_eq!(
        read(&file),
        "[targets.work]\nharness = \"pi\"\nmodel = \"opus\"\n"
    );
}

/// A fake Codex whose app server lists the model `gpt-6`, described by `description`, then waits
/// for its input to end.
fn codex_listing(description: &str) -> Scenario {
    codex_listing_after(description, Vec::new())
}

/// [`codex_listing`], whose answer to `model/list` waits for each of `before` first.
fn codex_listing_after(description: &str, before: Vec<Step>) -> Scenario {
    codex_listing_of(
        before,
        &json!([{"id": "gpt-6", "model": "gpt-6", "description": description, "hidden": false}]),
    )
}

/// A fake Codex whose answer to `model/list` waits for each of `before`, then lists `data`.
fn codex_listing_of(before: Vec<Step>, data: &serde_json::Value) -> Scenario {
    let mut steps = vec![
        Step::expect(json!({"method": "initialize"})),
        Step::Emit(json!({"id": 1, "result": {}})),
        Step::expect(json!({"method": "initialized"})),
        Step::expect(json!({"method": "model/list", "params": {"limit": 100}})),
    ];
    steps.extend(before);
    steps.extend([
        Step::Emit(json!({"id": 2, "result": {"data": data}})),
        Step::WaitEof,
    ]);
    Scenario {
        version: "codex-cli 0.169.0".to_owned(),
        steps,
    }
}

/// The numbered rows of the list a field asks, each with its cells one space apart.
fn list_rows(app: &mut crate::app::App) -> Vec<String> {
    popup_lines(app, 160, 60)
        .iter()
        .filter(|line| {
            line.trim_start_matches(['│', '›', ' '])
                .split_once(". ")
                .is_some_and(|(number, _)| number.parse::<usize>().is_ok())
        })
        .map(|line| words(choice(line)))
        .collect()
}

/// `text` with its words one space apart.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A row of [`the_model_is_chosen_from_the_list`].
type ModelRow<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    &'a [&'a str],
    &'a str,
    Option<&'a str>,
);

/// Claude Code's models, and the type row, as the `Model` list shows them.
const CLAUDE_ROWS: &[&str] = &[
    "best The same model as opus",
    "fable Fable, for the hardest and longest tasks",
    "opus The latest Opus, for complex reasoning",
    "sonnet The latest Sonnet, for daily coding",
    "haiku Haiku, fast for simple tasks",
    "sonnet[1m] Sonnet with a 1 million token context",
    "opus[1m] Opus with a 1 million token context",
    "opusplan Opus in plan mode, then Sonnet",
    "+ Type a model name",
];

#[test]
fn the_model_is_chosen_from_the_list() {
    // Each row: its name, the file, the description of the fake Codex's one model (none: Codex
    // is not installed), the list's rows, the row selected, and the line that says why the list
    // has no models.
    let rows: [ModelRow<'_>; 4] = [
        (
            "listed",
            "[targets.work]\nharness = \"claude-code\"\nmodel = \"opus\"\n",
            None,
            CLAUDE_ROWS,
            "opus The latest Opus, for complex reasoning",
            None,
        ),
        (
            "typed",
            "[targets.work]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5\"\n",
            None,
            CLAUDE_ROWS,
            "+ Type a model name",
            None,
        ),
        (
            "failed",
            "[targets.work]\nharness = \"codex\"\nmodel = \"gpt-6\"\n",
            None,
            &["+ Type a model name"],
            "+ Type a model name",
            Some("codex did not list its models: codex is not installed"),
        ),
        (
            "escaped",
            "[targets.work]\nharness = \"codex\"\nmodel = \"gpt-6\"\n",
            Some("fast\u{1b}[2J"),
            &[r"gpt-6 fast\u{1b}[2J", "+ Type a model name"],
            r"gpt-6 fast\u{1b}[2J",
            None,
        ),
    ];
    for (name, before, codex, listed, selected, problem) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(before);
        let _codex = codex.map(|description| {
            let bin = sandbox.root.path().join("bin");
            std::fs::create_dir_all(&bin).expect("create bin");
            HarnessFixture::install_as(&bin, "codex", &codex_listing(description))
        });
        let mut app = first_part(&sandbox, Section::Targets);
        open_row(&mut app, "Model");
        wait_until(&mut app, |shown| shown.contains("◆ Model"));

        assert_eq!(list_rows(&mut app), listed, "{name}");
        let cursor = cursor_line(&mut app).map(|row| words(&row));
        assert_eq!(cursor.as_deref(), Some(selected), "{name}");
        let lines = popup_lines(&mut app, 160, 60);
        let why = lines
            .iter()
            .map(|line| line.trim_start_matches(['│', ' ']))
            .find(|line| line.contains("did not list"));
        assert_eq!(why, problem, "{name}");
        let shown = crate::testing::text(&crate::testing::drawn(&mut app, 160, 60));
        assert!(!shown.contains('\u{1b}'), "{name}: {shown:?}");
    }
}

#[test]
fn the_model_is_asked_once_the_harness_listed_it() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"codex\"\nmodel = \"gpt-6\"\n");
    let bin = sandbox.root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("create bin");
    let _codex = HarnessFixture::install_as(
        &bin,
        "codex",
        &codex_listing_after("fast", vec![Step::WaitFile("go".to_owned())]),
    );
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| {
        shown
            .lines()
            .last()
            .is_some_and(|line| line.starts_with("Fetching codex's models"))
    });
    assert!(
        !popup_lines(&mut app, 160, 60)
            .iter()
            .any(|line| line.starts_with("◆ Model"))
    );

    std::fs::write(bin.join("go"), "").expect("let the listing go on");
    wait_until(&mut app, |shown| shown.contains("◆ Model"));
    assert_eq!(list_rows(&mut app), ["gpt-6 fast", "+ Type a model name"]);
}

#[test]
fn escape_while_the_models_are_read_stops_reading_them() {
    let sandbox = Sandbox::new();
    sandbox.config("[targets.work]\nharness = \"codex\"\nmodel = \"gpt-6\"\n");
    let bin = sandbox.root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("create bin");
    // A Codex that never answers `model/list`, since nothing creates `go`.
    let _codex = HarnessFixture::install_as(
        &bin,
        "codex",
        &codex_listing_after("fast", vec![Step::WaitFile("go".to_owned())]),
    );
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| {
        bottom_line(shown).starts_with("Fetching codex's models")
    });

    app.key(key(KeyCode::Esc));
    // Well before the listing's own 15 seconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.busy() {
        assert!(
            std::time::Instant::now() < deadline,
            "the listing still runs"
        );
        app.receive(std::time::Duration::from_millis(10));
    }
    let shown = crate::testing::text(&crate::testing::drawn(&mut app, 160, 60));
    assert!(
        !bottom_line(&shown).starts_with("Fetching"),
        "{}",
        bottom_line(&shown)
    );
    // From the first row, as `open_row` counts.
    for _ in 0..30 {
        app.key(key(KeyCode::Up));
    }
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| {
        bottom_line(shown).starts_with("Fetching codex's models")
    });
}

/// The last line of `shown`, a drawn console's text.
fn bottom_line(shown: &str) -> &str {
    shown.lines().last().unwrap_or_default()
}

#[test]
fn a_model_chosen_from_the_list_is_saved() {
    let sandbox = Sandbox::new();
    let file = sandbox.config("[targets.work]\nharness = \"claude-code\"\nmodel = \"opus\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| shown.contains("◆ Model"));
    choose(&mut app, "sonnet ");
    wait_until(&mut app, |shown| shown.contains("+ model"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    assert_eq!(
        read(&file),
        "[targets.work]\nharness = \"claude-code\"\nmodel = \"sonnet\"\n"
    );
}

#[test]
fn a_model_named_as_the_type_row_is_saved_as_listed() {
    let sandbox = Sandbox::new();
    let file = sandbox.config("[targets.work]\nharness = \"codex\"\nmodel = \"gpt-6\"\n");
    let bin = sandbox.root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("create bin");
    let _codex = HarnessFixture::install_as(
        &bin,
        "codex",
        &codex_listing_of(
            Vec::new(),
            &json!([
                {"id": "gpt-6", "model": "gpt-6", "description": "fast", "hidden": false},
                {"id": "odd", "model": "+ Type a model name", "description": "odd", "hidden": false}
            ]),
        ),
    );
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| shown.contains("◆ Model"));

    choose(&mut app, "odd");
    wait_until(&mut app, |shown| shown.contains("+ model"));
    crate::testing::confirm(&mut app);
    settle(&mut app);

    assert_eq!(
        read(&file),
        "[targets.work]\nharness = \"codex\"\nmodel = \"+ Type a model name\"\n"
    );
}

#[test]
fn the_type_row_starts_with_the_model_the_list_lacks() {
    let sandbox = Sandbox::new();
    let file =
        sandbox.config("[targets.work]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5\"\n");
    let mut app = first_part(&sandbox, Section::Targets);
    open_row(&mut app, "Model");
    wait_until(&mut app, |shown| shown.contains("◆ Model"));
    // The list does not hold it, so its cursor is on the type row.
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("◆ Model name"));
    crate::testing::type_text(&mut app, "-x");
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("+ model"));
    crate::testing::confirm(&mut app);
    settle(&mut app);
    assert_eq!(
        read(&file),
        "[targets.work]\nharness = \"claude-code\"\nmodel = \"claude-opus-5-5-x\"\n"
    );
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
