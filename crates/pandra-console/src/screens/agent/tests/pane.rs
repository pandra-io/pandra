//! The agent pane as one list: its parts, then under a rule its package, a long value wrapped
//! whole, and the `Backend` row of a VM run.

use ratatui::crossterm::event::KeyCode;

use super::{SLACK, opened, to_row, tree};
use crate::app::App;
use crate::style::Coloring;
use crate::testing::{key, notifier, wait_until};

#[test]
fn the_pane_is_one_list() {
    let sandbox = notifier(SLACK);
    sandbox.harness();
    let mut app = opened(&sandbox);
    let selected = |app: &App| app.panes.main().and_then(|pane| pane.screen.copied());
    // The last part, then the package's first row, its rule passed over.
    to_row(&mut app, "SLACK_CHANNEL");
    wait_until(&mut app, |shown| shown.contains("┏Agent━"));
    assert_eq!(selected(&app).as_deref(), Some("SLACK_CHANNEL"));
    app.key(key(KeyCode::Down));
    assert_eq!(selected(&app).as_deref(), Some("notifier"), "the Name row");
    // No other tab to change to.
    app.key(key(KeyCode::Char(']')));
    wait_until(&mut app, |shown| shown.contains("┏Agent━"));
    assert_eq!(selected(&app).as_deref(), Some("notifier"), "after ]");
}

#[test]
fn a_long_status_wraps_whole() {
    use crate::screens::agent::lines::parts_lines;
    use crate::screens::agent::summary;
    use crate::style::{Styles, Tone};
    let issue = pandra_protocol::Issue {
        code: pandra_protocol::IssueCode::VmAssetMissing,
        message: "the VM guest's build is missing beside /Users/me/bin/pandra; build it with cargo xtask build-vm".to_owned(),
        details: None,
    };
    let rows = [summary(&[issue])];
    let (lines, owners) = parts_lines(&rows, &[Tone::Waiting], 60, &Styles::new(Coloring::Off));
    let shown: Vec<String> = lines.iter().map(ToString::to_string).collect();
    // Its start on the first line, and every word of it on the lines under it.
    assert!(shown[0].contains("not ready: the VM guest's"), "{shown:#?}");
    assert!(
        shown[1..].iter().any(|line| line.contains("build-vm")),
        "{shown:#?}"
    );
    let words: Vec<&str> = shown
        .iter()
        .flat_map(|line| line.split_whitespace())
        .collect();
    assert_eq!(
        words.join(" "),
        "Status not ready: the VM guest's build is missing beside /Users/me/bin/pandra; build it with cargo xtask build-vm"
    );
    assert_eq!(owners, vec![0; shown.len()]);
}

#[test]
fn the_backend_row_shows_the_key_that_selects_it() {
    // Each row: the configuration, and the `Backend` row's value, or none.
    let rows = [
        (
            "defaults",
            "[defaults]\nbackend = \"vm\"\n",
            Some("vm (defaults.backend)"),
        ),
        (
            "agent",
            "[agents.notifier]\nbackend = \"vm\"\n",
            Some("vm (agents.notifier.backend)"),
        ),
        (
            "agent_host",
            "[agents.notifier]\nbackend = \"host\"\n",
            Some("host (agents.notifier.backend)"),
        ),
        (
            "defaults_host",
            "[defaults]\nbackend = \"host\"\n",
            Some("host (defaults.backend)"),
        ),
        ("host", "", None),
    ];
    for (name, config, expected) in rows {
        let sandbox = notifier("");
        sandbox.config(config);
        let mut app = opened(&sandbox);
        let backend = tree(&mut app)
            .into_iter()
            .find(|cells| cells[0] == "Backend")
            .map(|cells| cells[1..].join("  "));
        assert_eq!(backend.as_deref(), expected, "{name}");
    }
    // A project's identity is its directory, a key's quoted segment, shown with its quotes.
    let sandbox = notifier("");
    let dir = std::fs::canonicalize(sandbox.root.path().join("notifier")).expect("the project");
    let dir = dir.to_str().expect("UTF-8");
    sandbox.config(&format!("[agents.\"{dir}\"]\nbackend = \"host\"\n"));
    let mut app =
        crate::testing::app_in(sandbox.context_in(std::path::Path::new(dir)), Coloring::On);
    crate::testing::idle(&mut app);
    let backend = tree(&mut app)
        .into_iter()
        .find(|cells| cells[0] == "Backend")
        .map(|cells| cells[1..].concat().replace(' ', ""));
    // A long directory wraps, so the value is compared without the spaces a wrap leaves.
    assert_eq!(
        backend,
        Some(format!("host(agents.\"{dir}\".backend)").replace(' ', "")),
        "project"
    );
}

