use std::fs;
use std::path::Path;

use pandra_protocol::{Event, Phase};
use ratatui::crossterm::event::KeyCode;

use crate::app::App;
use crate::item::Item;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    Sandbox, app_observed, drawn, idle, key, lines, main_lines, panel_lines, render_screen, row,
    text,
};

mod remove;

/// An MCP server whose token nobody has set: one missing input.
const SEARCH: &str = "\n[mcp-servers.search]\nurl = \"https://search.example.com/mcp\"\n\n[mcp-servers.search.headers]\nAuthorization = \"Bearer {token}\"\n\n[mcp-servers.search.inputs.token]\nsecret = true\nrequired = true\n";

/// The cells of each row of the Agents panel: the agent and its state, which ends the row after
/// at least one space.
fn rows(app: &mut App) -> Vec<Vec<String>> {
    panel_lines(app, Section::Agents)
        .iter()
        .take_while(|line| !line.is_empty())
        .map(|line| split_row(line))
        .collect()
}

/// A panel row's agent and its state, `[line]` alone for a row that ends with no state.
fn split_row(line: &str) -> Vec<String> {
    let line = line.trim_end();
    let words: Vec<&str> = line.rsplit(' ').collect();
    // A state of two words, such as `1 missing` or `not ready`, or one, such as `ready`.
    let two = words.len() > 2
        && (words[0] == "missing"
            || [("not", "ready"), ("needs", "approval")].contains(&(words[1], words[0])));
    let length = if two {
        words[0].len() + words[1].len() + 1
    } else {
        words[0].len()
    };
    let (agent, state) = line.split_at(line.len() - length);
    if agent.trim().is_empty() {
        return vec![line.to_owned()];
    }
    vec![agent.trim_end().to_owned(), state.to_owned()]
}

/// A console opened in `dir`, whose agent list has loaded.
fn opened_in(sandbox: &Sandbox, dir: &Path) -> App {
    sandbox.app_in(dir, Coloring::On)
}

#[test]
fn the_list_shows_approval_missing_and_target() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    let plain = sandbox.project("plain", "");
    sandbox.load(&plain, "copy");
    sandbox.project("reviewer", SEARCH);
    sandbox.project("third", "");
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[targets.work]\nharness = \"claude-code\"\n\n[targets.cx]\nharness = \"codex\"\n\n[agents.reviewer]\ntarget = \"work\"\n\n[agents.third]\ntarget = \"cx\"\n",
    );
    let mut app = opened_in(&sandbox, sandbox.root.path());
    assert_eq!(
        rows(&mut app),
        vec![
            row(&["copy", "needs approval"]),
            row(&["plain", "ready"]),
            row(&["reviewer", "1 missing"]),
            // Codex is not installed, which a run reports, and which is no gap of the file.
            row(&["third", "not ready"]),
        ]
    );
}

#[test]
fn the_local_project_comes_first() {
    let sandbox = Sandbox::new();
    sandbox.project("aaa", "");
    let here = sandbox.project("here", "");
    let mut app = opened_in(&sandbox, &here);
    let names: Vec<String> = rows(&mut app)
        .into_iter()
        .map(|cells| cells[0].clone())
        .collect();
    assert_eq!(names, [". (here)", "aaa", "here"]);
    assert!(matches!(
        app.panes.panel(Section::Agents).screen.item(),
        Some(Item::Agent { reference, .. }) if reference == "."
    ));
}

#[test]
fn a_project_that_does_not_build_shows_its_error() {
    let sandbox = Sandbox::new();
    sandbox.project("good", "");
    let broken = sandbox.project("broken", "");
    let definition = broken.join("pandra.toml");
    let mut text_of = fs::read_to_string(&definition).expect("read pandra.toml");
    text_of.push_str("\nunknown-key = 1\n");
    fs::write(&definition, text_of).expect("write pandra.toml");
    let mut app = opened_in(&sandbox, &broken);
    let cells = rows(&mut app);
    assert_eq!(cells[0][1], "error");
    assert_eq!(
        cells[1..],
        [row(&["broken", "not ready"]), row(&["good", "not ready"])]
    );
    // The main pane shows the error of the selected row.
    let shown = main_lines(&mut app).join("\n");
    assert!(shown.contains("invalid pandra.toml"), "{shown}");
    assert!(shown.contains("unknown-key"), "{shown}");
}

