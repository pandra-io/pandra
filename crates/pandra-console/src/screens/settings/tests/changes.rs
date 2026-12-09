//! What Enter and `U` on the `Defaults` tab's rows change, through the save pop-up.

use super::*;

/// The console on the `Defaults` tab's row `label`, the main pane focused, with color.
fn on_row(sandbox: &Sandbox, label: &str) -> App {
    let at = DefaultsRow::all(&read_in(sandbox))
        .iter()
        .position(|row| row.label().trim() == label)
        .unwrap_or_else(|| panic!("no row {label}"));
    let mut app = sandbox.app(Coloring::On);
    focus_panel(&mut app, Section::Settings);
    open_main(&mut app);
    for _ in 0..at {
        app.key(key(KeyCode::Down));
    }
    app
}

/// The keys of `[defaults]` as the Settings panel reads them in `sandbox`.
fn read_in(sandbox: &Sandbox) -> Defaults {
    let document = block_on(config_show(&sandbox.context())).expect("config show");
    defaults_of(&document)
}

/// The bottom line of the console drawn on 160 by 60.
fn bottom(app: &mut App) -> String {
    lines(&drawn(app, 160, 60)).pop().expect("a bottom line")
}

/// What a test does at a form's field once it shows.
enum Step {
    /// Moves the list's cursor to the row whose first word is the text, then Enter.
    Pick(&'static str),
    /// Moves the list's cursor to the row that holds the text anywhere, then Enter.
    Choose(&'static str),
    /// Replaces the field's text, then Enter; an empty text keeps the field's text.
    Type(&'static str),
    /// Empties the field, then Enter.
    Clear,
    /// Toggles each row holding one of the texts with Space, then Enter.
    Toggle(&'static [&'static str]),
}

/// Moves the cursor of the list asked to the row holding `row`.
fn cursor_to(app: &mut App, row: &str) {
    for _ in 0..30 {
        // A list of several choices marks each row with its box.
        let first = cursor_line(app).and_then(|line| {
            let line = line.trim();
            let line = ["[ ] ", "[x] "]
                .iter()
                .find_map(|mark| line.strip_prefix(mark))
                .unwrap_or(line);
            line.split_whitespace().next().map(str::to_owned)
        });
        if first.as_deref() == Some(row) {
            return;
        }
        app.key(key(KeyCode::Down));
    }
    panic!("no row {row}: {}", text(&drawn(app, 160, 60)));
}

/// Takes `steps`, each once the form shows a field.
fn take(app: &mut App, steps: &[Step]) {
    for step in steps {
        wait_until(app, |shown| shown.contains('◆'));
        match step {
            Step::Pick(row) => {
                cursor_to(app, row);
                app.key(key(KeyCode::Enter));
            }
            Step::Choose(text) => {
                for _ in 0..30 {
                    if cursor_line(app).is_some_and(|line| line.contains(text)) {
                        break;
                    }
                    app.key(key(KeyCode::Down));
                }
                app.key(key(KeyCode::Enter));
            }
            Step::Type(text) => answer_field(app, text),
            Step::Clear => {
                app.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
                app.key(key(KeyCode::Enter));
            }
            Step::Toggle(rows) => {
                for row in *rows {
                    for _ in 0..10 {
                        app.key(key(KeyCode::Up));
                    }
                    cursor_to(app, row);
                    app.key(key(KeyCode::Char(' ')));
                }
                app.key(key(KeyCode::Enter));
            }
        }
    }
}

/// Waits for the save pop-up to show `command`, then saves.
fn save(app: &mut App, command: &str) {
    wait_until(app, |shown| {
        shown.contains("The same change from a shell") && popup_text(shown).contains(command)
    });
    app.key(key(KeyCode::Enter));
    settle(app);
    idle(app);
}

/// A row of [`enter_saves_a_default`]: its name, the file, the tab's row, the steps, the command,
/// and the file after.
type Saved = (
    &'static str,
    &'static str,
    &'static str,
    &'static [Step],
    &'static str,
    &'static str,
);

#[test]
fn enter_saves_a_default() {
    let variable = "[defaults.env]\nA = \"1\"\n";
    let rows: [Saved; 11] = [
        (
            "backend",
            "",
            "backend",
            &[Step::Pick("vm")],
            "pandra config set defaults.backend vm",
            "[defaults]\nbackend = \"vm\"\n",
        ),
        (
            "permission_mode",
            "",
            "permission-mode",
            &[Step::Pick("bypass")],
            "pandra config set defaults.permission-mode bypass",
            "[defaults]\npermission-mode = \"bypass\"\n",
        ),
        (
            "hooks",
            "",
            "hooks",
            &[Step::Pick("false")],
            "pandra config set defaults.hooks false",
            "[defaults]\nhooks = false\n",
        ),
        (
            "env",
            "",
            "env",
            &[Step::Type("HTTPS_PROXY"), Step::Type("http://p")],
            "pandra config set defaults.env.HTTPS_PROXY http://p",
            "[defaults.env]\nHTTPS_PROXY = \"http://p\"\n",
        ),
        (
            "env_empty",
            "",
            "env",
            &[Step::Type("EMPTY"), Step::Clear],
            "pandra config set defaults.env.EMPTY ''",
            "[defaults.env]\nEMPTY = \"\"\n",
        ),
        (
            "variable",
            variable,
            "A",
            &[Step::Type("2")],
            "pandra config set defaults.env.A 2",
            "[defaults.env]\nA = \"2\"\n",
        ),
        (
            "variable_emptied",
            variable,
            "A",
            &[Step::Clear],
            "pandra config unset defaults.env.A",
            "",
        ),
        (
            "preload_skills_emptied",
            "[defaults]\npreload-skills = [\"decide\"]\n",
            "preload-skills",
            &[Step::Clear],
            "pandra config unset defaults.preload-skills",
            "",
        ),
        // The list opens with the sources the file holds checked, and saves them in its order.
        (
            "instruction_sources",
            "[defaults]\ninstruction-sources = [\"home\"]\n",
            "instruction-sources",
            &[Step::Toggle(&["pandra"])],
            "pandra config set defaults.instruction-sources '[\"pandra\", \"home\"]'",
            "[defaults]\ninstruction-sources = [\"pandra\", \"home\"]\n",
        ),
        (
            "skill_sources",
            "[defaults]\nskill-sources = [\"home\"]\n",
            "skill-sources",
            &[Step::Toggle(&["home"])],
            "pandra config set defaults.skill-sources '[]'",
            "[defaults]\nskill-sources = []\n",
        ),
        (
            "preload_skills",
            "",
            "preload-skills",
            &[Step::Type("[\"decide\"]")],
            "pandra config set defaults.preload-skills '[\"decide\"]'",
            "[defaults]\npreload-skills = [\"decide\"]\n",
        ),
    ];
    for (name, config, label, steps, command, saved) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(config);
        let mut app = on_row(&sandbox, label);
        app.key(key(KeyCode::Enter));
        take(&mut app, steps);
        save(&mut app, command);
        assert_eq!(file(&sandbox), saved, "{name}");
    }
}

#[test]
fn enter_twice_keeps_a_value() {
    let skills: Vec<String> = (0..8)
        .map(|n| format!("review-the-change-for-securit{n}"))
        .collect();
    let quoted: Vec<String> = skills.iter().map(|skill| format!("\"{skill}\"")).collect();
    let config = format!(
        "[defaults]\npreload-skills = [{}]\n\n[defaults.env]\nPATTERN = 'a\\b'\nJSON = '{{\"k\":1}}'\nLONG = \"{}\"\nLONGER = \"{}\"\nEMPTY = \"\"\n",
        quoted.join(", "),
        long_value(),
        "b".repeat(1_200),
    );
    let mut more_skills = skills;
    more_skills.push("z".to_owned());
    // Each row: the tab's row, the keys that add to its field's end, and its value after.
    let rows: [(&str, &[KeyCode], Vec<String>); 6] = [
        ("PATTERN", &[KeyCode::Char('Z')], vec!["a\\bZ".to_owned()]),
        ("JSON", &[KeyCode::Char('Z')], vec!["{\"k\":1}Z".to_owned()]),
        (
            "LONG",
            &[KeyCode::Char('Z')],
            vec![format!("{}Z", long_value())],
        ),
        (
            "LONGER",
            &[KeyCode::Char('Z')],
            vec![format!("{}Z", "b".repeat(1_200))],
        ),
        ("EMPTY", &[KeyCode::Char('Z')], vec!["Z".to_owned()]),
        (
            "preload-skills",
            &[
                KeyCode::Left,
                KeyCode::Char(','),
                KeyCode::Char(' '),
                KeyCode::Char('"'),
                KeyCode::Char('z'),
                KeyCode::Char('"'),
            ],
            more_skills,
        ),
    ];
    for (label, added, after) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(&config);
        let mut app = on_row(&sandbox, label);
        // Enter, then Enter in the field: nothing to save, and the file as it was.
        app.key(key(KeyCode::Enter));
        take(&mut app, &[Step::Type("")]);
        idle(&mut app);
        assert!(app.stack.is_empty(), "{label}: a pop-up stayed open");
        assert_eq!(file(&sandbox), config, "{label}");
        // The field starts with the value as the file holds it, whole.
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| shown.contains('◆'));
        for code in added {
            app.key(key(*code));
        }
        app.key(key(KeyCode::Enter));
        // A whole long value pushes the command below the pop-up's fold, so wait for its title.
        wait_until(&mut app, |shown| popup_text(shown).contains("Changes to"));
        app.key(key(KeyCode::Enter));
        settle(&mut app);
        idle(&mut app);
        let defaults = read(Some(&file(&sandbox)));
        let read_back = match label {
            "preload-skills" => defaults.preload_skills.value,
            name => defaults.env.get(name).cloned().into_iter().collect(),
        };
        assert_eq!(read_back, after, "{label}");
    }
}

