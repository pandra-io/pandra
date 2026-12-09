//! The console on a terminal, changing the configuration: a target's field, a new target, and a
//! new secret from a picker.

use std::fs;

use crate::common::Sandbox;

use super::{OnTerminal, Stream, configure};

#[test]
fn u_typed_on_a_terminal_unsets_a_targets_effort() {
    let sandbox = Sandbox::new();
    configure(
        &sandbox,
        "[targets.work]\nharness = \"claude-code\"\neffort = \"max\"\n",
    );
    let file = sandbox.root.path().join("config/pandra/config.toml");
    let mut console = OnTerminal::start(
        &sandbox,
        &[],
        &[("TERM", "xterm-256color")],
        (Stream::Terminal, Stream::Terminal),
    );
    console.wait_for("┏[2] Agents");
    console.type_keys("3");
    console.wait_for("┏[3] Targets");
    console.wait_for("work");
    console.type_keys("\r");
    console.wait_for("Effort");
    console.wait_for("max");
    // Down past `Harness`, `Provider`, and `Model`, none of which holds a key, to `Effort`. The
    // terminal draws only the cells that changed, so the hint is waited for by its word.
    console.type_keys("jjj");
    console.wait_for("unset");
    console.type_keys("U");
    console.wait_for("targets.work.effort");
    console.type_keys("\r");
    // Once the save has ended, so that the pop-up no longer takes `q`.
    console.wait_for("Saved");
    assert_eq!(
        fs::read_to_string(&file).expect("read the configuration"),
        "[targets.work]\nharness = \"claude-code\"\n"
    );
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}

#[test]
fn a_key_queued_behind_a_zoom_acts_on_the_new_columns() {
    let sandbox = Sandbox::new();
    // `alpha` matches `beta` only through its model, which the half mode's column set shows and
    // the normal mode's does not.
    configure(
        &sandbox,
        "[targets.alpha]\nharness = \"claude-code\"\nmodel = \"beta-model\"\n\n\
         [targets.beta]\nharness = \"claude-code\"\n",
    );
    let size = (120, 40);
    let mut console = OnTerminal::start_sized(
        &sandbox,
        sandbox.root.path(),
        (&[], &[("TERM", "xterm-256color")]),
        (Stream::Terminal, Stream::Terminal),
        size,
    );
    console.wait_for("┏[2] Agents");
    console.type_keys("3");
    console.wait_for("┏[3] Targets");
    console.type_keys("+");
    console.wait_for("beta-model");
    console.type_keys("/beta\r");
    console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("alpha"))
            && rows.iter().any(|row| row.contains("filter: beta"))
    });
    // In one write, so both keys are taken before the next frame: `_` leaves the filter keeping
    // `beta` alone, which `x` then acts on.
    console.type_keys("_x");
    let rows = console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("Remove target"))
    });
    assert!(
        rows.iter().any(|row| row.contains("Remove target beta")),
        "{}",
        rows.join("\n")
    );
    console.type_keys("\x1b");
    console.wait_for_screen(size, |rows| {
        !rows.iter().any(|row| row.contains("Remove target"))
    });
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}

/// A server whose token is a secret input and whose tenant is a value.
const SLACK: &str = r#"
[mcp-servers.slack]
url = "https://mcp.slack.com/mcp"
headers.Authorization = "{token}"
headers.X-Tenant = "{tenant}"

[mcp-servers.slack.inputs.token]
secret = true
required = true

[mcp-servers.slack.inputs.tenant]
required = true
"#;

