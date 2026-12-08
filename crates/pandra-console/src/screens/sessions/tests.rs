use std::process::Child;
use std::time::{Duration, Instant};

use pandra_ops::session::{ListRequest, ListScope, session_ls};
use pandra_protocol::{Outcome, SessionState, SessionSummary};
use pandra_test_support::{PROMPT_ACK, Scenario};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier};

use crate::app::{App, Outcome as KeyOutcome};
use crate::style::Coloring;
use crate::testing::{PATIENCE, Sandbox, block_on, drawn, key, text, wait_until};

mod links;

/// The one session of the sandbox.
fn session(sandbox: &Sandbox) -> SessionSummary {
    let document = block_on(session_ls(
        &sandbox.context(),
        ListRequest {
            all: ListScope::All,
        },
    ))
    .expect("the sessions");
    assert_eq!(document.sessions.len(), 1, "{:?}", document.sessions);
    document.sessions[0].clone()
}

/// A run of the stored agent `plain` whose turn lasts until it is interrupted, and the console on
/// its session's row, asked to stop it.
fn asked_to_stop(sandbox: &Sandbox) -> (Child, App, SessionSummary) {
    let harness = sandbox.harness_playing(&Scenario::slow_until_interrupt());
    let dir = sandbox.project("plain", "");
    let run = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .spawn()
        .expect("start the run");
    harness.wait_for(PROMPT_ACK, PATIENCE);
    // The run marks its session active once its harness has started, which the console reads
    // when it opens.
    let deadline = Instant::now() + PATIENCE;
    let live = loop {
        let live = session(sandbox);
        if live.state == SessionState::Active {
            break live;
        }
        assert!(Instant::now() < deadline, "the session never became active");
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('1')));
    wait_until(&mut app, |shown| shown.contains("active"));
    app.key(key(KeyCode::Char('x')));
    wait_until(&mut app, |shown| shown.contains("Stop the run of"));
    (run, app, live)
}

#[test]
fn stop_names_the_session_and_stops_it() {
    let sandbox = Sandbox::new();
    let (mut run, mut app, live) = asked_to_stop(&sandbox);
    let question = format!(
        "Stop the run of {} (plain, {})?",
        live.session_id.short(),
        live.workspace
    );
    // The question wraps in the pop-up, each later row after the gutter, a long workspace path
    // cut between characters.
    let unbroken = |text: &str| {
        text.split_whitespace()
            .filter(|word| *word != "│")
            .collect::<String>()
    };
    let asks =
        |shown: &str| unbroken(&crate::testing::popup_text(shown)).contains(&unbroken(&question));
    let shown = text(&drawn(&mut app, 200, 30));
    assert!(asks(&shown), "{shown}");
    // The question opens the pop-up, marked as the question asked now.
    assert!(
        crate::testing::popup_text(&shown).starts_with("◆ Stop the run of"),
        "{shown}"
    );
    // Ctrl-Y is no answer, and `y` and the arrows only select a choice: the question stays and
    // nothing stops.
    for pressed in [
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
        key(KeyCode::Char('y')),
        key(KeyCode::Right),
        key(KeyCode::Left),
    ] {
        app.key(pressed);
        let shown = text(&drawn(&mut app, 200, 30));
        assert!(
            asks(&shown) && !shown.contains("Working"),
            "{pressed:?}: {shown}"
        );
        assert_eq!(session(&sandbox).state, SessionState::Active, "{pressed:?}");
    }
    assert!(
        text(&drawn(&mut app, 200, 30)).contains("● Yes    ○ No"),
        "the last arrow selected Yes"
    );
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Stopped session"));
    run.wait().expect("the run ends");

    let stopped = session(&sandbox);
    assert_eq!(
        (stopped.state, stopped.last_run_outcome),
        (SessionState::Idle, Some(Outcome::Interrupted))
    );
}

