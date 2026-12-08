//! Black-box tests of the session commands: `ps`, `session inspect`, and `session remove`, on sessions
//! that runs with the fake harness made.

use std::io::{BufRead, BufReader};
use std::process::Child;

use pandra_test_support::{GitFixture, Scenario, Step};
use serde_json::Value;

use crate::common;
use crate::runs;

use common::{Sandbox, assert_valid, json, ok, run_step, text};
use runs::{RunFixture, assert_snapshot, insert_before, loading};

/// `pandra ps` output with the relative time in the last column, which changes from run to run,
/// replaced by `<time>`.
fn without_times(table: &str) -> String {
    table
        .lines()
        .map(|row| match row.rsplit_once("  ") {
            Some((rest, time)) if time.ends_with(" ago") => format!("{rest}  <time>\n"),
            _ => format!("{row}\n"),
        })
        .collect()
}

/// Reads the event stream of the run `child` until its session exists, and returns the session's
/// full ID.
fn session_of(child: &mut Child) -> String {
    let stdout = BufReader::new(child.stdout.take().expect("piped"));
    for line in stdout.lines() {
        let event: Value = serde_json::from_str(&line.expect("read a line")).expect("JSON");
        if event["type"] == "session" {
            return event["session_id"].as_str().expect("an ID").to_owned();
        }
    }
    panic!("the run ended without a session");
}