#[test]
fn the_owners_new_target_reads_question_first() {
    let sandbox = Sandbox::new();
    configure(&sandbox, "");
    let size = (120, 40);
    let mut console = OnTerminal::start_sized(
        &sandbox,
        sandbox.root.path(),
        (&[], &[("TERM", "xterm-256color")]),
        (Stream::Terminal, Stream::Terminal),
        size,
    );
    console.wait_for("Settings");
    // The Settings panel, its `Defaults` tab's first row, `target`, and its picker's one row,
    // `+ New target`, each key once what it acts on is shown, since keys that arrive together
    // are all taken before the next frame.
    console.type_keys("0");
    console.wait_for_screen(size, |rows| {
        rows.iter()
            .any(|row| row.contains("Pandra picks the harness"))
    });
    console.type_keys("\r");
    console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("esc back to Settings"))
    });
    console.type_keys("\r");
    console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("+ New target"))
    });
    console.type_keys("\r");
    let rows = console.wait_for_screen(size, |rows| {
        rows.iter()
            .any(|row| row.contains("◆ Which harness does it use?"))
    });
    let top = rows
        .iter()
        .position(|row| row.contains("┏New target━"))
        .unwrap_or_else(|| panic!("the title: {}", rows.join("\n")));
    assert!(
        rows[top + 1].contains("For  Default target"),
        "{}",
        rows.join("\n")
    );
    // The header's rule, then the question, then the list's first row.
    assert!(rows[top + 2].contains('┠'), "{}", rows.join("\n"));
    assert!(
        rows[top + 3].contains("◆ Which harness does it use?"),
        "{}",
        rows.join("\n")
    );
    assert!(rows[top + 4].contains("claude-code"), "{}", rows.join("\n"));
    let bottom = rows[top..]
        .iter()
        .position(|row| row.contains('┗'))
        .map_or(rows.len(), |at| top + at);
    assert!(
        !rows[top + 1..bottom]
            .iter()
            .any(|row| row.contains("New target")),
        "{}",
        rows.join("\n")
    );
    // Ctrl-C ends the walk, which shows the picker again; Escape closes it.
    console.type_keys("\x03");
    console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("┏Default target━"))
    });
    console.type_keys("\x1b");
    // Escape and a key typed at once read as Alt and the key.
    console.wait_for_screen(size, |rows| {
        !rows.iter().any(|row| row.contains("┏Default target━"))
    });
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}

#[test]
fn a_new_secret_from_a_picker_is_titled_for_it() {
    let sandbox = Sandbox::new();
    let project = sandbox.project("notifier");
    let pandra = |args: &[&str]| {
        let out = sandbox.pandra(&project, args, &[]);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            crate::common::text(&out.stderr)
        );
    };
    pandra(&["init"]);
    let definition = project.join("pandra.toml");
    let mut text = fs::read_to_string(&definition).expect("read pandra.toml");
    text.push_str(SLACK);
    fs::write(&definition, text).expect("write pandra.toml");
    pandra(&["build", "--name", "notifier"]);
    configure(
        &sandbox,
        "[secrets.tok]\nenv = \"TOK\"\n\n[mcp.own]\ninputs.token = { secret = \"tok\" }\ninputs.tenant = \"T2\"\n\n[agents.notifier]\nmcp.slack = \"own\"\n",
    );
    let size = (120, 40);
    let mut console = OnTerminal::start_sized(
        &sandbox,
        sandbox.root.path(),
        (&[], &[("TERM", "xterm-256color")]),
        (Stream::Terminal, Stream::Terminal),
        size,
    );
    console.wait_for("token");
    // The agent's tree, then its seventh row, `token`, and its picker's `+ New secret`.
    console.type_keys("2\r");
    console.type_keys(&"\x1b[A".repeat(30));
    console.type_keys(&"\x1b[B".repeat(6));
    console.type_keys(" ");
    console.wait_for_screen(size, |rows| {
        rows.iter().any(|row| row.contains("+ New secret"))
    });
    console.type_keys("\x1b[B\r");
    // The question and a field row below it, which can arrive in a later read than the question.
    let rows = console.wait_for_screen(size, |rows| {
        rows.iter()
            .position(|row| row.contains("Secret name"))
            .is_some_and(|asked| rows[asked..].iter().any(|row| row.contains("│ ›")))
    });
    let top = rows
        .iter()
        .position(|row| row.contains("┏New secret━"))
        .unwrap_or_else(|| panic!("the title: {}", rows.join("\n")));
    assert!(
        rows[top + 1].contains("For  MCP configuration own"),
        "{}",
        rows.join("\n")
    );
    let asked = rows
        .iter()
        .position(|row| row.contains("◆ Secret name"))
        .unwrap_or_else(|| panic!("the question: {}", rows.join("\n")));
    assert!(rows[asked + 1].contains("│ ›"), "{}", rows.join("\n"));
    console.type_keys("\x03");
    console.type_keys("q");
    let (code, shown) = console.wait_exit();
    assert_eq!(code, Some(0), "{shown:?}");
}