#[test]
fn no_stops_nothing() {
    let sandbox = Sandbox::new();
    let (mut run, mut app, _) = asked_to_stop(&sandbox);
    // Enter on `No`, selected at first, declines, and Escape, Ctrl-C, and Ctrl-D cancel the
    // question without closing the console.
    let rows = [
        ("enter", key(KeyCode::Enter)),
        ("escape", key(KeyCode::Esc)),
        (
            "ctrl-c",
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ),
        (
            "ctrl-d",
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        ),
    ];
    for (row, pressed) in rows {
        assert_eq!(app.key(pressed), KeyOutcome::Continue, "{row}");
        wait_until(&mut app, |shown| {
            shown.contains("active") && !shown.contains("Stop the run of")
        });
        assert_eq!(session(&sandbox).state, SessionState::Active, "{row}");
        app.key(key(KeyCode::Char('x')));
        wait_until(&mut app, |shown| shown.contains("Stop the run of"));
    }

    run.kill().expect("end the run");
    run.wait().expect("the run ends");
}

#[test]
fn a_sessions_screen_shows_its_runs_and_an_invalid_file() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = sandbox.app(Coloring::On);
    app.key(key(KeyCode::Char('1')));
    wait_until(&mut app, |shown| shown.contains("idle"));
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("completed, exit code 0"));

    sandbox.config("[targets.work]\nharnes = \"claude-code\"\n");
    app.tick();
    // The message names the file by its path, which can wrap the sentence after it.
    let deadline = Instant::now() + PATIENCE;
    loop {
        let words = crate::testing::main_lines(&mut app).join(" ");
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        if words.contains("the configuration cannot be used") {
            break;
        }
        assert!(Instant::now() < deadline, "never shown: {words}");
        app.receive(Duration::from_millis(20));
    }
}

#[test]
fn the_panel_shows_a_session_without_a_name_by_its_id_and_status() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let id = session(&sandbox).session_id.short();
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    let rows = crate::testing::panel_lines(&mut app, crate::sections::Section::Sessions);
    let cells: Vec<&str> = rows[0].split_whitespace().collect();
    assert_eq!(cells, [id.as_str(), "idle"]);
}

#[test]
fn the_selected_session_stays_selected_when_the_list_sorts_again() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let dir = sandbox.project("plain", "");
    let run = || {
        let status = sandbox
            .pandra(&dir, &["run", "plain", "--prompt", "hi"])
            .status()
            .expect("run the agent");
        assert!(status.success(), "the run");
    };
    run();
    run();
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    // The older session, second in the list, the most recent first.
    app.key(key(KeyCode::Down));
    crate::testing::idle(&mut app);
    let selected = |app: &App| match app
        .panes
        .panel(crate::sections::Section::Sessions)
        .screen
        .item()
    {
        Some(crate::item::Item::Session(named)) => named.id,
        other => panic!("{other:?}"),
    };
    let before = selected(&app);
    // A run started elsewhere sorts a new session first.
    run();
    app.tick();
    crate::testing::idle(&mut app);
    assert_eq!(selected(&app), before);
}

