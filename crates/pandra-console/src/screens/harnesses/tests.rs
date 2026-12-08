use std::fs;

use pandra_test_support::{FakeRelease, FakeReleaseServer};
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, drawn, focus_panel, idle, key, lines, main_lines, panel_lines, popup_text, text,
    type_text, wait_until,
};

/// The newest stable release the fake bucket serves.
const STABLE: &str = "2.1.320";

/// The console on the Harnesses tab of `sandbox`, once its rows are read.
fn harnesses(sandbox: &Sandbox) -> App {
    sandbox.app_on(Section::Harnesses)
}

/// The panel's rows whose first cell starts with `harness`.
fn rows_of(app: &mut App, harness: &str) -> Vec<String> {
    panel_lines(app, Section::Harnesses)
        .into_iter()
        .filter(|line| line.starts_with(harness))
        .collect()
}

/// The panel's row whose first cell starts with `harness`.
fn row(app: &mut App, harness: &str) -> String {
    rows_of(app, harness)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no row of {harness}"))
}

/// Narrows the list to the row of `harness`, which is then selected.
fn select(app: &mut App, harness: &str) {
    app.key(key(KeyCode::Char('/')));
    type_text(app, harness);
    app.key(key(KeyCode::Enter));
    idle(app);
}

#[test]
fn a_harness_with_no_installation_can_be_installed() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        STABLE,
        vec![FakeRelease::everywhere(
            STABLE,
            FakeReleaseServer::script_binary(STABLE),
        )],
    );
    sandbox.releases(&releases);
    let mut app = harnesses(&sandbox);
    assert_eq!(
        row(&mut app, "claude-code")
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["claude-code", "not", "installed"]
    );

    app.key(key(KeyCode::Char('i')));
    wait_until(&mut app, |shown| shown.contains("managed"));

    assert_eq!(
        row(&mut app, "claude-code")
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["claude-code", "in", "use"]
    );
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.trim_end() == "Source   managed")
    );
}

#[test]
fn a_harness_used_by_lists_targets_and_their_agents() {
    let sandbox = Sandbox::new();
    sandbox.project("own", "");
    sandbox.project("p", "");
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[targets.cx]\nharness = \"codex\"\n\n[agents.own]\ntarget = \"home\"\n",
    );
    let mut app = harnesses(&sandbox);
    // The rows from the one before `Used by` on, without their trailing spaces.
    let mut used_by = |harness| {
        app.key(key(KeyCode::Esc));
        select(&mut app, harness);
        let shown: Vec<String> = main_lines(&mut app)
            .into_iter()
            .map(|line| line.trim_end().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        let at = shown
            .iter()
            .position(|line| line.starts_with("Used by"))
            .expect("a Used by row");
        shown[at - 1..].to_vec()
    };

    // Each target, a link, with the agents that use it under it, as a part's `Used by` lists
    // them, after whether it is the harness of `defaults.target`.
    assert_eq!(
        used_by("claude-code"),
        [
            "Default  the harness of defaults.target",
            "Used by",
            "  Target   home",
            "    Agent  own",
            "  Target   work",
            "    Agent  p (default target)"
        ]
    );
    assert_eq!(
        used_by("codex"),
        ["Version  not installed", "Used by", "  Target  cx"]
    );
    assert_eq!(used_by("pi"), ["Version  not installed", "Used by  -"]);
}

#[test]
fn making_a_harness_the_default_creates_its_target() {
    let sandbox = Sandbox::new();
    let file = sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = harnesses(&sandbox);
    select(&mut app, "codex");

    app.key(key(KeyCode::Char('D')));
    wait_until(&mut app, |shown| shown.contains("config target use codex"));
    let shown = text(&drawn(&mut app, 160, 40));
    assert!(
        shown.contains("config target set codex --harness codex"),
        "{shown}"
    );
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("┃codex *"));

    let written = fs::read_to_string(file).expect("read the file");
    assert!(
        written.contains("[targets.codex]\nharness = \"codex\""),
        "{written}"
    );
    assert!(written.contains("target = \"codex\""), "{written}");
}

