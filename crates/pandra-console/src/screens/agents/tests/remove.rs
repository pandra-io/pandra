//! Removing an agent: its confirmation, the forced removal, and the refusals.

use super::*;

/// Answers yes to the removal's confirmation.
fn yes(app: &mut App) {
    crate::testing::confirm(app);
}

/// Chooses `Remove it anyway` from the question whether to force the removal.
fn force(app: &mut App) {
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
}

/// The console on the Agents panel with its row of `reference` selected.
fn on_agent(sandbox: &Sandbox, reference: &str) -> App {
    let mut app = sandbox.app(Coloring::On);
    crate::testing::focus_panel(&mut app, Section::Agents);
    crate::testing::select_row(&mut app, reference);
    app
}

/// The references and local names in the store.
fn stored_references(sandbox: &Sandbox) -> Vec<String> {
    crate::testing::block_on(pandra_ops::agent_ls(
        &sandbox.context(),
        pandra_ops::ListScope::Held,
    ))
    .expect("the agents")
    .agents
    .iter()
    .flat_map(|entry| &entry.references)
    .map(|held| held.reference.clone())
    .collect()
}

/// Removes the local name `plain`, which the sandbox's build of the project `plain` stored, so
/// that the package it holds has only the references a test gives it.
fn without_plain(sandbox: &Sandbox) {
    crate::testing::block_on(pandra_ops::agent_rm(
        &sandbox.context(),
        pandra_ops::AgentRemoveRequest {
            references: vec!["plain".to_owned()],
            force: pandra_ops::Force::No,
        },
    ))
    .expect("remove plain");
}

/// The project `plain` loaded as the local name `copy`, which alone holds its package, and
/// approved.
fn approved_copy(sandbox: &Sandbox) {
    let dir = sandbox.project("plain", "");
    sandbox.load(&dir, "copy");
    without_plain(sandbox);
    crate::testing::block_on(pandra_ops::agent_trust(
        &sandbox.context(),
        pandra_ops::TrustRequest {
            reference: "copy".to_owned(),
        },
    ))
    .expect("approve it");
}

#[test]
fn x_removes_an_agent_after_a_confirmation() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let mut app = on_agent(&sandbox, "copy");

    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert!(stored_references(&sandbox).contains(&"copy".to_owned()));

    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    yes(&mut app);
    crate::testing::wait_until(&mut app, |shown| {
        let notice = crate::testing::popup_text(shown);
        notice.contains("Removed copy 0.1.0 (package deleted)")
            && notice.contains("Removed the approval")
    });
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert!(
        !rows(&mut app).iter().any(|cells| cells[0] == "copy"),
        "{:?}",
        rows(&mut app)
    );
}

