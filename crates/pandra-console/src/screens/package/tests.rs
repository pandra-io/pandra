use std::fs;

use pandra_ops::{InspectForm, InspectRequest, agent_inspect};
use pandra_protocol::{
    ApprovalChange, ApprovalState, ArgumentChange, ChangeKind, HookSummary, InspectDocument,
    InspectedMethod, McpIdentityDocument, McpIdentityKind,
};
use ratatui::buffer::Buffer;
use ratatui::style::Color;

use crate::screens::package::{Loaded, PackageRead, PackageRow, copied, package_rows};
use crate::style::{Coloring, Styles};
use crate::testing::{Sandbox, block_on, lines};
use crate::widgets::rows::RowView;

/// A remote server with two inputs, which a package's tab lists.
const SEARCH: &str = "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\n\n[mcp-servers.search.headers]\nAuthorization = \"Bearer {token}\"\nX-Region = \"{region}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\ndescription = \"Search API token\"\n\n[mcp-servers.search.inputs.region]\ndescription = \"Search region\"\n\n[env.NEEDED]\nrequired = true\ndescription = \"what it needs\"\n\n[prompt]\ntext = \"Review it.\"\n";

/// The document `agent inspect` returns for the stored agent `name`.
fn inspected(sandbox: &Sandbox, name: &str) -> InspectDocument {
    block_on(agent_inspect(
        &sandbox.context(),
        InspectRequest {
            reference: name.to_owned(),
            form: InspectForm::Text,
        },
    ))
    .expect("the document")
}

/// The project `name` with `tables` and a skill `check` that pre-approves `Read`, built into the
/// store.
fn project(sandbox: &Sandbox, name: &str, tables: &str) -> std::path::PathBuf {
    let dir = sandbox.project(name, tables);
    fs::create_dir_all(dir.join("skills/check")).expect("create the skill");
    fs::write(
        dir.join("skills/check/SKILL.md"),
        "---\nname: check\ndescription: Checks.\nallowed-tools: Read\n---\nCheck.\n",
    )
    .expect("write SKILL.md");
    let mut definition = fs::read_to_string(dir.join("pandra.toml")).expect("read pandra.toml");
    definition.push_str("\n[skills.check]\npath = \"skills/check\"\n");
    fs::write(dir.join("pandra.toml"), definition).expect("write pandra.toml");
    // Built again with the skill.
    block_on(pandra_ops::build(
        &sandbox.context_in(&dir),
        pandra_ops::BuildRequest {
            project: None,
            output: pandra_ops::BuildOutput::Store {
                name: Some(pandra_protocol::LocalName::try_new(name).expect("a name")),
            },
            lockfile: pandra_ops::LockfileMode::Update,
        },
    ))
    .expect("build");
    dir
}

/// A plugin's hook of `event` that runs `command`.
fn plugin_hook(event: &str, command: &str) -> HookSummary {
    HookSummary {
        event: event.to_owned(),
        matcher: None,
        runs: command.to_owned(),
        plugin: Some("ponytail".to_owned()),
    }
}

/// The rows of `document` drawn on `width` by `height` as an agent's pane draws them.
fn drawn(document: &InspectDocument, width: u16, height: u16, coloring: Coloring) -> Buffer {
    let rows = package_rows(document);
    let view = RowView::default();
    let styles = Styles::new(coloring);
    crate::testing::render(width, height, |frame| {
        draw_rows(&view, frame, &rows, &styles);
    })
}

/// Draws `rows` in `view` over the whole frame.
fn draw_rows(view: &RowView, frame: &mut ratatui::Frame<'_>, rows: &[PackageRow], styles: &Styles) {
    let area = frame.area();
    let (lines, owners) = crate::screens::package::lines(rows, usize::from(area.width), styles);
    view.draw(frame, area, lines, owners, rows.len(), styles);
}