#[test]
fn the_project_is_built_again_only_when_it_changed() {
    let sandbox = Sandbox::new();
    let here = sandbox.project("here", "");
    let (mut app, events) = app_observed(sandbox.context_in(&here), Coloring::On);
    idle(&mut app);
    let builds = || {
        events
            .try_iter()
            .filter(|event| {
                matches!(
                    event,
                    Event::Progress {
                        phase: Phase::Building,
                        ..
                    }
                )
            })
            .count()
    };
    assert_eq!(builds(), 1, "the first load builds the project");
    let cache = || listing(&sandbox.root.path().join("cache"));
    let cached = cache();
    for _ in 0..2 {
        app.tick();
        idle(&mut app);
    }
    assert_eq!(builds(), 0, "a tick with no change builds nothing");
    assert_eq!(cache(), cached);
    let definition = here.join("pandra.toml");
    let mut changed = fs::read_to_string(&definition).expect("read pandra.toml");
    changed.push_str("\n# changed\n");
    fs::write(&definition, changed).expect("write pandra.toml");
    app.tick();
    idle(&mut app);
    assert_eq!(builds(), 1, "a changed pandra.toml is built again");
    // A configuration edit reads the row again from the last build.
    let identity = fs::canonicalize(&here)
        .expect("the project")
        .display()
        .to_string();
    sandbox.config(&format!(
        "[targets.work]\nharness = \"claude-code\"\n\n[agents.\"{identity}\"]\ntarget = \"work\"\n"
    ));
    app.tick();
    idle(&mut app);
    assert_eq!(builds(), 0, "a configuration edit builds nothing");
    assert!(
        main_lines(&mut app)
            .join("\n")
            .contains("work (this agent)"),
        "the tree shows the new target"
    );
    app.key(key(KeyCode::Char('g')));
    idle(&mut app);
    assert_eq!(builds(), 1, "g builds it again");
    app.handed_back();
    idle(&mut app);
    assert_eq!(
        builds(),
        1,
        "a command the terminal was handed to may have changed it"
    );
}

/// Every path below `dir`, sorted.
fn listing(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path.clone());
            }
            paths.push(path);
        }
    }
    paths.sort();
    paths
}

#[test]
fn g_is_listed_only_with_the_projects_row() {
    let sandbox = Sandbox::new();
    let here = sandbox.project("here", "");
    for (row, dir, listed) in [
        ("in the project", here.as_path(), true),
        ("outside a project", sandbox.root.path(), false),
    ] {
        let mut app = opened_in(&sandbox, dir);
        let footer = lines(&drawn(&mut app, 200, 30)).pop().expect("a footer");
        assert_eq!(footer.contains("g build again"), listed, "{row}: {footer}");
    }
}

#[test]
fn g_leaves_with_the_projects_row_when_a_reload_fails() {
    let sandbox = Sandbox::new();
    let here = sandbox.project("here", "");
    let mut app = opened_in(&sandbox, &here);
    sandbox.config("unknown-key = 1\n");
    app.tick();
    idle(&mut app);
    let shown = lines(&drawn(&mut app, 200, 30));
    assert!(
        text(&drawn(&mut app, 200, 30)).contains("unknown key"),
        "{shown:#?}"
    );
    let footer = shown.last().expect("a footer");
    assert!(!footer.contains("g build"), "{footer}");
}

/// The state of `agent`'s row in the Agents panel at 80 by 30, and the color of its first cell.
fn state_of(app: &mut App, agent: &str) -> (String, ratatui::style::Color) {
    use ratatui::layout::Rect;
    let buffer = drawn(app, 80, 30);
    let panel =
        crate::layout::arrange(Rect::new(0, 0, 80, 30), &app.panes.view(app.mode)).panels[2];
    let y = (panel.y + 1..panel.bottom() - 1)
        .find(|&y| {
            let line: String = (panel.x + 1..panel.right() - 1)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            line.starts_with(agent) || line.starts_with('…') && agent.starts_with('.')
        })
        .unwrap_or_else(|| panic!("no row of {agent}"));
    let cells: Vec<(String, ratatui::style::Color)> = (panel.x + 1..panel.right() - 1)
        .map(|x| (buffer[(x, y)].symbol().to_owned(), buffer[(x, y)].fg))
        .collect();
    let line: String = cells.iter().map(|(symbol, _)| symbol.as_str()).collect();
    let line = line.trim_end();
    let state = split_row(line).pop().unwrap_or_default();
    // The state's first cell, counted in cells from the row's end.
    let at = line.chars().count() - state.chars().count();
    (state, cells[at].1)
}

