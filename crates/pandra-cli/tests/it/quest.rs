//! `pandra quest run`, end to end through the binary with the fake harness: the event stream,
//! the human output with its labels, verdicts, send-backs, and where `next` sends the quest, and the exit codes.

use std::fs;
use std::path::Path;
use std::process::Output;

use pandra_test_support::{
    HarnessFixture, Reply, Scenario, Step, one_command_step, one_step, one_step_with_prompt,
    write_quest,
};
use serde_json::{Value, json};

use crate::common::{schema, text, with_stdin};
use crate::runs::{RunFixture, insert_before, stream};

mod asks;
mod detached;
mod inspect;
mod lines;
mod list;
mod profile;
mod remove;
mod resume;
mod stream;
mod work;

/// The first line of the message that sends a step back.
const SENT_BACK: &str = "These checks asked for changes.";

/// A quest `change`: `implement`, checked by `code`, then `note`; and a quest `triage`, whose
/// step ends it by its output. `with_guild` writes the quests of [`SCRIPTS`] and `broken` beside
/// them.
const QUESTS: &[(&str, &str)] = &[
    (
        "change",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "code", member = "checker", prompt = "Review: ${{ steps.previous.output }}" }]

[[steps]]
name = "note"
member = "writer"
prompt = "Note: ${{ steps.previous.output }}"
"#,
    ),
    (
        "strict",
        r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "code", member = "checker", prompt = "Strict: ${{ steps.previous.output }}" }]
"#,
    ),
    (
        "triage",
        r#"[[steps]]
name = "triage"
member = "writer"
output-schema = "route.json"
prompt = "Triage: ${{ quest.prompt }}"
next = [
  { when = { output.route = "end" }, to = "end" },
  { when = { output.route = "plan" }, to = "plan" },
  { when = { output.route = "fail" }, to = "fail" },
]

[[steps]]
name = "plan"
member = "writer"
"#,
    ),
    (
        "tested",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "tests", run = "test -f approved || { echo nope; : > approved; exit 1; }" }]
"#,
    ),
    (
        "never",
        r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "tests", run = "echo out\nexit 1" }]
"#,
    ),
    (
        "paired",
        r#"[[steps]]
name = "implement"
member = "writer"
prompt = "Implement: ${{ quest.prompt }}"
checks = [
  { name = "a", run = 'test -f a-ok || { printf "a1\na2\na3\na4\n"; : > a-ok; exit 1; }' },
  { name = "b", run = "echo b1; echo b2" },
]
"#,
    ),
    (
        "reviewed",
        r#"[[steps]]
name = "implement"
member = "writer"
max-retries = 0
prompt = "Implement: ${{ quest.prompt }}"
checks = [{ name = "review", member = "checker", output-schema = "review.json", prompt = "Custom: ${{ steps.previous.output }}" }]
"#,
    ),
];

/// Quests of one command step `s`, each a quest's name and the step's script.
const SCRIPTS: &[(&str, &str)] = &[
    (
        "say",
        "#!/bin/bash\nset -euo pipefail\n\necho \"one\" \\\n  two\necho three\n",
    ),
    (
        "only-true",
        "#!/bin/bash\nset -e\n# Says why the next line runs.\n  # indented\ntrue\n",
    ),
    ("boilerplate", "#!/bin/bash\nset -e\n# only a comment\n"),
    // The script itself holds a control character.
    ("escape", "printf 'say \"hi\" \\033[31m\\n' # \u{1b}[2J"),
    ("stdin", "cat"),
    ("failing", "echo bad\nexit 4"),
    ("made", "echo made > made.txt"),
    (
        "committed",
        "echo work > work.txt && git add work.txt && git -c user.name=t -c user.email=t@example.com commit -qm work",
    ),
];

/// The example of the quest specification's check schemas.
const REVIEW: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["approved", "findings", "feedback"],
  "properties": {
    "approved": {"type": "boolean"},
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["priority", "message", "rule", "fix"],
        "properties": {
          "priority": {"type": "integer", "enum": [0, 1, 2, 3]},
          "message": {"type": "string"},
          "rule": {"type": "string"},
          "fix": {"type": "string"}
        }
      }
    },
    "feedback": {"type": "array", "items": {"type": "string"}}
  }
}"#;