/// A session a guild's quest started, with a worktree, provenance, two preloaded skills, two
/// children, and two runs, as `session inspect` returns it.
fn detailed_session() -> pandra_protocol::SessionDetail {
    let run = |id: &str, outcome: &str, exit: Option<i32>| {
        serde_json::json!({
            "run_id": id, "guild": null, "mode": "headless",
            "started_at": "2026-11-07T06:12:03Z", "ended_at": "2026-11-07T06:14:41Z",
            "outcome": outcome, "exit_code": exit,
            "usage": {"cached_input_tokens": null, "cost_usd": null, "input_tokens": null, "output_tokens": null},
            "depth": 0, "pandra_skill": false,
            "effective": {"effort": null, "environment": null, "generation": null, "harness": null,
                "harness_args": 0, "harness_path": null, "harness_version": null, "model": null,
                "output_schema_sha256": null, "permission_mode": null, "provider": null},
            "mcp_servers": {}, "runtime_mcp_servers": [],
            "added": {"first_launch_instructions": [], "instruction_sources": [], "instructions": [],
                "skill_sources": [], "skills": []},
            "skills": null
        })
    };
    let mut first = run("4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b", "completed", Some(0));
    first["guild"] = serde_json::json!({
        "file": "guild.toml", "identity": "guild.toml", "member": "dev", "profile": null,
        "quest": {"name": "ship", "id": "0123456789abcdef0123456789abcdef", "attempt": 1,
            "step": "build", "check_of": null, "turn": 2}
    });
    first["effective"]["harness"] = "claude-code".into();
    first["effective"]["harness_version"] = "2.1.285".into();
    first["effective"]["model"] = "opus".into();
    first["effective"]["permission_mode"] = "auto".into();
    first["mcp_servers"] = serde_json::json!({
        "github": {"configuration": null, "method": "stdio", "replaced": false},
        "slack": {"configuration": "slack-work", "method": "remote:https://mcp.slack.com/mcp", "replaced": false}
    });
    first["skills"] = serde_json::json!({
        "loaded": ["review"], "loaded_in_run": ["review"], "not_loaded": [], "preloaded": ["notes"]
    });
    first["added"] = serde_json::json!({
        "first_launch_instructions": [], "instruction_sources": ["pandra"],
        "instructions": [{"paths": ["/home/me/.config/pandra/AGENTS.md"],
            "sha256": "3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a", "source": "pandra"}],
        "skill_sources": ["pandra"], "skills": ["notes"]
    });
    // The run asked for the skill guide, which its harness does not take.
    let mut second = run("5c2e1f0b3d8a6c7f9e4d2b1a0f9e8d7c", "failed", None);
    second["effective"]["harness"] = "claude-code".into();
    second["added"]["instruction_sources"] = serde_json::json!(["skill-guide"]);
    second["vm"] = serde_json::json!({
        "image": "ghcr.io/acme/base:1",
        "image_digest": "sha256:abababababababababababababababababababababababababababababababab",
        "kernel": null, "cpus": 2, "memory": "2GiB", "network": "balanced",
        "allow_hosts": ["a.test:443"], "publish": ["3000:3000"]
    });
    let child = |id: &str, agent: &str, state: &str| {
        serde_json::json!({"session_id": id, "name": null, "agent": agent, "state": state,
            "parent_run": "4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b", "created_at": "2026-11-07T06:13:00Z"})
    };
    let session = serde_json::json!({
        "session_id": "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6", "name": "review1",
        "agent": "ghcr.io/acme/reviewer",
        "package_digest": "sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67",
        "provenance": {
            "source": {"path": "reviewer", "revision": "8d2e5f0c", "uri": "git+https://github.com/acme/agents"},
            "base": {"uri": "ghcr.io/acme/base", "revision": null, "path": null,
                "digest": "sha256:1111111111111111111111111111111111111111111111111111111111111111"}
        },
        "guild": {"file": "guild.toml", "identity": "guild.toml", "member": "dev", "profile": null,
            "quest": {"name": "ship", "id": "0123456789abcdef0123456789abcdef", "attempt": 1,
                "step": "build", "check_of": null}},
        "harness": "claude-code", "state": "idle", "last_run_outcome": "failed",
        "workspace": "/home/me/project",
        "created_at": "2026-11-07T06:12:03Z", "updated_at": "2026-11-07T06:14:41Z",
        "identity": {"key": "ghcr.io/acme/reviewer", "kind": "oci"},
        "target": "work", "instructions_mode": null,
        "preload": {"skills": [{"name": "notes", "bytes": 2048}, {"name": "style", "bytes": null}],
            "bytes": 2048, "sha256": "ab"},
        "harness_home": "/home/me/.local/share/pandra/homes/9f2c",
        "environment": null, "native_conversation_id": null, "workspace_kind": "worktree",
        "worktree": {"repository": "/home/me/project/.git", "branch": "pandra/review1",
            "start_commit": "8d2e5f0c1b4a7d9e3f6a2c5b8e1d4f7a0c3b6e9d"},
        "lineage": null, "ancestry": null,
        "children": [child("a1b2c3d4e5f60718293a4b5c6d7e8f90", "plain", "active"),
            child("b2c3d4e5f60718293a4b5c6d7e8f90a1", "helper", "idle")],
        "removal": null,
        "backend": {"kind": "vm", "disk": "0123456789abcdef0123456789abcdef",
            "image": "ghcr.io/acme/base:1",
            "image_digest": "sha256:abababababababababababababababababababababababababababababababab",
            "approved_hosts": ["a.test:443", "b.\u{1b}test:443"], "recorded_network": "open"},
        "runs": [first, second]
    });
    serde_json::from_value(session).expect("a session's details")
}