#[test]
fn making_a_harness_the_default_with_several_targets_asks_which() {
    let sandbox = Sandbox::new();
    let file = sandbox.config(
        "[defaults]\ntarget = \"cx\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[targets.home]\nharness = \"claude-code\"\n\n[targets.cx]\nharness = \"codex\"\n",
    );
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");

    app.key(key(KeyCode::Char('D')));
    // The question, not the `Default target` row of the harness's details.
    wait_until(&mut app, |shown| shown.contains("┃ ◆ Default target"));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("config target use work"));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("┃claude-code *"));

    let written = fs::read_to_string(file).expect("read the file");
    assert!(written.contains("target = \"work\""), "{written}");
}

#[test]
fn pinning_and_unpinning_go_through_the_save_screen() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    let file = sandbox.config("");
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");

    app.key(key(KeyCode::Char('u')));
    wait_until(&mut app, |shown| {
        shown.contains("harness use claude-code --path")
    });
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(fs::read_to_string(&file).expect("read the file"), "");

    app.key(key(KeyCode::Char('u')));
    wait_until(&mut app, |shown| {
        shown.contains("harness use claude-code --path")
    });
    app.key(key(KeyCode::Enter));
    // The pinned program is a row of its own.
    wait_until(&mut app, |shown| {
        shown
            .lines()
            .filter(|line| line.starts_with("┃claude-code"))
            .count()
            == 2
    });
    let pinned = fs::read_to_string(&file).expect("read the file");
    assert!(
        pinned.contains("[harnesses.claude-code]\npath = "),
        "{pinned}"
    );

    app.key(key(KeyCode::Char('U')));
    wait_until(&mut app, |shown| {
        shown.contains("harness unuse claude-code")
    });
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| {
        shown
            .lines()
            .filter(|line| line.starts_with("┃claude-code"))
            .count()
            == 1
    });
    let unpinned = fs::read_to_string(&file).expect("read the file");
    assert!(!unpinned.contains("path = "), "{unpinned}");
}

#[test]
fn a_removal_and_the_list_show_their_warnings() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        STABLE,
        vec![FakeRelease::everywhere(
            STABLE,
            FakeReleaseServer::script_binary(STABLE),
        )],
    );
    sandbox.releases(&releases);
    sandbox.config(&format!(
        "[harnesses.claude-code]\nversion = \"{STABLE}\"\n"
    ));
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");
    app.key(key(KeyCode::Char('i')));
    wait_until(&mut app, |shown| shown.contains("managed"));

    app.key(key(KeyCode::Char('x')));
    wait_until(&mut app, |shown| shown.contains("Remove claude-code"));
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| {
        popup_text(shown).contains(&format!("still pins claude-code {STABLE}"))
    });
    // The warning's step, which clears the pin, shows with it.
    wait_until(&mut app, |shown| {
        shown.contains("harness unuse claude-code")
    });
    app.key(key(KeyCode::Enter));
    // The list's own warning is one line over the rows, read in full with `w`.
    wait_until(&mut app, |shown| shown.contains("1 warning: w shows it"));
    app.key(key(KeyCode::Char('w')));
    wait_until(&mut app, |shown| {
        popup_text(shown).contains(&format!(
            "pins claude-code {STABLE}, which is not installed"
        ))
    });
}

#[test]
fn warnings_leave_the_rows_in_sight() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    // A pin of each harness that names no installation, each a warning of its own.
    let config = "[harnesses.claude-code]\nversion = \"9.9.9\"\n\n[harnesses.codex]\nversion = \"9.9.9\"\n\n[harnesses.pi]\nversion = \"9.9.9\"\n\n[harnesses.antigravity]\nversion = \"9.9.9\"\n";
    sandbox.config(config);
    let mut app = harnesses(&sandbox);
    wait_until(&mut app, |shown| shown.contains("w show the warnings"));
    let shown = lines(&drawn(&mut app, 60, 15)).join("\n");
    // Each row's harness, cut to leave room for its state.
    for row in ["cl", "co", "pi", "an"] {
        assert!(shown.contains(&format!("┃{row}")), "{row}: {shown}");
    }
}