fn approved() -> Reply {
    Reply::Structured(json!({
        "approved": true,
        "findings": [{ "priority": 3, "message": "Nit." }],
        "notes": "",
    }))
}

fn refused() -> Reply {
    Reply::Structured(json!({
        "approved": false,
        "findings": [{ "priority": 1, "message": "Rename x." }],
        "notes": "",
    }))
}

/// A sandbox whose guild has the `path` members `writer` and `checker`, both the fixture's
/// project, and [`QUESTS`], with the fake Claude Code answering each prompt.
fn fixture() -> RunFixture {
    with_guild(&scenario())
}

/// The fake Claude Code's answer to each prompt of [`QUESTS`].
fn scenario() -> Scenario {
    let text = |text: &str| Reply::Text(text.to_owned());
    Scenario::choosing(&[
        (SENT_BACK, text("Fixed.")),
        ("Implement: ", text("Draft.")),
        ("Review: Draft.", refused()),
        ("Review: Fixed.", approved()),
        ("Strict: ", refused()),
        (
            "Custom: ",
            Reply::Structured(json!({
                "approved": false,
                "findings": [{"priority": 1, "message": "Rename x.", "rule": "naming-rule", "fix": "Call it count."}],
                "feedback": ["The prompt named no file."],
            })),
        ),
        ("Note: ", text("Released.")),
        (
            "Triage: Plan.",
            Reply::Structured(json!({ "route": "plan" })),
        ),
        (
            "Triage: Fail.",
            Reply::Structured(json!({ "route": "fail" })),
        ),
        ("Triage: ", Reply::Structured(json!({ "route": "end" }))),
        (r#"{"route":"plan"}"#, text("Planned.")),
        (
            "Break: ",
            Reply::Fail {
                subtype: "error_during_execution".to_owned(),
                text: "Broken.".to_owned(),
                exit: 3,
            },
        ),
    ])
}

/// Links `program`, found on the test's `PATH`, into the `bin` of the sandbox whose root is `root`.
fn link_program(root: &Path, program: &str) {
    let found = std::env::split_paths(&std::env::var_os("PATH").expect("a PATH"))
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{program} on PATH"));
    std::os::unix::fs::symlink(found, root.join("bin").join(program)).expect("link it");
}

/// A sandbox with the guild of [`fixture`], whose fake Claude Code plays `scenario`.
fn with_guild(scenario: &Scenario) -> RunFixture {
    let fixture = RunFixture::new(scenario);
    let root = fixture.sandbox.root.path();
    // The commands' `bash` and `cat`, beside the fake harness.
    for program in ["bash", "cat"] {
        link_program(root, program);
    }
    let mut guild =
        "[members.checker]\npath = \"reviewer\"\n\n[members.writer]\npath = \"reviewer\"\n"
            .to_owned();
    let mut add = |name: &str, text: &str| {
        guild.push('\n');
        guild.push_str(&write_quest(root, name, text));
    };
    for (name, text) in QUESTS {
        add(name, text);
    }
    add(
        "broken",
        &one_step_with_prompt("implement", "writer", "Break: ${{ quest.prompt }}"),
    );
    for (name, script) in SCRIPTS {
        add(name, &one_command_step("s", script));
    }
    fs::write(root.join("pandra-guild.toml"), guild).expect("write the guild file");
    fs::write(
        root.join("quests/triage/route.json"),
        r#"{"type":"object","properties":{"route":{"type":"string"}}}"#,
    )
    .expect("write the schema");
    fs::write(root.join("quests/reviewed/review.json"), REVIEW).expect("write the check schema");
    fixture
}

/// Runs `pandra` in the guild's directory.
fn quest(fixture: &RunFixture, args: &[&str]) -> Output {
    let path = fixture.sandbox.root.path().join("bin");
    let path = path.to_str().expect("UTF-8");
    fixture
        .sandbox
        .pandra(fixture.sandbox.root.path(), args, &[("PATH", path)])
}

#[test]
fn quest_logs_refuses_full_with_json_wherever_json_is() {
    let fixture = fixture();
    let path = fixture.sandbox.root.path().join("bin");
    let path = path.to_str().expect("UTF-8");
    // The first row's context would fail on PANDRA_OFFLINE, so the refusal comes before it.
    let offline = Some(("PANDRA_OFFLINE", "maybe"));
    let rows = [
        (
            &["--json", "quest", "logs", "--full", "7f3a9c2e1b04"],
            offline,
        ),
        (&["quest", "--json", "logs", "--full", "7f3a9c2e1b04"], None),
        (&["quest", "logs", "--full", "--json", "7f3a9c2e1b04"], None),
    ];
    for (args, more) in rows {
        let env: Vec<(&str, &str)> = [("PATH", path)].into_iter().chain(more).collect();
        let out = fixture
            .sandbox
            .pandra(fixture.sandbox.root.path(), args, &env);

        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stderr), "", "{args:?}");
        let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
        assert_eq!(
            document["error"]["code"], "usage_error",
            "{args:?}: {document}"
        );
        let message = document["error"]["message"].as_str().expect("a message");
        assert!(message.contains("--full"), "{args:?}: {message}");
    }
}

