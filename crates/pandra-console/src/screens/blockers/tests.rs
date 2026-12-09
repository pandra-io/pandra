use std::time::{Duration, Instant};

use pandra_ops::session::{ListRequest, ListScope, session_ls};
use pandra_ops::{PullRequest, TrustRequest, UntrustRequest, agent_trust, agent_untrust, pull};
use pandra_test_support::HarnessFixture;
use ratatui::crossterm::event::KeyCode;

use crate::HandoffCommand;
use crate::app::App;
use crate::panes::Focus;
use crate::sections::Section;
use crate::style::Coloring;
use crate::testing::{
    PATIENCE, Sandbox, artifact, block_on, drawn, key, lines, main_lines, select_row, serving,
    text, type_text, wait_until,
};

/// A remote server with a required input `tenant`, which the agent's tree lists.
const SLACK: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.tenant]
required = true
"#;

/// The console on `agent` in the Agents panel, its `r` typed, once the check found its blockers.
fn blocked(sandbox: &Sandbox, agent: &str) -> App {
    let mut app = sandbox.app(Coloring::Off);
    select_row(&mut app, agent);
    app.key(key(KeyCode::Char('r')));
    wait_until(&mut app, |shown| {
        shown.contains("These keep it from running")
    });
    app
}

/// Whether the Agents panel has the focus and the tree in the main pane selects the row whose
/// label is `label`.
fn tree_selects(app: &mut App, label: &str) -> bool {
    // The rows above the package's rule, a wrapped value's later lines, further in than any
    // label, left out.
    let at = main_lines(app)
        .iter()
        .take_while(|line| !line.starts_with('─'))
        .filter(|line| !line.starts_with("     "))
        .position(|line| line.trim_start_matches(['!', ' ']).starts_with(label));
    app.panes.focus() == Focus::Panel(Section::Agents)
        && at.is_some_and(|at| {
            app.panes
                .main()
                .and_then(|main| main.screen.position())
                .is_some_and(|(selected, _)| selected == at + 1)
        })
}

/// Waits until the console hands the terminal over, and returns the command.
fn handed(app: &mut App) -> HandoffCommand {
    let deadline = Instant::now() + PATIENCE;
    loop {
        app.receive(Duration::from_millis(20));
        if let Some(command) = app.take_handoff() {
            return command;
        }
        assert!(
            Instant::now() < deadline,
            "nothing handed over: {}",
            text(&drawn(app, 160, 40))
        );
    }
}

/// Waits until what `app` draws satisfies `opens`.
fn until(app: &mut App, opens: fn(&mut App) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !opens(app) {
        assert!(
            Instant::now() < deadline,
            "never opened: {}",
            text(&drawn(app, 160, 40))
        );
        app.receive(Duration::from_millis(20));
    }
}