#[test]
fn each_state_has_its_words_and_tone() {
    use ratatui::style::Color;

    let sandbox = Sandbox::new();
    sandbox.harness();
    let plain = sandbox.project("plain", "");
    sandbox.load(&plain, "copy");
    sandbox.project("reviewer", SEARCH);
    let good = sandbox.project("good", "");
    let broken = sandbox.project("broken", "");
    let definition = broken.join("pandra.toml");
    let mut text_of = fs::read_to_string(&definition).expect("read pandra.toml");
    text_of.push_str("\nunknown-key = 1\n");
    fs::write(&definition, text_of).expect("write pandra.toml");
    // Each row: the console's directory, the agent's row, its state, and the state's color.
    let rows = [
        ("ready", sandbox.root.path(), "plain", "ready", Color::Green),
        (
            "a local project with nothing missing",
            good.as_path(),
            ". (",
            "ready",
            Color::Green,
        ),
        (
            "needs approval",
            sandbox.root.path(),
            "copy",
            "needs approval",
            Color::Yellow,
        ),
        (
            "1 missing",
            sandbox.root.path(),
            "reviewer",
            "1 missing",
            Color::Yellow,
        ),
        (
            "a local project that does not build",
            broken.as_path(),
            ". (",
            "error",
            Color::Red,
        ),
    ];
    for (row, dir, agent, state, color) in rows {
        let mut app = opened_in(&sandbox, dir);
        assert_eq!(
            state_of(&mut app, agent),
            (state.to_owned(), color),
            "{row}"
        );
        if state == "error" {
            let shown = main_lines(&mut app).join("\n");
            assert!(shown.contains("unknown-key"), "{row}: {shown}");
        }
    }

    // No harness on `PATH` and none managed: nothing else blocks it.
    let bare = Sandbox::new();
    bare.project("plain", "");
    let mut app = opened_in(&bare, bare.root.path());
    assert_eq!(
        state_of(&mut app, "plain"),
        ("not ready".to_owned(), Color::Yellow),
        "no harness"
    );

    // Two harnesses installed and no target that chooses one: a run refuses to choose.
    let two = Sandbox::new();
    two.harness();
    let bin = two.root.path().join("bin");
    let _codex = pandra_test_support::HarnessFixture::install_as(
        &bin,
        "codex",
        &pandra_test_support::Scenario::codex_headless("ok"),
    );
    let local = two.project("local", "");
    let mut app = opened_in(&two, &local);
    assert_eq!(
        state_of(&mut app, ". ("),
        ("not ready".to_owned(), Color::Yellow),
        "two harnesses"
    );
}

#[test]
fn rows_name_agents_short() {
    let mut sandbox = Sandbox::new();
    let (identity, _server) = crate::testing::pull_git_agent(&mut sandbox, "2.0.0", "1.0.0");
    // A local name that meets the remote agent's name.
    sandbox.project("reviewer", "");
    let here = sandbox.root.path().join("src/notifier");
    fs::create_dir_all(&here).expect("the project's directory");
    crate::testing::block_on(pandra_ops::init(
        &sandbox.context_in(&here),
        pandra_ops::InitRequest::default(),
    ))
    .expect("init");
    let mut app = opened_in(&sandbox, &here);
    let names: Vec<String> = rows(&mut app)
        .into_iter()
        .map(|cells| cells[0].clone())
        .collect();
    // The remote agent by the end of its identity that tells it from the local name.
    assert!(identity.ends_with("/agents.git//reviewer"), "{identity}");
    assert_eq!(names, [". (notifier)", "agents.git//reviewer", "reviewer"]);
}