#[test]
fn the_guild_group_takes_no_quest_command() {
    let fixture = fixture();

    for args in [
        &["guild", "quest", "change"][..],
        &["guild", "wait", "7d3e"],
        &["guild", "stop", "7d3e"],
        &["guild", "logs", "7d3e"],
    ] {
        let out = quest(&fixture, args);

        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stdout), "", "{args:?}");
    }
}

#[test]
fn the_json_stream_validates_with_each_run_s_step() {
    let fixture = fixture();

    let validator = schema("quest-event.schema.json");
    let valid = |stdout: &[u8]| {
        let events = stream(stdout);
        for event in &events {
            assert!(
                validator.is_valid(event),
                "{event}: {:?}",
                validator.iter_errors(event).collect::<Vec<_>>()
            );
        }
        events
    };

    // A quest with a command check, its lines.
    let out = quest(
        &fixture,
        &[
            "quest", "run", "tested", "--prompt", "x", "--json", "--events", "activity",
        ],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let events = valid(&out.stdout);
    let lines: Vec<(&Value, &Value)> = events
        .iter()
        .filter(|event| event["type"] == "activity" && event["step"] == "tests")
        .map(|event| (&event["update"], &event["text"]))
        .collect();
    assert_eq!(lines, [(&json!("output"), &json!("nope"))], "{events:?}");

    // A quest of commands only: its step_result without a session, and its usage of nulls.
    let out = quest(
        &fixture,
        &["quest", "run", "say", "--json", "--events", "activity"],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let events = valid(&out.stdout);
    let answer = events
        .iter()
        .find(|event| event["type"] == "answer" && event["step"].is_null())
        .expect("the quest's answer");
    assert_eq!(answer["text"], "one two\nthree");
}

#[test]
fn people_see_labeled_lines_and_the_quest_s_output_alone() {
    let fixture = fixture();

    let out = quest(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag."],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Released.\n");
    let stderr = fixture.normalize(&text(&out.stderr));
    let lines: Vec<&str> = stderr.lines().collect();
    // Inside the current directory, the guild file and a `path` member's directory are relative;
    // the members follow the first line once each, in the order the quest first names them.
    assert_eq!(
        lines.get(..4),
        Some(
            &[
                "change: 2 steps, 1 check (pandra-guild.toml)",
                "  writer   claude-code  (harness)  reviewer",
                "  checker  claude-code  (harness)  reviewer",
                "",
            ][..]
        ),
        "{stderr}"
    );
    // One session field per run, naming its member, in order: the resumed turns too, and none
    // twice.
    let runs: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.contains("Session:"))
        .collect();
    assert_eq!(
        runs,
        [
            "[implement] Session:  <session-id> (writer)",
            "[implement / code] Session:  <session-id> (checker)",
            "[implement] Session:  <session-id> (writer)",
            "[implement / code] Session:  <session-id> (checker)",
            "[note] Session:  <session-id> (writer)",
        ],
        "{stderr}"
    );
    for expected in [
        "[implement / code] changes requested",
        "  P1 Rename x.",
        "[implement] sent back (1 of 3)",
        "[implement / code] approved",
    ] {
        assert!(lines.contains(&expected), "{expected:?} in {stderr}");
    }
    // An approving check's findings are shown too.
    assert!(
        lines
            .windows(2)
            .any(|pair| pair == ["[implement / code] approved", "  P3 Nit."]),
        "{stderr}"
    );
    // One field per run: no member line beside it.
    for line in &lines {
        assert!(
            !line.contains(": writer: ") && !line.contains(": checker: "),
            "{line:?} in {stderr}"
        );
    }
    // Every line after the list and a verdict's findings carries a run's label.
    for line in &lines[4..] {
        assert!(
            ["[implement] ", "[implement / code] ", "[note] ", "  P"]
                .iter()
                .any(|label| line.starts_with(label)),
            "{line:?} in {stderr}"
        );
    }
}

#[test]
fn quiet_leaves_out_the_members_and_the_session_fields() {
    let fixture = fixture();

    let out = quest(
        &fixture,
        &["quest", "run", "change", "--prompt", "Add a flag.", "-q"],
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Released.\n");
    let stderr = text(&out.stderr);
    assert!(!stderr.contains("claude-code"), "{stderr}");
    assert!(!stderr.contains("Session:"), "{stderr}");
    assert!(!stderr.contains("\n\n"), "{stderr}");
}

#[test]
fn a_next_says_where_the_quest_goes() {
    let fixture = fixture();

    let out = quest(&fixture, &["quest", "run", "triage", "--prompt", "Crash."]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "{\"route\":\"end\"}\n");
    let stderr = text(&out.stderr);
    assert!(
        stderr.lines().any(|line| line == "[triage] end"),
        "{stderr}"
    );

    let out = quest(&fixture, &["quest", "run", "triage", "--prompt", "Plan."]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "Planned.\n");
    let stderr = text(&out.stderr);
    assert!(
        stderr.lines().any(|line| line == "[triage] next plan"),
        "{stderr}"
    );
}

#[test]
fn a_next_to_fail_is_reported_as_the_quest_s_error() {
    let fixture = fixture();

    let out = quest(&fixture, &["quest", "run", "triage", "--prompt", "Fail."]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = fixture.normalize(&text(&out.stderr));
    // The step's `Session:` field is its only labeled line: no line says where the quest goes.
    let labeled: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("[triage]"))
        .collect();
    assert_eq!(
        labeled,
        ["[triage] Session:  <session-id> (writer)"],
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|line| line == "error: step triage failed the quest"),
        "{stderr}"
    );
}

#[test]
fn verbose_labels_the_harness_stderr_with_its_step() {
    let mut scenario = Scenario::answer("Done.");
    insert_before(
        &mut scenario,
        "result",
        [Step::Stderr("harness says hello".to_owned())],
    );
    let fixture = RunFixture::new(&scenario);
    let root = fixture.sandbox.root.path();
    let entry = write_quest(root, "one", &one_step("implement", "writer"));
    fs::write(
        root.join("pandra-guild.toml"),
        format!("[members.writer]\npath = \"reviewer\"\n\n{entry}"),
    )
    .expect("write the guild file");

    let out = quest(&fixture, &["quest", "run", "one", "--prompt", "x", "-v"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr
            .lines()
            .any(|line| line == "[implement] harness says hello"),
        "{stderr}"
    );
}

#[test]
fn the_exit_code_is_the_quest_s() {
    let fixture = fixture();

    let strict = quest(&fixture, &["quest", "run", "strict", "--prompt", "x"]);
    let failed = quest(&fixture, &["quest", "run", "broken", "--prompt", "x"]);
    let broken = quest(
        &fixture,
        &["quest", "run", "broken", "--prompt", "x", "--json"],
    );

    // quest_checks_failed exits 1.
    assert_eq!(strict.status.code(), Some(1), "{}", text(&strict.stderr));
    // What the refusing check asked for is readable without --json.
    let stderr = text(&strict.stderr);
    let error = stderr
        .find("error: the checks of step implement did not approve")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        stderr[error..].contains("  code asked for:\n    P1 Rename x.\n"),
        "{stderr}"
    );
    // A failing run's error carries its label.
    assert!(
        text(&failed.stderr)
            .lines()
            .any(|line| line.starts_with("[implement] error: ") && line.contains("Broken.")),
        "{}",
        text(&failed.stderr)
    );
    // A failing run's exit code is the quest's.
    let events = stream(&broken.stdout);
    let run = events
        .iter()
        .find(|event| event["type"] == "step_result")
        .expect("the step's result");
    let code = run["exit_code"].as_i64().expect("an exit code");
    // Not the quest's own failure code, so the run's code is the one passed on.
    assert_ne!(code, 1);
    assert_ne!(code, 0);
    assert_eq!(broken.status.code(), i32::try_from(code).ok());
}

/// Stderr shows a custom check's verdict and the priority and message of each finding, and none
/// of the fields the schema adds.
#[test]
fn a_check_s_own_schema_shows_only_its_verdict() {
    let fixture = fixture();

    let output = quest(&fixture, &["quest", "run", "reviewed", "--prompt", "x"]);

    assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
    let stderr = text(&output.stderr);
    assert!(
        stderr.contains("[implement / review] changes requested\n  P1 Rename x.\n"),
        "{stderr}"
    );
    let error = stderr
        .find("error: the checks of step implement did not approve: review")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(
        stderr[error..].contains("  review asked for:\n    P1 Rename x.\n"),
        "{stderr}"
    );
    for added in ["naming-rule", "Call it count.", "The prompt named no file."] {
        assert!(!stderr.contains(added), "{added}: {stderr}");
    }
}

#[test]
fn workspace_and_worktree_conflict_before_anything_is_read() {
    let fixture = fixture();
    // Without a guild file, anything that read one would fail otherwise.
    fs::remove_file(fixture.sandbox.root.path().join("pandra-guild.toml"))
        .expect("remove the guild file");

    let out = quest(
        &fixture,
        &["quest", "run", "change", "--workspace", "new", "--worktree"],
    );

    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("cannot be used with"),
        "{}",
        text(&out.stderr)
    );
}