#[test]
fn u_unsets_a_defaults_key() {
    // Each row: its name, the file, the tab's row, the command, and the file after the save.
    let rows = [
        (
            "target",
            format!("{WORK}\n[defaults]\ntarget = \"work\"\nbackend = \"vm\"\n"),
            "target",
            "pandra config unset defaults.target",
            format!("{WORK}\n[defaults]\nbackend = \"vm\"\n"),
        ),
        (
            "backend",
            "[defaults]\nbackend = \"vm\"\nhooks = false\n".to_owned(),
            "backend",
            "pandra config unset defaults.backend",
            "[defaults]\nhooks = false\n".to_owned(),
        ),
        (
            "env",
            "[defaults]\nhooks = false\n\n[defaults.env]\nA = \"1\"\nB = \"2\"\n".to_owned(),
            "env",
            "pandra config unset defaults.env",
            "[defaults]\nhooks = false\n".to_owned(),
        ),
        (
            "env_inline",
            "[defaults]\nhooks = false\nenv = { A = \"1\", B = \"2\" }\n".to_owned(),
            "env",
            "pandra config unset defaults.env",
            "[defaults]\nhooks = false\n".to_owned(),
        ),
        (
            "variable",
            "[defaults.env]\nA = \"1\"\nB = \"2\"\n".to_owned(),
            "A",
            "pandra config unset defaults.env.A",
            "[defaults.env]\nB = \"2\"\n".to_owned(),
        ),
    ];
    for (name, config, label, command, saved) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(&config);
        let mut app = on_row(&sandbox, label);
        app.key(key(KeyCode::Char('U')));
        save(&mut app, command);
        assert_eq!(file(&sandbox), saved, "{name}");
    }
    // The target's row then reads as none is set.
    let sandbox = Sandbox::new();
    sandbox.config(&format!("{WORK}\n[defaults]\ntarget = \"work\"\n"));
    let mut app = on_row(&sandbox, "target");
    app.key(key(KeyCode::Char('U')));
    save(&mut app, "pandra config unset defaults.target");
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.contains("target               none (Pandra picks the harness)")),
        "{:#?}",
        main_lines(&mut app)
    );
}