#[test]
fn a_listings_warnings_are_said_in_the_bottom_line() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    sandbox.config("[harnesses.codex]\nversion = \"9.9.9\"\n");
    let mut app = sandbox.app(Coloring::On);
    wait_until(&mut app, |shown| shown.contains("1 warning: w shows it"));
    let shown = lines(&drawn(&mut app, 80, 24));
    assert!(shown[23].starts_with("1 warning: w shows it"), "{shown:#?}");
    // The panel without the focus, 3 rows high at 80 by 24, keeps its row in sight: the Targets
    // panel keeps the Harnesses tab once the focus leaves it.
    focus_panel(&mut app, Section::Harnesses);
    focus_panel(&mut app, Section::Agents);
    let buffer = drawn(&mut app, 80, 24);
    let area = crate::layout::arrange(
        ratatui::layout::Rect::new(0, 0, 80, 24),
        &app.panes.view(app.mode),
    )
    .panels[3];
    let panel = crate::testing::inside(&buffer, area);
    assert!(panel[0].starts_with("claude-code"), "{panel:#?}");
    assert!(
        !shown.iter().any(|line| line.contains("│1 warning")),
        "{shown:#?}"
    );
}

#[test]
fn an_install_with_warnings_leaves_the_rows_in_sight() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        STABLE,
        vec![FakeRelease::everywhere(
            STABLE,
            FakeReleaseServer::script_binary(STABLE),
        )],
    );
    sandbox.releases(&releases);
    // A pin of a version the install does not bring, which its result warns about with steps.
    sandbox.config("[harnesses.claude-code]\nversion = \"9.9.9\"\n");
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");

    app.key(key(KeyCode::Char('i')));
    wait_until(&mut app, |shown| shown.contains("┏Notice"));
    let shown = text(&drawn(&mut app, 60, 15));
    assert!(
        shown.contains(&format!("Installed claude-code {STABLE}")),
        "{shown}"
    );
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("managed"));
}

#[test]
fn the_bottom_line_leaves_out_whole_keys_and_keeps_help_and_quit() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        STABLE,
        vec![FakeRelease::everywhere(
            STABLE,
            FakeReleaseServer::script_binary(STABLE),
        )],
    );
    sandbox.releases(&releases);
    let mut app = harnesses(&sandbox);
    app.key(key(KeyCode::Char('i')));
    wait_until(&mut app, |shown| shown.contains("managed"));
    // A key ends the notice of the installation.
    app.key(key(KeyCode::Up));
    // A managed installation has every key of the panel.
    let mut footer = |width| lines(&drawn(&mut app, width, 24))[23].clone();
    assert_eq!(
        footer(200),
        "i install the newest · I install a version · D make the default · u use · U stop pinning · x remove · tab next panel · + zoom in · ? keys · q quit"
    );
    for width in [80, 60] {
        assert_eq!(
            footer(width),
            "i install the newest · I install a version · ? keys · q quit",
            "{width} columns"
        );
    }
}

#[test]
fn a_key_the_screen_lists_is_listed_once() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    sandbox.config("");
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");
    app.key(key(KeyCode::Char('u')));
    wait_until(&mut app, |shown| {
        shown.contains("harness use claude-code --path")
    });
    assert_eq!(
        lines(&drawn(&mut app, 160, 30))[29],
        "enter save · esc back · ↑↓ scroll"
    );
}

