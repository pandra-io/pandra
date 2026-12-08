//! Where a quest's work stays: the line that ends a quest that did not complete, and the
//! workspace field of a quest that created its workspace, from `quest run` and `quest wait`.

use std::fs;

use pandra_test_support::{Scenario, Step};
use serde_json::Value;

use super::{fixture, quest, scenario, with_guild};
use crate::common::text;

#[test]
fn a_quest_with_no_session_left_names_only_the_workspace_it_created() {
    let fixture = fixture();

    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "failing",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
    );

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(4), "{stderr}");
    let line = stderr.lines().last().unwrap_or_default();
    let work = stays_in(line).unwrap_or_else(|| panic!("{stderr}"));
    assert!(work.is_dir(), "{stderr}");
    let id = work
        .file_name()
        .and_then(|name| name.to_str())
        .expect("the quest's short ID");
    let waited = quest(&fixture, &["quest", "wait", id]);
    let waited_stderr = text(&waited.stderr);
    assert_eq!(waited.status.code(), Some(4), "{waited_stderr}");
    assert_eq!(waited_stderr.lines().last(), Some(line), "{waited_stderr}");
}

#[test]
fn a_quest_names_the_workspace_it_created_and_left_files_in_unless_quiet() {
    let fixture = fixture();

    let shown = quest(
        &fixture,
        &[
            "quest",
            "run",
            "made",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
    );
    let quiet = quest(
        &fixture,
        &[
            "-q",
            "quest",
            "run",
            "made",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
    );

    let stderr = text(&shown.stderr);
    assert_eq!(shown.status.code(), Some(0), "{stderr}");
    let workspace = stderr
        .lines()
        .last()
        .and_then(|line| line.strip_prefix("Workspace:  "))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        std::path::Path::new(workspace).join("made.txt").is_file(),
        "{stderr}"
    );
    let quiet_stderr = text(&quiet.stderr);
    assert_eq!(quiet.status.code(), Some(0), "{quiet_stderr}");
    assert!(
        !quiet_stderr
            .lines()
            .any(|line| line.starts_with("Workspace:")),
        "{quiet_stderr}"
    );
}

/// Where the work line `line` of a quest with no session left says its work stays, once it names
/// the command that resumes the quest by the workspace's name, its short ID.
fn stays_in(line: &str) -> Option<&std::path::Path> {
    let (path, id) = line
        .strip_prefix("The work stays in ")?
        .strip_suffix("` carries the quest on from where it stopped.")?
        .split_once(", and `pandra quest resume ")?;
    let path = std::path::Path::new(path);
    (path.file_name()?.to_str()? == id).then_some(path)
}

/// The short ID in the line that ends the stderr of a quest `quest` that did not complete, whose
/// work stays in `work`, after checking that the line names the command that resumes it.
pub(super) fn work_line_id(stderr: &str, work: &str, quest: &str) -> String {
    let line = stderr.lines().last().unwrap_or_default();
    let id = line
        .rsplit_once(&format!(
            "; `pandra guild ps -a` lists its sessions as {quest} "
        ))
        .and_then(|(_, id)| id.strip_suffix('.'))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{stderr}"
    );
    assert!(
        line.starts_with(&format!(
            "The work stays in {work}, and `pandra quest resume {id}` carries the quest on from where it stopped; "
        )),
        "{stderr}"
    );
    id.to_owned()
}

#[test]
fn a_failed_quest_says_where_its_work_stays() {
    let fixture = fixture();
    let root = fs::canonicalize(fixture.sandbox.root.path()).expect("canonical");
    let root = root.to_str().expect("UTF-8");

    let refused = quest(&fixture, &["quest", "run", "strict", "--prompt", "x"]);
    let quiet = quest(&fixture, &["-q", "quest", "run", "strict", "--prompt", "x"]);
    let streamed = quest(
        &fixture,
        &["quest", "run", "strict", "--prompt", "x", "--json"],
    );
    let listed = quest(&fixture, &["guild", "ps", "-a", "--json"]);

    let stderr = text(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{stderr}");
    // The findings are still printed, without the sentence the work line replaced.
    assert!(
        stderr.contains("  code asked for:\n    P1 Rename x.\n"),
        "{stderr}"
    );
    assert!(!stderr.contains("pandra ps -a"), "{stderr}");
    let ids = [
        work_line_id(&stderr, root, "strict"),
        work_line_id(&text(&quiet.stderr), root, "strict"),
    ];
    assert!(
        !text(&streamed.stderr).contains("The work stays"),
        "{}",
        text(&streamed.stderr)
    );
    // Each line names its own quest, as `guild ps` lists it.
    let document: Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    let mut quests: Vec<String> = document["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .map(|entry| entry["quest"]["id"].as_str().expect("a quest ID")[..12].to_owned())
        .collect();
    quests.sort();
    quests.dedup();
    assert_eq!(quests.len(), 3, "{document}");
    for id in &ids {
        assert!(quests.contains(id), "{id} in {document}");
    }
    assert_ne!(ids[0], ids[1]);
}

/// A first step whose harness exits before it created a conversation leaves no session, so the
/// line names only the workspace the quest created.
#[test]
fn a_first_step_without_a_conversation_names_only_the_workspace() {
    let fixture = with_guild(&Scenario {
        steps: vec![Step::Exit(5)],
        ..scenario()
    });

    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "broken",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
    );

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "{stderr}");
    let line = stderr.lines().last().unwrap_or_default();
    let work = stays_in(line).unwrap_or_else(|| panic!("{stderr}"));
    assert!(work.is_dir(), "{stderr}");
}

