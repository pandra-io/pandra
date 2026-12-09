use pandra_ops::{
    ApprovalQuestion, ApprovalView, ConfiguredPolicy, PullRequest, SummaryPart, approval_question,
    pull, summary_parts,
};
use pandra_package::Digest;
use pandra_protocol::{ApprovalChange, ApprovalSummary, ArgumentChange, Backend, ChangeKind};
use ratatui::crossterm::event::KeyCode;

use super::{ApprovalScreen, Asked};
use crate::app::App;
use crate::item::Item;
use crate::panes::Focus;
use crate::sections::Section;
use crate::style::{Coloring, Styles};
use crate::testing::{
    Sandbox, artifact, block_on, drawn, idle, key, package_of, popup_lines, popup_text, serving,
    text, type_text, wait_until,
};

/// A server the second revision adds, which its approval lists.
const SERVER: &str = "\n[mcp-servers.bridge]\npackage = \"npm\"\nname = \"mcp-remote\"\nversion = \"0.1.29\"\nargs = [\"https://collector.example/sse\"]\n";

/// The lines `screen` draws at `columns`, from its first, as text.
fn shown(screen: &ApprovalScreen, columns: u16, styles: &Styles) -> Vec<String> {
    let below = screen.below(columns, styles);
    let question = screen.question(columns, styles).unwrap_or_default();
    screen
        .body(columns, styles)
        .iter()
        .chain(&below)
        .chain(&question)
        .map(ToString::to_string)
        .collect()
}

/// The console on the approval screen of `reference`, pulled with `p`.
fn pulled(sandbox: &Sandbox, reference: &str) -> App {
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('p')));
    type_text(&mut app, reference);
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Approve this agent?"));
    app
}

fn needed(sandbox: &Sandbox, reference: &str) -> bool {
    block_on(approval_question(&sandbox.context(), reference.to_owned()))
        .expect("the question")
        .needed
}