/// A row of [`each_blocker_opens_its_screen`].
struct Row {
    name: &'static str,
    /// Prepares the sandbox and returns the agent, with the fake harness when it installs one.
    setup: fn(&Sandbox) -> (&'static str, Option<HarnessFixture>),
    /// The words of the problem Enter is typed on.
    problem: &'static str,
    /// What shows once Enter opened its screen.
    opens: fn(&mut App) -> bool,
}

#[test]
fn each_blocker_opens_its_screen() {
    let rows = [
        Row {
            name: "package_not_approved",
            setup: |sandbox| {
                let harness = sandbox.harness();
                let dir = sandbox.project("plain", "");
                sandbox.load(&dir, "loaded");
                ("loaded", Some(harness))
            },
            problem: "has not been approved",
            opens: |app| text(&drawn(app, 160, 40)).contains("Approve this agent?"),
        },
        Row {
            name: "input_missing",
            setup: |sandbox| {
                let harness = sandbox.harness();
                sandbox.project("notifier", SLACK);
                ("notifier", Some(harness))
            },
            problem: "needs input",
            opens: |app| tree_selects(app, "tenant"),
        },
        Row {
            name: "env_missing",
            setup: |sandbox| {
                let harness = sandbox.harness();
                sandbox.project("needs", "\n[env.NEEDED_VAR]\nrequired = true\n");
                ("needs", Some(harness))
            },
            problem: "NEEDED_VAR",
            opens: |app| tree_selects(app, "NEEDED_VAR"),
        },
        Row {
            name: "harness_not_found",
            setup: |sandbox| {
                sandbox.project("plain", "");
                ("plain", None)
            },
            problem: "",
            opens: |app| app.panes.focus() == Focus::Panel(Section::Harnesses),
        },
    ];
    for row in rows {
        let sandbox = Sandbox::new();
        sandbox.config("");
        let (agent, harness) = (row.setup)(&sandbox);
        let mut app = blocked(&sandbox, agent);
        if !row.problem.is_empty() {
            app.key(key(KeyCode::Char('/')));
            type_text(&mut app, row.problem);
            app.key(key(KeyCode::Enter));
        }
        app.key(key(KeyCode::Enter));
        until(&mut app, row.opens);
        assert_eq!(app.take_handoff(), None, "{}", row.name);
        if let Some(harness) = harness {
            // The Harnesses tab reads versions; nothing else ran the harness.
            let runs: Vec<_> = harness
                .invocations()
                .into_iter()
                .filter(|run| !run.argv.iter().any(|arg| arg == "--version"))
                .collect();
            assert_eq!(runs, Vec::new(), "{}", row.name);
        }
    }
}

#[test]
fn a_resume_whose_approval_was_removed_opens_the_approval_screen() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let _harness = sandbox.harness();
    // Built elsewhere, so that no local name of this sandbox holds the packages.
    let builder = Sandbox::new();
    let first = artifact(&builder, "plain", "");
    let (registry, _server, reference) = serving(&first);
    let cx = sandbox.context();
    let pulled = || {
        block_on(pull(
            &cx,
            PullRequest {
                reference: reference.clone(),
            },
        ))
        .expect("pull the agent");
    };
    pulled();
    block_on(agent_trust(
        &cx,
        TrustRequest {
            reference: reference.clone(),
        },
    ))
    .expect("approve the package");
    let status = sandbox
        .pandra(sandbox.root.path(), &["run", &reference, "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    block_on(agent_untrust(
        &cx,
        UntrustRequest {
            reference: reference.clone(),
        },
    ))
    .expect("remove the approval");
    // The tag moves on to another package: the resume needs the session's own package approved,
    // not the one the tag names now.
    registry.put_package(
        "acme/plain",
        Some("1.0.0"),
        &artifact(&builder, "other", "\n[env.X]\ndescription = \"x\"\n"),
    );
    pulled();
    let listed = block_on(session_ls(
        &cx,
        ListRequest {
            all: ListScope::All,
        },
    ))
    .expect("the sessions");
    let session = listed.sessions[0].session_id;
    assert_eq!(listed.sessions[0].package_digest, first.digest());
    let mut app = sandbox.app(Coloring::Off);
    app.key(key(KeyCode::Char('1')));
    wait_until(&mut app, |shown| shown.contains("idle"));

    app.key(key(KeyCode::Char('R')));
    wait_until(&mut app, |shown| {
        shown.contains("These keep it from running")
    });
    app.key(key(KeyCode::Enter));
    wait_until(&mut app, |shown| shown.contains("Approve this agent?"));
    assert!(
        text_of(&mut app).contains(&first.digest().to_string()),
        "the session's package: {}",
        text_of(&mut app)
    );
    assert_eq!(app.take_handoff(), None);
    crate::testing::confirm(&mut app);

    assert_eq!(handed(&mut app), HandoffCommand::Resume { session });
    // The approval took the blockers pop-up's place, so none is left under it.
    assert!(
        !text_of(&mut app).contains("┏Blockers"),
        "{}",
        text_of(&mut app)
    );
}

/// What `app` shows on a terminal wide enough for a digest.
fn text_of(app: &mut App) -> String {
    text(&drawn(app, 200, 60))
}

#[test]
fn a_blocker_fixed_elsewhere_leaves_the_list_and_runs_nothing() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    sandbox.project("plain", "");
    let mut app = blocked(&sandbox, "plain");
    // The missing harness is installed from another terminal while the list shows.
    let harness = sandbox.harness();
    app.tick();
    wait_until(&mut app, |shown| shown.contains("Nothing blocks it now"));
    assert_eq!(app.take_handoff(), None);
    assert_eq!(
        harness
            .invocations()
            .iter()
            .filter(|run| !run.argv.iter().any(|arg| arg == "--version"))
            .count(),
        0
    );
}

/// Waits until the console shows the tree of `agent` with the row of `NEEDED_VAR` selected.
fn shows_the_variable_of(app: &mut App, agent: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let shows = app
            .panes
            .main()
            .is_some_and(|main| main.screen.title().as_str() == agent);
        if shows && tree_selects(app, "NEEDED_VAR") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            lines(&drawn(app, 200, 40)).join("\n")
        );
        app.receive(Duration::from_millis(20));
    }
}