/// A pulled agent whose repository's subdirectory reads as the local project's mark grows past
/// it, and one whose short name only looks like a mark shows its identity, so only the local
/// project's row reads `. (DIR)`, also where the panel cuts it.
#[test]
fn a_stored_row_never_reads_as_the_local_project() {
    let long = "customer-billing-service-backend-monorepo-workspace";
    // Each row: the repository's subdirectory, the console's directory, and the names shown.
    let rows_of: [(&str, String, &str, [&str; 3]); 2] = [
        (
            "same",
            ". (here)".to_owned(),
            "here",
            [". (here)", "agents.git//. (here)", "reviewer"],
        ),
        (
            "cut alike",
            format!(". (x{long})"),
            long,
            [
                ". (…kend-monorepo-workspace)",
                "…backend-monorepo-workspace)",
                "reviewer",
            ],
        ),
    ];
    for (row, subdirectory, directory, expected) in rows_of {
        let mut sandbox = Sandbox::new();
        let (identity, _server) =
            crate::testing::serve_git_agent_in(&mut sandbox, &subdirectory, "2.0.0", "1.0.0");
        crate::testing::block_on(pandra_ops::pull(
            &sandbox.context(),
            pandra_ops::PullRequest {
                reference: identity.clone(),
            },
        ))
        .expect("pull");
        // Approved, so its state takes the room the local project's does.
        crate::testing::block_on(pandra_ops::agent_trust(
            &sandbox.context(),
            pandra_ops::TrustRequest {
                reference: identity,
            },
        ))
        .expect("approve it");
        // A local name that meets the pulled agent's name.
        sandbox.project("reviewer", "");
        let here = sandbox.root.path().join("src").join(directory);
        fs::create_dir_all(&here).expect("the project's directory");
        crate::testing::block_on(pandra_ops::init(
            &sandbox.context_in(&here),
            pandra_ops::InitRequest::default(),
        ))
        .expect("init");
        let mut app = opened_in(&sandbox, &here);
        let names: Vec<String> = rows(&mut app)
            .into_iter()
            .map(|cells| cells[0].clone())
            .collect();
        assert_eq!(names, expected, "{row}");
    }
}

#[test]
fn a_refresh_keeps_a_selected_default_branch_row() {
    let mut sandbox = Sandbox::new();
    // The default branch's row is spelled as the identity.
    let (identity, _server) = crate::testing::pull_git_agent(&mut sandbox, "2.0.0", "1.0.0");
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, Section::Agents);
    crate::testing::select_row(&mut app, &identity);
    app.tick();
    idle(&mut app);
    let selected = app.panes.panel(Section::Agents).screen.item();
    assert!(
        matches!(&selected, Some(Item::Agent { reference, .. }) if *reference == identity),
        "{selected:?}"
    );
}

/// The lines of `screen`, a panel, in `mode`, drawn `width` columns wide, without their trailing
/// spaces and empty lines.
fn panel_in(
    screen: &mut dyn crate::screen::Screen,
    mode: crate::layout::ScreenMode,
    width: u16,
) -> Vec<String> {
    screen.set_mode(mode);
    lines(&render_screen(screen, width, 3, Coloring::Off))
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect()
}

/// The row a load gives the reference `reference` of `agent`, named `name`, held by `held_by`
/// with the label `label`, run on claude-code, and ready.
fn stored(
    name: &str,
    agent: &str,
    (reference, label, held_by): (&str, &str, pandra_protocol::HeldByKind),
) -> super::AgentRow {
    let held = pandra_protocol::AgentReference {
        reference: reference.to_owned(),
        label: label.to_owned(),
        held_by,
        lockfile: None,
    };
    let entry = pandra_protocol::AgentEntry {
        agent: agent.to_owned(),
        reference: reference.to_owned(),
        name: name.to_owned(),
        references: vec![held.clone()],
        package_digest: "sha256:4f2a9c1e7b3d5a6f8e0c1b2a3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f67"
            .parse()
            .expect("a digest"),
        description: Some("Reviews".to_owned()),
        harness: Some("claude-code".to_owned()),
        ready: true,
        blockers: Vec::new(),
    };
    super::AgentRow::stored(&entry, &held, name)
}