#[test]
fn ps_inspect_rm() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["build", "--name", "reviewer"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = fixture.pandra(["run", "reviewer", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    let short = &id[..12];

    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_snapshot(
        "ps-all.txt",
        &without_times(&fixture.normalize(&text(&out.stdout))),
    );

    let out = fixture.pandra(["ps", "-a", "-q"]);
    assert_eq!(text(&out.stdout), format!("{short}\n"));

    let out = fixture.pandra(["session", "inspect", short, "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("session-inspect.schema.json", &document);
    assert_eq!(document["sessions"][0]["session_id"], id.as_str());

    let out = fixture.pandra(["session", "remove", short]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("Removed session {id}\n"));

    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(text(&out.stderr), "No sessions.\n");
}

/// With no active session, `ps` and `session list` each name themselves with `-a`, so the hint
/// works as the user typed the command.
#[test]
fn an_empty_listing_names_the_command_that_ran() {
    let sandbox = Sandbox::new();
    let dir = sandbox.root.path();
    for (args, message) in [
        (
            &["ps"][..],
            "No active sessions; `pandra ps -a` lists every session.\n",
        ),
        (
            &["session", "list"],
            "No active sessions; `pandra session list -a` lists every session.\n",
        ),
    ] {
        let out = sandbox.pandra(dir, args, &[]);
        assert_eq!(ok(&out), "", "{args:?}");
        assert_eq!(text(&out.stderr), message, "{args:?}");
    }
}

#[test]
fn rm_force_several() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let mut runs = [
        fixture.spawn(["run", ".", "--prompt", "x", "--json"]),
        fixture.spawn(["run", ".", "--prompt", "x", "--json"]),
    ];
    let ids = runs.each_mut().map(session_of);

    let out = fixture.pandra(["session", "remove", "-f", &ids[0], &ids[1]]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Removed session {}\nRemoved session {}\n", ids[0], ids[1])
    );
    for run in runs {
        let status = run.wait_with_output().expect("wait for the run").status;
        assert_eq!(status.code(), Some(130), "a stopped run is interrupted");
    }
    assert_eq!(fixture.sessions(), Vec::<serde_json::Value>::new());
}

/// `pandra session ARGS --json` in `fixture`: its exit code and its document, checked against
/// the command's schema.
fn session_json(fixture: &RunFixture, command: &str, args: &[&str]) -> (Option<i32>, Value) {
    let out = fixture.pandra(["session", command, "--json"].iter().chain(args));
    let document = json(&out);
    assert_valid(&format!("session-{command}.schema.json"), &document);
    (out.status.code(), document)
}

#[test]
fn wait_and_stop_a_running_run() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let mut run = fixture.spawn(["run", ".", "--prompt", "x", "--name", "worker", "--json"]);
    let id = session_of(&mut run);

    let out = fixture.pandra(["session", "wait", "--timeout", "1s", &id]);
    assert_eq!(out.status.code(), Some(124), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains("is still running"),
        "{}",
        text(&out.stderr)
    );
    let (code, document) = session_json(&fixture, "wait", &["--timeout", "1s", "worker"]);
    assert_eq!(
        (code, &document["running"]),
        (Some(124), &Value::Bool(true))
    );

    let (code, document) = session_json(&fixture, "stop", &["worker"]);
    assert_eq!(code, Some(0), "{document}");
    assert!(document["stopped"][0]["run_id"].is_string(), "{document}");
    let status = run.wait_with_output().expect("wait for the run").status;
    assert_eq!(status.code(), Some(130), "a stopped run is interrupted");

    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        format!("interrupted, session {}\n", &id[..12])
    );
    let (code, document) = session_json(&fixture, "wait", &[&id]);
    assert_eq!(
        (code, &document["outcome"]),
        (Some(130), &Value::from("interrupted"))
    );

    let out = fixture.pandra(["session", "stop", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Session {id} (worker) is not running\n")
    );
    let (code, document) = session_json(&fixture, "stop", &[&id]);
    assert_eq!(
        (code, &document["stopped"][0]["run_id"]),
        (Some(0), &Value::Null)
    );

    let out = fixture.pandra(["session", "stop", "nosuch", &id]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Session {id} (worker) is not running\n")
    );
    assert!(
        text(&out.stderr).contains("nosuch"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn wait_prints_the_answer_of_an_ended_run() {
    let fixture = RunFixture::new(&Scenario::answer("hello"));
    let out = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();

    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "hello\n");
    let (code, document) = session_json(&fixture, "wait", &[&id]);
    assert_eq!(
        (code, &document["outcome"]),
        (Some(0), &Value::from("completed"))
    );
}

#[test]
fn stop_names_the_session_it_stopped() {
    let fixture = RunFixture::new(&Scenario::slow_until_interrupt());
    let mut run = fixture.spawn(["run", ".", "--prompt", "x", "--name", "worker", "--json"]);
    let id = session_of(&mut run);

    let out = fixture.pandra(["session", "stop", "worker"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Stopped session {id} (worker)\n")
    );
    let status = run.wait_with_output().expect("wait for the run").status;
    assert_eq!(status.code(), Some(130), "a stopped run is interrupted");
}

#[test]
fn wait_prints_a_failed_runs_warnings_and_error_as_the_run_did() {
    let mut scenario = Scenario::failed_turn("error_during_execution", "the model gave up", 3)
        .with_mcp_status(vec![vec![
            serde_json::json!({"name": "notes", "status": "failed"}),
        ]]);
    insert_before(
        &mut scenario,
        "result",
        [Step::Stderr(
            "warning: \u{1b}[31mdisk \"almost\" full\u{1b}[0m".to_owned(),
        )],
    );
    *scenario.steps.last_mut().expect("the scenario ends") = Step::Exit(3);
    let fixture = RunFixture::new(&scenario);
    let definition = fixture.project.join("pandra.toml");
    let mut tables = std::fs::read_to_string(&definition).expect("read pandra.toml");
    tables.push_str("\n[mcp-servers.notes]\nurl = \"https://notes.example/mcp\"\n");
    std::fs::write(&definition, tables).expect("write pandra.toml");
    let run = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(run.status.code(), Some(3), "{}", text(&run.stderr));
    assert!(
        text(&run.stderr).contains("warning: MCP server"),
        "{}",
        text(&run.stderr)
    );
    let id = fixture.session_id();

    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    let ran = text(&run.stderr);
    let (_, after_session) = ran
        .split_once('\n')
        .expect("the run names its session first");
    assert_eq!(text(&out.stderr), after_session);
}

#[test]
fn wait_shows_kept_text_inert() {
    let fixture = RunFixture::new(&Scenario::answer("hello"));
    let run = fixture.pandra(["run", ".", "--prompt", "x"]);
    assert_eq!(run.status.code(), Some(0), "{}", text(&run.stderr));
    let id = fixture.session_id();
    let runs = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/sessions")
        .join(&id)
        .join("runs");
    let mut dirs = std::fs::read_dir(&runs).expect("the session's runs");
    let kept = dirs.next().expect("one run").expect("a run").path();
    let planted = [
        serde_json::json!({"type": "warning", "code": "record_invalid",
            "message": "disk \u{1b}]52;c;eA==\u{7} full"}),
        serde_json::json!({"type": "error", "code": "harness_failed", "origin": "harness",
            "message": "gave up \u{1b}[2J\rnow \u{202e}", "issues": [], "details": null,
            "remediation": []}),
    ]
    .map(|event| format!("{event}\n"))
    .concat();
    std::fs::write(kept.join("events.jsonl"), planted).expect("plant the kept events");

    let out = fixture.pandra(["session", "wait", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "warning: disk \\u{1b}]52;c;eA==\\u{7} full\n\
         error: gave up \\u{1b}[2J\\rnow \\u{202e}\n"
    );
}

/// Writes a Pandra-level `AGENTS.md` and skill `extra` beside the configuration file, and runs
/// once with both sources; returns the session's short ID.
fn run_with_added(fixture: &RunFixture) -> String {
    let dir = fixture.sandbox.root.path().join("config/pandra");
    std::fs::create_dir_all(dir.join("skills/extra")).expect("create the skill directory");
    std::fs::write(dir.join("AGENTS.md"), "Be brief.\n").expect("write AGENTS.md");
    std::fs::write(
        dir.join("skills/extra/SKILL.md"),
        "---\nname: extra\ndescription: d\n---\nBody.\n",
    )
    .expect("write SKILL.md");
    let out = fixture.pandra([
        "run",
        ".",
        "--prompt",
        "x",
        "--instruction-sources",
        "pandra",
        "--skill-sources",
        "pandra",
    ]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    fixture.session_id()[..12].to_owned()
}

#[test]
fn session_inspect_shows_what_the_run_added() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let short = run_with_added(&fixture);

    let out = fixture.pandra(["session", "inspect", &short]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = fixture.normalize(&text(&out.stdout));
    let prefix = "    instructions  pandra  yes  <root>/config/pandra/AGENTS.md  ";
    let digest = shown
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no instructions row in\n{shown}"));
    assert!(
        digest.len() == 12 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{shown}"
    );
    assert!(shown.contains("  Added\n"), "{shown}");
    assert!(
        shown.contains("\n    skills        pandra  yes  extra\n"),
        "{shown}"
    );
}

#[test]
fn session_inspect_json_has_what_the_run_added() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let short = run_with_added(&fixture);

    let out = fixture.pandra(["session", "inspect", &short, "--json"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    let added = &document["sessions"][0]["runs"][0]["added"];
    let path = fixture.sandbox.root.path().join("config/pandra/AGENTS.md");
    assert_eq!(added["instructions"][0]["source"], "pandra", "{added}");
    assert_eq!(
        added["instructions"][0]["paths"],
        serde_json::json!([path.to_str().expect("UTF-8")])
    );
    assert_eq!(
        added["instructions"][0]["sha256"].as_str().map(str::len),
        Some(64),
        "{added}"
    );
    assert_eq!(added["instruction_sources"], serde_json::json!(["pandra"]));
    assert_eq!(added["skills"], serde_json::json!(["extra"]));
}

#[test]
fn send_hands_a_message_to_the_run_of_a_named_session() {
    let fixture = RunFixture::new(&Scenario::reading_message());
    let mut run = fixture.spawn(["run", ".", "--prompt", "x", "--name", "worker", "--json"]);
    let id = session_of(&mut run);

    let out = fixture.pandra(["session", "send", "worker", "--prompt", "Use v2."]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Sent a message to session {id} (worker)\n")
    );
    let status = run.wait_with_output().expect("wait for the run").status;
    assert_eq!(status.code(), Some(0), "the run read it and answered");

    // The run has ended: the session can be resumed with the message instead.
    let out = fixture.pandra(["session", "send", "worker", "--prompt", "late"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("--prompt -"),
        "the resume step: {}",
        text(&out.stderr)
    );
}

#[test]
fn send_reads_the_message_from_standard_input() {
    let fixture = RunFixture::new(&Scenario::reading_message());
    let mut run = fixture.spawn(["run", ".", "--prompt", "x", "--json"]);
    let id = session_of(&mut run);

    let out = common::with_stdin(
        &fixture.sandbox,
        &["session", "send", &id, "--prompt", "-"],
        &[],
        b"Use v2.",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!("Sent a message to session {id}\n")
    );
    run.wait_with_output().expect("wait for the run");
    let read: Vec<String> = fixture
        .harness
        .invocations()
        .into_iter()
        .flat_map(|invocation| invocation.stdin)
        .collect();
    assert!(
        read.iter()
            .any(|line| line.contains("\"content\":\"Use v2.\"")),
        "the message from standard input: {read:?}"
    );
}

#[test]
fn send_prints_its_document_with_json() {
    let fixture = RunFixture::new(&Scenario::reading_message());
    let mut run = fixture.spawn(["run", ".", "--prompt", "x", "--json"]);
    let id = session_of(&mut run);

    let out = fixture.pandra(["session", "send", &id, "--prompt", "Use v2.", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document = json(&out);
    assert_valid("session-send.schema.json", &document);
    assert_eq!(
        (&document["session_id"], &document["name"]),
        (&Value::from(id), &Value::Null)
    );
    assert!(document["run_id"].is_string(), "{document}");
    run.wait_with_output().expect("wait for the run");
}

#[test]
fn send_stops_reading_standard_input_past_the_message_bound() {
    let fixture = RunFixture::new(&Scenario::answer("unused"));
    let mut child = fixture
        .command(["session", "send", "nosuch", "--prompt", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start pandra");
    let mut stdin = child.stdin.take().expect("piped");
    // One byte past the bound, written beside the wait so that a command that stops reading
    // cannot block the test; the pipe stays open, so the command decides without its end.
    let writer = std::thread::spawn(move || {
        let _ =
            std::io::Write::write_all(&mut stdin, &vec![b'a'; pandra_protocol::MESSAGE_MAX + 1]);
        stdin
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll pandra") {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    if status.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    drop(writer.join().expect("the writer ends once pandra does"));
    let status = status.expect("pandra decided without the end of standard input");
    assert_eq!(status.code(), Some(2), "a usage error");
}

/// Makes the record of the session `id`, which can be resumed, one of an older form, as an older
/// Pandra could have written it.
fn make_unusable(fixture: &RunFixture, id: &str) {
    make_unusable_in(&fixture.sandbox.root.path().join("data"), id);
}

/// [`make_unusable`] for a session of the data directory `data`, the `XDG_DATA_HOME` its runs had.
fn make_unusable_in(data: &std::path::Path, id: &str) {
    let file = data.join("pandra/sessions").join(id).join("session.json");
    let text = std::fs::read_to_string(&file).expect("read the record");
    assert!(text.contains(r#""resumable": true"#), "{text}");
    std::fs::write(
        &file,
        text.replace(r#""resumable": true"#, r#""resumable": "yes""#),
    )
    .expect("write the record");
}

/// While a session record of an older form could name the package a name moves away from, the
/// steps that `pandra build` and `pandra agent remove` print run as printed, and `system prune` then
/// deletes the packages that record kept.
#[test]
fn the_steps_for_a_package_an_older_form_keeps_run_as_printed() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let succeeds = |out: &std::process::Output| {
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    };
    succeeds(&fixture.pandra(["build"]));
    succeeds(&fixture.pandra(["run", ".", "--prompt", "x"]));
    let id = fixture.sessions()[0]["session_id"]
        .as_str()
        .expect("the session")
        .to_owned();
    make_unusable(&fixture, &id);
    std::fs::write(
        fixture.project.join("instructions.md"),
        "Review the diff.\n",
    )
    .expect("edit");

    let built = fixture.pandra(["build"]);
    succeeds(&built);
    let refused = fixture.pandra(["agent", "remove", "reviewer"]);
    assert_eq!(refused.status.code(), Some(1), "{}", text(&refused.stderr));
    let forced = run_step(
        &fixture,
        &text(&refused.stderr),
        "keeping the package until the record is gone:",
    );
    succeeds(&forced);
    let removed = run_step(&fixture, &text(&built.stderr), "To remove the session:");
    succeeds(&removed);
    assert_eq!(text(&removed.stdout), format!("Removed session {id}\n"));
    let pruned = fixture.pandra(["system", "prune", "--yes"]);

    succeeds(&pruned);
    let packages = fixture
        .sandbox
        .root
        .path()
        .join("data/pandra/store/packages/sha256");
    let left: Vec<_> = std::fs::read_dir(packages)
        .expect("the store")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(
        left,
        Vec::<std::ffi::OsString>::new(),
        "both builds are deleted"
    );
}

/// `session remove --force` of an older session whose workspace was a worktree removes Pandra's
/// directories and leaves Git's locked entry, which the warning's step, run as printed from a data
/// directory whose path has a space, drops while the branch stays.
#[test]
fn an_older_session_s_worktree_drops_with_the_printed_step() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let root = fixture.sandbox.root.path();
    let data = root.join("data space");
    std::fs::create_dir(&data).expect("create the data directory");
    let path = format!("{}:/usr/bin:/bin", root.join("bin").display());
    let env = [
        ("XDG_DATA_HOME", data.to_str().expect("UTF-8")),
        ("PATH", path.as_str()),
    ];
    let pandra = |args: &[&str]| fixture.pandra_with(args, &env);
    let repo = GitFixture::init(&fixture.project);
    repo.commit_all("initial project");
    let out = pandra(&["run", ".", "--worktree", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let listed = pandra(&["ps", "-a", "--json"]);
    let id = json(&listed)["sessions"][0]["session_id"]
        .as_str()
        .expect("the session")
        .to_owned();
    let short = &id[..12];
    let workspace = data.join("pandra/workspaces").join(short);
    let workspace_text = workspace.to_str().expect("UTF-8").to_owned();
    // The agent left work in the worktree, which a forced removal takes too.
    std::fs::write(workspace.join("agent-work.txt"), "work").expect("write the work");
    make_unusable_in(&data, &id);

    let out = pandra(&["session", "remove", "--force", &id]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("Removed session {id}\n"));
    let stderr = text(&out.stderr);
    let branch = format!("pandra/{short}");
    assert_eq!(stderr.matches("warning: ").count(), 1, "{stderr}");
    for part in ["if its workspace was a Git worktree", branch.as_str()] {
        assert!(stderr.contains(part), "{stderr}");
    }
    // Pandra's directories are gone; Git's locked entry stays until the step drops it.
    for gone in [
        data.join("pandra/sessions").join(&id),
        data.join("pandra/environments/homes").join(&id),
        workspace,
    ] {
        assert!(!gone.exists(), "{} is left", gone.display());
    }
    let listing = repo.git(&["worktree", "list", "--porcelain"]);
    assert!(listing.contains(&workspace_text), "{listing}");
    assert!(
        fixture
            .project
            .join(".git/worktrees")
            .join(short)
            .join("locked")
            .is_file(),
        "{listing}"
    );
    let out = pandra(&["ps", "-a"]);
    assert_eq!(
        (text(&out.stdout), text(&out.stderr)),
        (String::new(), "No sessions.\n".to_owned())
    );
    let mut lines = stderr.lines();
    lines
        .find(|line| line.ends_with("with REPOSITORY the repository the worktree was made from:"))
        .unwrap_or_else(|| panic!("no step in: {stderr}"));
    let step = lines.next().expect("the step's command").trim();
    let ran = fixture
        .sandbox
        .program(
            "sh",
            &fixture.project,
            [
                "-c",
                &step.replacen("REPOSITORY", "\"$1\"", 1),
                "sh",
                fixture.project.to_str().expect("UTF-8"),
            ],
            &[("PATH", path.as_str())],
        )
        .output()
        .expect("run the step");
    assert!(ran.status.success(), "{step}: {}", text(&ran.stderr));
    let listing = repo.git(&["worktree", "list", "--porcelain"]);
    assert!(!listing.contains(&workspace_text), "{listing}");
    assert_eq!(
        repo.git(&["branch", "--list", &branch])
            .trim_start_matches(['*', '+', ' ']),
        branch
    );
}

#[test]
fn the_steps_for_an_older_form_remove_it() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let run = |args: &[&str]| {
        let out = fixture.pandra(args);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        fixture
            .sessions()
            .first()
            .and_then(|session| session["session_id"].as_str())
            .expect("the newest session")
            .to_owned()
    };

    // The warnings' step, for one session and for two.
    let id = run(&["run", ".", "--prompt", "x"]);
    make_unusable(&fixture, &id);
    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "expected a boolean\n  To remove the session whose record is damaged or of an older form:\n    pandra session remove --force {id}\n"
        )),
        "the step is on lines of its own: {stderr}"
    );
    let out = run_step(
        &fixture,
        &stderr,
        "To remove the session whose record is damaged or of an older form:",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("Removed session {id}\n"));
    let first = run(&["run", ".", "--prompt", "x"]);
    make_unusable(&fixture, &first);
    let second = run(&["run", ".", "--prompt", "x"]);
    make_unusable(&fixture, &second);
    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let out = run_step(
        &fixture,
        &text(&out.stderr),
        "To remove the sessions whose records are damaged or of an older form:",
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let removed = text(&out.stdout);
    for id in [&first, &second] {
        assert!(
            removed.contains(&format!("Removed session {id}\n")),
            "{removed}"
        );
    }
    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(
        text(&out.stderr),
        "No sessions.\n",
        "no record is left to warn about"
    );

    // The refusal's step.
    let id = run(&["run", ".", "--prompt", "x"]);
    make_unusable(&fixture, &id);
    let out = fixture.pandra(["session", "remove", "--json", &id]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "record_invalid");
    let out = fixture.pandra(["session", "remove", &id]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains(&format!("pandra session remove --force {id}")),
        "{stderr}"
    );
    let out = run_step(&fixture, &stderr, "remove the sessions anyway:");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // The step of a removal that stopped part way.
    if !pandra_test_support::skip_as_root() {
        let id = run(&["run", ".", "--workspace", "new", "--prompt", "x"]);
        make_unusable(&fixture, &id);
        let data = fixture.sandbox.root.path().join("data/pandra");
        let homes = data.join("environments/homes");
        let mode = |mode| {
            std::fs::set_permissions(&homes, std::os::unix::fs::PermissionsExt::from_mode(mode))
                .expect("chmod");
        };
        mode(0o555);
        let out = fixture.pandra(["session", "remove", "--json", "--force", &id]);
        mode(0o700);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        let error = &json(&out)["error"];
        assert_eq!(error["code"], "removal_incomplete", "{error}");
        let message = error["message"].as_str().expect("a message");
        assert!(
            message.contains("after its workspace was removed"),
            "{message}"
        );
        assert!(!data.join("workspaces").join(&id[..12]).exists());
        assert!(homes.join(&id).exists());
        let step = error["remediation"][0]["command"].as_str().expect("a step");
        assert!(step.starts_with("pandra session remove --force"), "{step}");
        let args = step.strip_prefix("pandra ").expect("a pandra command");
        let out = fixture.pandra(args.split(' '));
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    }

    let out = fixture.pandra(["ps", "-a"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "No sessions.\n");
}

#[test]
fn ps_gives_one_step_for_damaged_and_older_records() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let data = fixture.sandbox.root.path().join("data/pandra");
    let run = || {
        let out = fixture.pandra(["run", ".", "--prompt", "x"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        fixture.sessions()[0]["session_id"]
            .as_str()
            .expect("the newest session")
            .to_owned()
    };
    let newer = data.join("sessions/ffffffffffffffffffffffffffffffff");
    std::fs::create_dir_all(&newer).expect("the newer session's directory");
    std::fs::write(
        newer.join("session.json"),
        r#"{"version": 2, "id": "ffffffffffffffffffffffffffffffff"}"#,
    )
    .expect("the newer record");
    let damaged = run();
    let damaged_dir = data.join("sessions").join(&damaged);
    std::fs::remove_dir_all(&damaged_dir).expect("remove the directory");
    std::fs::write(&damaged_dir, "planted").expect("a file in its place");
    std::fs::remove_file(data.join(format!("locks/session-{damaged}.lock")))
        .expect("remove the lock file");
    let older = run();
    make_unusable(&fixture, &older);

    let out = fixture.pandra(["ps", "-a", "--json"]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let warnings = json(&out)["warnings"].clone();
    let warnings = warnings.as_array().expect("warnings");
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    let names = |warning: &Value, id: &str| {
        warning["message"]
            .as_str()
            .is_some_and(|message| message.contains(&format!("sessions/{id}")))
    };
    assert!(
        names(&warnings[0], "ffffffffffffffffffffffffffffffff"),
        "{warnings:?}"
    );
    assert_eq!(warnings[0]["details"].get("remediation"), None);
    let in_order = if names(&warnings[1], &damaged) {
        [&damaged, &older]
    } else {
        [&older, &damaged]
    };
    assert!(names(&warnings[2], in_order[1]), "{warnings:?}");
    assert_eq!(
        warnings[2]["details"]["remediation"][0]["command"],
        format!(
            "pandra session remove --force {} {}",
            in_order[0], in_order[1]
        )
    );

    let human = fixture.pandra(["ps", "-a"]);
    let out = run_step(
        &fixture,
        &text(&human.stderr),
        "To remove the sessions whose records are damaged or of an older form:",
    );

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(std::fs::symlink_metadata(&damaged_dir).is_err());
    assert!(!data.join("sessions").join(&older).exists());
    assert!(newer.join("session.json").is_file());
}

/// `session inspect` shows the session's preloaded skills with the size of each `SKILL.md`, as
/// the dry run of its resume does, and its JSON holds them with their text's length and digest.
#[test]
fn session_inspect_shows_the_preloads() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let dir = fixture.sandbox.root.path().join("config/pandra");
    std::fs::create_dir_all(dir.join("skills/review")).expect("create the skill");
    std::fs::write(
        dir.join("skills/review/SKILL.md"),
        "---\nname: review\ndescription: d\n---\nReview.\n",
    )
    .expect("write SKILL.md");
    std::fs::write(
        dir.join("config.toml"),
        "[defaults]\nskill-sources = [\"pandra\"]\npreload-skills = [\"review\"]\n",
    )
    .expect("write the configuration");
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let session = fixture.session_id();

    let shown = fixture.pandra(["session", "inspect", &session]);
    let document = fixture.pandra(["session", "inspect", &session, "--json"]);

    assert_eq!(shown.status.code(), Some(0), "{}", text(&shown.stderr));
    let shown = text(&shown.stdout);
    assert!(
        shown
            .lines()
            .any(|line| line == "Preload      review (44 B)"),
        "{shown}"
    );
    assert_eq!(
        document.status.code(),
        Some(0),
        "{}",
        text(&document.stderr)
    );
    let preload = &json(&document)["sessions"][0]["preload"];
    assert_eq!(
        preload["skills"],
        serde_json::json!([{"name": "review", "bytes": 44}])
    );
    // The note and a blank line, then `<skill>`, the `<name>` and `<path>` lines, the file, and
    // `</skill>`.
    assert_eq!(preload["bytes"], 303, "{preload}");
}

/// `session inspect` shows each run's skills: the conversation's by the run's end, and those the
/// run itself loaded.
#[test]
fn inspect_shows_a_runs_skills() {
    // Recorded before the first run started, as a fork copies a conversation: no run loaded them.
    let before = "2000-01-01T00:00:00.000Z";
    let fixture = RunFixture::new(&loading(
        loading(Scenario::answer("OK"), "simplify", before),
        "review",
        before,
    ));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    // The resume loads the first of the two again, so `earlier` keeps only the second.
    fixture.play(&loading(
        Scenario::answer("OK"),
        "review",
        "2999-01-01T00:00:00.000Z",
    ));
    let out = fixture.pandra(["resume", &id, "--prompt", "again"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    let shown = fixture.pandra(["session", "inspect", &id]);

    assert_eq!(shown.status.code(), Some(0), "{}", text(&shown.stderr));
    let shown = text(&shown.stdout);
    // Each `Skills` heading and the indented rows below it.
    let mut under_skills = false;
    let rows: Vec<&str> = shown
        .lines()
        .filter(|line| {
            under_skills = *line == "  Skills" || under_skills && line.starts_with("    ");
            under_skills
        })
        .collect();
    assert_eq!(
        rows,
        [
            "  Skills",
            "    loaded",
            "      earlier     review, simplify",
            "    not loaded    pandra",
            "  Skills",
            "    loaded",
            "      earlier     simplify",
            "      this run    review",
            "    not loaded    pandra",
        ],
        "{shown}"
    );
}
