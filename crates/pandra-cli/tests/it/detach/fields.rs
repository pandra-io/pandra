//! What a run prints of its session, its skills, and its workspace when it runs detached, or on
//! a terminal, which a helper child of the test binary gives the command as `detach` describes.

use std::fs;
use std::process::Stdio;
use std::time::Duration;

use pandra_test_support::{Scenario, Step};
use serde_json::Value;

use super::terminal::{Terminal, wait_for_shown};
use super::{helper_root, is_helper, owner, run_helper, stderr_log};
use crate::common::text;
use crate::runs::{RunFixture, loading};

/// What the renderer writes to show the cursor again.
const SHOW_CURSOR: &str = "\u{1b}[?25h";

#[test]
fn on_a_terminal_the_session_field_and_then_the_id_end_what_the_command_shows() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));

    run_helper(&fixture, "fields::shows_the_id");

    let id = fixture.session_id();
    let root = fixture.sandbox.root.path();
    let shown = fs::read_to_string(root.join("shown")).expect("the helper kept the terminal");
    let mut lines = shown.rsplit("\r\n");
    assert_eq!(lines.next(), Some(""), "ends with a newline: {shown:?}");
    assert_eq!(lines.next(), Some(id.as_str()), "{shown:?}");
    // Two spaces in, under the line of the phase that the session ends. The renderer shows the
    // cursor again when it settles a phase it drew animated, an escape that moves no text, so
    // the line starts with it whenever the ticker drew a frame first.
    assert_eq!(
        lines
            .next()
            .map(|line| line.trim_start_matches(SHOW_CURSOR)),
        Some(format!("  Session:  {} (reviewer)", &id[..12]).as_str()),
        "{shown:?}"
    );
    let phase = lines.next().expect("a line before the session field");
    assert!(phase.contains("Prepared"), "{shown:?}");
    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn on_a_terminal_without_progress_the_session_field_starts_its_line() {
    let fixture = RunFixture::new(&Scenario::answer("ok"));

    run_helper(&fixture, "fields::shows_no_progress");

    let id = fixture.session_id();
    let shown = fs::read_to_string(fixture.sandbox.root.path().join("shown"))
        .expect("the helper kept the terminal");
    assert_eq!(
        shown,
        format!("Session:  {} (reviewer)\r\nok\r\n", &id[..12])
    );
}

#[test]
#[ignore = "runs only as a child of on_a_terminal_without_progress_the_session_field_starts_its_line"]
fn shows_no_progress() {
    if !is_helper("fields::shows_no_progress") {
        return;
    }
    let root = helper_root();
    let terminal = Terminal::take();
    let status = terminal
        .command(
            &root,
            &["run", ".", "--headless", "--no-progress", "--prompt", "hi"],
        )
        .stdout(terminal.copy())
        .status()
        .expect("run the command");
    assert!(status.success(), "{status}");
    let shown = wait_for_shown(&terminal.shown, &["ok\r\n"]);
    // The command was the last to write to the terminal; anything after the answer is here by now.
    let after = terminal.shown.recv_timeout(Duration::from_millis(200));
    assert!(after.is_err(), "{after:?} after {shown:?}");
    fs::write(root.join("shown"), shown).expect("keep what the terminal showed");
    println!("ok");
}

/// The fake harness of the TUI tests: it leaves a file in its workspace and exits.
fn tui_scenario() -> Scenario {
    Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![
            Step::WriteFile {
                path: "notes.md".to_owned(),
                contents: "Reviewed.\n".to_owned(),
            },
            Step::Exit(0),
        ],
    }
    .with_transcript()
}