#[test]
fn a_harnesses_details_name_its_fields_in_words() {
    let mut sandbox = Sandbox::new();
    let releases = FakeReleaseServer::start(
        STABLE,
        vec![FakeRelease::everywhere(
            STABLE,
            FakeReleaseServer::script_binary(STABLE),
        )],
    );
    sandbox.releases(&releases);
    sandbox.config(
        "[targets.work]\nharness = \"claude-code\"\n\n[targets.claude]\nharness = \"claude-code\"\n",
    );
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");
    app.key(key(KeyCode::Char('i')));
    wait_until(&mut app, |shown| shown.contains("managed"));

    let shown: Vec<String> = main_lines(&mut app)
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    let labels: Vec<String> = shown
        .iter()
        .map(|line| line.split("  ").next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        labels,
        [
            "Version", "Source", "Path", "Support", "In use", "Used by", "", ""
        ],
        "{shown:#?}"
    );
    assert_eq!(shown[0], format!("Version  {STABLE}"));
    assert_eq!(shown[1], "Source   managed");
    assert_eq!(shown[3], "Support  supported");
    assert_eq!(shown[4], "In use   yes");
    assert_eq!(
        shown[5..],
        ["Used by", "  Target  claude", "  Target  work"]
    );
    assert!(!text(&drawn(&mut app, 120, 40)).contains("PANDRA SUPPORT"));
    // The support's value is a state, green when the harness is supported.
    let buffer = drawn(&mut app, 120, 40);
    let main = crate::layout::arrange(
        ratatui::layout::Rect::new(0, 0, 120, 40),
        &app.panes.view(app.mode),
    )
    .main;
    let y = lines(&buffer)
        .iter()
        .position(|line| line.contains("supported"))
        .expect("the support row");
    let x = lines(&buffer)[y].find("supported").expect("the value");
    let x = u16::try_from(lines(&buffer)[y][..x].chars().count()).expect("a column");
    assert!(x > main.x);
    assert_eq!(
        buffer[(x, u16::try_from(y).expect("a row"))].fg,
        ratatui::style::Color::Green
    );

    // Enter on a target's row opens it in its own panel.
    app.key(key(KeyCode::Enter));
    for _ in 0..7 {
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), crate::panes::Focus::Main);
    assert_eq!(app.panes.followed(), Section::Targets);
    assert!(
        matches!(
            app.panes.panel(Section::Targets).screen.item(),
            Some(crate::item::Item::Part { name, .. }) if name == "work"
        ),
        "{:?}",
        app.panes.panel(Section::Targets).screen.item()
    );
}

/// Writes a managed installation of `harness` at `dir`, `VERSION` or `VERSION-PLATFORM`, with its
/// program at `entry`; `harness list` reads its version from the directory's name.
fn managed(sandbox: &Sandbox, harness: &str, dir: &str, entry: &str) {
    let program = sandbox
        .root
        .path()
        .join("data/pandra/harnesses")
        .join(harness)
        .join(dir)
        .join(entry);
    fs::create_dir_all(program.parent().expect("a directory")).expect("create the directory");
    fs::write(&program, "").expect("write the program");
}

/// The Harnesses tab's rows in `mode`, on a terminal of `width` by 30, without trailing spaces.
fn rows_in(app: &mut App, mode: crate::layout::ScreenMode, width: u16) -> Vec<String> {
    use crate::layout::ScreenMode;
    for _ in 0..2 {
        app.key(key(KeyCode::Char('_')));
    }
    let presses = match mode {
        ScreenMode::Normal => 0,
        ScreenMode::Half => 1,
        ScreenMode::Full => 2,
    };
    for _ in 0..presses {
        app.key(key(KeyCode::Char('+')));
    }
    assert_eq!(app.mode, mode);
    let area = ratatui::layout::Rect::new(0, 0, width, 30);
    let panel = crate::layout::arrange(area, &app.panes.view(app.mode)).panels[3];
    crate::testing::inside(&drawn(app, width, 30), panel)
        .into_iter()
        .map(|line| line.trim_end().to_owned())
        .filter(|line| !line.is_empty())
        .collect()
}