/// The console on the blockers of the one session of `sandbox`, whose run of `target` in `dir`
/// had `NEEDED_VAR`, which the console's environment lacks.
fn resume_blocked_on_the_variable(sandbox: &Sandbox, dir: &std::path::Path, target: &str) -> App {
    let status = sandbox
        .pandra(dir, &["run", target, "--prompt", "hi"])
        .env("NEEDED_VAR", "here")
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = sandbox.app(Coloring::Off);
    app.key(key(KeyCode::Char('1')));
    wait_until(&mut app, |shown| shown.contains("idle"));
    app.key(key(KeyCode::Char('R')));
    wait_until(&mut app, |shown| shown.contains("NEEDED_VAR"));
    app
}

/// A project that needs `NEEDED_VAR`, in a sandbox with a configuration file and the fake
/// harness, which the sandbox keeps.
fn needing() -> (Sandbox, HarnessFixture, std::path::PathBuf) {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let harness = sandbox.harness();
    let dir = sandbox.project("needs", "\n[env.NEEDED_VAR]\nrequired = true\n");
    (sandbox, harness, dir)
}

#[test]
fn a_projects_resume_opens_the_projects_tree() {
    let (sandbox, _harness, dir) = needing();
    let mut app = resume_blocked_on_the_variable(&sandbox, &dir, ".");
    app.key(key(KeyCode::Enter));

    // The tree of the project's directory, whose settings the resume reads, at the variable.
    shows_the_variable_of(&mut app, &dir.display().to_string());
    assert_eq!(app.take_handoff(), None);
}

#[test]
fn a_loaded_names_resume_opens_its_tree() {
    let (sandbox, _harness, dir) = needing();
    sandbox.load(&dir, "loaded");
    block_on(agent_trust(
        &sandbox.context(),
        TrustRequest {
            reference: "loaded".to_owned(),
        },
    ))
    .expect("approve the name");
    let mut app = resume_blocked_on_the_variable(&sandbox, &dir, "loaded");
    app.key(key(KeyCode::Enter));

    // The stored agent's tree, whose settings the resume reads under its name.
    shows_the_variable_of(&mut app, "loaded");
    assert_eq!(app.take_handoff(), None);
}

#[test]
fn a_package_files_resume_shows_the_blockers_steps() {
    let (sandbox, _harness, dir) = needing();
    sandbox.load(&dir, "loaded");
    let file = sandbox.root.path().join("loaded.agent.tar");
    block_on(agent_trust(
        &sandbox.context(),
        TrustRequest {
            reference: file.display().to_string(),
        },
    ))
    .expect("approve the file");
    let mut app = resume_blocked_on_the_variable(&sandbox, &dir, &file.display().to_string());
    // A screen Enter opens is pushed at once, before any job.
    app.key(key(KeyCode::Enter));

    // No screen shows a package file's settings: the list stays, with the blocker's steps.
    let shown = lines(&drawn(&mut app, 200, 40));
    assert!(
        shown.iter().any(|line| line.contains("┏Blockers")),
        "{}",
        shown.join("\n")
    );
    assert!(
        shown.iter().any(|line| line.contains("NEEDED_VAR")),
        "{}",
        shown.join("\n")
    );
    assert_eq!(app.take_handoff(), None);
}

#[test]
fn a_blockers_steps_are_drawn_as_an_errors() {
    let sandbox = Sandbox::new();
    let _harness = sandbox.harness();
    sandbox.project("notifier", SLACK);
    let mut app = blocked(&sandbox, "notifier");
    let shown = crate::testing::popup_lines(&mut app, 160, 40);
    let command = shown
        .iter()
        .position(|line| line.trim_start().starts_with("pandra "))
        .unwrap_or_else(|| panic!("a step's command: {shown:#?}"));
    let indent = |line: &str| line.len() - line.trim_start().len();
    let description = shown[command - 1].trim_end();
    // Its description without a colon, and its command on the row under it, two columns deeper.
    assert!(!description.ends_with(':'), "{shown:#?}");
    assert!(!description.trim().is_empty(), "{shown:#?}");
    assert_eq!(
        indent(&shown[command]),
        indent(description) + 2,
        "{shown:#?}"
    );
}

