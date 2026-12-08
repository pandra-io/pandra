//! Enter on the agent pane's summary row: the fix, which asks only about what stops the agent, with
//! its checklist, and ends in the blockers pop-up.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{opened, to_row};
use crate::app::App;
use crate::testing::{Do, Sandbox, block_on, drawn, file, idle, key, notifier, wait_until, walk};

/// A remote server that misses its secret `token`, a remote server with no input, and a required
/// variable `REGION`.
const TWO_SERVERS: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.time]
url = "https://time.example/mcp"

[env.REGION]
description = "region"
required = true
"#;

/// A remote server whose URL takes its input `region` as a path segment.
const ZONE: &str = r#"
[mcp-servers.zone]
url = "https://zone.example/a/{region}/b"

[mcp-servers.zone.inputs.region]
required = true
"#;

/// `slack`'s questions: new values, its token from `TOK` under the proposed name, sent as it is,
/// and allowed.
const SLACK_ANSWERS: &[(&str, Do)] = &[
    ("Which values does it use?", Do::Choose(0)),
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
];

/// `time`'s questions once they show: its configuration kept, and allowed.
const TIME_ANSWERS: &[(&str, Do)] = &[
    ("Which values does it use?", Do::Choose(0)),
    ("● Don't allow", Do::Yes),
];

/// Waits until the checklist of the pop-up titled `Fix NAME` marks `time`'s row as the one
/// being fixed, as its first question shows.
fn wait_for_time(app: &mut App, name: &str) {
    wait_until(app, |shown| {
        checklist_in(shown, name).contains(&"→ MCP server time  changed".to_owned())
    });
}

/// Waits until the save is done and the blockers pop-up of the fix of `name` shows `word`.
fn wait_for_blockers(app: &mut App, name: &str, word: &str) {
    idle(app);
    let title = format!("┏Fix {name}");
    wait_until(app, |shown| {
        shown.contains(&title) && !shown.contains("Changes to") && popup_lists(shown, word)
    });
}

/// `notifier` with [`TWO_SERVERS`] and `more`, `REGION` set in its environment, a harness
/// installed, and a configuration of `time` that the agent `agent` uses, whose allowance names
/// another URL, so the server changed since it was allowed: a server never allowed blocks no run,
/// which asks.
fn sandbox(agent: &str, more: &str) -> Sandbox {
    let mut sandbox = notifier(&format!("{TWO_SERVERS}{more}"));
    sandbox.var("REGION", "eu");
    sandbox.harness();
    sandbox.config(&format!(
        "[mcp.clock]\n\n[agents.\"{agent}\"]\nmcp.time = \"clock\"\n\n[allowed-servers.\"{agent}\".time]\nurl = \"https://old.example/mcp\"\n"
    ));
    sandbox
}

/// The console on the agent `loaded`, loaded from `notifier`'s package, which waits for its
/// approval, since a project built here needs none.
fn waiting(sandbox: &Sandbox) -> App {
    sandbox.load(&sandbox.root.path().join("notifier"), "loaded");
    let mut app = opened(sandbox);
    crate::testing::select_row(&mut app, "loaded");
    app
}

/// Enter on the summary row of `notifier`'s tree.
fn fix(app: &mut App) {
    to_row(app, "Status");
    app.key(key(KeyCode::Enter));
}