#[test]
fn harness_rows_by_mode() {
    use crate::layout::ScreenMode;
    let sandbox = Sandbox::new();
    managed(&sandbox, "claude-code", "2.1.317", "claude");
    managed(&sandbox, "claude-code", "2.1.317-linux-arm64", "claude");
    managed(&sandbox, "codex", "0.172.0", "bin/codex");
    // Two more of codex, neither in use nor pinned: a managed one and one on `PATH`.
    managed(&sandbox, "codex", "0.171.0", "bin/codex");
    let bin = sandbox.root.path().join("bin");
    fs::create_dir_all(&bin).expect("create the directory");
    let _codex = pandra_test_support::HarnessFixture::install_as(
        &bin,
        "codex",
        &pandra_test_support::Scenario {
            version: "codex-cli 0.170.0".to_owned(),
            ..pandra_test_support::Scenario::answer("ok")
        },
    );
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[harnesses.codex]\nversion = \"0.172.0\"\n",
    );
    let mut app = harnesses(&sandbox);
    let rows = [
        (
            ScreenMode::Normal,
            80,
            vec![
                "claude-code *     in use",
                "claude-code  linux-arm64",
                "codex             pinned",
                "codex 0.171.0    managed",
                "codex 0.170.0       PATH",
                "pi         not installed",
                "antigravi… not installed",
            ],
        ),
        (
            ScreenMode::Half,
            120,
            vec![
                "claude-code * 2.1.317                               in use",
                "claude-code   2.1.317                          linux-arm64",
                "codex         0.172.0                               pinned",
                "codex         0.171.0                              managed",
                "codex         0.170.0                                 PATH",
                "pi                                           not installed",
                "antigravity                                  not installed",
            ],
        ),
        (
            ScreenMode::Full,
            80,
            vec![
                "claude-code * 2.1.317 managed                                           in use",
                "claude-code   2.1.317 managed                                      linux-arm64",
                "codex         0.172.0 managed                                           pinned",
                "codex         0.171.0 managed                                          managed",
                "codex         0.170.0 PATH                                                PATH",
                "pi                                                               not installed",
                "antigravity                                                      not installed",
            ],
        ),
    ];
    for (mode, width, want) in rows {
        assert_eq!(rows_in(&mut app, mode, width), want, "{mode:?}");
    }
    // A source as the state is in the terminal's own color.
    let buffer = drawn(&mut app, 80, 24);
    let mut seen = 0;
    for (y, line) in lines(&buffer).iter().enumerate() {
        for state in ["0.171.0 managed", "0.170.0 PATH"] {
            if line.contains(state) {
                seen += 1;
                // The state's last character, inside the panel's border.
                let state_end = line.trim_end_matches('┃').trim_end().chars().count() - 1;
                let x = u16::try_from(state_end).expect("a column");
                let y = u16::try_from(y).expect("a row");
                assert_eq!(buffer[(x, y)].fg, ratatui::style::Color::Reset, "{line}");
            }
        }
    }
    assert_eq!(seen, 2, "{:#?}", lines(&buffer));
}