#[test]
fn a_generated_workspace_s_work_line_replaces_the_workspace_line() {
    let mut scenario = scenario();
    scenario.steps.insert(
        0,
        Step::WriteFile {
            path: "notes.md".to_owned(),
            contents: "findings".to_owned(),
        },
    );
    let fixture = with_guild(&scenario);

    let out = quest(
        &fixture,
        &[
            "quest",
            "run",
            "broken",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
    );

    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    let line = stderr.lines().last().unwrap_or_default();
    let work = line
        .strip_prefix("The work stays in ")
        .and_then(|rest| rest.split_once(", and `"))
        .map_or_else(|| panic!("{stderr}"), |(work, _)| work);
    work_line_id(&stderr, work, "broken");
    assert_eq!(
        fs::read_to_string(std::path::Path::new(work).join("notes.md")).expect("the work"),
        "findings"
    );
    assert!(
        !stderr.lines().any(|line| line.starts_with("Workspace:")),
        "{stderr}"
    );
}

/// A quest whose member's step works before a step that fails until a file `gate` is in the
/// quest's workspace.
const CONFIGURED: &str = r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"

[[steps]]
name = "wait"
run = "test -e gate"
"#;

#[test]
fn the_printed_resume_command_runs() {
    let fixture = super::resume::with_quests(&[("configured", CONFIGURED)]);
    let root = fixture.sandbox.root.path();
    // The harness is only where this configuration file says, so the default one finds none.
    let elsewhere = root.join("elsewhere");
    fs::create_dir(&elsewhere).expect("a directory of its own");
    pandra_test_support::HarnessFixture::install(&elsewhere, &scenario());
    fs::remove_file(root.join("bin/claude")).expect("take the harness off PATH");
    let config = root.join("quest-config.toml");
    fs::write(
        &config,
        format!(
            "[harnesses.claude-code]\npath = \"{}\"\n",
            elsewhere.join("claude").display()
        ),
    )
    .expect("the configuration file");
    let config = config.to_str().expect("UTF-8");

    let failed = quest(
        &fixture,
        &[
            "--config-file",
            config,
            "quest",
            "run",
            "configured",
            "--prompt",
            "x",
        ],
    );
    let stderr = text(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    let line = stderr.lines().last().unwrap_or_default();
    let command = line
        .split_once(", and `")
        .and_then(|(_, rest)| rest.split_once("` carries the quest on"))
        .map_or_else(|| panic!("{stderr}"), |(command, _)| command);
    let words: Vec<&str> = command.split(' ').collect();
    assert_eq!(words.first(), Some(&"pandra"), "{stderr}");
    fs::write(root.join("gate"), "").expect("open the gate");

    let resumed = quest(&fixture, &words[1..]);

    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{command}: {}",
        text(&resumed.stderr)
    );
}

#[test]
fn a_work_line_read_outside_the_guild_names_where_to_resume() {
    let fixture = super::resume::with_quests(&[("configured", CONFIGURED)]);
    let root = fixture.sandbox.root.path();
    // A workspace of its own, so the guild's directory is not the directory the work stays in.
    let id = super::resume::carried_out(
        &fixture,
        &[
            "quest",
            "run",
            "configured",
            "--prompt",
            "x",
            "--workspace",
            "new",
        ],
        1,
    );
    let outside = pandra_test_support::TempDir::new();
    let path = root.join("bin");
    let path = path.to_str().expect("UTF-8");

    let waited = fixture.sandbox.pandra(
        outside.path(),
        ["quest", "wait", id.as_str()],
        &[("PATH", path)],
    );

    let stderr = text(&waited.stderr);
    let line = stderr.lines().last().unwrap_or_default();
    let (workspace, rest) = line
        .strip_prefix("The work stays in ")
        .and_then(|rest| rest.split_once(", and `"))
        .unwrap_or_else(|| panic!("{stderr}"));
    let (command, dir) = rest
        .split_once("` in ")
        .and_then(|(command, rest)| Some((command, rest.split_once(" carries the quest on")?.0)))
        .unwrap_or_else(|| panic!("{stderr}"));
    let words: Vec<&str> = command.split(' ').collect();
    assert_eq!(words.first(), Some(&"pandra"), "{stderr}");
    fs::write(std::path::Path::new(workspace).join("gate"), "").expect("open the gate");

    let resumed = fixture
        .sandbox
        .pandra(std::path::Path::new(dir), &words[1..], &[("PATH", path)]);

    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{command} in {dir}: {}",
        text(&resumed.stderr)
    );
}