#[test]
fn a_sessions_details_give_each_item_a_row() {
    use ratatui::style::Color;

    let details = super::details::session_rows(&detailed_session());
    let mut table = crate::list::Table::new(&[], "No fields.");
    table.set_toned(details.rows, details.tones);
    let styles = crate::style::Styles::new(Coloring::On);
    let buffer = crate::testing::render(120, 64, |frame| table.draw(frame, frame.area(), &styles));
    let shown: Vec<String> = crate::testing::lines(&buffer)
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect();
    let expected = [
        "Session        9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
        "Name           review1",
        "Agent          ghcr.io/acme/reviewer",
        "Digest         sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67",
        "Source         git+https://github.com/acme/agents at 8d2e5f0c, path reviewer",
        "Base           ghcr.io/acme/base (sha256:1111111111111111111111111111111111111111111111111111111111111111)",
        "Guild          guild.toml, member dev",
        "Quest          ship 0123456789ab, attempt 1, step build",
        "Target         work",
        "Harness        claude-code",
        "Backend        vm",
        "               disk 0123456789abcdef0123456789abcdef",
        "               image ghcr.io/acme/base:1",
        "               network open (recorded)",
        "               approved a.test:443",
        r"               approved b.\u{1b}test:443",
        "State          idle",
        "Last run       failed",
        "Workspace      /home/me/project",
        "Branch         pandra/review1",
        "From           8d2e5f0c1b4a",
        "Harness home   /home/me/.local/share/pandra/homes/9f2c",
        "Created        2026-11-07T06:12:03Z",
        "Updated        2026-11-07T06:14:41Z",
        "Preload        notes (2.0 KiB)",
        "               style (not found)",
        "Children       a1b2c3d4e5f6  plain   active",
        "               b2c3d4e5f607  helper  idle",
        "Runs",
        "Run            4b1d0e9a2c7f",
        "  Guild        guild.toml, member dev",
        "  Quest        ship 0123456789ab, attempt 1, step build, turn 2",
        "  Harness      claude-code 2.1.285",
        "  Model        opus",
        "  Permission   auto",
        "  Mode         headless",
        "  MCP servers  github as packaged",
        "               slack slack-work",
        "  Outcome      completed, exit code 0",
        "  Skills       Preloaded",
        "                 notes",
        "               Loaded in this run",
        "                 review",
        "  Added        instructions pandra /home/me/.config/pandra/AGENTS.md 3b4c5d6e7f80",
        "               skills from pandra",
        "               skill notes",
        "Run            5c2e1f0b3d8a",
        "  Harness      claude-code",
        "  Mode         headless",
        "  Backend      vm",
        "               image ghcr.io/acme/base:1",
        "               kernel local",
        "               cpus 2",
        "               memory 2GiB",
        "               network balanced",
        "               allow-host a.test:443",
        "               publish 3000:3000",
        "  Outcome      failed",
        "  Added        instructions skill-guide not supported by claude-code",
    ];
    assert_eq!(shown, expected);
    // The color of the value of the row that `row` starts, read where the value starts.
    let tone_of = |row: &str| {
        let shown = crate::testing::lines(&buffer);
        let y = shown
            .iter()
            .position(|line| line.starts_with(row))
            .expect("the row");
        let x = u16::try_from(15).expect("the value column");
        buffer[(x, u16::try_from(y).expect("y"))].fg
    };
    assert_eq!(tone_of("  Outcome      completed"), Color::Green);
    assert_eq!(tone_of("  Outcome      failed"), Color::Red);
}

#[test]
fn a_listings_warning_leaves_the_sessions_row_in_sight() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    let dir = sandbox.project("plain", "");
    let status = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    // A record that cannot be read beside the session's.
    let planted = sandbox
        .root
        .path()
        .join("data/pandra/sessions/0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&planted).expect("create the session directory");
    std::fs::write(planted.join("session.json"), "{").expect("write the record");
    let mut app = sandbox.app(Coloring::On);
    wait_until(&mut app, |shown| shown.contains("1 warning: w shows it"));
    let buffer = drawn(&mut app, 80, 24);
    let shown = crate::testing::lines(&buffer);
    assert!(shown[23].starts_with("1 warning: w shows it"), "{shown:#?}");
    // The panel without the focus, 3 rows high, keeps its one row in sight.
    let area = crate::layout::arrange(
        ratatui::layout::Rect::new(0, 0, 80, 24),
        &app.panes.view(app.mode),
    )
    .panels[1];
    let panel = crate::testing::inside(&buffer, area);
    assert!(panel[0].ends_with("idle"), "{panel:#?}");
}