#[test]
fn blockers_are_numbered_and_a_digit_opens_one() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let _harness = sandbox.harness();
    sandbox.project(
        "needs",
        "\n[env.FIRST_VAR]\nrequired = true\n\n[env.SECOND_VAR]\nrequired = true\n",
    );
    let mut app = blocked(&sandbox, "needs");
    let rows = crate::testing::popup_lines(&mut app, 160, 40);
    let numbered: Vec<&str> = rows
        .iter()
        .map(String::as_str)
        .filter(|row| row.ends_with("which is not set"))
        .collect();
    assert!(
        numbered.len() == 2
            && numbered[0].starts_with("› 1. ")
            && numbered[0].contains("FIRST_VAR")
            && numbered[1].starts_with("  2. ")
            && numbered[1].contains("SECOND_VAR"),
        "{rows:#?}"
    );
    // `2` opens the second blocker's fix at once, as Enter on it would.
    app.key(key(KeyCode::Char('2')));
    until(&mut app, |app| tree_selects(app, "SECOND_VAR"));
}

#[test]
fn a_long_blocker_wraps_whole() {
    use pandra_protocol::{Issue, IssueCode, PlannedProblem, RemediationStep};

    use crate::screen::Screen;
    use crate::screens::blockers::{BlockersScreen, Check, Problems};
    use crate::style::Styles;

    let problem = |code, message: &str, remediation| PlannedProblem {
        issue: Issue {
            code,
            message: message.to_owned(),
            details: None,
        },
        remediation,
    };
    let step = RemediationStep {
        command: Some("pandra config set defaults.backend host".to_owned()),
        needs_user: false,
        description: "Run on the host".to_owned(),
    };
    let mut screen = BlockersScreen::new(Check::Run {
        reference: "plain".to_owned(),
    });
    screen.loaded(Ok(Box::new(Problems {
        problems: vec![
            problem(
                IssueCode::VmAssetMissing,
                "the VM guest's build is missing beside /Users/me/bin/pandra; build it with cargo xtask build-vm",
                Vec::new(),
            ),
            problem(IssueCode::BackendUnsupported, "the vm backend is not here", vec![step]),
        ],
        agent: pandra_ops::session::ResumedAgent {
            approve: "plain".to_owned(),
            configure: Some("plain".to_owned()),
        },
    })));
    let shown = |screen: &BlockersScreen| {
        lines(&crate::testing::render_screen(
            screen,
            60,
            20,
            Coloring::Off,
        ))
    };
    let first = shown(&screen);
    let start = first
        .iter()
        .position(|line| line.contains("1. the VM guest's"))
        .unwrap_or_else(|| panic!("{first:#?}"));
    let second = first
        .iter()
        .position(|line| line.contains("2. the vm backend"))
        .unwrap_or_else(|| panic!("{first:#?}"));
    // The whole message on the lines from the first to the second blocker's.
    let words: Vec<&str> = first[start..second]
        .iter()
        .flat_map(|line| line.split_whitespace())
        .collect();
    assert_eq!(
        words.join(" "),
        "› 1. the VM guest's build is missing beside /Users/me/bin/pandra; build it with cargo xtask build-vm",
        "{first:#?}"
    );
    assert!(
        !first.join("\n").contains("pandra config set"),
        "{first:#?}"
    );
    // The pop-up's height: the heading's two lines, the first blocker's three and the second's
    // one, and the second's two lines of steps.
    assert_eq!(screen.height(60, &Styles::new(Coloring::Off)), 8);
    screen.handle(key(KeyCode::Char('2')));
    let selected = shown(&screen);
    assert!(
        selected
            .iter()
            .any(|line| line.contains("pandra config set defaults.backend host")),
        "{selected:#?}"
    );
}

#[test]
fn the_steps_show_whole_at_the_height_asked() {
    use pandra_protocol::{Issue, IssueCode, PlannedProblem, RemediationStep};

    use crate::screen::Screen;
    use crate::screens::blockers::{BlockersScreen, Check, Problems};
    use crate::style::Styles;

    let mut screen = BlockersScreen::new(Check::Run {
        reference: "plain".to_owned(),
    });
    screen.loaded(Ok(Box::new(Problems {
        problems: vec![PlannedProblem {
            issue: Issue {
                code: IssueCode::BackendUnsupported,
                message: "the vm backend is not here".to_owned(),
                details: None,
            },
            remediation: vec![RemediationStep {
                command: Some("pandra config set defaults.backend host".to_owned()),
                needs_user: false,
                description: "Run on the host".to_owned(),
            }],
        }],
        agent: pandra_ops::session::ResumedAgent {
            approve: "plain".to_owned(),
            configure: Some("plain".to_owned()),
        },
    })));
    let styles = Styles::new(Coloring::Off);
    let height = u16::try_from(screen.height(60, &styles)).expect("a small height");
    let shown = lines(&crate::testing::render_screen(
        &screen,
        60,
        height,
        Coloring::Off,
    ));
    assert!(
        shown
            .iter()
            .any(|line| line.contains("pandra config set defaults.backend host")),
        "{shown:#?}"
    );
}