/// The rows the tab draws, the trailing empty ones left out.
fn rows(buffer: &Buffer) -> Vec<String> {
    let mut rows = lines(buffer);
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

#[test]
fn the_package_tab_shows_each_field_and_section() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", SEARCH);
    let mut document = inspected(&sandbox, "plain");
    // A second identity of the same package, a second method of the server, and a registry
    // entry, which a small project does not give.
    let mut copy = document.agent.identities[0].clone();
    copy.agent = "copy".to_owned();
    copy.path = None;
    document.agent.identities.push(copy);
    document.mcp_servers[0].methods.push(InspectedMethod {
        id: "npm:search-mcp".to_owned(),
        default: false,
        supported: false,
        reasons: vec!["no npm".to_owned()],
    });
    // Hooks, which a project gives only with a hook file.
    document.hooks = vec![
        HookSummary {
            event: "PreToolUse".to_owned(),
            matcher: Some("Bash".to_owned()),
            runs: "hooks/agents/plain/deny.sh".to_owned(),
            plugin: None,
        },
        plugin_hook("SessionStart", "node x.js"),
    ];
    document.mcp_servers[0].identity = McpIdentityDocument {
        kind: McpIdentityKind::Registry,
        name: Some("io.example/search".to_owned()),
        registry: Some("https://registry.example".to_owned()),
        version: Some("1.0.0".to_owned()),
        runtime: None,
        digest: None,
    };
    let digest = document.agent.package_digest.to_string();
    let bytes = document.instructions.as_ref().map_or(0, String::len);
    let shown = rows(&drawn(&document, 160, 60, Coloring::Off));
    let path = sandbox.root.path().join("plain");
    let expected = [
        "Name                plain".to_owned(),
        "Version             0.1.0".to_owned(),
        "Description         Add your description here".to_owned(),
        format!("Digest              {digest}"),
        format!("Identities          plain (built from {})", path.display()),
        "                    copy".to_owned(),
        "Pre-approved tools  check: Read".to_owned(),
        "Hooks               PreToolUse Bash runs hooks/agents/plain/deny.sh".to_owned(),
        "                    SessionStart runs node x.js (plugin ponytail)".to_owned(),
        String::new(),
        format!("Instructions ({bytes} bytes)"),
        "  Describe what the agent does and how.".to_owned(),
        String::new(),
        "Prompt (11 bytes)".to_owned(),
        "  Review it.".to_owned(),
        String::new(),
        "Skills".to_owned(),
        "  check".to_owned(),
        String::new(),
        "MCP servers".to_owned(),
        "  search".to_owned(),
        "    Server:       io.example/search 1.0.0".to_owned(),
        "    Registry:     MCP Registry, registry.example".to_owned(),
        "    URL:          https://search.example.com/mcp".to_owned(),
        "    Methods:      remote:https://search.example.com/mcp (default)  supported".to_owned(),
        "                  npm:search-mcp  not supported: no npm".to_owned(),
        "    Inputs:       region  optional  Search region".to_owned(),
        "                  token  required, secret  Search API token".to_owned(),
        String::new(),
        "Environment variables".to_owned(),
        "  NEEDED  required  what it needs".to_owned(),
    ];
    assert_eq!(shown, expected);
}

#[test]
fn a_long_value_goes_on_under_its_value() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", "");
    let mut document = inspected(&sandbox, "plain");
    let description = "word ".repeat(24);
    document.agent.manifest["description"] = serde_json::Value::String(description);
    let shown = rows(&drawn(&document, 52, 22, Coloring::Off));
    let at = shown
        .iter()
        .position(|row| row.starts_with("Description"))
        .expect("the description");
    // The value column, after the label `Pre-approved tools`.
    assert!(
        shown[at + 1].starts_with(&format!("{}word", " ".repeat(20))),
        "{shown:#?}"
    );
}

#[test]
fn the_package_tab_keeps_agent_inspects_bounds() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", "");
    let mut document = inspected(&sandbox, "plain");
    document.instructions = Some(format!("{}\ntwo\nthree\nfour\nfive\n", "x".repeat(300)));
    let shown = rows(&drawn(&document, 400, 60, Coloring::Off));
    let at = shown
        .iter()
        .position(|row| row.starts_with("Instructions"))
        .expect("the instructions");
    assert_eq!(
        shown[at + 1..at + 4],
        [
            format!("  {}… 100 more characters", "x".repeat(200)),
            "  two".to_owned(),
            "  … 3 more lines".to_owned(),
        ]
    );
}