/// The Agents panel with a remote agent's installed reference, a local name, and a remote agent
/// whose identity and label hold an escape sequence.
fn three_agents() -> super::Agents {
    use crate::screen::Screen as _;
    let mut agents = super::Agents::new();
    agents.loaded(Ok(Box::new(super::Listing {
        warnings: Vec::new(),
        stored: vec![
            stored(
                "reviewer",
                "ghcr.io/acme/reviewer",
                (
                    "ghcr.io/acme/reviewer:1.2.0",
                    "1.2.0",
                    pandra_protocol::HeldByKind::Installed,
                ),
            ),
            stored(
                "notes",
                "notes",
                ("notes", "-", pandra_protocol::HeldByKind::LocalName),
            ),
            // What a registry or a repository chose is drawn escaped.
            stored(
                "red",
                "ghcr.io/\u{1b}[31m/red",
                (
                    "ghcr.io/\u{1b}[31m/red:1\u{1b}[31m",
                    "1\u{1b}[31m",
                    pandra_protocol::HeldByKind::Installed,
                ),
            ),
        ],
        local: super::LocalLoad::None,
    })));
    agents
}

#[test]
fn a_long_ref_keeps_its_end() {
    use crate::screen::Screen as _;
    let mut agents = super::Agents::new();
    agents.loaded(Ok(Box::new(super::Listing {
        warnings: Vec::new(),
        stored: vec![stored(
            "reviewer",
            "github.com/acme/agents//reviewer",
            (
                "github.com/acme/agents//reviewer@release/team/platform/final-review",
                "release/team/platform/final-review",
                pandra_protocol::HeldByKind::Installed,
            ),
        )],
        local: super::LocalLoad::None,
    })));
    assert_eq!(
        panel_in(&mut agents, crate::layout::ScreenMode::Full, 60),
        ["reviewer claude-code …al-review github.com/acme/agents ready"]
    );
}

#[test]
fn columns_by_mode() {
    use crate::layout::ScreenMode;
    use crate::screen::Screen as _;
    let mut agents = three_agents();
    let sandbox = Sandbox::new();
    sandbox.config(
        "[defaults]\ntarget = \"work\"\n\n[secrets.tok]\nenv = \"TOK\"\n\n[targets.work]\nharness = \"claude-code\"\nmodel = \"opus\"\nenv.ANTHROPIC_API_KEY = { secret = \"tok\" }\n\n[targets.cx]\nharness = \"codex\"\n",
    );
    let lists = crate::testing::block_on(crate::used_by::read_lists(&sandbox.context()))
        .expect("the lists");
    let mut targets =
        crate::screens::parts::PartsScreen::new(crate::screens::parts::PartKind::Target);
    targets.loaded(Ok(Box::new(lists.clone())));
    let mut secrets =
        crate::screens::parts::PartsScreen::new(crate::screens::parts::PartKind::Secret);
    secrets.loaded(Ok(Box::new(lists)));
    let screens: [(&str, &mut dyn crate::screen::Screen, [Vec<&str>; 3]); 3] = [
        (
            "agents",
            &mut agents,
            [
                vec![
                    "reviewer           ready",
                    "notes              ready",
                    "red                ready",
                ],
                vec![
                    "reviewer claude-code                                 ready",
                    "notes    claude-code                                 ready",
                    "red      claude-code                                 ready",
                ],
                vec![
                    "reviewer claude-code 1.2.0       ghcr.io/acme                            ready",
                    "notes    claude-code             local                                   ready",
                    r"red      claude-code 1\u{1b}[31m ghcr.io/\u{1b}[31m                      ready",
                ],
            ],
        ),
        (
            "targets",
            &mut targets,
            [
                vec!["cx                 codex", "work *       claude-code"],
                vec![
                    "cx                                                   codex",
                    "work * opus                                    claude-code",
                ],
                vec![
                    "cx                                                                       codex",
                    "work * opus tok                                                    claude-code",
                ],
            ],
        ),
        (
            "secrets",
            &mut secrets,
            [
                vec!["tok                  env"],
                vec!["tok TOK                                                env"],
                vec![
                    "tok TOK                                                                    env",
                ],
            ],
        ),
    ];
    for (name, screen, wants) in screens {
        let modes = [
            (ScreenMode::Normal, 24),
            (ScreenMode::Half, 58),
            (ScreenMode::Full, 78),
        ];
        for ((mode, width), want) in modes.into_iter().zip(wants) {
            assert_eq!(panel_in(screen, mode, width), want, "{name} {mode:?}");
        }
    }
}