#[test]
fn a_removal_sessions_use_asks_again_and_forces() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    approved_copy(&sandbox);
    let status = sandbox
        .pandra(sandbox.root.path(), &["run", "copy", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = on_agent(&sandbox, "copy");
    let ask = |app: &mut App| {
        app.key(key(KeyCode::Char('x')));
        crate::testing::wait_until(app, |shown| shown.contains("Remove copy?"));
        yes(app);
        crate::testing::wait_until(app, |shown| shown.contains("Remove it anyway?"));
    };

    ask(&mut app);
    let shown = crate::testing::popup_text(&text(&drawn(&mut app, 160, 60)));
    assert!(
        shown.contains("remove it anyway; the package goes with its last session"),
        "{shown}"
    );
    // `Cancel`, selected at first.
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert!(!app.popup_open());
    assert!(stored_references(&sandbox).contains(&"copy".to_owned()));

    ask(&mut app);
    force(&mut app);
    // The package stays while its session does.
    crate::testing::wait_until(&mut app, |shown| {
        shown.contains("Removed copy 0.1.0") && !shown.contains("package deleted")
    });
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
}

#[test]
fn the_remove_pop_ups_filter_shows_its_words_and_the_cursor() {
    let sandbox = Sandbox::new();
    sandbox.harness();
    approved_copy(&sandbox);
    let status = sandbox
        .pandra(sandbox.root.path(), &["run", "copy", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let mut app = on_agent(&sandbox, "copy");
    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    yes(&mut app);
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove it anyway?"));
    crate::testing::type_text(&mut app, "/an");
    app.key(key(KeyCode::Left));
    let (buffer, cursor) = crate::testing::drawn_cursor(&mut app, 100, 24);
    let cursor = cursor.map(|cursor| crate::testing::at_cursor(&buffer, cursor));
    assert_eq!(cursor, Some(("n".to_owned(), "filter: a".to_owned())));
    app.paste("c");
    let (buffer, _) = crate::testing::drawn_cursor(&mut app, 100, 24);
    assert!(
        crate::testing::lines(&buffer)[23].starts_with("filter: acn"),
        "{:?}",
        crate::testing::lines(&buffer)[23]
    );
    app.key(ratatui::crossterm::event::KeyEvent::new(
        KeyCode::Char('u'),
        ratatui::crossterm::event::KeyModifiers::CONTROL,
    ));
    let (buffer, _) = crate::testing::drawn_cursor(&mut app, 100, 24);
    assert_eq!(crate::testing::lines(&buffer)[23], "filter:");
}

#[test]
fn a_forced_removal_names_every_reference() {
    let sandbox = Sandbox::new();
    // The installed reference and the local name `plain` of the sandbox's build hold one package.
    let artifact = crate::testing::artifact(&sandbox, "plain", "");
    let (_registry, _server, tagged) = crate::testing::serving(&artifact);
    let pinned = format!(
        "{}@{}",
        tagged.strip_suffix(":1.0.0").expect("a tag"),
        artifact.digest()
    );
    crate::testing::block_on(pandra_ops::pull(
        &sandbox.context(),
        pandra_ops::PullRequest {
            reference: pinned.clone(),
        },
    ))
    .expect("pull");
    let plain = "plain".to_owned();
    let mut app = on_agent(&sandbox, &pinned);

    ask_removal(&mut app);
    // A `y` held down, however long after the first answer its repeats come, then Enter: neither
    // forces the removal.
    crate::testing::confirm(&mut app);
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove it anyway?"));
    for _ in 0..3 {
        app.key(key(KeyCode::Char('y')));
    }
    idle(&mut app);
    assert!(
        text(&drawn(&mut app, 160, 60)).contains("Remove it anyway?"),
        "a repeat answered it"
    );
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert!(!app.popup_open());
    assert!(stored_references(&sandbox).contains(&pinned));
    // `Remove it anyway`, chosen, forces it.
    ask_removal(&mut app);
    yes(&mut app);
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove it anyway?"));
    force(&mut app);
    // Each reference it removed, the last with the package.
    crate::testing::wait_until(&mut app, |shown| {
        let notice: String = crate::testing::popup_text(shown)
            .split_whitespace()
            .collect();
        [&pinned, &plain]
            .iter()
            .all(|reference| notice.contains(&format!("Removed{reference}0.1.0")))
            && notice.matches("(packagedeleted)").count() == 1
    });
    let left = stored_references(&sandbox);
    assert!(
        !left.contains(&pinned) && !left.contains(&plain),
        "{left:?}"
    );
}

#[test]
fn x_on_the_local_project_says_so() {
    // Each row: the project's own row, built and failed to build.
    for broken in [false, true] {
        let sandbox = Sandbox::new();
        let here = sandbox.project("here", "");
        if broken {
            let definition = here.join("pandra.toml");
            let mut text_of = fs::read_to_string(&definition).expect("read pandra.toml");
            text_of.push_str("\nunknown-key = 1\n");
            fs::write(&definition, text_of).expect("write pandra.toml");
        }
        let mut app = opened_in(&sandbox, &here);
        crate::testing::focus_panel(&mut app, Section::Agents);
        assert_eq!(rows(&mut app)[0][1] == "error", broken);
        app.key(key(KeyCode::Char('x')));
        idle(&mut app);
        assert!(!app.popup_open(), "broken {broken}");
        let shown = lines(&drawn(&mut app, 160, 60));
        assert!(
            shown
                .last()
                .is_some_and(|line| line.starts_with("The local project is not in the store")),
            "broken {broken}: {shown:#?}"
        );
    }
}

#[test]
fn a_refusal_without_force_opens_the_error_pop_up() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let mut app = on_agent(&sandbox, "copy");
    // Removed from a shell after the panel read it: `agent remove` refuses it as not found.
    crate::testing::block_on(pandra_ops::agent_rm(
        &sandbox.context(),
        pandra_ops::AgentRemoveRequest {
            references: vec!["copy".to_owned()],
            force: pandra_ops::Force::No,
        },
    ))
    .expect("remove copy");

    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    crate::testing::confirm(&mut app);
    crate::testing::wait_until(&mut app, |shown| {
        shown.contains("┏Error") && !shown.contains("Remove it anyway?")
    });
}

/// A store record's refusal has a step of its own, so the console offers no forced removal.
#[test]
fn a_store_record_s_refusal_offers_no_forced_removal() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let mut app = on_agent(&sandbox, "copy");
    // The entry of `copy` becomes one of an older form after the panel read it.
    let names = sandbox.root.path().join("data/pandra/store/names.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&names).expect("read the names")).expect("JSON");
    record["names"]["copy"]["bound_at"] = serde_json::json!(5);
    fs::write(&names, serde_json::to_vec(&record).expect("JSON")).expect("write the names");

    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    yes(&mut app);
    crate::testing::wait_until(&mut app, |shown| {
        shown.contains("┏Error")
            && crate::testing::popup_text(shown).contains("pandra agent remove --force copy")
            && !shown.contains("Remove it anyway?")
    });
}

#[test]
fn a_partial_removal_lists_what_it_removed() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    // The approval's record, which the removal of the last name of its digest removes, is damaged:
    // the name goes, then the removal fails.
    let approvals = sandbox.root.path().join("data/pandra/approvals");
    let mut records = Vec::new();
    let mut dirs = vec![approvals];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("read the approvals") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                records.push(path);
            }
        }
    }
    let [record]: [std::path::PathBuf; 1] = records.try_into().expect("one approval record");
    fs::write(&record, "not json").expect("damage the record");
    let mut app = on_agent(&sandbox, "copy");

    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove copy?"));
    yes(&mut app);
    crate::testing::wait_until(&mut app, |shown| {
        shown.contains("┏Error")
            && crate::testing::popup_text(shown).contains("Removed copy 0.1.0 (package deleted)")
    });
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
}