/// The lines `pandra quest run NAME` prints on stderr, with `more` arguments, after its exit
/// code was `code`.
fn stderr_lines(fixture: &RunFixture, name: &str, more: &[&str], code: i32) -> Vec<String> {
    let mut args = vec!["quest", "run", name, "--prompt", "x"];
    args.extend(more);
    let out = quest(fixture, &args);
    assert_eq!(
        out.status.code(),
        Some(code),
        "{name}: {}",
        text(&out.stderr)
    );
    text(&out.stderr).lines().map(str::to_owned).collect()
}

#[test]
fn a_command_shows_its_first_command_and_its_lines() {
    let fixture = fixture();

    let shown = stderr_lines(&fixture, "say", &[], 0);
    let quiet = stderr_lines(&fixture, "say", &["-q"], 0);
    let only_true = stderr_lines(&fixture, "only-true", &[], 0);
    let boilerplate = stderr_lines(&fixture, "boilerplate", &[], 0);

    // A quest of commands lists no members, so its first line has no empty line under it.
    assert_eq!(
        shown,
        [
            "say: 1 step, 0 checks (pandra-guild.toml)",
            "[s] $ echo \"one\" two",
            "[s] one two",
            "[s] three",
        ]
    );
    assert_eq!(quiet, ["[s] one two", "[s] three"]);
    assert!(
        only_true.contains(&"[s] $ true".to_owned()),
        "{only_true:?}"
    );
    assert!(
        !boilerplate.iter().any(|line| line.starts_with("[s] $")),
        "{boilerplate:?}"
    );
}