/// A session's row as a load of the panel names it, its agent by its identity's last segment.
fn listed(
    id: &str,
    name: Option<&str>,
    agent: &str,
    harness: pandra_protocol::HarnessKind,
    last_run: Option<Outcome>,
    ago: &str,
    status: SessionState,
) -> super::Named {
    let id: pandra_protocol::SessionId =
        serde_json::from_value(serde_json::json!(id)).expect("an ID");
    super::Named {
        id,
        title: name.map_or_else(|| id.short(), str::to_owned),
        agent: agent.to_owned(),
        agent_name: agent.rsplit('/').next().unwrap_or(agent).to_owned(),
        workspace: "/w".to_owned(),
        status,
        updated: serde_json::from_value(serde_json::json!("2026-11-29T10:00:00Z")).expect("a time"),
        harness,
        last_run,
        ago: ago.to_owned(),
    }
}

/// The Sessions panel's lines with `named`, in `mode`, `width` columns wide, without their
/// trailing spaces, and the buffer they were drawn in.
fn panel_in(
    named: Vec<super::Named>,
    mode: crate::layout::ScreenMode,
    width: u16,
) -> (Vec<String>, ratatui::buffer::Buffer) {
    use crate::screen::Screen as _;
    let mut sessions = super::Sessions::new();
    sessions.loaded(Ok(Box::new(super::Listing {
        named,
        warnings: Vec::new(),
    })));
    sessions.set_mode(mode);
    let buffer = crate::testing::render_screen(&sessions, width, 3, Coloring::On);
    let lines = crate::testing::lines(&buffer);
    (lines, buffer)
}

/// Three sessions: a named one that is active, and two idle ones whose last runs completed and
/// failed.
fn three_sessions() -> Vec<super::Named> {
    use pandra_protocol::HarnessKind;
    vec![
        listed(
            "1a2b3c4d5e6f708192a3b4c5d6e7f809",
            Some("review1"),
            "ghcr.io/acme/reviewer",
            HarnessKind::ClaudeCode,
            None,
            "2m",
            SessionState::Active,
        ),
        listed(
            "4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b",
            None,
            "ghcr.io/acme/reviewer",
            HarnessKind::ClaudeCode,
            Some(Outcome::Completed),
            "3h",
            SessionState::Idle,
        ),
        listed(
            "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
            None,
            "ghcr.io/acme/notifier",
            HarnessKind::Codex,
            Some(Outcome::Failed),
            "1d",
            SessionState::Idle,
        ),
    ]
}

#[test]
fn session_rows_by_mode() {
    use crate::layout::ScreenMode;
    use pandra_protocol::HarnessKind;
    let rows = [
        (
            ScreenMode::Normal,
            24,
            [
                "review1           active",
                "4b1d0e9a2c7f        idle",
                "9f2c4e1a7b3d        idle",
            ],
        ),
        (
            ScreenMode::Half,
            58,
            [
                "review1      reviewer 2m                            active",
                "4b1d0e9a2c7f reviewer 3h                              idle",
                "9f2c4e1a7b3d notifier 1d                              idle",
            ],
        ),
        (
            ScreenMode::Full,
            78,
            [
                "review1      reviewer claude-code           2m                          active",
                "4b1d0e9a2c7f reviewer claude-code completed 3h                            idle",
                "9f2c4e1a7b3d notifier codex       failed    1d                            idle",
            ],
        ),
    ];
    for (mode, width, want) in rows {
        assert_eq!(panel_in(three_sessions(), mode, width).0, want, "{mode:?}");
    }
    // An agent a package chose with an escape sequence is drawn escaped.
    let escaped = listed(
        "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
        None,
        "acme/\u{1b}[31mred",
        HarnessKind::Codex,
        None,
        "1d",
        SessionState::Idle,
    );
    assert_eq!(
        panel_in(vec![escaped], ScreenMode::Half, 58).0[0],
        r"9f2c4e1a7b3d \u{1b}[31mred 1d                         idle"
    );
}