/// The console with the question whether to force a removal open over it, after a refusal whose
/// message names `references`; its forced removal says `Removed them`.
fn asked_to_force(sandbox: &Sandbox, references: usize) -> App {
    let names: Vec<String> = (0..references)
        .map(|n| format!("ghcr.io/acme/a-long-repository-name:tag-{n:02}"))
        .collect();
    let context = crate::text::ErrorView {
        message: format!("the package is held by {}", names.join(", ")),
        problems: vec![
            "remove the package with every reference and local name that holds it".to_owned(),
        ],
        steps: Vec::new(),
        tone: crate::style::Tone::Plain,
    };
    let mut app = sandbox.app(Coloring::On);
    app.push(Box::new(super::super::choice::ChoiceScreen::force(
        &context,
        Box::new(|| {
            crate::jobs::Job::new(|_cx| async {
                Ok(crate::screens::confirm::Changed(Ok(
                    "Removed them".to_owned()
                )))
            })
        }),
        Box::new(|error| super::super::removal_error(error, &[])),
    )));
    app
}

#[test]
fn a_long_refusal_keeps_the_choices_in_sight() {
    let sandbox = Sandbox::new();
    let mut app = asked_to_force(&sandbox, 12);
    // The fewest columns the console draws on, at the rows the pop-up is laid out for.
    let shown = |app: &mut App| lines(&drawn(app, 60, 24)).join("\n");
    let selected = |app: &mut App, choice: &str| {
        crate::testing::cursor_line_at(app, 60, 24).is_some_and(|line| line.trim() == choice)
    };
    assert!(selected(&mut app, "Cancel"), "{}", shown(&mut app));
    let screen = shown(&mut app);
    for row in [
        "◆ Remove it anyway?",
        "│ the package is held by",
        "2. Remove it anyway",
    ] {
        assert!(screen.contains(row), "{row}: {screen}");
    }
    // The choice that forces is selected in sight, before Enter can choose it.
    app.key(key(KeyCode::Down));
    assert!(
        selected(&mut app, "Remove it anyway"),
        "{}",
        shown(&mut app)
    );
}