#[test]
fn u_on_a_built_in_row_says_nothing_to_unset() {
    let many: Vec<String> = (0..101).map(|n| format!("V{n:03} = \"x\"")).collect();
    let many = format!("[defaults.env]\n{}\n", many.join("\n"));
    // Each row: its name, the file, and the tab's row.
    let rows = [
        ("built_in", "", "backend"),
        ("no_variables", "", "env"),
        ("more_variables", many.as_str(), "… 1 more variable"),
    ];
    for (name, config, label) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(config);
        let mut app = on_row(&sandbox, label);
        let line = bottom(&mut app);
        assert!(!line.contains("U unset"), "{name}: {line}");
        app.key(key(KeyCode::Char('U')));
        idle(&mut app);
        assert!(
            bottom(&mut app).starts_with("Nothing to unset"),
            "{name}: {}",
            bottom(&mut app)
        );
        assert!(app.stack.is_empty(), "{name}: a pop-up opened");
        assert_eq!(file(&sandbox), config, "{name}");
    }
}

#[test]
fn a_refused_list_writes_nothing() {
    let sandbox = Sandbox::new();
    let config = "[defaults]\nbackend = \"vm\"\n";
    sandbox.config(config);
    let mut app = on_row(&sandbox, "preload-skills");
    app.key(key(KeyCode::Enter));
    take(&mut app, &[Step::Type("decide")]);
    wait_until(&mut app, |shown| {
        popup_text(shown).contains("a TOML list of strings")
    });
    assert_eq!(file(&sandbox), config);
}