/// The rows of the pop-up titled `Fix NAME` in `shown`, a drawn console's text, above its
/// first rule, as drawn; none when no such pop-up shows.
fn checklist_rows(shown: &str, name: &str) -> Vec<String> {
    let title = format!("┏Fix {name}");
    let shown: Vec<&str> = shown.lines().collect();
    let Some((top, column)) = shown
        .iter()
        .enumerate()
        .find_map(|(at, line)| Some((at, line.find(&title)?)))
    else {
        return Vec::new();
    };
    // The border's column, then a column of padding.
    let column = shown[top][..column].chars().count() + 2;
    shown[top + 1..]
        .iter()
        .map(|line| {
            line.chars()
                .skip(column)
                .take_while(|&symbol| symbol != '┃')
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .take_while(|row| !row.starts_with('─') && !row.is_empty())
        .collect()
}

/// The rows [`checklist_rows`] finds, each as its mark and its cells two spaces apart.
fn checklist_in(shown: &str, name: &str) -> Vec<String> {
    checklist_rows(shown, name)
        .iter()
        .map(|row| {
            let mark: String = row.chars().take(2).collect();
            let rest: String = row.chars().skip(2).collect();
            let cells: Vec<&str> = rest
                .split("  ")
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect();
            format!("{mark}{}", cells.join("  "))
        })
        .collect()
}

/// The checklist [`checklist_in`] finds on the console drawn now.
fn checklist(app: &mut App, name: &str) -> Vec<String> {
    checklist_in(&crate::testing::text(&drawn(app, 160, 60)), name)
}

/// The words inside the pop-up, one space apart.
fn popup(app: &mut App) -> String {
    crate::testing::popup_text(&crate::testing::text(&drawn(app, 160, 60)))
}

#[test]
fn enter_on_the_summary_fixes_only_the_blockers() {
    let sandbox = sandbox("loaded", "");
    let before = file(&sandbox);
    let mut app = waiting(&sandbox);
    fix(&mut app);
    wait_until(&mut app, |shown| shown.contains("Approve this agent?"));
    assert_eq!(
        checklist(&mut app, "loaded"),
        [
            "→ Approval  needs approval",
            "  MCP server slack  missing: token",
            "  MCP server time  changed",
        ]
    );
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    assert_eq!(
        checklist(&mut app, "loaded"),
        [
            "✓ Approval  needs approval",
            "→ MCP server slack  missing: token",
            "  MCP server time  changed",
        ]
    );
    walk(&mut app, SLACK_ANSWERS);
    walk(&mut app, &[("● Don't allow", Do::Yes)]);
    wait_for_time(&mut app, "loaded");
    assert_eq!(
        checklist(&mut app, "loaded"),
        [
            "✓ Approval  needs approval",
            "  MCP server slack  missing: token",
            "→ MCP server time  changed",
        ]
    );
    walk(&mut app, TIME_ANSWERS);
    wait_until(&mut app, |shown| shown.contains("Changes to"));
    assert_eq!(
        checklist(&mut app, "loaded"),
        [
            "✓ Approval  needs approval",
            "  MCP server slack  missing: token",
            "  MCP server time  changed",
        ]
    );
    let shown = popup(&mut app);
    assert!(
        shown.contains("Agent loaded")
            && shown.contains("MCP server slack")
            && shown.contains("MCP server time")
            && !shown.contains("REGION")
            && !shown.contains("Target"),
        "{shown}"
    );
    assert_eq!(file(&sandbox), before, "nothing before y");
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| shown.contains("Nothing blocks it now"));
    let written = file(&sandbox);
    assert!(
        written.contains("mcp.slack = ")
            && written.contains("[allowed-servers.\"loaded\".slack]")
            && written.contains("https://time.example/mcp")
            && !written.contains("https://old.example/mcp"),
        "{written}"
    );
    let shown = crate::testing::text(&drawn(&mut app, 160, 60));
    assert!(shown.contains("┏Fix loaded"), "{shown}");
    assert!(
        popup(&mut app).contains("Nothing blocks it now; r runs it."),
        "{shown}"
    );
    idle(&mut app);
    assert_eq!(app.take_handoff(), None);
}

#[test]
fn a_skipped_server_is_left_to_the_blockers() {
    let sandbox = sandbox("notifier", "");
    let mut app = opened(&sandbox);
    fix(&mut app);
    walk(&mut app, &[("Which values does it use?", Do::Pick("Skip"))]);
    wait_for_time(&mut app, "notifier");
    walk(&mut app, TIME_ANSWERS);
    wait_until(&mut app, |shown| shown.contains("Changes to"));
    crate::testing::confirm(&mut app);
    wait_for_blockers(&mut app, "notifier", "token");
    let written = file(&sandbox);
    assert!(
        written.contains("https://time.example/mcp") && !written.contains("slack"),
        "{written}"
    );
    let shown = popup(&mut app);
    assert!(!shown.contains("time"), "{shown}");
}

/// Whether the pop-up of `shown`, a drawn console's text, holds `word`.
fn popup_lists(shown: &str, word: &str) -> bool {
    crate::testing::popup_text(shown).contains(word)
}

#[test]
fn a_fix_ends_with_what_is_left() {
    let sandbox = notifier(&format!(
        "{}\n[env.CHANNEL]\ndescription = \"channel to post to\"\nrequired = true\n",
        super::TOKEN_ONLY
    ));
    let mut app = opened(&sandbox);
    fix(&mut app);
    walk(
        &mut app,
        &[
            ("Which values does it use?", Do::Choose(0)),
            ("┃ ◆ Value  ", Do::Type("T0123")),
            ("● Don't allow", Do::Yes),
        ],
    );
    wait_until(&mut app, |shown| {
        checklist_in(shown, "notifier").contains(&"→ Variable CHANNEL  not set".to_owned())
    });
    walk(&mut app, &[("┃ ◆ Value", Do::Type("alerts"))]);
    wait_until(&mut app, |shown| shown.contains("Changes to"));
    // A blocker the walk does not fix is a row of its message, which sets no column.
    let rows = checklist_rows(&crate::testing::text(&drawn(&mut app, 160, 60)), "notifier");
    assert_eq!(rows.len(), 3, "{rows:#?}");
    // In the order of the blockers, as the summary row names them.
    assert_eq!(rows[0], "  Variable CHANNEL  not set");
    assert_eq!(rows[1], "  MCP server slack  missing: token");
    assert!(
        rows[2].starts_with("  no harness is installed"),
        "{rows:#?}"
    );
    crate::testing::confirm(&mut app);
    wait_for_blockers(&mut app, "notifier", "harness");
    let written = file(&sandbox);
    assert!(
        written.contains("[allowed-servers.\"notifier\".slack]")
            && written.contains("env.CHANNEL = \"alerts\""),
        "{written}"
    );
    let shown = popup(&mut app);
    assert!(
        !shown.contains("token") && !shown.contains("CHANNEL"),
        "{shown}"
    );
}

#[test]
fn a_cancelled_fix_keeps_its_approval() {
    let sandbox = sandbox("loaded", "");
    let before = file(&sandbox);
    let mut app = waiting(&sandbox);
    fix(&mut app);
    wait_until(&mut app, |shown| shown.contains("Approve this agent?"));
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    idle(&mut app);
    assert_eq!(file(&sandbox), before);
    let shown = crate::testing::text(&drawn(&mut app, 160, 60));
    assert!(
        !shown.contains("┏Fix loaded") && shown.contains("┏Agent"),
        "{shown}"
    );
    let listed = block_on(pandra_ops::agent_ls(
        &sandbox.context(),
        pandra_ops::ListScope::Held,
    ))
    .expect("the agents");
    let blockers: Vec<_> = listed.agents[0]
        .blockers
        .iter()
        .map(|issue| issue.code)
        .collect();
    assert!(
        !blockers.contains(&pandra_protocol::IssueCode::PackageNotApproved),
        "{blockers:?}"
    );
}

#[test]
fn a_fix_without_gaps_lists_the_other_blockers() {
    let sandbox = notifier("");
    let before = file(&sandbox);
    let mut app = opened(&sandbox);
    fix(&mut app);
    // The first pop-up is the blockers', which has no checklist: a walk's or a save's pop-up
    // before it draws the checklist's rule.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let shown = crate::testing::text(&drawn(&mut app, 160, 60));
        assert!(!shown.contains('┠'), "{shown}");
        if popup_lists(&shown, "These keep it from running") {
            assert!(shown.contains("┏Fix notifier"), "{shown}");
            assert!(popup_lists(&shown, "harness"), "{shown}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "never shown: {shown}");
        app.receive(std::time::Duration::from_millis(10));
    }
    idle(&mut app);
    assert_eq!(file(&sandbox), before);
}

/// 40 remote servers, `s00` to `s39`, each with a required input `key` without a value.
fn forty_servers() -> String {
    use std::fmt::Write as _;

    let mut servers = String::new();
    for n in 0..40 {
        write!(
            servers,
            "\n[mcp-servers.s{n:02}]\nurl = \"https://s{n:02}.example/mcp\"\nheaders.X-Key = \"{{key}}\"\n\n[mcp-servers.s{n:02}.inputs.key]\nrequired = true\n"
        )
        .expect("a string takes what is written");
    }
    servers
}

#[test]
fn a_long_checklist_leaves_the_question_in_sight() {
    let sandbox = notifier(&forty_servers());
    sandbox.harness();
    let mut app = waiting(&sandbox);
    fix(&mut app);
    wait_until(&mut app, |shown| shown.contains("◆ Approve this agent?"));
    // 24 rows leave the pop-up 16 inside its border: the checklist gives way to the question.
    let rows = crate::testing::popup_lines(&mut app, 160, 24);
    let place = |row: &str| rows.iter().position(|shown| shown == row);
    let (Some(approval), Some(question), Some(answer)) = (
        rows.iter().position(|row| row.starts_with("→ Approval")),
        place("◆ Approve this agent?"),
        place("│ ○ Approve    ● Don't approve"),
    ) else {
        panic!("the approval's rows: {rows:#?}");
    };
    assert!(
        approval + 1 < question && question + 1 == answer,
        "{rows:#?}"
    );
    // The row the summary keeps above the question is its first.
    assert!(rows[question - 1].starts_with("Source "), "{rows:#?}");
    // Scrolled past its end, the summary keeps its last row in sight, and Up moves it at once.
    let above = |app: &mut crate::app::App| {
        let rows = crate::testing::popup_lines(app, 160, 24);
        rows[place_in(&rows, "◆ Approve this agent?") - 1].clone()
    };
    for _ in 0..500 {
        app.key(key(KeyCode::Down));
    }
    let end = above(&mut app);
    app.key(key(KeyCode::Up));
    let before_end = above(&mut app);
    assert!(
        !end.is_empty() && !before_end.is_empty() && end != before_end,
        "{end:?} {before_end:?}"
    );
    crate::testing::confirm(&mut app);
    // The first server's input, then every other server skipped.
    for n in 0..40 {
        let current = format!("→ MCP server s{n:02}  missing: key");
        wait_until(&mut app, |shown| {
            checklist_in(shown, "loaded").contains(&current)
                && shown.contains("┃ ◆ Which values does it use?")
        });
        let answers: &[(&str, Do)] = if n == 0 {
            &[
                ("Which values does it use?", Do::Choose(0)),
                ("┃ ◆ Value  ", Do::Type("k")),
                ("● Don't allow", Do::Yes),
            ]
        } else {
            &[("Which values does it use?", Do::Pick("Skip"))]
        };
        walk(&mut app, answers);
    }
    // The save's question, the only `Allow it?` after the servers skipped.
    wait_until(&mut app, |shown| {
        shown.contains("┃ │ ○ Allow    ● Don't allow") && !shown.contains("◆ Which values")
    });
    let rows = crate::testing::popup_lines(&mut app, 160, 24);
    for row in ["◆ Allow it?", "│ ○ Allow    ● Don't allow"] {
        assert!(rows.iter().any(|shown| shown == row), "{row}: {rows:#?}");
    }
    // The row the save keeps above its question is the first of what it saves.
    assert_eq!(
        rows[place_in(&rows, "◆ Allow it?") - 1],
        "MCP server \"s00\" of loaded would receive:",
        "{rows:#?}"
    );
}

/// The index of `row` among `rows`.
fn place_in(rows: &[String], row: &str) -> usize {
    rows.iter()
        .position(|shown| shown == row)
        .unwrap_or_else(|| panic!("no {row}: {rows:#?}"))
}

#[test]
fn a_value_that_does_not_expand_keeps_its_reason() {
    let sandbox = notifier(ZONE);
    sandbox.config("[mcp.z]\ninputs.region = \"..\"\n\n[agents.\"notifier\"]\nmcp.zone = \"z\"\n");
    let mut app = opened(&sandbox);
    fix(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains("┏Fix notifier") && shown.contains("Which values does it use?")
    });
    let rows = checklist(&mut app, "notifier");
    assert!(
        rows.iter()
            .any(|row| row.starts_with("→ MCP server \"zone\" of notifier: ")),
        "{rows:#?}"
    );
}

/// An npm server, whose runner `npx` the sandbox's `PATH` lacks, that misses its input `token`.
const NO_RUNNER: &str = r#"
[mcp-servers.notes]
package = "npm"
name = "@acme/notes-mcp"
version = "1.0.0"
args = ["--token", "{token}"]

[mcp-servers.notes.inputs.token]
required = true
"#;

#[test]
fn the_walk_marks_the_gap_it_asks() {
    let sandbox = notifier(NO_RUNNER);
    let mut app = opened(&sandbox);
    fix(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains("Which values does it use?")
    });
    let rows = checklist(&mut app, "notifier");
    let current: Vec<&String> = rows.iter().filter(|row| row.starts_with('→')).collect();
    assert_eq!(current, ["→ MCP server notes  missing: token"], "{rows:#?}");
}