#[test]
fn a_click_selects_a_force_choice_and_a_second_chooses_it() {
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let sandbox = Sandbox::new();
    let mut app = asked_to_force(&sandbox, 1);
    let click = |app: &mut App| {
        let shown = lines(&drawn(app, 120, 40));
        let row = shown
            .iter()
            .position(|line| {
                line.contains("Remove it anyway") && !line.contains("Remove it anyway?")
            })
            .expect("the choice");
        let column = shown[row].find("Remove it anyway").expect("the choice");
        let column = u16::try_from(shown[row][..column].chars().count()).expect("a column");
        app.mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row: u16::try_from(row).expect("a row"),
            modifiers: KeyModifiers::NONE,
        });
        idle(app);
    };

    click(&mut app);
    assert!(app.popup_open(), "one click chose it");
    click(&mut app);
    crate::testing::wait_until(&mut app, |shown| shown.contains("Removed them"));
}

/// The settings `copy` has in the configuration: its own target.
const COPY_SETTINGS: &str =
    "[targets.work]\nharness = \"claude-code\"\n\n[agents.copy]\ntarget = \"work\"\n";

/// Presses `x` on the selected row and waits for the removal's question, past its check.
fn ask_removal(app: &mut App) -> String {
    app.key(key(KeyCode::Char('x')));
    crate::testing::wait_until(app, |shown| {
        let popup = crate::testing::popup_text(shown);
        popup.contains('?') && !popup.contains("Checking...")
    });
    crate::testing::popup_text(&text(&drawn(app, 160, 60)))
}

/// Chooses `Remove it and its settings` and waits for its save pop-up.
fn remove_with_its_settings(app: &mut App) {
    assert_eq!(
        crate::testing::cursor_line_at(app, 160, 60).as_deref(),
        Some("Cancel")
    );
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));
    crate::testing::wait_until(app, |shown| {
        let popup = crate::testing::popup_text(shown);
        popup.contains("Agent copy") && popup.contains("- target")
    });
}

#[test]
fn removal_offers_the_settings() {
    // Each row: the configuration, and whether the question offers the settings.
    let rows = [
        ("settings", COPY_SETTINGS, true),
        (
            "records alone",
            "[allowed-servers.copy.slack]\nurl = \"https://mcp.slack.com/mcp\"\n",
            true,
        ),
        (
            "another agent's settings",
            "[agents.other]\nenv.REGION = \"eu\"\n",
            false,
        ),
        ("no file", "", false),
    ];
    for (row, config, offered) in rows {
        let sandbox = Sandbox::new();
        approved_copy(&sandbox);
        sandbox.config(config);
        let mut app = on_agent(&sandbox, "copy");

        let shown = ask_removal(&mut app);

        assert!(shown.contains("Remove copy?"), "{row}: {shown}");
        assert_eq!(
            shown.contains("Remove it and its settings"),
            offered,
            "{row}: {shown}"
        );
    }
}

#[test]
fn remove_with_settings_removes_both() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let file = sandbox.config(COPY_SETTINGS);
    let mut app = on_agent(&sandbox, "copy");
    ask_removal(&mut app);
    remove_with_its_settings(&mut app);
    let shown = crate::testing::popup_text(&text(&drawn(&mut app, 160, 60)));
    // The agent's removal comes first among the commands.
    let removal = shown.find("pandra agent remove copy").expect("the removal");
    let unset = shown.find("config unset agents.copy").expect("the unset");
    assert!(removal < unset, "{shown}");

    app.key(key(KeyCode::Enter));

    crate::testing::wait_until(&mut app, |shown| shown.contains("Removed copy 0.1.0"));
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
    let text = fs::read_to_string(file).expect("read the configuration");
    assert!(!text.contains("[agents"), "{text}");
}

/// The console asking whether to force `Remove it and its settings` on `copy`, which a session
/// uses, and the configuration file that holds its settings.
fn purge_asked_to_force(sandbox: &Sandbox) -> (App, std::path::PathBuf) {
    sandbox.harness();
    approved_copy(sandbox);
    let status = sandbox
        .pandra(sandbox.root.path(), &["run", "copy", "--prompt", "hi"])
        .status()
        .expect("run the agent");
    assert!(status.success(), "the run");
    let file = sandbox.config(COPY_SETTINGS);
    let mut app = on_agent(sandbox, "copy");
    ask_removal(&mut app);
    remove_with_its_settings(&mut app);
    app.key(key(KeyCode::Enter));
    crate::testing::wait_until(&mut app, |shown| shown.contains("Remove it anyway?"));
    (app, file)
}

