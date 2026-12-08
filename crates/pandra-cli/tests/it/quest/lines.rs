//! A quest's lines file: what it holds of the quest's stderr in every output form, and the line
//! that names where a quest's work or workspace stays.

use std::collections::BTreeSet;
use std::fs;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::thread;

use pandra_test_support::Step;

use super::work::work_line_id;
use super::{fixture, quest, scenario, with_guild};
use crate::common::text;
use crate::detach::terminal::open_terminal;
use crate::runs::RunFixture;

/// The directories of the quests in the sandbox's data directory.
pub(super) fn quest_dirs(fixture: &RunFixture) -> BTreeSet<PathBuf> {
    let quests = fixture.sandbox.root.path().join("data/pandra/quests");
    fs::read_dir(quests).map_or_else(
        |_| BTreeSet::new(),
        |entries| {
            entries
                .map(|entry| entry.expect("a quest's directory").path())
                .collect()
        },
    )
}

/// The lines file of the one quest whose directory is not among `before`.
fn new_lines(fixture: &RunFixture, before: &BTreeSet<PathBuf>) -> String {
    fs::read_to_string(new_dir(fixture, before).join("lines.log")).expect("the quest's lines")
}

/// The directory of the one quest whose directory is not among `before`.
pub(super) fn new_dir(fixture: &RunFixture, before: &BTreeSet<PathBuf>) -> PathBuf {
    let after = quest_dirs(fixture);
    let new: Vec<&PathBuf> = after.difference(before).collect();
    let [dir] = new.as_slice() else {
        panic!("one new quest: {new:?}");
    };
    (*dir).clone()
}

/// What `stderr` printed before the quest's ID, once `lines`, the quest's lines file, is checked
/// to be `stderr`'s first line followed by the end of `stderr` from the ID on.
fn before_the_id<'s>(stderr: &'s str, lines: &str) -> &'s str {
    let (first, from_id) = lines.split_once('\n').expect("a first line");
    assert!(stderr.starts_with(&format!("{first}\n")), "{lines}");
    stderr
        .strip_suffix(from_id)
        .unwrap_or_else(|| panic!("{stderr} ends with {from_id}"))
}

/// Runs `pandra` with `args` in the guild's directory, and returns its output and the lines
/// file of the quest it carried out.
pub(super) fn quest_and_lines(fixture: &RunFixture, args: &[&str]) -> (Output, String) {
    let before = quest_dirs(fixture);
    let out = quest(fixture, args);
    (out, new_lines(fixture, &before))
}

/// Runs `pandra` with `args` in the guild's directory with a terminal as its standard error, and
/// returns its exit code, what the terminal showed, and the lines file of the quest it carried
/// out.
pub(super) fn quest_on_terminal(
    fixture: &RunFixture,
    args: &[&str],
) -> (Option<i32>, String, String) {
    let before = quest_dirs(fixture);
    let (emulator, own_end, _) = open_terminal();
    let shown = thread::spawn(move || {
        let mut shown = Vec::new();
        // The read fails once every program has closed the terminal; what it read stays.
        let _ = fs::File::from(emulator).read_to_end(&mut shown);
        shown
    });
    let path = fixture.sandbox.root.path().join("bin");
    let mut command = fixture.sandbox.command(
        fixture.sandbox.root.path(),
        args,
        &[("PATH", path.to_str().expect("UTF-8"))],
    );
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(own_end)
        .status()
        .expect("run pandra");
    drop(command);
    let shown = shown.join().expect("the terminal's reader");
    (
        status.code(),
        String::from_utf8_lossy(&shown).into_owned(),
        new_lines(fixture, &before),
    )
}

#[test]
fn a_quest_s_lines_are_its_plain_stderr_from_its_id_in_every_output_form() {
    let fixture = fixture();
    let args = ["quest", "run", "change", "--prompt", "Add a flag."];

    let (plain, lines) = quest_and_lines(&fixture, &args);
    let (quiet, quiet_lines) = quest_and_lines(&fixture, &[&args[..], &["-q"]].concat());
    let (streamed, streamed_lines) = quest_and_lines(&fixture, &[&args[..], &["--json"]].concat());
    let (code, shown, terminal_lines) = quest_on_terminal(&fixture, &args);

    let stderr = text(&plain.stderr);
    assert_eq!(plain.status.code(), Some(0), "{stderr}");
    // What comes before the quest's ID is not in its file, but for its first line: the members.
    assert_eq!(
        before_the_id(&stderr, &lines),
        "change: 2 steps, 1 check (pandra-guild.toml)\n  writer   claude-code  (harness)  reviewer\n  checker  claude-code  (harness)  reviewer\n\n",
        "{lines}"
    );
    assert_eq!(quiet.status.code(), Some(0), "{}", text(&quiet.stderr));
    assert_eq!(
        streamed.status.code(),
        Some(0),
        "{}",
        text(&streamed.stderr)
    );
    assert_eq!(code, Some(0), "{shown}");
    // On the terminal, the field goes under the run's progress lines.
    assert!(shown.contains("[note]   Session:  "), "{shown}");
    for other in [&quiet_lines, &streamed_lines, &terminal_lines] {
        assert_eq!(fixture.normalize(other), fixture.normalize(&lines));
    }
    // Neither a step's answer nor the quest's.
    for answer in ["Draft.", "Fixed.", "Released."] {
        assert!(!lines.contains(answer), "{answer} in {lines}");
    }
}