#[test]
fn a_command_s_lines_cannot_act_on_the_terminal() {
    let fixture = fixture();

    let lines = stderr_lines(&fixture, "escape", &[], 0);

    assert!(
        lines.contains(&"[s] $ printf 'say \"hi\" \\033[31m\\n' # \\u{1b}[2J".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"[s] say \"hi\" \\u{1b}[31m".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_command_reads_nothing_from_pandra_s_standard_input() {
    let fixture = fixture();
    let path = fixture.sandbox.root.path().join("bin");

    let out = with_stdin(
        &fixture.sandbox,
        &["quest", "run", "stdin"],
        &[("PATH", path.to_str().expect("UTF-8"))],
        b"secret",
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim_end(), "");
}

#[test]
fn a_command_check_s_verdict_shows_its_exit_status() {
    let fixture = fixture();

    let lines = stderr_lines(&fixture, "tested", &[], 0);

    let refused = lines
        .iter()
        .position(|line| line == "[implement / tests] changes requested (exit status 1)")
        .unwrap_or_else(|| panic!("{lines:?}"));
    // The output was printed as the script wrote it, so no finding follows.
    assert!(lines[refused + 1].starts_with("[implement]"), "{lines:?}");
    assert!(
        lines.contains(&"[implement / tests] nope".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"[implement / tests] approved".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn failing_command_checks_and_steps_report_their_status() {
    let fixture = fixture();
    let rows = [
        (
            "command check never approves",
            "never",
            1,
            "  tests asked for:\n    P1 The script exited with status 1.\n",
            "Script:",
        ),
        (
            "failing command step",
            "failing",
            4,
            "The script exited with status 4.\n\nScript:\necho bad\nexit 4\n\nOutput:\nbad",
            // The current directory is no work of the quest's, and no session of it remains.
            "The work stays",
        ),
    ];
    for (name, quest, code, expected, absent) in rows {
        let lines = stderr_lines(&fixture, quest, &[], code).join("\n");
        assert!(lines.contains(expected), "{name}: {lines}");
        assert!(!lines.contains(absent), "{name}: {lines}");
    }
}

/// The command a member's issue names to create a target, then its step, each run as printed with
/// values in place of `TARGET` and `HARNESS`, from another directory, let the same quest start:
/// with an empty configuration file of the quest's own and a member whose path has a space.
#[test]
fn a_member_s_target_step_runs_as_printed() {
    let fixture = fixture();
    let root = fixture.sandbox.root.path();
    let bin = root.join("bin");
    let path = bin.to_str().expect("UTF-8");
    let _codex = HarnessFixture::install_as(&bin, "codex", &Scenario::codex_headless("ok"));
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_pandra"), bin.join("pandra"))
        .expect("link pandra");
    let member = root.join("the writer");
    fs::create_dir(&member).expect("the member's directory");
    let init = fixture.sandbox.pandra(&member, ["init"], &[("PATH", path)]);
    assert_eq!(init.status.code(), Some(0), "{}", text(&init.stderr));
    let entry = write_quest(
        root,
        "solo",
        &one_step_with_prompt("implement", "writer", "Implement: ${{ quest.prompt }}"),
    );
    fs::write(
        root.join("pandra-guild.toml"),
        format!("[members.writer]\npath = \"the writer\"\n\n{entry}"),
    )
    .expect("write the guild file");
    let config = root.join("own.toml");
    fs::write(&config, "").expect("the configuration");
    let config = config.to_str().expect("UTF-8");
    let args = [
        "--config-file",
        config,
        "quest",
        "run",
        "solo",
        "--prompt",
        "x",
        "--json",
    ];

    let refused = quest(&fixture, &args);

    let events = stream(&refused.stdout);
    let error = events
        .iter()
        .find(|event| event["type"] == "error")
        .unwrap_or_else(|| panic!("{events:?}"));
    let issue = &error["issues"][0];
    assert_eq!(issue["code"], "harness_ambiguous", "{error}");
    // The command between the words around it, since the sandbox's path may hold a backtick.
    let create = issue["message"]
        .as_str()
        .and_then(|message| message.split_once("which `"))
        .and_then(|(_, rest)| rest.rsplit_once("` creates"))
        .and_then(|(command, _)| command.strip_suffix(" target set TARGET --harness HARNESS"))
        .map_or_else(
            || panic!("no command in {issue}"),
            |start| format!("{start} target set c --harness claude-code"),
        );
    let step = error["remediation"][0]["command"]
        .as_str()
        .expect("a step")
        .replacen(
            " config target use TARGET --agent ",
            " config target use c --agent ",
            1,
        );
    for command in [create, step] {
        let ran = fixture
            .sandbox
            .program(
                "/bin/sh",
                &root.join("home"),
                ["-c", &command],
                &[("PATH", path)],
            )
            .output()
            .expect("run the command");
        assert_eq!(
            ran.status.code(),
            Some(0),
            "{command}: {}",
            text(&ran.stderr)
        );
    }
    let started = quest(&fixture, &args);
    assert_eq!(started.status.code(), Some(0), "{}", text(&started.stderr));
}