#[test]
fn a_mode_change_keeps_a_load_error() {
    let sandbox = Sandbox::new();
    let here = sandbox.project("here", "");
    let mut app = opened_in(&sandbox, &here);
    crate::testing::focus_panel(&mut app, Section::Agents);
    sandbox.config("unknown-key = 1\n");
    app.tick();
    idle(&mut app);
    assert_eq!(rows(&mut app)[0], ["error"]);
    for mode in ['+', '_'] {
        app.key(key(KeyCode::Char(mode)));
        assert_eq!(rows(&mut app)[0], ["error"], "after {mode}");
    }
}

/// In a guild that pins another version, the lone installed package of an identity is not the row
/// its identity selects, as `config show --agent IDENTITY` refuses that identity as ambiguous.
#[test]
fn a_lone_row_is_not_selected_beside_the_guilds_pin() {
    let sandbox = Sandbox::new();
    let (one, two) = (
        crate::testing::artifact(&sandbox, "plain", ""),
        crate::testing::artifact(&sandbox, "other", ""),
    );
    let registry = pandra_test_support::FakeOciRegistry::new();
    registry.put_package("acme/plain", Some("1.0.0"), &one);
    registry.put_package("acme/plain", Some("2.0.0"), &two);
    let server = pandra_test_support::PlainServer::start(registry.handler());
    let identity = format!(
        "{}/acme/plain",
        server.url("").strip_prefix("http://").expect("a plain URL")
    );
    let guild = sandbox.root.path().join("guild");
    fs::create_dir(&guild).expect("the guild directory");
    fs::write(guild.join("pandra-guild.toml"), "").expect("the guild file");
    let cx = sandbox.context_in(&guild);
    let pull = |tag: &str| {
        crate::testing::block_on(pandra_ops::pull(
            &cx,
            pandra_ops::PullRequest {
                reference: format!("{identity}:{tag}"),
            },
        ))
        .expect("pull")
    };
    pull("2.0.0");
    let store = pandra_state::Store::open(cx.dirs()).expect("the store");
    let locks = store.lock_dir().expect("the lock directory");
    let lock = crate::testing::block_on(locks.store(|| {})).expect("the store lock");
    store
        .record_fetch(
            &lock,
            &pandra_state::RecordedFetch {
                identity: pandra_protocol::Identity::Oci(identity.clone()),
                reference: pandra_state::RemoteRef::Tag("2.0.0".to_owned()),
                digest: two.digest(),
                name: Some("other".parse().expect("a name")),
                commit: None,
                now: pandra_protocol::Timestamp::from_system_time(std::time::SystemTime::now()),
                registry_names: std::collections::BTreeMap::new(),
                holder: pandra_state::FetchHolder::Pin {
                    lockfile: fs::canonicalize(&guild)
                        .expect("the guild directory")
                        .join("pandra-guild.lock"),
                },
            },
            &pandra_state::NoPackageUsers,
        )
        .expect("the pin");
    drop(lock);
    pull("1.0.0");

    let listing = crate::testing::block_on(super::listing(&cx, None)).expect("listed");

    let rows: Vec<(String, bool)> = listing
        .stored
        .iter()
        .filter(|row| row.identity == identity)
        .map(|row| {
            let digest = row.mark.rsplit(' ').next().unwrap_or_default();
            (digest.to_owned(), row.selects)
        })
        .collect();
    assert_eq!(rows, [(one.digest().to_string(), false)]);
}

/// A remote agent's record that cannot be used leaves the other agents listed; the bottom line
/// says the panel left something out, and `w` names the record.
#[test]
fn an_unusable_store_record_leaves_the_other_agents_listed() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    sandbox.project("a", "");
    let references = sandbox.root.path().join("data/pandra/store/references");
    fs::create_dir_all(&references).expect("create the references");
    let record = references.join("damaged.json");
    fs::write(&record, "not json").expect("damage a record");
    let mut app = opened_in(&sandbox, sandbox.root.path());
    crate::testing::wait_until(&mut app, |shown| shown.contains("1 warning: w shows it"));
    assert_eq!(rows(&mut app), vec![row(&["a", "ready"])]);
    app.key(key(KeyCode::Char('w')));
    // A long path wraps in the pop-up, so the words are compared without the spaces.
    crate::testing::wait_until(&mut app, |shown| {
        let popup: String = crate::testing::popup_text(shown)
            .split_whitespace()
            .collect();
        popup.contains("damaged.json")
    });
}