#[test]
fn changes_are_marked_and_colored() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", "");
    let base = inspected(&sandbox, "plain");
    let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let rows_of_table = [
        ("a changed argument", "a b", "a c"),
        ("a reorder", "a b", "b a"),
        ("a removed duplicate", "a a b", "a b"),
    ];
    for (row, before, after) in rows_of_table {
        let mut document = base.clone();
        document.agent.approval.state = ApprovalState::NeedsApproval;
        document.agent.approval.changes = vec![ApprovalChange {
            kind: ChangeKind::ServerChanged,
            server: Some("bridge".to_owned()),
            skill: None,
            entry: None,
            detail: "arguments changed".to_owned(),
            arguments: Some(ArgumentChange {
                before: words(before),
                after: words(after),
            }),
            hook: None,
            directory: None,
        }];
        let quoted = |text: &str| {
            text.split(' ')
                .map(|word| format!("\"{word}\""))
                .collect::<Vec<_>>()
                .join(" ")
        };
        for (coloring, removed, added) in [
            (Coloring::On, Color::Red, Color::Green),
            (Coloring::Off, Color::Reset, Color::Reset),
        ] {
            let buffer = drawn(&document, 120, 60, coloring);
            let shown = rows(&buffer);
            let minus = format!("    - arguments  {}", quoted(before));
            let plus = format!("    + arguments  {}", quoted(after));
            let at = shown
                .iter()
                .position(|line| *line == minus)
                .unwrap_or_else(|| panic!("{row}: {shown:#?}"));
            assert_eq!(shown[at + 1], plus, "{row}");
            let y = u16::try_from(at).expect("a row");
            assert_eq!(buffer[(4, y)].fg, removed, "{row}: the - row");
            assert_eq!(buffer[(4, y + 1)].fg, added, "{row}: the + row");
            assert!(!shown.join("").contains('\u{1b}'), "{row}");
        }
    }
}

#[test]
fn package_text_is_escaped() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", "");
    let mut document = inspected(&sandbox, "plain");
    document.agent.manifest["description"] =
        serde_json::Value::String("a\u{1b}[2Jb\u{202e}c".to_owned());
    document.hooks = vec![plugin_hook("Stop", "echo \"\u{1b}[31m\"")];
    let shown = rows(&drawn(&document, 160, 40, Coloring::Off)).join("\n");
    assert!(shown.contains(r"a\u{1b}[2Jb\u{202e}c"), "{shown}");
    assert!(
        shown.contains(r#"Stop runs echo "\u{1b}[31m" (plugin ponytail)"#),
        "{shown}"
    );
    assert!(
        !shown.contains('\u{1b}') && !shown.contains('\u{202e}'),
        "{shown}"
    );
}

#[test]
fn the_package_tab_shows_a_stored_agents_provenance_approval_and_base() {
    let sandbox = Sandbox::new();
    project(&sandbox, "plain", "");
    let mut document = inspected(&sandbox, "plain");
    let digest = document.agent.package_digest;
    document.named_reference = Some("ghcr.io/acme/plain:1.0.0".to_owned());
    document.agent.manifest["provenance"] = serde_json::to_value(pandra_package::Provenance {
        source: Some(pandra_package::SourceProvenance {
            uri: "https://github.com/acme/plain".to_owned(),
            revision: "0123456789ab".to_owned(),
            path: Some("agents/plain".to_owned()),
        }),
        base: Some(pandra_package::BaseProvenance {
            uri: "ghcr.io/acme/base:1".to_owned(),
            digest,
            revision: None,
            path: None,
        }),
        dependencies: Vec::new(),
    })
    .expect("a provenance");
    document.agent.approval.state = ApprovalState::Approved;
    document.agent.approval.approved_at =
        Some(serde_json::from_value(serde_json::json!("2026-11-02T10:00:00Z")).expect("a time"));
    document.removed = vec![pandra_protocol::RemovedItem::Hooks {
        skill: "check".to_owned(),
    }];
    document.base = Some(
        serde_json::from_value(serde_json::json!({
            "source": "ghcr.io/acme/base:1",
            "name": "base",
            "digest": digest.to_string(),
            "revision": null,
            "previous_digest": null,
            "parts": [
                {"kind": "instructions", "name": null, "namespace": null, "fate": "inherited", "cause": null, "line": null},
                {"kind": "skill", "name": "lint", "namespace": null, "fate": "left_out", "cause": "not wanted", "line": 7},
            ],
            "own_instructions": 1,
            "servers": [],
            "hooks": [],
            "hook_files_changed": [],
        }))
        .expect("a base report"),
    );
    let shown = rows(&drawn(&document, 160, 60, Coloring::Off));
    let short = format!("sha256:{}", &digest.hex()[..12]);
    for row in [
        "Reference            ghcr.io/acme/plain:1.0.0".to_owned(),
        "Source               https://github.com/acme/plain at 0123456789ab, path agents/plain"
            .to_owned(),
        format!("Base                 ghcr.io/acme/base:1 ({digest})"),
        "Approval             approved 2026-11-02".to_owned(),
        "Removed from skills  check: hooks".to_owned(),
        format!("Base ghcr.io/acme/base:1 ({short})"),
        "  inherited:".to_owned(),
        "    instructions  followed by this project's 1 entry".to_owned(),
        "  left out:".to_owned(),
        "    skill lint  not wanted (pandra.toml:7)".to_owned(),
    ] {
        assert!(shown.contains(&row), "{row}: {shown:#?}");
    }
}