#[test]
fn a_guest_only_harness_keeps_its_row_here() {
    let sandbox = Sandbox::new();
    managed(&sandbox, "claude-code", "2.1.317-linux-arm64", "claude");
    sandbox.config("[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n");
    let mut app = harnesses(&sandbox);
    let words: Vec<Vec<String>> = rows_in(&mut app, crate::layout::ScreenMode::Half, 120)
        .iter()
        .map(|row| row.split_whitespace().map(str::to_owned).collect())
        .collect();
    assert_eq!(
        words[..2],
        [
            vec!["claude-code", "2.1.317", "linux-arm64"],
            vec!["claude-code", "*", "not", "installed"]
        ]
    );
    let _ = rows_in(&mut app, crate::layout::ScreenMode::Normal, 80);
    // The guest's row, selected first, names its platform in its `Details`.
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.trim_end() == "Platform  linux-arm64"),
        "{:#?}",
        main_lines(&mut app)
    );

    // Enter on the target's `Harness` row opens this machine's row, not the guest's.
    focus_panel(&mut app, Section::Targets);
    crate::testing::open_main(&mut app);
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Harnesses);
    match app.panes.panel(Section::Harnesses).screen.item() {
        Some(crate::item::Item::Harness(row)) => {
            assert_eq!(row.installed, None, "{row:?}");
            assert!(row.marked, "{row:?}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_unused_and_an_unsupported_installation_say_so() {
    let sandbox = Sandbox::new();
    // The newest runs; an older one runs nothing and says its source, and one Pandra does not
    // run says so.
    managed(&sandbox, "claude-code", "2.1.317", "claude");
    managed(&sandbox, "claude-code", "2.1.316", "claude");
    managed(&sandbox, "claude-code", "2.1.284", "claude");
    let mut app = harnesses(&sandbox);
    assert_eq!(
        rows_in(&mut app, crate::layout::ScreenMode::Half, 120)[..3],
        [
            "claude-code 2.1.317                                 in use",
            "claude-code 2.1.316                                managed",
            "claude-code 2.1.284                          not supported",
        ]
    );
}

#[test]
fn an_installation_of_an_unknown_version_says_so() {
    use std::os::unix::fs::PermissionsExt as _;
    let sandbox = Sandbox::new();
    // A program on `PATH` whose version cannot be read.
    let bin = sandbox.root.path().join("bin");
    fs::create_dir_all(&bin).expect("create the directory");
    let program = bin.join("claude");
    fs::write(&program, "#!/bin/sh\nexit 1\n").expect("write the program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
    let mut app = harnesses(&sandbox);
    let row = rows_in(&mut app, crate::layout::ScreenMode::Half, 120)[0].clone();
    assert_eq!(
        row.split_whitespace().take(2).collect::<Vec<_>>(),
        ["claude-code", "unknown"],
        "{row}"
    );
}

#[test]
fn a_long_version_keeps_the_harness_and_its_source() {
    let sandbox = Sandbox::new();
    managed(&sandbox, "codex", "0.172.0", "bin/codex");
    let bin = sandbox.root.path().join("bin");
    fs::create_dir_all(&bin).expect("create the directory");
    let _codex = pandra_test_support::HarnessFixture::install_as(
        &bin,
        "codex",
        &pandra_test_support::Scenario {
            version: "codex-cli 0.171.0-alpha.10".to_owned(),
            ..pandra_test_support::Scenario::answer("ok")
        },
    );
    sandbox.config("[harnesses.codex]\nversion = \"0.172.0\"\n");
    let mut app = harnesses(&sandbox);
    // At 60 columns the panel has 18 inside its border: the version's start is cut first.
    let rows = rows_in(&mut app, crate::layout::ScreenMode::Normal, 60);
    assert!(rows.contains(&"codex …pha.10 PATH".to_owned()), "{rows:#?}");
}

#[test]
fn a_hidden_panel_keeps_what_its_filter_keeps() {
    let sandbox = Sandbox::new();
    managed(&sandbox, "claude-code", "2.1.317", "claude");
    sandbox.config("[targets.work]\nharness = \"claude-code\"\n");
    let mut app = harnesses(&sandbox);
    app.key(key(KeyCode::Char('+')));
    // At 160 columns the half mode's panel has 78 inside its border, so it shows the source.
    let _ = drawn(&mut app, 160, 40);
    type_text(&mut app, "/managed");
    app.key(key(KeyCode::Enter));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.focus(), crate::panes::Focus::Main);
    // The main pane alone: the panel is hidden.
    let _ = drawn(&mut app, 160, 40);
    idle(&mut app);
    assert_eq!(app.panes.focus(), crate::panes::Focus::Main);
}

#[test]
fn versions_from_one_source_keep_their_last_digits() {
    let sandbox = Sandbox::new();
    // The newest runs; the two older ones differ only in their versions.
    managed(&sandbox, "claude-code", "2.1.318", "claude");
    managed(&sandbox, "claude-code", "2.1.317", "claude");
    managed(&sandbox, "claude-code", "2.1.316", "claude");
    let mut app = harnesses(&sandbox);
    // At 80 columns the panel has 24 inside its border.
    assert_eq!(
        rows_in(&mut app, crate::layout::ScreenMode::Normal, 80)[..3],
        [
            "claude-code       in use",
            "claude-code …317 managed",
            "claude-code …316 managed",
        ]
    );
}

#[test]
fn a_harness_link_is_underlined() {
    let sandbox = Sandbox::new();
    sandbox.config("[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n");
    let mut app = harnesses(&sandbox);
    select(&mut app, "claude-code");
    // Each row: its words, the value in it, and whether Enter on it opens a part.
    let rows = [("Target", "work", true), ("Default", "the harness", false)];
    for (row, value, link) in rows {
        assert_eq!(
            crate::testing::underlined(&mut app, row, value),
            link,
            "{row}"
        );
    }
}