#[test]
fn the_blockers_filter_shows_its_words_and_the_cursor() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let _harness = sandbox.harness();
    sandbox.project("needs", "\n[env.FIRST_VAR]\nrequired = true\n");
    let mut app = blocked(&sandbox, "needs");
    // The bottom line, and the cell under the cursor with the text left of it.
    let bottom = |app: &mut App| {
        let (buffer, cursor) = crate::testing::drawn_cursor(app, 100, 24);
        let line = lines(&buffer)[23].clone();
        (
            line,
            cursor.map(|cursor| crate::testing::at_cursor(&buffer, cursor)),
        )
    };
    type_text(&mut app, "/ab");
    app.key(key(KeyCode::Left));
    let (line, cursor) = bottom(&mut app);
    assert!(line.starts_with("filter: ab"), "{line}");
    assert_eq!(cursor, Some(("b".to_owned(), "filter: a".to_owned())));
    app.paste("c");
    assert!(bottom(&mut app).0.starts_with("filter: acb"));
    // Ctrl-U clears the words typed, as in any text, and pages nothing.
    app.key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('u'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    let line = bottom(&mut app).0;
    assert!(
        line.starts_with("filter:") && !line.contains("acb"),
        "{line}"
    );
    type_text(&mut app, "acb");
    app.key(key(KeyCode::Enter));
    let line = bottom(&mut app).0;
    assert!(line.starts_with("filter: acb · esc clear"), "{line}");
    // Typing has ended, so `?` opens the keys pop-up, which Escape closes.
    app.key(key(KeyCode::Char('?')));
    assert_eq!(
        app.stack.last().map(|top| top.screen.title().to_string()),
        Some("Keys".to_owned())
    );
    app.key(key(KeyCode::Esc));
    app.key(key(KeyCode::Esc));
    assert!(app.popup_open(), "Escape clears the filter first");
    assert!(!bottom(&mut app).0.starts_with("filter:"));
}

#[test]
fn the_check_takes_no_paging_key_but_pgup_and_pgdn() {
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    let sandbox = Sandbox::new();
    sandbox.config("");
    let _harness = sandbox.harness();
    sandbox.project(
        "needs",
        "\n[env.FIRST_VAR]\nrequired = true\n\n[env.SECOND_VAR]\nrequired = true\n",
    );
    let mut app = blocked(&sandbox, "needs");
    for letter in ['f', 'd'] {
        app.key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL));
        let rows = crate::testing::popup_lines(&mut app, 160, 40);
        assert!(
            rows.iter()
                .any(|row| row.starts_with("› 1. ") && row.contains("FIRST_VAR")),
            "ctrl+{letter} moved the selection: {rows:#?}"
        );
    }
}

/// A way to select a problem in the check's pop-up.
type Select = fn(&mut App);

#[test]
fn another_problems_steps_page_as_single_keys() {
    let sandbox = Sandbox::new();
    sandbox.config("");
    let _harness = sandbox.harness();
    // The second problem's steps wrap to about three pages of the steps' rows on 60 by 15.
    let long = format!("SECOND_{}", "LONG_".repeat(40));
    sandbox.project(
        "needs",
        &format!("\n[env.FIRST_VAR]\nrequired = true\n\n[env.{long}]\nrequired = true\n"),
    );
    // Each row selects the second problem its own way.
    let rows: [(&str, Select); 2] = [
        ("a_key", |app| {
            app.key(key(KeyCode::Down));
        }),
        ("a_pasted_filter", |app| {
            app.key(key(KeyCode::Char('/')));
            app.paste("SECOND");
        }),
    ];
    for (row, select) in rows {
        let mut app = blocked(&sandbox, "needs");
        crate::testing::popup_lines(&mut app, 60, 15);
        // The second problem, then past its steps' end and a page back, with no frame between.
        select(&mut app);
        for _ in 0..5 {
            app.key(key(KeyCode::PageDown));
        }
        app.key(key(KeyCode::PageUp));
        let lines = crate::testing::popup_lines(&mut app, 60, 15);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("› ") && line.contains("requires SECOND")),
            "{row}: the second problem: {lines:#?}"
        );
        assert!(
            !lines.iter().any(|line| line.ends_with("=...")),
            "{row}: a page above the steps' end: {lines:#?}"
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("set the environment variable")),
            "{row}: below the steps' top: {lines:#?}"
        );
    }
}