#[test]
fn the_target_row_links_and_picks() {
    let home = "[targets.home]\nharness = \"claude-code\"\n";
    let sandbox = Sandbox::new();
    sandbox.config(&format!("{WORK}\n{home}\n[defaults]\ntarget = \"home\"\n"));
    let mut app = on_row(&sandbox, "target");
    assert!(underlined(&mut app, "target", "home"));
    assert!(!underlined(&mut app, "target", "target"));
    // Enter opens the target, and Escape comes back to the row.
    app.key(key(KeyCode::Enter));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Targets);
    assert_eq!(
        app.panes
            .panel(Section::Targets)
            .screen
            .item()
            .map(|item| item.id()),
        Some(ItemId::Part(PartKind::Target, "home".to_owned()))
    );
    app.key(key(KeyCode::Esc));
    idle(&mut app);
    assert_eq!(app.panes.followed(), Section::Settings);
    assert_eq!(
        app.panes.main().and_then(|main| main.screen.copied()),
        Some("home".to_owned())
    );
    // Space opens the picker.
    app.key(key(KeyCode::Char(' ')));
    take(&mut app, &[Step::Pick("work")]);
    save(&mut app, "pandra config target use work");
    assert_eq!(
        file(&sandbox),
        format!("{WORK}\n{home}\n[defaults]\ntarget = \"work\"\n")
    );

    // On `none`, Enter opens the picker.
    let sandbox = Sandbox::new();
    sandbox.config(WORK);
    let mut app = on_row(&sandbox, "target");
    app.key(key(KeyCode::Enter));
    take(&mut app, &[Step::Pick("work")]);
    save(&mut app, "pandra config target use work");
    assert_eq!(
        file(&sandbox),
        format!("[defaults]\ntarget = \"work\"\n\n{WORK}")
    );
}

#[test]
fn no_config_refuses_a_default() {
    let mut sandbox = Sandbox::new();
    let config = "[defaults]\nbackend = \"vm\"\n";
    sandbox.config(config);
    sandbox.no_config();
    let mut app = on_row(&sandbox, "backend");
    assert!(
        main_lines(&mut app)
            .iter()
            .any(|line| line.contains("backend              host (built-in)")),
        "{:#?}",
        main_lines(&mut app)
    );
    app.key(key(KeyCode::Enter));
    take(&mut app, &[Step::Pick("vm")]);
    wait_until(&mut app, |shown| popup_text(shown).contains("--no-config"));
    assert_eq!(file(&sandbox), config);
}

#[test]
fn the_bottom_line_names_each_rows_keys() {
    let many: Vec<String> = (0..101).map(|n| format!("V{n:03} = \"x\"")).collect();
    let many = format!("[defaults.env]\n{}\n", many.join("\n"));
    let set = format!("{WORK}\n[defaults]\ntarget = \"work\"\nbackend = \"vm\"\n");
    // Each row: its name, the file, the tab's row, and the keys the bottom line gives first.
    let rows = [
        (
            "target_set",
            set.as_str(),
            "target",
            "enter open · space change · U unset · ",
        ),
        (
            "target_none",
            "",
            "target",
            "enter change · space change · ",
        ),
        ("env", "", "env", "enter add · "),
        (
            "backend_set",
            set.as_str(),
            "backend",
            "enter change · U unset · ",
        ),
        (
            "more_variables",
            many.as_str(),
            "… 1 more variable",
            "tab next panel",
        ),
    ];
    for (name, config, label, keys) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(config);
        let mut app = on_row(&sandbox, label);
        let line = bottom(&mut app);
        assert!(
            line.starts_with(&format!("esc back to Settings · {keys}")),
            "{name}: {line}"
        );
    }
}