#[test]
fn session_columns_are_colored() {
    let (lines, buffer) = panel_in(three_sessions(), crate::layout::ScreenMode::Full, 78);
    let cell = |row: usize, word: &str| {
        let x = lines[row][..lines[row].find(word).expect("the word")]
            .chars()
            .count();
        buffer[(u16::try_from(x).expect("x"), u16::try_from(row).expect("y"))].clone()
    };
    let dim = |row: usize, word: &str| cell(row, word).modifier.contains(Modifier::DIM);
    // The session plain, the agent and the harness dim.
    assert_eq!(
        [
            dim(1, "4b1d0e9a2c7f"),
            dim(1, "reviewer"),
            dim(1, "claude-code")
        ],
        [false, true, true]
    );
    // The last run is colored as a state, and a time is blue, but on the selected row's blue
    // bar, the first row's here.
    let rows = [
        ("completed", 1, "completed", Color::Green),
        ("failed", 2, "failed", Color::Red),
        ("a time", 1, "3h", Color::Blue),
        ("the selected row's time", 0, "2m", Color::Reset),
    ];
    for (row, y, word, want) in rows {
        assert_eq!(cell(y, word).fg, want, "{row}");
    }
}

/// A finished run of the stored agent `plain`, through the fake harness.
fn run_plain(sandbox: &Sandbox, dir: &std::path::Path) {
    let status = sandbox
        .pandra(dir, &["run", "plain", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
}

/// The bottom line of the console drawn on 160 by 60.
fn bottom(app: &mut App) -> String {
    crate::testing::bottom_line_at(app, 160, 60)
}

#[test]
fn x_on_an_idle_session_says_so_at_once() {
    let sandbox = Sandbox::new();
    let harness = sandbox.harness();
    let dir = sandbox.project("plain", "");
    run_plain(&sandbox, &dir);
    let id = session(&sandbox).session_id.short();
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    // The console's listing of the harnesses starts it too.
    let started = harness.invocations().len();
    assert!(!bottom(&mut app).contains("x stop"), "{}", bottom(&mut app));

    app.key(key(KeyCode::Char('x')));
    crate::testing::idle(&mut app);

    assert!(!app.popup_open());
    assert!(
        bottom(&mut app).starts_with(&format!("Session {id} is not running")),
        "{}",
        bottom(&mut app)
    );
    assert_eq!(harness.invocations().len(), started);
    // The keys pop-up still lists it.
    app.key(key(KeyCode::Char('?')));
    let shown = crate::testing::popup_text(&text(&drawn(&mut app, 160, 60)));
    assert!(shown.contains("Stop this session's run"), "{shown}");
}

#[test]
fn a_session_that_ended_since_the_read_is_stopped_as_before() {
    let sandbox = Sandbox::new();
    let (mut run, mut app, live) = asked_to_stop(&sandbox);
    app.key(key(KeyCode::Enter));
    // The run ends after the panel read it as active.
    block_on(pandra_ops::session::session_stop(
        &sandbox.context(),
        pandra_ops::session::StopSessionsRequest {
            sessions: vec![live.session_id.to_string()],
        },
    ))
    .expect("stop");
    run.wait().expect("the run ends");

    app.key(key(KeyCode::Char('x')));
    wait_until(&mut app, |shown| shown.contains("Stop the run of"));
    crate::testing::confirm(&mut app);
    wait_until(&mut app, |shown| {
        shown.contains(&format!("Session {} is not running", live.session_id))
    });
}

/// The console on the Sessions panel of `sandbox`, with `P` pressed, once its question shows.
fn asked_to_prune(sandbox: &Sandbox) -> App {
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    app.key(key(KeyCode::Char('P')));
    app
}

#[test]
fn p_prunes_after_the_commands_question() {
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    sandbox.harness();
    run_plain(&sandbox, &dir);
    run_plain(&sandbox, &dir);
    // A third session, which its running process owns: the same program, playing another
    // scenario.
    let bin = sandbox.root.path().join("bin");
    std::fs::write(
        bin.join(format!("claude{}", pandra_test_support::SCENARIO_SUFFIX)),
        serde_json::to_vec(&Scenario::slow_until_interrupt()).expect("a scenario is JSON"),
    )
    .expect("write the scenario");
    let harness = pandra_test_support::HarnessFixture::at(&bin, "claude");
    let mut run = sandbox
        .pandra(&dir, &["run", "plain", "--prompt", "hi"])
        .spawn()
        .expect("start the run");
    harness.wait_for(PROMPT_ACK, PATIENCE);
    let deadline = Instant::now() + PATIENCE;
    let live = loop {
        assert!(Instant::now() < deadline, "the session never became active");
        assert!(
            run.try_wait().expect("the run's status").is_none(),
            "the run ended before its session became active"
        );
        let document = block_on(session_ls(
            &sandbox.context(),
            ListRequest {
                all: ListScope::All,
            },
        ))
        .expect("the sessions");
        if let Some(live) = document
            .sessions
            .iter()
            .find(|session| session.state == SessionState::Active)
        {
            break live.session_id;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let mut app = asked_to_prune(&sandbox);
    wait_until(&mut app, |shown| shown.contains("Remove 2 sessions?"));
    answer(&mut app, 'n');
    // The session it skipped is said even when nothing is removed, as the command says it.
    wait_until(&mut app, |shown| {
        bottom_of(shown).starts_with("Nothing removed")
            && crate::testing::popup_text(shown).contains(&format!("skipped {}", live.short()))
    });
    app.key(key(KeyCode::Esc));

    app.key(key(KeyCode::Char('P')));
    wait_until(&mut app, |shown| shown.contains("Remove 2 sessions?"));
    answer(&mut app, 'y');
    wait_until(&mut app, |shown| {
        crate::testing::popup_text(shown).contains(&format!(
            "skipped {}: a running process owns it",
            live.short()
        )) && bottom_of(shown).starts_with("Removed 2 sessions")
    });
    let left = block_on(session_ls(
        &sandbox.context(),
        ListRequest {
            all: ListScope::All,
        },
    ))
    .expect("the sessions");
    assert_eq!(
        left.sessions
            .iter()
            .map(|session| session.session_id)
            .collect::<Vec<_>>(),
        [live]
    );
    run.kill().expect("end the run");
    run.wait().expect("the run ends");
}

/// Answers the prune's question with `answer`, which selects its choice, then Enter.
fn answer(app: &mut App, answer: char) {
    app.key(key(KeyCode::Char(answer)));
    app.key(key(KeyCode::Enter));
}

/// The last line of `shown`.
fn bottom_of(shown: &str) -> &str {
    shown.lines().last().unwrap_or_default()
}

#[test]
fn prune_of_an_ended_quest_says_so() {
    let sandbox = Sandbox::new();
    let created = pandra_state::Sessions::open(sandbox.context().dirs())
        .expect("open the sessions")
        .create_quest(
            &pandra_state::testing::quest_record(pandra_protocol::QuestId::from_random_bytes(
                [3; 16],
            )),
            "",
        )
        .expect("the quest");
    drop(created);
    let mut app = asked_to_prune(&sandbox);
    wait_until(&mut app, |shown| shown.contains("Remove 1 quest?"));
    answer(&mut app, 'y');
    wait_until(&mut app, |shown| {
        bottom_of(shown).starts_with("Removed 1 quest")
    });
}

#[test]
fn prune_with_nothing_to_remove_asks_nothing() {
    let sandbox = Sandbox::new();
    let mut app = asked_to_prune(&sandbox);
    wait_until(&mut app, |shown| {
        bottom_of(shown).starts_with("Nothing to remove")
    });
    assert!(!app.popup_open());
}

#[test]
fn a_failed_prune_lists_what_it_did() {
    use std::os::unix::fs::PermissionsExt as _;
    if pandra_test_support::skip_as_root() {
        return;
    }
    let sandbox = Sandbox::new();
    let dir = sandbox.project("plain", "");
    sandbox.harness();
    run_plain(&sandbox, &dir);
    let removed = session(&sandbox).session_id;
    run_plain(&sandbox, &dir);
    let document = block_on(session_ls(
        &sandbox.context(),
        ListRequest {
            all: ListScope::All,
        },
    ))
    .expect("the sessions");
    let stuck = document
        .sessions
        .iter()
        .find(|session| session.session_id != removed)
        .expect("the second session")
        .session_id;
    // The second session's files cannot be removed from its directory.
    let record = sandbox
        .root
        .path()
        .join("data/pandra/sessions")
        .join(stuck.to_string());
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o555)).expect("read-only");

    let mut app = asked_to_prune(&sandbox);
    wait_until(&mut app, |shown| shown.contains("Remove 2 sessions?"));
    answer(&mut app, 'y');
    wait_until(&mut app, |shown| {
        let popup = crate::testing::popup_text(shown);
        shown.contains("┏Error")
            && popup.contains("could not be removed")
            && popup.contains(&format!("Removed session {removed}"))
    });
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o755))
        .expect("writable again");
}