#[test]
fn a_command_s_lines_are_in_its_quest_s_lines() {
    let fixture = fixture();

    let (plain, lines) = quest_and_lines(&fixture, &["quest", "run", "say", "--prompt", "x"]);
    let (_, quiet_lines) =
        quest_and_lines(&fixture, &["quest", "run", "say", "--prompt", "x", "-q"]);

    assert_eq!(plain.status.code(), Some(0), "{}", text(&plain.stderr));
    assert_eq!(
        lines,
        "say: 1 step, 0 checks (pandra-guild.toml)\n[s] $ echo \"one\" two\n\u{1e}[s] one two\n\u{1e}[s] three\n"
    );
    assert_eq!(quiet_lines, lines);
}

#[test]
fn quest_logs_shows_the_rounds_and_full_shows_what_quest_run_printed() {
    let fixture = fixture();
    let before = quest_dirs(&fixture);
    let run = quest(&fixture, &["quest", "run", "paired", "--prompt", "x"]);
    let stderr = text(&run.stderr);
    assert_eq!(run.status.code(), Some(0), "{stderr}");
    let dir = new_dir(&fixture, &before);
    let id = dir
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a UTF-8 ID");

    let rounds = text(&quest(&fixture, &["quest", "logs", id]).stdout);
    let full = text(&quest(&fixture, &["quest", "logs", "--full", id]).stdout);

    let verdict = "[implement / a] changes requested (exit status 1)";
    let lines: Vec<&str> = rounds.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == verdict)
        .unwrap_or_else(|| panic!("the verdict in {rounds}"));
    assert!(
        lines.get(at + 1).is_some_and(|line| line.starts_with("  ")),
        "{rounds}"
    );
    for command in ["[implement / a] a1", "[implement / b] b1"] {
        assert!(!lines.contains(&command), "{command} in {rounds}");
    }
    let first = "paired: 1 step, 2 checks (pandra-guild.toml)\n";
    let preamble = format!("{first}  writer  claude-code  (harness)  reviewer\n\n");
    let after = stderr
        .strip_prefix(&preamble)
        .unwrap_or_else(|| panic!("{stderr} starts with the preamble"));
    assert_eq!(full, format!("{first}{after}{}", text(&run.stdout)));
    assert!(!full.contains(&format!("{verdict}\n  ")), "{full}");
}

#[test]
fn a_failed_quest_s_lines_end_with_where_its_work_stays() {
    let fixture = fixture();
    let root = fs::canonicalize(fixture.sandbox.root.path()).expect("canonical");
    let root = root.to_str().expect("UTF-8");
    let args = ["quest", "run", "strict", "--prompt", "x"];

    let (plain, lines) = quest_and_lines(&fixture, &args);
    let (_, quiet_lines) = quest_and_lines(&fixture, &[&args[..], &["-q"]].concat());
    let (_, streamed_lines) = quest_and_lines(&fixture, &[&args[..], &["--json"]].concat());

    let stderr = text(&plain.stderr);
    assert_eq!(plain.status.code(), Some(1), "{stderr}");
    before_the_id(&stderr, &lines);
    let ids =
        [&lines, &quiet_lines, &streamed_lines].map(|lines| work_line_id(lines, root, "strict"));
    let dirs: Vec<String> = quest_dirs(&fixture)
        .iter()
        .map(|dir| dir.file_name().expect("a name").to_string_lossy()[..12].to_owned())
        .collect();
    for id in &ids {
        assert!(dirs.contains(id), "{id} in {dirs:?}");
    }
}

#[test]
fn a_quest_that_kept_a_workspace_names_it_last_in_its_lines() {
    let mut scenario = scenario();
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    let fixture = with_guild(&scenario);
    let args = [
        "quest",
        "run",
        "triage",
        "--prompt",
        "x",
        "--workspace",
        "new",
    ];

    let (plain, lines) = quest_and_lines(&fixture, &args);

    let stderr = text(&plain.stderr);
    assert_eq!(plain.status.code(), Some(0), "{stderr}");
    before_the_id(&stderr, &lines);
    let last = lines.lines().last().unwrap_or_default();
    assert!(last.starts_with("Workspace:  "), "{lines}");
}
