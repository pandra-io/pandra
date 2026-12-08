//! Command-line contracts for continuing sessions and passing invocation options.

use pandra_test_support::Scenario;
use serde_json::json;

use crate::common;
use crate::runs;
use common::text;
use runs::{RunFixture, stream};

#[test]
fn run_then_resume_by_name() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let first = fixture.pandra(["run", ".", "--name", "pr-12", "--prompt", "hi"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let id = fixture.session_id();
    let resumed = fixture.pandra(["resume", "pr-12", "--prompt", "again"]);
    assert_eq!(resumed.status.code(), Some(0), "{}", text(&resumed.stderr));
    assert_eq!(text(&resumed.stdout), "OK\n");
    assert!(text(&first.stderr).contains(&id[..12]));
    assert!(text(&resumed.stderr).contains(&id[..12]));
    assert_eq!(fixture.session_id(), id);
}

#[test]
fn resume_last() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let id = fixture.session_id();
    let out = fixture.pandra(["resume", "--last", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains(&id[..12]));
    assert_eq!(fixture.session_id(), id);
}

#[test]
fn a_headless_resume_without_a_prompt_names_prompt() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["run", ".", "--prompt", "hi"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let started = fixture.harness.invocations().len();
    let out = fixture.pandra(["resume", "--last"]);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("--prompt TEXT"), "{stderr}");
    // Only the version check ran; the harness never started a conversation.
    let invocations = fixture.harness.invocations();
    assert!(
        invocations[started..]
            .iter()
            .all(|invocation| invocation.argv[1..] == ["--version"]),
        "{invocations:?}"
    );
}

#[test]
fn resume_without_a_terminal_needs_a_session() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["resume", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("no session was named, and nobody can be asked to pick one"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn structured_answer_is_one_json_line() {
    let fixture = RunFixture::new(&Scenario::structured(&json!({"n": 7})));
    std::fs::write(
        fixture.project.join("s.json"),
        r#"{"type":"object","properties":{"n":{"type":"integer"}},"required":["n"]}"#,
    )
    .expect("write schema");
    let out = fixture.pandra(["run", ".", "--output-schema", "s.json", "--prompt", "x"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "{\"n\":7}\n");
}

#[test]
fn overlapping_harness_args() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let out = fixture.pandra(["run", ".", "--prompt", "x", "--json", "--", "--model", "x"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let events = stream(&out.stdout);
    let error = events
        .iter()
        .find(|event| event["type"] == "error")
        .expect("error event");
    assert_eq!(error["code"], "preflight_failed");
    assert_eq!(error["issues"][0]["code"], "harness_args_overlap");

    // A flag Pandra passes none of is still Pandra's: the step sets it with Pandra's option.
    let out = fixture.pandra(["run", ".", "--prompt", "hi", "--", "--effort", "high"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("the harness arguments repeat flags Pandra owns: --effort"),
        "{stderr}"
    );
    assert!(
        stderr.contains("\n    pandra run . --headless --prompt hi --effort LEVEL\n"),
        "{stderr}"
    );
}

/// The steps a dry run of a resume gives to other sessions plan them as printed, in the resume's
/// mode: the newest session anywhere for `--last`, and a new session when the session's target
/// names another harness now. Neither starts a harness or changes the session.
#[test]
fn a_dry_run_s_steps_to_other_sessions_plan_as_printed() {
    let fixture = RunFixture::new(&Scenario::answer("OK"));
    let bin = fixture.sandbox.root.path().join("bin");
    let codex = pandra_test_support::HarnessFixture::install_as(
        &bin,
        "codex",
        &Scenario::codex_headless("OK"),
    );
    let elsewhere = fixture.sandbox.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("create another directory");
    let elsewhere = elsewhere.to_str().expect("UTF-8").to_owned();
    let set = fixture.pandra(["config", "target", "set", "w", "--harness", "claude-code"]);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));
    let first = fixture.pandra([
        "run",
        ".",
        "--target",
        "w",
        "--workspace",
        &elsewhere,
        "--prompt",
        "hi",
    ]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let id = fixture.session_id();
    let record = || fixture.pandra(["session", "inspect", &id, "--json"]).stdout;
    let before = record();
    let sessions = fixture.sessions();
    // Every start of either harness but a version probe.
    let starts = || {
        [&fixture.harness, &codex]
            .into_iter()
            .flat_map(pandra_test_support::HarnessFixture::invocations)
            .filter(|invocation| invocation.argv[1..] != ["--version"])
            .count()
    };
    let started = starts();
    // The printed step with its prompt written, run as printed.
    let replay = |stderr: &str, intro: &str| {
        let mut step = common::printed_step(stderr, intro);
        assert_eq!(step.last().map(String::as_str), Some("..."), "{step:?}");
        *step.last_mut().expect("a prompt") = "again".to_owned();
        let out = fixture.pandra(&step);
        // What the step started or made, before what it printed.
        assert_eq!(starts(), started, "{step:?} started no harness");
        assert_eq!(fixture.sessions(), sessions, "{step:?} made no session");
        out
    };
    let permission = |out: &std::process::Output| {
        text(&out.stdout)
            .lines()
            .find(|line| line.starts_with("Permission"))
            .map(|line| {
                line.split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
    };

    let out = fixture.pandra([
        "resume",
        "--last",
        "--dry-run",
        "--permission-mode",
        "read-only",
        "--prompt",
        "x",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let planned = replay(
        &text(&out.stderr),
        "To dry-run the resume of the most recently active session in any directory:",
    );
    assert_eq!(planned.status.code(), Some(0), "{}", text(&planned.stderr));
    assert_eq!(
        permission(&planned).as_deref(),
        Some("Permission read-only")
    );

    let set = fixture.pandra(["config", "target", "set", "w", "--harness", "codex"]);
    assert_eq!(set.status.code(), Some(0), "{}", text(&set.stderr));
    let out = fixture.pandra([
        "resume",
        &id,
        "--dry-run",
        "--permission-mode",
        "read-only",
        "--prompt",
        "x",
    ]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let planned = replay(&text(&out.stderr), "To dry-run a new session:");
    assert_eq!(planned.status.code(), Some(0), "{}", text(&planned.stderr));
    assert_eq!(
        permission(&planned).as_deref(),
        Some("Permission read-only")
    );

    assert_eq!(record(), before, "the session is unchanged");
}