#[test]
fn the_skills_are_grouped_by_kind() {
    let mut session = detailed_session();
    session.runs.truncate(1);
    let shown: Vec<Vec<String>> = super::details::session_rows(&session)
        .rows
        .into_iter()
        .skip_while(|row| row[0] != "  Skills")
        .take_while(|row| row[0] == "  Skills" || row[0].is_empty())
        .collect();
    assert_eq!(
        shown,
        [
            vec!["  Skills", "Preloaded"],
            vec!["", "  notes"],
            vec!["", "Loaded in this run"],
            vec!["", "  review"],
        ]
    );
    // A group's heading holds no value to copy; a skill under it does.
    let details = super::details::session_rows(&session);
    let at = |row: [&str; 2]| {
        details
            .rows
            .iter()
            .position(|cells| *cells == row)
            .expect("the row")
    };
    let (heading, skill) = (at(["  Skills", "Preloaded"]), at(["", "  notes"]));
    let mut screen = super::SessionScreen::new(listed(
        "9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6",
        Some("review1"),
        "ghcr.io/acme/reviewer",
        pandra_protocol::HarnessKind::ClaudeCode,
        None,
        "2m",
        SessionState::Idle,
    ));
    crate::screen::Screen::loaded(&mut screen, Ok(Box::new(details)));
    screen.table.select(heading);
    assert_eq!(crate::screen::Screen::copied(&screen), None);
    screen.table.select(skill);
    assert_eq!(
        crate::screen::Screen::copied(&screen).as_deref(),
        Some("notes")
    );
}