#[test]
fn a_declined_force_removes_nothing() {
    let sandbox = Sandbox::new();
    let (mut app, file) = purge_asked_to_force(&sandbox);

    // `Cancel`, selected at first.
    app.key(key(KeyCode::Enter));
    idle(&mut app);

    assert!(!app.popup_open());
    assert!(stored_references(&sandbox).contains(&"copy".to_owned()));
    assert_eq!(
        fs::read_to_string(file).expect("read the configuration"),
        COPY_SETTINGS
    );
}

#[test]
fn a_forced_removal_with_settings_removes_both() {
    let sandbox = Sandbox::new();
    let (mut app, file) = purge_asked_to_force(&sandbox);

    force(&mut app);

    crate::testing::wait_until(&mut app, |shown| shown.contains("Removed copy 0.1.0"));
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
    let text = fs::read_to_string(file).expect("read the configuration");
    assert!(!text.contains("[agents"), "{text}");
}

#[test]
fn a_file_changed_before_the_forced_retry_removes_nothing() {
    let sandbox = Sandbox::new();
    let (mut app, file) = purge_asked_to_force(&sandbox);
    let edited = format!("# edited\n{COPY_SETTINGS}");
    fs::write(&file, &edited).expect("edit the configuration");

    force(&mut app);

    crate::testing::wait_until(&mut app, |shown| {
        let popup = crate::testing::popup_text(shown);
        popup.contains(crate::screens::save::CHANGED) && popup.contains("- target")
    });
    assert!(stored_references(&sandbox).contains(&"copy".to_owned()));
    assert_eq!(
        fs::read_to_string(file).expect("read the configuration"),
        edited
    );
}

#[test]
fn a_file_changed_after_the_preview_removes_nothing() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let file = sandbox.config(COPY_SETTINGS);
    let mut app = on_agent(&sandbox, "copy");
    ask_removal(&mut app);
    remove_with_its_settings(&mut app);
    let edited = format!("# edited\n{COPY_SETTINGS}");
    fs::write(&file, &edited).expect("edit the configuration");

    app.key(key(KeyCode::Enter));

    crate::testing::wait_until(&mut app, |shown| {
        let popup = crate::testing::popup_text(shown);
        popup.contains(crate::screens::save::CHANGED) && popup.contains("- target")
    });
    assert!(stored_references(&sandbox).contains(&"copy".to_owned()));
    assert_eq!(
        fs::read_to_string(file).expect("read the configuration"),
        edited
    );
}

#[test]
fn a_preview_checked_again_reads_the_settings_again() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let file = sandbox.config(COPY_SETTINGS);
    let mut app = on_agent(&sandbox, "copy");
    ask_removal(&mut app);
    remove_with_its_settings(&mut app);
    // A record of the agent added after the preview, as `config mcp use` adds one.
    let edited = format!(
        "{COPY_SETTINGS}\n[allowed-servers.\"copy\".slack]\nurl = \"https://mcp.slack.com/mcp\"\n"
    );
    fs::write(&file, &edited).expect("edit the configuration");
    app.key(key(KeyCode::Enter));
    crate::testing::wait_until(&mut app, |shown| {
        let popup = crate::testing::popup_text(shown);
        popup.contains(crate::screens::save::CHANGED)
            && popup.contains("config unset allowed-servers.copy")
    });

    app.key(key(KeyCode::Enter));

    crate::testing::wait_until(&mut app, |shown| shown.contains("Removed copy 0.1.0"));
    let text = fs::read_to_string(file).expect("read the configuration");
    assert_eq!(text, "[targets.work]\nharness = \"claude-code\"\n");
}

#[test]
fn remove_it_leaves_the_settings_and_says_so() {
    let sandbox = Sandbox::new();
    approved_copy(&sandbox);
    let file = sandbox.config(COPY_SETTINGS);
    let mut app = on_agent(&sandbox, "copy");
    ask_removal(&mut app);

    app.key(key(KeyCode::Down));
    app.key(key(KeyCode::Enter));

    crate::testing::wait_until(&mut app, |shown| {
        let notice = crate::testing::popup_text(shown);
        notice.contains("Removed copy 0.1.0")
            && notice.contains("Its settings stay in config.toml.")
    });
    assert!(!stored_references(&sandbox).contains(&"copy".to_owned()));
    assert_eq!(
        fs::read_to_string(file).expect("read the configuration"),
        COPY_SETTINGS
    );
}