/// A TUI run on a terminal draws its progress until its harness takes the terminal, with its
/// session field under the phase lines; the fields that end it start their lines, and the
/// resume command comes last.
#[test]
fn on_a_terminal_a_tui_run_shows_its_progress_until_the_harness_starts() {
    let fixture = RunFixture::new(&tui_scenario());

    run_helper(&fixture, "fields::shows_the_tui_end");

    let session = &fixture.sessions()[0];
    let workspace = session["workspace"].as_str().expect("a workspace");
    let id = session["session_id"].as_str().expect("an ID");
    let shown = fs::read_to_string(fixture.sandbox.root.path().join("shown"))
        .expect("the helper kept the terminal");
    // Two spaces in, under the line of the phase that the session ends.
    let field = format!("  Session:  {} (reviewer)\r\n", &id[..12]);
    let prepared = shown
        .find(" Prepared ")
        .unwrap_or_else(|| panic!("{shown:?}"));
    assert!(shown[prepared..].contains(&field), "{shown:?}");
    // The harness's start settles as the harness takes the terminal, and nothing is drawn after
    // it: what follows is the fields that end the run, at the start of their lines.
    let started = shown
        .find(" Started claude-code ")
        .expect("the start's line");
    let (_, after) = shown[started..].split_once("\r\n").expect("a whole line");
    assert_eq!(
        after.trim_start_matches(SHOW_CURSOR),
        format!(
            "Workspace:  {workspace}\r\n\
             To resume this session:\r\n  pandra resume {id} --tui\r\n"
        ),
        "{shown:?}"
    );
}

#[test]
#[ignore = "runs only as a child of the TUI tests on a terminal"]
fn shows_the_tui_end() {
    if !is_helper("fields::shows_the_tui_end") {
        return;
    }
    let root = helper_root();
    let terminal = Terminal::take();
    // The options a test adds, one on each line.
    let added = fs::read_to_string(root.join("added")).unwrap_or_default();
    let mut args = vec!["run", ".", "--tui", "--workspace", "new"];
    args.extend(added.lines());
    let status = terminal
        .command(&root, &args)
        .stdout(terminal.copy())
        .status()
        .expect("run the command");
    assert!(status.success(), "{status}");
    // The step that resumes the session ends what the command shows; a warning's steps before it
    // can end with `--tui` too.
    let shown = wait_for_shown(&terminal.shown, &["To resume this session:", " --tui\r\n"]);
    // The command was the last to write to the terminal; anything after its end is here by now.
    let after = terminal.shown.recv_timeout(Duration::from_millis(200));
    assert!(after.is_err(), "{after:?} after {shown:?}");
    fs::write(root.join("shown"), shown).expect("keep what the terminal showed");
    println!("ok");
}

#[test]
fn on_a_terminal_a_tui_run_without_progress_draws_none() {
    let fixture = RunFixture::new(&tui_scenario());
    let root = fixture.sandbox.root.path();
    for added in ["--no-progress", "-q"] {
        fs::write(root.join("added"), added).expect("name the option");

        run_helper(&fixture, "fields::shows_the_tui_end");

        let shown = fs::read_to_string(root.join("shown")).expect("the helper kept the terminal");
        assert!(!shown.contains("Prepar"), "{added}: {shown:?}");
    }
}

/// A TUI run in whose session the user signed in with a Console account, which the user's own
/// Claude Code lacks, warns once the harness has given the terminal back, before the step that
/// resumes the session.
// Only on Linux does Claude Code keep a sign-in made in a TUI run in the session's `.claude.json`.
#[cfg(target_os = "linux")]
#[test]
fn on_a_terminal_a_sign_in_in_a_tui_run_warns_between_the_harness_and_the_resume_step() {
    let signs_in = Scenario {
        version: "2.1.285 (Claude Code)".to_owned(),
        steps: vec![
            Step::WriteFile {
                path: "${env:CLAUDE_CONFIG_DIR}/.claude.json".to_owned(),
                contents: r#"{"primaryApiKey":"sk-ant-api03-session"}"#.to_owned(),
            },
            Step::Stderr("FAKE-TUI: signed in with a Console account".to_owned()),
            Step::Exit(0),
        ],
    }
    .with_transcript();
    let fixture = RunFixture::new(&signs_in);
    let root = fixture.sandbox.root.path();
    // Without colors, so the warning's label reads as text.
    fs::write(root.join("added"), "--color\nnever").expect("name the option");

    run_helper(&fixture, "fields::shows_the_tui_end");

    let shown = fs::read_to_string(root.join("shown")).expect("the helper kept the terminal");
    let at = |text: &str| {
        shown
            .find(text)
            .unwrap_or_else(|| panic!("no {text:?}: {shown:?}"))
    };
    let harness = at("FAKE-TUI: signed in with a Console account");
    let warning =
        at("warning: the Claude Code sign-in made in this session holds only for this session");
    let resume = at("To resume this session:");
    assert!(harness < warning && warning < resume, "{shown:?}");
}