#[test]
fn a_session_s_agent_is_short() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    // Two projects of one name, `planner`, in the directories `a` and `b`, and one of its own.
    for project in ["a/planner", "b/planner", "c/notifier"] {
        let dir = sandbox.root.path().join(project);
        std::fs::create_dir_all(&dir).expect("the project's directory");
        let cx = sandbox.context_in(&dir);
        block_on(pandra_ops::init(&cx, pandra_ops::InitRequest::default())).expect("init");
        let status = sandbox
            .pandra(&dir, &["run", ".", "--prompt", "hi"])
            .status()
            .expect("run the project");
        assert!(status.success(), "the run of {project}");
    }
    let mut app = sandbox.app(Coloring::Off);
    crate::testing::focus_panel(&mut app, crate::sections::Section::Sessions);
    // The half mode's set shows the agent.
    app.key(key(KeyCode::Char('+')));
    let shown = crate::testing::panel_lines(&mut app, crate::sections::Section::Sessions);
    let mut agents: Vec<&str> = shown
        .iter()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    agents.sort_unstable();
    assert_eq!(agents, ["a/planner", "b/planner", "notifier"], "{shown:#?}");
}

#[test]
fn u_on_a_session_says_nothing_to_unset() {
    // Each row: its name, and the tab the main pane shows.
    for (name, tab) in [("details", "Details"), ("log", "Log")] {
        let sandbox = Sandbox::new();
        let _harness = sandbox.harness();
        let dir = sandbox.project("plain", "");
        run_plain(&sandbox, &dir);
        let mut app = sandbox.app(Coloring::On);
        app.key(key(KeyCode::Char('1')));
        wait_until(&mut app, |shown| shown.contains("idle"));
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| shown.contains("completed, exit code 0"));
        if tab == "Log" {
            app.key(key(KeyCode::Char(']')));
            crate::testing::idle(&mut app);
        }
        let (tabs, at) = app.panes.tabs();
        assert_eq!(tabs[at].name(), tab, "{name}");
        assert!(
            !bottom(&mut app).contains("U unset"),
            "{name}: {}",
            bottom(&mut app)
        );

        app.key(key(KeyCode::Char('U')));
        crate::testing::idle(&mut app);

        assert!(!app.popup_open(), "{name}");
        assert!(
            bottom(&mut app).starts_with("Nothing to unset"),
            "{name}: {}",
            bottom(&mut app)
        );
        // The keys pop-up still lists it.
        app.key(key(KeyCode::Char('?')));
        let shown = crate::testing::popup_text(&text(&drawn(&mut app, 160, 60)));
        assert!(shown.contains("U Unset this setting"), "{name}: {shown}");
    }
}