#[test]
fn the_package_is_read_again_for_a_newer_invalidation() {
    let mut tab = PackageRead::new("approved a".to_owned());
    let read = |tab: &PackageRead| tab.wanted().is_some();
    assert!(read(&tab), "at first");
    let answered = |read: u64| Loaded {
        read,
        rows: Ok(Vec::new()),
        environment: Vec::new(),
    };
    tab.loaded(answered(0));
    assert!(!read(&tab), "once read");
    assert!(!tab.refreshed("approved a"), "the row it opened from");
    assert!(!read(&tab), "the same row");
    assert!(tab.refreshed("approved b"), "another digest");
    assert!(read(&tab), "after another digest");
    tab.loaded(answered(1));
    tab.invalidate();
    assert!(read(&tab), "after a change");
    // A read that started before the change arrives after it: the tab is read again.
    tab.loaded(answered(1));
    assert!(read(&tab), "a read older than the change");
    tab.loaded(answered(2));
    assert!(!read(&tab), "the read the change asked for");
}

/// Three fields, the second a value of 60 words with `MIDDLE` halfway, as a read gives them.
fn tall_rows() -> Vec<PackageRow> {
    let words: Vec<String> = (0..60)
        .map(|n| {
            if n == 30 {
                "MIDDLE".to_owned()
            } else {
                format!("w{n:02}")
            }
        })
        .collect();
    let field = |label, value: String| PackageRow::Field {
        label,
        value: vec![(value, crate::style::Tone::Plain)],
    };
    vec![
        field("Name", "plain".to_owned()),
        field("Description", words.join(" ")),
        field("Version", "0.1.0".to_owned()),
    ]
}

/// The lines `rows` take in `view` on 30 by 4.
fn drawn_view(view: &RowView, rows: &[PackageRow]) -> Vec<String> {
    let styles = Styles::new(Coloring::Off);
    lines(&crate::testing::render(30, 4, |frame| {
        draw_rows(view, frame, rows, &styles);
    }))
}

#[test]
fn each_line_of_a_row_taller_than_the_pane_comes_in_sight() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (view, rows) = (RowView::default(), tall_rows());
    let mut seen = drawn_view(&view, &rows).join("\n");
    // Down to the last row, a frame after each key, as the console draws them.
    for _ in 0..40 {
        view.handle(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            rows.len(),
            |_| false,
        );
        seen.push_str(&drawn_view(&view, &rows).join("\n"));
    }
    assert!(seen.contains("MIDDLE"), "{seen}");
    assert_eq!(
        rows.get(view.selected()).and_then(copied).as_deref(),
        Some("0.1.0")
    );
}

#[test]
fn a_click_selects_the_row_under_it() {
    let (view, rows) = (RowView::default(), tall_rows());
    let shown = drawn_view(&view, &rows);
    let area = ratatui::layout::Rect::new(0, 0, 30, 4);
    // The description's second line, not its first.
    let y = u16::try_from(
        1 + shown
            .iter()
            .position(|line| line.starts_with("Description"))
            .expect("the row"),
    )
    .expect("a row");
    assert_eq!(
        rows.get(view.selected()).and_then(copied).as_deref(),
        Some("plain")
    );
    assert!(matches!(
        view.click(area, 20, y),
        crate::mouse::Click::Selected
    ));
    assert!(
        rows.get(view.selected())
            .and_then(copied)
            .is_some_and(|value| value.starts_with("w00 w01"))
    );
}
