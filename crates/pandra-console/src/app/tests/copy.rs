//! `y`: what each kind of row copies, and the terminal's clipboard when no program takes it.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use pandra_test_support::Scenario;
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{Sandbox, app_in, focus_panel, idle, key, open_main, select_row};

/// The program the console runs first on this platform.
#[cfg(target_os = "macos")]
const PROGRAM: &str = "pbcopy";
#[cfg(not(target_os = "macos"))]
const PROGRAM: &str = "xclip";

/// A clipboard program on the sandbox's `PATH` that keeps what it is given; returns the file it
/// keeps it in.
fn clipboard(sandbox: &Sandbox) -> PathBuf {
    let bin = sandbox.root.path().join("bin");
    fs::create_dir_all(&bin).expect("create the directory");
    let taken = sandbox.root.path().join("clipboard");
    let program = bin.join(PROGRAM);
    // The sandbox's `PATH` holds no `cat`.
    fs::write(
        &program,
        format!("#!/bin/sh\n/bin/cat > '{}'\n", taken.display()),
    )
    .expect("write");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("executable");
    taken
}

/// The bottom line of the console drawn on 80 by 24.
fn bottom(app: &mut App) -> String {
    crate::testing::bottom_line_at(app, 80, 24)
}

/// Presses `y`, waits for the copy, and gives what the program took, or `None`.
fn copied(app: &mut App, taken: &Path) -> Option<String> {
    let _ = fs::remove_file(taken);
    app.key(key(KeyCode::Char('y')));
    idle(app);
    fs::read_to_string(taken).ok()
}

/// Moves the main pane's selection to its row that starts with `label`.
fn to_main_row(app: &mut App, label: &str) {
    let shown = crate::testing::main_lines(app);
    let at = shown
        .iter()
        .position(|line| line.starts_with(label))
        .unwrap_or_else(|| panic!("no row {label}: {shown:#?}"));
    app.key(key(KeyCode::Home));
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
}

#[test]
fn y_copies_each_kind_of_row() {
    let sandbox = Sandbox::new();
    sandbox.harness_playing(&Scenario {
        version: "2.1.317 (Claude Code)".to_owned(),
        ..Scenario::answer("ok")
    });
    let taken = clipboard(&sandbox);
    let dir = sandbox.project("plain", "");
    // The project's description, which a package chose, holds a right-to-left override, which a
    // terminal would act on; a definition refuses a control character there.
    let definition = dir.join("pandra.toml");
    let text = fs::read_to_string(&definition).expect("read pandra.toml");
    fs::write(
        &definition,
        text.replace("Add your description here", "Posts \\u202e in red"),
    )
    .expect("write pandra.toml");
    sandbox
        .config("[targets.work]\nharness = \"claude-code\"\n\n[agents.plain]\ntarget = \"work\"\n");
    let status = sandbox
        .pandra(
            &dir,
            &["run", "plain", "--name", "review1", "--prompt", "hi"],
        )
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let session = crate::testing::block_on(pandra_ops::session::session_ls(
        &sandbox.context(),
        pandra_ops::session::ListRequest {
            all: pandra_ops::session::ListScope::All,
        },
    ))
    .expect("the sessions")
    .sessions[0]
        .clone();
    let mut app = app_in(sandbox.context_in(&dir), Coloring::On);
    idle(&mut app);

    // A named session's row: its full ID, not its name.
    focus_panel(&mut app, Section::Sessions);
    assert_eq!(
        copied(&mut app, &taken),
        Some(session.session_id.to_string())
    );
    assert!(
        bottom(&mut app).starts_with("Copied "),
        "{}",
        bottom(&mut app)
    );
    // A `Details` row the screen cuts: the whole value.
    open_main(&mut app);
    to_main_row(&mut app, "Harness home");
    let inspected = crate::testing::block_on(pandra_ops::session::session_inspect(
        &sandbox.context(),
        pandra_ops::session::InspectSessionsRequest {
            sessions: vec![session.session_id.to_string()],
            run: None,
        },
    ))
    .expect("the session's details");
    assert_eq!(
        copied(&mut app, &taken),
        Some(inspected.sessions[0].harness_home.clone())
    );
    // A heading: nothing.
    to_main_row(&mut app, "Runs");
    assert_eq!(copied(&mut app, &taken), None);
    assert!(
        bottom(&mut app).starts_with("Nothing to copy"),
        "{}",
        bottom(&mut app)
    );
    // A harness's row: `NAME@VERSION`.
    app.key(key(KeyCode::Esc));
    focus_panel(&mut app, Section::Harnesses);
    select_row(&mut app, "claude-code");
    assert_eq!(
        copied(&mut app, &taken).as_deref(),
        Some("claude-code@2.1.317")
    );
    // An agent's row: its local name.
    focus_panel(&mut app, Section::Agents);
    select_row(&mut app, "plain");
    assert_eq!(copied(&mut app, &taken).as_deref(), Some("plain"));
    // A row of its tree that names a part: the part's name, not the row's words.
    open_main(&mut app);
    to_main_row(&mut app, "  Target");
    assert_eq!(copied(&mut app, &taken).as_deref(), Some("work"));
    app.key(key(KeyCode::Esc));
    // The local project's description under its parts: escaped, as the pane shows it. Its row
    // is the one after the version's.
    select_row(&mut app, ".");
    open_main(&mut app);
    let selected = |app: &App| app.panes.main().and_then(|main| main.screen.copied());
    for _ in 0..40 {
        if selected(&app).as_deref() == Some("0.1.0") {
            break;
        }
        app.key(key(KeyCode::Down));
    }
    app.key(key(KeyCode::Down));
    assert_eq!(
        copied(&mut app, &taken).as_deref(),
        Some(r"Posts \u{202e} in red")
    );
}

#[test]
fn copy_falls_back_to_osc_52() {
    let sandbox = Sandbox::new();
    sandbox.project("plain", "");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Agents);
    select_row(&mut app, "plain");

    app.key(key(KeyCode::Char('y')));
    idle(&mut app);

    let sent = app.take_terminal_output().expect("an OSC 52 sequence");
    let payload = base64::engine::general_purpose::STANDARD.encode("plain");
    assert_eq!(sent, format!("\u{1b}]52;c;{payload}\u{7}"));
    assert!(
        bottom(&mut app).starts_with("Sent plain to the terminal's clipboard"),
        "{}",
        bottom(&mut app)
    );
}

#[test]
fn a_copy_waits_for_a_free_load() {
    let sandbox = Sandbox::new();
    let taken = clipboard(&sandbox);
    sandbox.project("plain", "");
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Agents);
    select_row(&mut app, "plain");
    // Every load's place is taken.
    let mut holds = Vec::new();
    for _ in 0..crate::jobs::MAX_LOADS {
        let (job, held) = crate::testing::held("held");
        assert!(app.jobs.load(crate::jobs::ScreenId::next(), job));
        held.started.recv().expect("the load started");
        holds.push(held);
    }

    app.key(key(KeyCode::Char('y')));
    assert_eq!(app.take_terminal_output(), None);
    assert!(!taken.exists());
    // A place comes free: the program takes it.
    let _ = holds.pop().expect("a hold").release.send(());
    drop(holds);
    idle(&mut app);
    assert_eq!(fs::read_to_string(&taken).ok().as_deref(), Some("plain"));
    assert_eq!(app.take_terminal_output(), None);
    assert!(
        bottom(&mut app).starts_with("Copied plain"),
        "{}",
        bottom(&mut app)
    );
}