/// A detached run's stderr file names the workspace its agent left files in, as a run's stderr
/// does, and not with `-q`.
#[test]
fn the_stderr_file_names_the_workspace_but_not_with_quiet() {
    let rows: [(&str, &[&str], bool); 2] = [("plain", &[], true), ("-q", &["-q"], false)];
    for (name, extra, named) in rows {
        let mut scenario = Scenario::answer("ok");
        scenario.steps.insert(
            0,
            Step::WriteFile {
                path: "notes.md".to_owned(),
                contents: "Reviewed.\n".to_owned(),
            },
        );
        let fixture = RunFixture::new(&scenario);
        let mut options = vec!["--workspace", "new"];
        options.extend_from_slice(extra);

        // The owner itself, whose exit follows its last write to the stderr file; `session wait`
        // can return before it.
        let out = fixture
            .command(owner(&options))
            .output()
            .expect("run the owner");
        assert_eq!(out.status.code(), Some(0), "{name}: {}", text(&out.stderr));
        let id = fixture.session_id();

        let workspace = fixture.sessions()[0]["workspace"]
            .as_str()
            .expect("a workspace")
            .to_owned();
        let log = fs::read_to_string(stderr_log(fixture.sandbox.root.path(), &id))
            .expect("read the stderr file");
        assert_eq!(
            log.contains(&format!("Workspace:  {workspace}\n")),
            named,
            "{name}: {log:?}"
        );
    }
}

#[test]
#[ignore = "runs only as a child of on_a_terminal_the_session_field_and_then_the_id_end_what_the_command_shows"]
fn shows_the_id() {
    if !is_helper("fields::shows_the_id") {
        return;
    }
    let root = helper_root();
    let terminal = Terminal::take();
    let status = terminal
        .command(&root, &["run", ".", "--detach", "--prompt", "hi"])
        .stdout(terminal.copy())
        .status()
        .expect("run the command");
    assert!(status.success(), "{status}");
    let listed = terminal
        .command(&root, &["ps", "-a", "--json"])
        .stdout(Stdio::piped())
        .output()
        .expect("list the sessions");
    let listed: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let id = listed["sessions"][0]["session_id"]
        .as_str()
        .expect("one session");
    let line = format!("{id}\r\n");
    let shown = wait_for_shown(&terminal.shown, &[&line]);
    // The command was the last to write to the terminal; anything after the ID is here by now.
    let after = terminal.shown.recv_timeout(Duration::from_millis(200));
    assert!(after.is_err(), "{after:?} after {shown:?}");
    fs::write(root.join("shown"), shown).expect("keep what the terminal showed");
    println!("ok");
}

/// `session wait` prints the skills fields of the run after the run's answer, as the run
/// printed it at its end, and not with `-q`.
#[test]
fn wait_prints_the_skills_fields() {
    let fixture = RunFixture::new(&loading(
        Scenario::answer("ok"),
        "review",
        "2999-01-01T00:00:00.000Z",
    ));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();

    let waited = fixture.pandra(["session", "wait", &id]);
    let quiet = fixture.pandra(["session", "wait", "-q", &id]);

    assert_eq!(waited.status.code(), Some(0), "{}", text(&waited.stderr));
    assert_eq!(text(&waited.stdout), "ok\n");
    assert_eq!(text(&waited.stderr), "Skills loaded:  review\n");
    assert_eq!(quiet.status.code(), Some(0), "{}", text(&quiet.stderr));
    assert_eq!(text(&quiet.stdout), "ok\n");
    assert_eq!(text(&quiet.stderr), "", "-q");
}