#[test]
fn an_answer_that_changes_nothing_saves_nothing() {
    // Each row: its name, the file, the tab's row, the key that opens the editor, and the steps.
    let rows: [(&str, String, &str, KeyCode, &[Step]); 5] = [
        (
            "backend",
            "[defaults]\nbackend = \"vm\"\n".to_owned(),
            "backend",
            KeyCode::Enter,
            &[Step::Pick("vm")],
        ),
        (
            "sources",
            "[defaults]\ninstruction-sources = [\"pandra\"]\n".to_owned(),
            "instruction-sources",
            KeyCode::Enter,
            &[Step::Toggle(&[])],
        ),
        // The file's order is not the list's, and the same checks still change nothing.
        (
            "sources_in_another_order",
            "[defaults]\ninstruction-sources = [\"home\", \"pandra\"]\n".to_owned(),
            "instruction-sources",
            KeyCode::Enter,
            &[Step::Toggle(&[])],
        ),
        (
            "target",
            format!("{WORK}\n[defaults]\ntarget = \"work\"\n"),
            "target",
            KeyCode::Char(' '),
            &[Step::Pick("work")],
        ),
        // A built-in value has no key for its emptied field to take back.
        (
            "preload_skills_built_in_emptied",
            String::new(),
            "preload-skills",
            KeyCode::Enter,
            &[Step::Clear],
        ),
    ];
    for (name, config, label, opens, steps) in rows {
        let sandbox = Sandbox::new();
        sandbox.config(&config);
        let mut app = on_row(&sandbox, label);
        app.key(key(opens));
        take(&mut app, steps);
        idle(&mut app);
        assert!(app.stack.is_empty(), "{name}: a pop-up stayed open");
        assert_eq!(file(&sandbox), config, "{name}");
    }
    // A built-in value chosen as it is still sets the key.
    let sandbox = Sandbox::new();
    let mut app = on_row(&sandbox, "backend");
    app.key(key(KeyCode::Enter));
    take(&mut app, &[Step::Pick("host")]);
    save(&mut app, "pandra config set defaults.backend host");
    assert_eq!(
        file(&sandbox),
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[defaults]\nbackend = \"host\"\n"
    );
}

#[test]
fn a_defaults_pop_up_does_not_repeat_its_title() {
    // Each row: the tab's row, the pop-up's title, and its first row.
    let rows = [
        ("target", "Default target", "◆ Target"),
        ("backend", "backend", "◆ Value"),
        ("permission-mode", "permission-mode", "◆ Value"),
        ("hooks", "hooks", "◆ Value"),
        ("instruction-sources", "instruction-sources", "◆ Sources"),
        ("skill-sources", "skill-sources", "◆ Sources"),
        ("preload-skills", "preload-skills", "◆ Value"),
    ];
    for (label, title, first) in rows {
        let sandbox = Sandbox::new();
        let mut app = on_row(&sandbox, label);
        app.key(key(KeyCode::Enter));
        wait_until(&mut app, |shown| shown.contains('◆'));
        let shown = lines(&drawn(&mut app, 160, 60));
        let at = shown
            .iter()
            .position(|line| line.contains('◆'))
            .expect("a question");
        // The border's title, then the question on the first row inside.
        assert!(
            shown[at - 1].contains(&format!("┏{title}━")),
            "{label}: {shown:#?}"
        );
        assert!(
            shown[at].contains(&format!("┃ {first} ")),
            "{label}: {shown:#?}"
        );
    }
}

/// From the `target` row on `none` to the save pop-up of a new target `claude-code` made the
/// default.
fn new_default_target(app: &mut App) {
    app.key(key(KeyCode::Enter));
    take(app, &[Step::Choose("+ New target")]);
    crate::testing::walk(
        app,
        &[
            ("◆ Which harness", crate::testing::Do::Pick("claude-code")),
            (
                "◆ How does it log in?",
                crate::testing::Do::Pick("own login"),
            ),
            ("◆ Model", crate::testing::Do::Pick("claude-code's default")),
            ("◆ Effort", crate::testing::Do::Pick("The model's default")),
            ("◆ Target name", crate::testing::Do::Type("")),
        ],
    );
    wait_until(app, |shown| {
        let text = popup_text(shown);
        text.contains("pandra config target set claude-code --harness claude-code")
            && text.contains("pandra config target use claude-code")
    });
}

#[test]
fn a_new_target_becomes_the_default_in_one_save() {
    let sandbox = Sandbox::new();
    let _claude = sandbox.harness();
    let mut app = on_row(&sandbox, "target");
    new_default_target(&mut app);
    assert!(
        !popup_text(&text(&drawn(&mut app, 160, 60))).contains("--agent"),
        "the default, not an agent's"
    );
    app.key(key(KeyCode::Enter));
    settle(&mut app);
    idle(&mut app);
    let defaults = read_in(&sandbox);
    assert_eq!(defaults.target.as_deref(), Some("claude-code"));
    assert!(
        file(&sandbox).contains("[targets.claude-code]"),
        "{}",
        file(&sandbox)
    );

    // Escape before the save writes neither.
    let sandbox = Sandbox::new();
    let _claude = sandbox.harness();
    let mut app = on_row(&sandbox, "target");
    new_default_target(&mut app);
    for _ in 0..30 {
        if app.stack.is_empty() {
            break;
        }
        app.key(key(KeyCode::Esc));
    }
    assert!(app.stack.is_empty(), "the pop-ups closed");
    assert!(
        !sandbox
            .root
            .path()
            .join("config/pandra/config.toml")
            .exists()
    );
}
