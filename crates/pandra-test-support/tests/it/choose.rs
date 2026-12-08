//! The fake harness's `Choose` step picks a branch by the line it reads and by its own
//! environment, so the members of a quest, whose prompts hold each other's text, can each get
//! their own answer from one scenario.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};

use pandra_test_support::{Branch, HarnessFixture, Scenario, Step, TempDir};
use serde_json::{Value, json};

/// Variables, each with its text or value.
type Vars = &'static [(&'static str, &'static str)];

/// A branch that emits `answer`, with what it requires of the line and of the environment.
fn branch(contains: Option<&str>, env: Vars, answer: &str) -> Branch {
    Branch {
        contains: contains.map(str::to_owned),
        env: env
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        steps: vec![Step::Emit(json!({"answer": answer}))],
    }
}

#[test]
fn a_branch_is_chosen_by_the_line_and_the_environment() {
    let dir = TempDir::new();
    HarnessFixture::install(
        dir.path(),
        &Scenario {
            version: "2.1.285 (Claude Code)".to_owned(),
            steps: vec![Step::Choose {
                branches: vec![
                    branch(
                        Some("TASK"),
                        &[("MODE", "fast"), ("ROLE", "second")],
                        "SECOND",
                    ),
                    branch(None, &[("ROLE", "review")], "REVIEW"),
                    branch(Some("TASK"), &[], "PLAIN"),
                ],
            }],
        },
    );
    // The first branch's entries are tried as the map orders them, `MODE` before `ROLE`, so the
    // row where only `ROLE` fails tells code that checks only the first entry.
    let rows: [(&str, Vars, &str, &str); 5] = [
        (
            "every entry and contains hold",
            &[("MODE", "fast"), ("ROLE", "agents/second")],
            "TASK",
            "SECOND",
        ),
        (
            "the second entry fails",
            &[("MODE", "fast"), ("ROLE", "agents/reviewer")],
            "TASK",
            "REVIEW",
        ),
        (
            "the first entry fails",
            &[("MODE", "slow"), ("ROLE", "agents/second")],
            "TASK",
            "PLAIN",
        ),
        (
            "env holds but contains fails",
            &[("MODE", "fast"), ("ROLE", "second-review")],
            "OTHER",
            "REVIEW",
        ),
        (
            "an unset variable fails its entry",
            &[("MODE", "fast")],
            "TASK",
            "PLAIN",
        ),
    ];
    for (name, env, line, answer) in rows {
        let mut command = Command::new(dir.path().join("claude"));
        command
            .arg("-p")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(env.iter().copied());
        let mut child = command.spawn().expect("start the fake harness");
        let mut stdin = child.stdin.take().expect("the child's standard input");
        writeln!(stdin, "{}", json!({"prompt": line})).expect("write the line");
        drop(stdin);
        let out = child.wait_with_output().expect("wait for the fake harness");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{name}: {stderr}");
        let emitted: Value = serde_json::from_slice(&out.stdout).expect("one JSON line");
        assert_eq!(emitted["answer"], answer, "{name}");
    }
}