#[test]
fn the_package_is_read_again_only_when_its_agent_changes() {
    use crate::screen::Screen;
    use crate::screens::agent::AgentScreen;
    use crate::screens::package::Loaded;

    let mut screen = AgentScreen::new(
        "plain".to_owned(),
        "plain".to_owned(),
        "approved a".to_owned(),
    );
    let wanted = |screen: &AgentScreen| screen.package.wanted();
    let arrived = |screen: &mut AgentScreen, read| {
        screen.package.loaded(Loaded {
            read,
            rows: Ok(Vec::new()),
            environment: Vec::new(),
        });
    };
    let row = |mark: &str| crate::item::Item::Agent {
        reference: "plain".to_owned(),
        title: "plain".to_owned(),
        mark: mark.to_owned(),
    };
    assert_eq!(wanted(&screen), Some(0), "at first");
    arrived(&mut screen, 0);
    assert!(
        !screen.refreshed(&row("approved a")),
        "the row it opened from"
    );
    assert_eq!(wanted(&screen), None, "the 2-second reload");
    assert!(screen.refreshed(&row("approved b")), "another digest");
    assert_eq!(wanted(&screen), Some(1), "after another digest");
    arrived(&mut screen, 1);
    screen.handed_back();
    assert_eq!(wanted(&screen), Some(2), "after a handoff");
    arrived(&mut screen, 2);
    screen.changed();
    assert_eq!(wanted(&screen), Some(3), "after a change");
}

#[test]
fn a_cut_text_opens_whole() {
    let sandbox = crate::testing::Sandbox::new();
    let prompt = format!("{} TAIL", "word ".repeat(59).trim_end());
    let dir = sandbox.project("plain", &format!("\n[prompt]\ntext = \"{prompt}\"\n"));
    std::fs::write(
        dir.join("instructions.md"),
        "First.\nSecond.\nThird.\nFourth.\nEND-OF-TEXT\n",
    )
    .expect("write the instructions");
    let mut app = crate::testing::app_in(sandbox.context_in(&dir), Coloring::Off);
    crate::testing::idle(&mut app);
    crate::testing::select_row(&mut app, ".");
    crate::testing::open_main(&mut app);
    let selected = |app: &App| app.panes.main().and_then(|main| main.screen.copied());
    // Each row: the cut row Enter is typed on, and the title and the text its pop-up shows.
    let rows = [
        ("… 3 more lines", "Instructions of", "END-OF-TEXT"),
        ("more characters", "Prompt of", "TAIL"),
    ];
    for (row, title, text) in rows {
        for _ in 0..60 {
            if selected(&app).is_some_and(|value| value.ends_with(row)) {
                break;
            }
            app.key(key(KeyCode::Down));
        }
        let at = selected(&app);
        assert!(
            at.as_deref().is_some_and(|value| value.ends_with(row)),
            "{row}: {at:?}"
        );
        assert!(
            !crate::testing::text(&crate::testing::drawn(&mut app, 160, 60)).contains(text),
            "{row}: shown before the pop-up"
        );
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| {
            shown.contains(title) && shown.contains(text)
        });
        app.key(key(KeyCode::Esc));
        wait_until(&mut app, |shown| !shown.contains(title));
        assert_eq!(selected(&app), at, "{row}: the pane keeps its place");
    }
}