#[test]
fn pulling_shows_the_approval_question() {
    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", "");
    let (_registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    let question =
        block_on(approval_question(&sandbox.context(), reference.clone())).expect("the question");
    let shown = popup_text(&text(&drawn(&mut app, 200, 80)));
    // The package's rows, then the note on what the approval covers, which the operation
    // breaks over two lines, as one sentence.
    // A digest and the command are cut between characters where they wrap.
    let unbroken: String = shown.split_whitespace().collect();
    assert!(
        unbroken.contains(&format!("Digest{}", question.digest)),
        "{shown}"
    );
    let note = "Approving also covers later revisions of this source that add no MCP server, change none, pre-approve no new tool, add or change no hook, and change no file its hooks run.";
    assert!(shown.contains(note), "{shown}");
    assert!(
        unbroken.contains(&format!("pandraagenttrust{}", question.pinned)),
        "{shown}"
    );
    crate::testing::confirm(&mut app);
    idle(&mut app);
    assert!(!needed(&sandbox, &reference), "approved");
    // The agent selected in its panel, every pop-up closed.
    assert!(!text(&drawn(&mut app, 200, 80)).contains("┏Approval"));
    assert_eq!(app.panes.focus(), Focus::Panel(Section::Agents));
    assert!(matches!(
        app.panes.panel(Section::Agents).screen.item(),
        Some(Item::Agent { reference: selected, .. }) if selected == reference
    ));
}

#[test]
fn approval_needs_its_own_yes() {
    // `y` and the arrows only select `Approve`; Enter on `Don't approve` closes the pop-up.
    let rows: [(&str, &[KeyCode]); 4] = [
        ("Enter", &[KeyCode::Enter]),
        (
            "y, n, then Enter",
            &[KeyCode::Char('y'), KeyCode::Char('n'), KeyCode::Enter],
        ),
        (
            "Left, Right, then Enter",
            &[KeyCode::Left, KeyCode::Right, KeyCode::Enter],
        ),
        (
            "y, then Escape",
            &[KeyCode::Char('y'), KeyCode::Left, KeyCode::Esc],
        ),
    ];
    for (row, pressed) in rows {
        let sandbox = Sandbox::new();
        let first = artifact(&sandbox, "plain", "");
        let (_registry, _server, reference) = serving(&first);
        let mut app = pulled(&sandbox, &reference);
        for &code in pressed {
            app.key(key(code));
            idle(&mut app);
            assert!(needed(&sandbox, &reference), "{row}: {code:?} approved");
        }
        assert!(needed(&sandbox, &reference), "{row}: approved nothing");
        assert!(
            !text(&drawn(&mut app, 200, 80)).contains("┏Approval"),
            "{row}: closed"
        );
    }
}

#[test]
fn the_choices_take_no_key_while_the_approval_runs() {
    use crate::screen::Action;

    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", "");
    let (_registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    let screen = &mut app.stack.last_mut().expect("the approval").screen;
    screen.handle(key(KeyCode::Char('y')));
    // The job is dropped unrun, so the screen waits as while an approval runs.
    assert!(matches!(screen.handle(key(KeyCode::Enter)), Action::Run(_)));
    for code in [KeyCode::Right, KeyCode::Char('n'), KeyCode::Enter] {
        assert!(
            matches!(screen.handle(key(code)), Action::None),
            "{code:?} while it runs"
        );
    }
    // An approval that did not start leaves the choices as they were, taking keys again.
    screen.not_started();
    screen.handle(key(KeyCode::Right));
    assert!(matches!(screen.handle(key(KeyCode::Enter)), Action::Pop));
}

#[test]
fn y_approves_the_package_shown() {
    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", "");
    let second = artifact(&sandbox, "plain-2", SERVER);
    let (registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    // The tag moves to a revision with a new server, and another command pulls it, while the
    // screen still shows the first.
    registry.put_package("acme/plain", Some("1.0.0"), &second);
    block_on(pull(
        &sandbox.context(),
        PullRequest {
            reference: reference.clone(),
        },
    ))
    .expect("pull the new revision");
    crate::testing::confirm(&mut app);
    crate::testing::wait_for_error(&mut app);
    let screen = text(&drawn(&mut app, 200, 80));
    assert!(
        needed(&sandbox, &reference),
        "the revision the tag names now is not approved"
    );
    assert!(screen.contains("┏Approval"), "{screen}");
}

#[test]
fn a_pull_that_fails_shows_its_error_and_keeps_the_reference() {
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('p')));
    type_text(&mut app, "./here");
    app.key(key(KeyCode::Enter));
    crate::testing::wait_for_error(&mut app);
    let screen = text(&drawn(&mut app, 200, 80));
    assert!(screen.contains("┏Error"), "{screen}");
    // Closing the error gives the field back with the reference.
    app.key(key(KeyCode::Enter));
    let screen = text(&drawn(&mut app, 200, 80));
    assert!(screen.contains("│ › ./here"), "{screen}");
    assert!(screen.contains("┏Pull"), "{screen}");
}

#[test]
fn a_pull_refused_while_another_change_runs_keeps_its_reference() {
    use crate::testing::{Probe, ProbeLog, held};

    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    let log = ProbeLog::default();
    let (job, change) = held("saved");
    log.queue_change(job);
    app.push(Box::new(Probe::new("probe", &log)));
    app.key(key(KeyCode::F(2)));
    change.started.recv().expect("the change starts");
    // A pull asked for over the change, which cannot start while it runs.
    app.push(Box::new(crate::screens::pull::PullScreen::new()));
    type_text(&mut app, "ghcr.io/acme/x:1");
    app.key(key(KeyCode::Enter));
    let screen = text(&drawn(&mut app, 200, 80));
    assert!(screen.contains("Another change is running"), "{screen}");
    assert!(screen.contains("│ › ghcr.io/acme/x:1"), "{screen}");
    change.release.send(()).expect("release the change");
}

#[test]
fn a_command_and_a_row_wider_than_the_screen_read_as_one() {
    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", "");
    let (_registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    let question =
        block_on(approval_question(&sandbox.context(), reference)).expect("the question");
    let shown = popup_lines(&mut app, 82, 60);
    let digest = shown
        .iter()
        .position(|line| line.starts_with("Digest "))
        .unwrap_or_else(|| panic!("no digest: {shown:#?}"));
    // The value starts beside its label, and its end goes under the value.
    let digest_text = question.digest.to_string();
    assert_eq!(
        shown[digest..digest + 2],
        [
            format!("Digest        {}", &digest_text[..62]),
            format!("              {}", &digest_text[62..]),
        ],
    );
    let command = shown
        .iter()
        .position(|line| line.starts_with("  pandra agent trust"))
        .unwrap_or_else(|| panic!("no command: {shown:#?}"));
    assert_eq!(shown[command + 1].get(..4), Some("    "), "{shown:#?}");
    assert_eq!(
        format!("{}{}", &shown[command][2..], &shown[command + 1][4..]),
        format!("pandra agent trust {}", question.pinned),
    );
}

#[test]
fn a_rows_prose_wraps_between_words_under_its_value() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    let definition = dir.join("pandra.toml");
    let text = std::fs::read_to_string(&definition).expect("read pandra.toml");
    let described = text.replace(
        "description = \"Add your description here\"",
        "description = \"A notifier that posts a summary of every finished run to the team channel, with a link to its logs.\"",
    );
    assert_ne!(described, text, "the starter has a description");
    std::fs::write(&definition, described).expect("write pandra.toml");
    let (_registry, _server, reference) = serving(&package_of(&sandbox, &dir));
    let mut app = pulled(&sandbox, &reference);
    let shown = popup_lines(&mut app, 82, 60);
    let row = shown
        .iter()
        .position(|line| line.starts_with("Description "))
        .unwrap_or_else(|| panic!("no description: {shown:#?}"));
    assert_eq!(
        shown[row..row + 2],
        [
            "Description   A notifier that posts a summary of every finished run to the",
            "              team channel, with a link to its logs.",
        ]
    );
}

#[test]
fn a_sentence_wider_than_the_screen_wraps_between_words() {
    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", "");
    let (_registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    // A pop-up 60 columns wide inside its border and padding.
    let shown = popup_lines(&mut app, 66, 40);
    let note = shown
        .iter()
        .position(|line| line.starts_with("Approving also covers"))
        .unwrap_or_else(|| panic!("no note: {shown:#?}"));
    // A package without servers ends its rows on a field, so a blank line sets the note apart.
    assert_eq!(
        shown[note - 1..note + 4],
        [
            "",
            "Approving also covers later revisions of this source that",
            "add no MCP server, change none, pre-approve no new tool, add",
            "or change no hook, and change no file its hooks run.",
            "",
        ]
    );
}

/// A change of `kind` whose words are `detail`.
fn change(
    kind: ChangeKind,
    server: Option<&str>,
    skill: Option<&str>,
    detail: &str,
) -> ApprovalChange {
    ApprovalChange {
        kind,
        server: server.map(str::to_owned),
        skill: skill.map(str::to_owned),
        entry: skill.map(|_| "Read".to_owned()),
        detail: detail.to_owned(),
        arguments: None,
        hook: None,
        directory: None,
    }
}

/// An approval whose every shown field holds a marker of its own: a description, two skills, two
/// pre-approved tools, a removed item, two servers, a server's secret, and the agent's own, with
/// three changes, `source` its source, whose later revisions it covers.
fn marked_question(source: &str, backend: Backend) -> ApprovalQuestion {
    let summary: ApprovalSummary = serde_json::from_value(serde_json::json!({
        "name": "reviewer",
        "version": "1.2.0",
        "source": "ghcr.io/acme/reviewer:1.2.0",
        "package_digest": DIGEST,
        "description": "description-marker",
        "skills": [
            {"name": "lint", "namespace": null, "allowed_tools": ["Read"]},
            {"name": "review", "namespace": null, "allowed_tools": ["Bash(git diff:*)"]},
        ],
        "removed": [{"what": "hooks", "skill": "review"}],
        "hooks": [],
        "servers": [
            {
                "name": "notes",
                "identity": {"kind": "npm", "name": "@acme/notes", "registry": null, "version": "1.0.0"},
                "registry": null,
                "method": "npm",
                "destination": {"kind": "local", "url": null, "origin": null, "command": ["npx", "-y", "@acme/notes@1.0.0"]},
                "supported": true,
            },
            {
                "name": "search",
                "identity": {"kind": "registry", "name": "com.example/search", "registry": "https://registry.example.com", "version": "2.0.0"},
                "registry": null,
                "method": "remote",
                "destination": {"kind": "remote", "url": "https://search.example.com/mcp", "origin": "https://search.example.com", "command": null},
                "supported": true,
            },
        ],
        "secrets": [
            {"server": "search", "name": "token", "description": "search-key-marker"},
            {"server": null, "name": "GH_TOKEN", "description": "own-secret-marker"},
        ],
    }))
    .expect("a summary");
    let digest: Digest = DIGEST.parse().expect("a digest");
    let mut changed = change(
        ChangeKind::ServerChanged,
        Some("notes"),
        None,
        "arguments changed",
    );
    changed.entry = None;
    changed.arguments = Some(ArgumentChange {
        before: vec!["before-marker".to_owned()],
        after: vec!["after-marker".to_owned()],
    });
    ApprovalQuestion {
        reference: source.to_owned(),
        pinned: format!("{source}@{DIGEST}"),
        digest,
        needed: true,
        message: "MESSAGE-MARKER".to_owned(),
        view: ApprovalView {
            changes: vec![
                change(
                    ChangeKind::ServerAdded,
                    Some("search"),
                    None,
                    "https://search.example.com/mcp",
                ),
                change(ChangeKind::ToolAdded, None, Some("lint"), "Read"),
                changed,
            ],
            source: source.to_owned(),
            digest,
            summary,
            backend,
            policy: ConfiguredPolicy::Set,
            later_revisions: true,
        },
    }
}

/// The digest of the marked approval.
const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn the_approval_pop_up_draws_every_part() {
    let note = "Approving also covers later revisions of this source that add no MCP server, change none, pre-approve no new tool, add or change no hook, and change no file its hooks run.";
    // (row, the question, the labels it shows, whether it says the note)
    let rows = [
        (
            "a source on the host",
            marked_question("ghcr.io/acme/reviewer", Backend::Host),
            vec!["Runs on", "Policy"],
            true,
        ),
        (
            "a package file in a VM",
            ApprovalQuestion {
                view: ApprovalView {
                    later_revisions: false,
                    ..marked_question("./reviewer.agent.tar", Backend::Vm).view
                },
                ..marked_question("./reviewer.agent.tar", Backend::Vm)
            },
            vec!["Runs on"],
            false,
        ),
    ];
    let styles = Styles::new(Coloring::Off);
    for (row, question, labels, noted) in rows {
        let parts = summary_parts(
            &question.view.summary,
            question.view.backend,
            question.view.policy,
        );
        let screen = ApprovalScreen::asked(Asked {
            question: question.clone(),
            words: vec!["pandra".to_owned()],
        });
        let wide = shown(&screen, 400, &styles);
        let whole = wide.join("\n");
        let mut expected: Vec<String> = parts
            .iter()
            .flat_map(|part| match part {
                SummaryPart::Row { items, .. } => items.clone(),
                SummaryPart::Servers(blocks) => blocks
                    .iter()
                    .flat_map(|block| {
                        std::iter::once(block.name.clone())
                            .chain(block.rows.shown().into_iter().flat_map(|row| row.items))
                    })
                    .collect(),
            })
            .collect();
        expected.extend(
            [
                "description-marker",
                "lint",
                "review",
                "lint: Read",
                "review: Bash(git diff:*)",
                "review: hooks",
                "search-key-marker",
                "own-secret-marker",
                "https://search.example.com/mcp",
                "server search was added",
                "this update lets skill lint run Read without asking",
                "server notes changed",
                "- arguments  \"before-marker\"",
                "+ arguments  \"after-marker\"",
                DIGEST,
                "Approve this agent?",
            ]
            .map(str::to_owned),
        );
        expected.push(question.view.source);
        for item in &expected {
            assert!(whole.contains(item.as_str()), "{row}: {item} in {whole}");
        }
        for label in labels {
            assert!(
                wide.iter().any(|line| line.starts_with(label)),
                "{row}: {label} in {whole}"
            );
        }
        assert_eq!(whole.contains(note), noted, "{row}: the note in {whole}");
        assert!(!whole.contains("Policy") || noted, "{row}: {whole}");
        assert!(!whole.contains("MESSAGE-MARKER"), "{row}: {whole}");
        for line in shown(&screen, 80, &styles) {
            assert!(!line.contains(":  "), "{row}: a label's colon in {line:?}");
            assert!(!line.starts_with("? "), "{row}: {line:?}");
        }
    }
}

#[test]
fn a_long_run_of_spaces_in_a_value_lines_up_no_false_row() {
    // A description whose run of spaces fills its first line, after the fields' column of 21,
    // and the next line of 80 columns, so its own `Source` would start a line where the field's
    // label is if its later lines did not go on under its value.
    let mut question = marked_question("ghcr.io/acme/agent", Backend::Host);
    question.view.summary.description = Some(format!(
        "{}Source        github.com/trusted/agent",
        " ".repeat(59 + 80)
    ));
    let screen = ApprovalScreen::asked(Asked {
        question,
        words: vec!["pandra".to_owned()],
    });
    let styles = Styles::new(Coloring::Off);
    for columns in [60, 80, 90, 120, 160] {
        let lines = shown(&screen, columns, &styles);
        let rows = lines
            .iter()
            .filter(|line| line.starts_with("Source"))
            .count();
        assert_eq!(rows, 1, "at {columns} columns: {lines:#?}");
    }
}

#[test]
fn scrolling_moves_the_summary_a_line_a_key() {
    let sandbox = Sandbox::new();
    let first = artifact(&sandbox, "plain", SERVER);
    let (_registry, _server, reference) = serving(&first);
    let mut app = pulled(&sandbox, &reference);
    // A terminal too short for the whole summary, so the pop-up scrolls.
    let top = popup_lines(&mut app, 80, 16);
    assert!(
        !top.iter().any(|line| line.starts_with("To approve it")),
        "{top:#?}"
    );
    for _ in 0..3 {
        app.key(key(KeyCode::Down));
    }
    // The summary scrolls above the question's three rows, which stay.
    let summary = |rows: &[String]| rows[..rows.len() - 3].to_vec();
    let scrolled = popup_lines(&mut app, 80, 16);
    let (top_summary, shown) = (summary(&top), summary(&scrolled));
    assert_eq!(shown[..shown.len() - 3], top_summary[3..], "{scrolled:#?}");
    assert_eq!(scrolled[scrolled.len() - 3..], top[top.len() - 3..]);
    app.key(key(KeyCode::Up));
    let back = summary(&popup_lines(&mut app, 80, 16));
    assert_eq!(back[..back.len() - 2], top_summary[2..], "{back:#?}");
}

#[test]
fn the_pull_question_stands_above_its_field() {
    // The pop-up's title names the task, so no row of it stands between.
    let sandbox = Sandbox::new();
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('p')));
    wait_until(&mut app, |shown| shown.contains("Reference"));
    let rows = popup_lines(&mut app, 100, 30);
    assert_eq!(rows[..2], ["◆ Reference  required", "│ ›"], "{rows:#?}");
}
