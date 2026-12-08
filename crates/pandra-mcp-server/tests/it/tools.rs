//! What each tool runs: its command line, its standard input, what it refuses before anything
//! runs, its slots, its deadline, and its cancellation.

use std::fs;
use std::time::{Duration, Instant};

use pandra_mcp_server::ServeOptions;
use pandra_ops::testing::ContextBuilder;
use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario, hermetic_env};
use serde_json::{Value, json};

use crate::fixture::{Served, alive, count, error_code, eventually, is_error, script, text};

/// A server whose `pandra` is the fake tool, answering every command with `{}`.
async fn faked(options: ServeOptions) -> (Served, FakeTool) {
    let temp = TempDir::new();
    let tool = FakeTool::install(
        temp.path(),
        "pandra",
        &ToolScenario::new([ToolAnswer::ok(&[], "{}\n")]),
    );
    (Served::start(temp, options).await, tool)
}

/// The arguments of each call `tool` recorded after the first `skip`, without the program,
/// sorted, since a call's commands run at once.
fn recorded(tool: &FakeTool, skip: usize) -> Vec<Vec<String>> {
    let mut calls: Vec<Vec<String>> = tool
        .calls()
        .into_iter()
        .skip(skip)
        .map(|call| call.argv.into_iter().skip(1).collect())
        .collect();
    calls.sort();
    calls
}

/// The arguments the server starts every command with, the global options first.
fn line(command: &[&str], rest: &[&str]) -> Vec<String> {
    ["--no-config", "--offline"]
        .iter()
        .chain(command)
        .chain(&["--json", "--no-interactive"])
        .chain(rest)
        .map(|&arg| arg.to_owned())
        .collect()
}

/// `run --detach` with `rest`.
fn run(rest: &[&str]) -> Vec<Vec<String>> {
    let mut args = vec!["--detach"];
    args.extend(rest);
    vec![line(&["run"], &args)]
}

/// `resume --detach` with `rest`.
fn resume(rest: &[&str]) -> Vec<Vec<String>> {
    let mut args = vec!["--detach"];
    args.extend(rest);
    vec![line(&["resume"], &args)]
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one table of rows, one per argument")]
async fn each_argument_reaches_its_option() {
    let rows: Vec<(&str, &str, Value, Vec<Vec<String>>)> = vec![
        (
            "list_agents profile",
            "list_agents",
            json!({"profile": "P"}),
            vec![
                line(&["agent", "list"], &[]),
                line(&["guild", "list"], &["--profile=P"]),
            ],
        ),
        (
            "list_sessions",
            "list_sessions",
            json!({}),
            vec![line(&["ps"], &[])],
        ),
        (
            "list_sessions all",
            "list_sessions",
            json!({"all": true}),
            vec![line(&["ps"], &["--all"])],
        ),
        (
            "list_sessions all false",
            "list_sessions",
            json!({"all": false}),
            vec![line(&["ps"], &[])],
        ),
        (
            "run_agent agent",
            "run_agent",
            json!({"agent": "A"}),
            run(&["A"]),
        ),
        (
            "run_agent member and profile",
            "run_agent",
            json!({"member": "M", "profile": "P"}),
            vec![line(&["guild", "run"], &["--detach", "--profile=P", "M"])],
        ),
        (
            "run_agent prompt",
            "run_agent",
            json!({"agent": "A", "prompt": "-x"}),
            run(&["--prompt=-", "A"]),
        ),
        (
            "run_agent prompt_append",
            "run_agent",
            json!({"agent": "A", "prompt_append": ["-x", "y"]}),
            run(&["--prompt-append=-x", "--prompt-append=y", "A"]),
        ),
        (
            "run_agent workspace",
            "run_agent",
            json!({"agent": "A", "workspace": "new"}),
            run(&["--workspace=new", "A"]),
        ),
        (
            "run_agent worktree",
            "run_agent",
            json!({"agent": "A", "worktree": true}),
            run(&["--worktree", "A"]),
        ),
        (
            "run_agent name",
            "run_agent",
            json!({"agent": "A", "name": "N"}),
            run(&["--name=N", "A"]),
        ),
        (
            "run_agent target",
            "run_agent",
            json!({"agent": "A", "target": "T"}),
            run(&["--target=T", "A"]),
        ),
        (
            "run_agent harness",
            "run_agent",
            json!({"agent": "A", "harness": "codex"}),
            run(&["--harness=codex", "A"]),
        ),
        (
            "run_agent harness_version",
            "run_agent",
            json!({"agent": "A", "harness_version": "2.1.317"}),
            run(&["--harness-version=2.1.317", "A"]),
        ),
        (
            "run_agent provider",
            "run_agent",
            json!({"agent": "A", "provider": "anthropic"}),
            run(&["--provider=anthropic", "A"]),
        ),
        (
            "run_agent model",
            "run_agent",
            json!({"agent": "A", "model": "M"}),
            run(&["--model=M", "A"]),
        ),
        (
            "run_agent effort",
            "run_agent",
            json!({"agent": "A", "effort": "xhigh"}),
            run(&["--effort=xhigh", "A"]),
        ),
        (
            "run_agent permission_mode",
            "run_agent",
            json!({"agent": "A", "permission_mode": "read-only"}),
            run(&["--permission-mode=read-only", "A"]),
        ),
        (
            "run_agent instruction_sources",
            "run_agent",
            json!({"agent": "A", "instruction_sources": ["repo", "skill-guide"]}),
            run(&[
                "--instruction-sources=repo",
                "--instruction-sources=skill-guide",
                "A",
            ]),
        ),
        (
            "run_agent skill_sources",
            "run_agent",
            json!({"agent": "A", "skill_sources": ["home", "pandra"]}),
            run(&["--skill-sources=home", "--skill-sources=pandra", "A"]),
        ),
        (
            "run_agent output_schema",
            "run_agent",
            json!({"agent": "A", "output_schema": "schema.json"}),
            run(&["--output-schema=schema.json", "A"]),
        ),
        (
            "run_agent lock_update",
            "run_agent",
            json!({"agent": "A", "lock_update": true}),
            run(&["--lock-update", "A"]),
        ),
        (
            "run_agent dry_run",
            "run_agent",
            json!({"agent": "A", "dry_run": true}),
            run(&["--dry-run", "A"]),
        ),
        (
            "run_agent backend",
            "run_agent",
            json!({"agent": "A", "backend": "vm"}),
            run(&["--backend=vm", "A"]),
        ),
        (
            "run_agent cpus",
            "run_agent",
            json!({"agent": "A", "cpus": 4}),
            run(&["--cpus=4", "A"]),
        ),
        (
            "run_agent memory",
            "run_agent",
            json!({"agent": "A", "memory": "4GiB"}),
            run(&["--memory=4GiB", "A"]),
        ),
        (
            "run_agent network_preset",
            "run_agent",
            json!({"agent": "A", "network_preset": "strict"}),
            run(&["--network-preset=strict", "A"]),
        ),
        (
            "run_agent allow_host",
            "run_agent",
            json!({"agent": "A", "allow_host": ["a.example", "b.example:8443"]}),
            run(&["--allow-host=a.example", "--allow-host=b.example:8443", "A"]),
        ),
        (
            "run_agent publish",
            "run_agent",
            json!({"agent": "A", "publish": ["8080", "9000:80"]}),
            run(&["--publish=8080", "--publish=9000:80", "A"]),
        ),
        (
            "run_agent env",
            "run_agent",
            json!({"agent": "A", "env": ["X=1", "HOME"]}),
            run(&["--env=X=1", "--env=HOME", "A"]),
        ),
        (
            "run_agent harness_args",
            "run_agent",
            json!({"agent": "A", "harness_args": ["-x", "--y"]}),
            run(&["A", "--", "-x", "--y"]),
        ),
        (
            "resume_session session",
            "resume_session",
            json!({"session": "S"}),
            resume(&["S"]),
        ),
        (
            "resume_session last and all",
            "resume_session",
            json!({"last": true, "all": true}),
            resume(&["--last", "--all"]),
        ),
        (
            "resume_session prompt",
            "resume_session",
            json!({"session": "S", "prompt": "P"}),
            resume(&["--prompt=-", "S"]),
        ),
        (
            "resume_session model",
            "resume_session",
            json!({"session": "S", "model": "M"}),
            resume(&["--model=M", "S"]),
        ),
        (
            "resume_session effort",
            "resume_session",
            json!({"session": "S", "effort": "low"}),
            resume(&["--effort=low", "S"]),
        ),
        (
            "resume_session harness_version",
            "resume_session",
            json!({"session": "S", "harness_version": "1.2.3"}),
            resume(&["--harness-version=1.2.3", "S"]),
        ),
        (
            "resume_session permission_mode",
            "resume_session",
            json!({"session": "S", "permission_mode": "bypass"}),
            resume(&["--permission-mode=bypass", "S"]),
        ),
        (
            "resume_session instruction_sources",
            "resume_session",
            json!({"session": "S", "instruction_sources": ["none"]}),
            resume(&["--instruction-sources=none", "S"]),
        ),
        (
            "resume_session skill_sources",
            "resume_session",
            json!({"session": "S", "skill_sources": ["pandra"]}),
            resume(&["--skill-sources=pandra", "S"]),
        ),
        (
            "resume_session output_schema",
            "resume_session",
            json!({"session": "S", "output_schema": "schema.json"}),
            resume(&["--output-schema=schema.json", "S"]),
        ),
        (
            "resume_session dry_run",
            "resume_session",
            json!({"session": "S", "dry_run": true}),
            resume(&["--dry-run", "S"]),
        ),
        (
            "resume_session cpus",
            "resume_session",
            json!({"session": "S", "cpus": 2}),
            resume(&["--cpus=2", "S"]),
        ),
        (
            "resume_session memory",
            "resume_session",
            json!({"session": "S", "memory": "512MiB"}),
            resume(&["--memory=512MiB", "S"]),
        ),
        (
            "resume_session network_preset",
            "resume_session",
            json!({"session": "S", "network_preset": "open"}),
            resume(&["--network-preset=open", "S"]),
        ),
        (
            "resume_session allow_host",
            "resume_session",
            json!({"session": "S", "allow_host": ["a.example"]}),
            resume(&["--allow-host=a.example", "S"]),
        ),
        (
            "resume_session publish",
            "resume_session",
            json!({"session": "S", "publish": ["8080"]}),
            resume(&["--publish=8080", "S"]),
        ),
        (
            "resume_session env",
            "resume_session",
            json!({"session": "S", "env": ["X=-1"]}),
            resume(&["--env=X=-1", "S"]),
        ),
        (
            "resume_session harness_args",
            "resume_session",
            json!({"session": "S", "harness_args": ["--z"]}),
            resume(&["S", "--", "--z"]),
        ),
        (
            "send_message",
            "send_message",
            json!({"session": "S", "prompt": "P"}),
            vec![line(&["session", "send"], &["--prompt=-", "S"])],
        ),
        (
            "wait_sessions",
            "wait_sessions",
            json!({"sessions": ["S2", "S1"], "timeout": "10s"}),
            vec![
                line(&["session", "wait"], &["--timeout=8s", "S1"]),
                line(&["session", "wait"], &["--timeout=8s", "S2"]),
            ],
        ),
        (
            "read_logs session",
            "read_logs",
            json!({"session": "S"}),
            vec![line(&["logs"], &["S"])],
        ),
        (
            "read_logs item",
            "read_logs",
            json!({"session": "S", "item": ["3", "5..7"]}),
            vec![line(&["logs"], &["--item=3", "--item=5..7", "S"])],
        ),
        (
            "read_logs failed",
            "read_logs",
            json!({"session": "S", "failed": true}),
            vec![line(&["logs"], &["--failed", "S"])],
        ),
        (
            "read_logs full",
            "read_logs",
            json!({"session": "S", "full": true}),
            vec![line(&["logs"], &["--full", "S"])],
        ),
        (
            "read_logs tail",
            "read_logs",
            json!({"session": "S", "tail": 3}),
            vec![line(&["logs"], &["--tail=3", "S"])],
        ),
        (
            "read_logs since",
            "read_logs",
            json!({"session": "S", "since": "10m"}),
            vec![line(&["logs"], &["--since=10m", "S"])],
        ),
        (
            "stop_sessions",
            "stop_sessions",
            json!({"sessions": ["S2", "S1"]}),
            vec![line(&["session", "stop"], &["S2", "S1"])],
        ),
    ];
    let options = ServeOptions {
        global_args: vec!["--no-config".into(), "--offline".into()],
    };
    let (mut served, tool) = faked(options).await;
    for (name, tool_name, arguments, expected) in rows {
        let before = tool.calls().len();
        // The fake prints `{}`, which a wait reads as no document; only the command line counts.
        served.call(tool_name, arguments).await;
        assert_eq!(recorded(&tool, before), expected, "{name}");
    }
}

#[tokio::test]
async fn the_prompt_goes_through_standard_input() {
    let (mut served, tool) = faked(ServeOptions::default()).await;
    let prompt = "-rf / --yes";
    let rows = [
        ("run_agent", json!({"agent": "A", "prompt": prompt})),
        ("resume_session", json!({"session": "S", "prompt": prompt})),
        ("send_message", json!({"session": "S", "prompt": prompt})),
    ];
    for (name, arguments) in rows {
        served.call(name, arguments).await;
        let call = tool.calls().pop().expect("a call");
        assert!(
            call.argv.iter().any(|arg| arg == "--prompt=-"),
            "{name}: {:?}",
            call.argv
        );
        assert!(
            !call.argv.iter().any(|arg| arg.contains("-rf")),
            "{name}: {:?}",
            call.argv
        );
        assert_eq!(call.stdin, prompt, "{name}");
    }
    served.call("list_agents", json!({})).await;
    let calls = tool.calls();
    assert!(
        calls.iter().rev().take(2).all(|call| call.stdin.is_empty()),
        "{calls:?}"
    );
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "two tables of rows")]
async fn a_refused_call_runs_nothing() {
    let sessions = |count: usize| (0..count).map(|n| format!("S{n}")).collect::<Vec<_>>();
    let big_env: Vec<String> = (0..40)
        .map(|n| format!("V{n}={}", "x".repeat(30_000)))
        .collect();
    let rows: Vec<(&str, &str, Value)> = vec![
        (
            "unknown argument",
            "run_agent",
            json!({"agent": "A", "detach": true}),
        ),
        (
            "list_sessions unknown argument",
            "list_sessions",
            json!({"quiet": true}),
        ),
        (
            "cpus as a string",
            "run_agent",
            json!({"agent": "A", "cpus": "4"}),
        ),
        ("no sessions", "wait_sessions", json!({"sessions": []})),
        (
            "9 sessions",
            "stop_sessions",
            json!({"sessions": sessions(9)}),
        ),
        (
            "a NUL",
            "run_agent",
            json!({"agent": "A", "model": "a\u{0}b"}),
        ),
        (
            "a NUL in the prompt",
            "send_message",
            json!({"session": "S", "prompt": "a\u{0}b"}),
        ),
        (
            "a prompt_append of 131072 bytes as an argument",
            "run_agent",
            json!({"agent": "A", "prompt_append": ["x".repeat(131_056)]}),
        ),
        (
            "a harness argument of 131072 bytes",
            "run_agent",
            json!({"agent": "A", "harness_args": ["x".repeat(131_072)]}),
        ),
        (
            "a session of 131072 bytes",
            "read_logs",
            json!({"session": "x".repeat(131_072)}),
        ),
        (
            "arguments past 1 MiB together",
            "run_agent",
            json!({"agent": "A", "env": big_env}),
        ),
        (
            "an agent that is an option",
            "run_agent",
            json!({"agent": "--config-file=/x"}),
        ),
        (
            "a member that is an option",
            "run_agent",
            json!({"member": "-x"}),
        ),
        (
            "a session that is an option",
            "resume_session",
            json!({"session": "-a"}),
        ),
        (
            "sessions that are options",
            "stop_sessions",
            json!({"sessions": ["S", "--all"]}),
        ),
        (
            "agent and member",
            "run_agent",
            json!({"agent": "A", "member": "M"}),
        ),
        ("neither agent nor member", "run_agent", json!({})),
        (
            "profile without member",
            "run_agent",
            json!({"agent": "A", "profile": "P"}),
        ),
        (
            "session and last",
            "resume_session",
            json!({"session": "S", "last": true}),
        ),
        (
            "neither session nor last",
            "resume_session",
            json!({"all": true}),
        ),
        (
            "a timeout that is no duration",
            "wait_sessions",
            json!({"sessions": ["S"], "timeout": "soon"}),
        ),
        ("an unknown tool", "run", json!({})),
    ];
    let (mut served, tool) = faked(ServeOptions::default()).await;
    for (name, tool_name, arguments) in rows {
        let result = served.call(tool_name, arguments).await;
        assert!(is_error(&result), "{name}: {result}");
        assert_eq!(error_code(&result), "usage_error", "{name}");
        assert!(tool.calls().is_empty(), "{name}");
    }

    // One byte below each bound, and a prompt far past an argument's, the commands run.
    let rows: Vec<(&str, &str, Value)> = vec![
        (
            "a prompt_append of 131071 bytes as an argument",
            "run_agent",
            json!({"agent": "A", "prompt_append": ["x".repeat(131_055)]}),
        ),
        (
            "a harness argument of 131071 bytes",
            "run_agent",
            json!({"agent": "A", "harness_args": ["x".repeat(131_071)]}),
        ),
        (
            "a prompt of 2 MiB",
            "run_agent",
            json!({"agent": "A", "prompt": "x".repeat(2 * 1024 * 1024)}),
        ),
    ];
    for (name, tool_name, arguments) in rows {
        let before = tool.calls().len();
        let result = served.call(tool_name, arguments).await;
        assert!(!is_error(&result), "{name}: {result}");
        assert_eq!(tool.calls().len(), before + 1, "{name}");
    }
}

/// The server's environment variables count toward the 1 MiB of a command line: arguments that
/// fit it alone are refused once the environment passes it with them.
#[tokio::test]
async fn the_environment_counts_toward_the_command_line() {
    let temp = TempDir::new();
    let tool = FakeTool::install(
        temp.path(),
        "pandra",
        &ToolScenario::new([ToolAnswer::ok(&[], "{}\n")]),
    );
    // 600,000 bytes in five variables, each within the 131072 bytes Linux passes in one.
    let mut vars = hermetic_env(temp.path());
    vars.extend((0..5).map(|n| (format!("BIG{n}").into(), "x".repeat(120_000).into())));
    let cx = ContextBuilder::new(temp.path())
        .vars(vars)
        .pandra_bin(temp.path().join("pandra"))
        .build()
        .expect("HOME is set");
    let mut served = Served::serve(temp, &cx, ServeOptions::default(), Some(json!({}))).await;
    let appended = |count: usize| vec!["x".repeat(130_000); count];

    // 520,000 bytes of arguments and 600,000 of environment variables pass 1 MiB together.
    let result = served
        .call(
            "run_agent",
            json!({"agent": "A", "prompt_append": appended(4)}),
        )
        .await;
    assert_eq!(error_code(&result), "usage_error", "{result}");
    assert!(tool.calls().is_empty());

    // 260,000 bytes of arguments fit beside them.
    let result = served
        .call(
            "run_agent",
            json!({"agent": "A", "prompt_append": appended(2)}),
        )
        .await;
    assert!(!is_error(&result), "{result}");
    assert_eq!(tool.calls().len(), 1);
}

/// A script that records each call's arguments, then: for `session send`, marks its start and
/// waits for the file `release`; for `session wait`, sleeps for the given `--timeout` and prints a
/// running run's wait document for the session `slow`, marks its start and waits for the release
/// for a session named `held...`, and prints an ended run's document.
const WAITS: &str = r#"dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls"
for arg in "$@"; do case "$arg" in --timeout=*) timeout=${arg#--timeout=}; timeout=${timeout%s};; esac; session=$arg; done
release() { touch "$dir/$1.$$"; while [ ! -e "$dir/release" ]; do sleep 0.02; done; }
case "$*" in
*"session send"*) release started; echo '{}';;
*"session wait"*)
  running=false; outcome='"completed"'
  case "$session" in
  slow) sleep "$timeout"; running=true; outcome=null;;
  held*) release waiting;;
  esac
  printf '{"schema_version":"1.0","session_id":"9f2c4e1a7b3d5c6e8f90a1b2c3d4e5f6","run_id":"4b1d0e9a2c7f5b6e8d3c1a0f9e8d7c6b","running":%s,"outcome":%s,"exit_code":null,"usage":null,"skills":null,"answer":null,"error":null,"warnings":[]}\n' "$running" "$outcome";;
esac
"#;

/// A server whose `pandra` is [`WAITS`].
async fn waits() -> Served {
    let temp = TempDir::new();
    script(temp.path(), WAITS);
    Served::start(temp, ServeOptions::default()).await
}

/// The lines of the calls [`WAITS`] recorded that hold `text`.
fn calls_with(served: &Served, text: &str) -> Vec<String> {
    fs::read_to_string(served.dir().join("calls"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(text))
        .map(str::to_owned)
        .collect()
}

/// Sends `count` `send_message` calls, whose commands wait for the release, and waits until each
/// has started.
async fn hold(served: &mut Served, count: usize) -> Vec<Value> {
    let mut ids = Vec::new();
    for _ in 0..count {
        ids.push(
            served
                .send("send_message", json!({"session": "S", "prompt": "hi"}))
                .await,
        );
    }
    let dir = served.dir().to_owned();
    eventually("the commands start", || count_started(&dir) == count).await;
    ids
}

fn count_started(dir: &std::path::Path) -> usize {
    count(dir, "started.")
}

#[tokio::test]
async fn wait_sessions_answers_by_its_deadline() {
    // With every slot held, the wait answers by its deadline that no command could start.
    let mut served = waits().await;
    let held = hold(&mut served, 16).await;
    let arrived = Instant::now();
    let result = served
        .call(
            "wait_sessions",
            json!({"sessions": ["slow"], "timeout": "3s"}),
        )
        .await;
    assert!(
        arrived.elapsed() < Duration::from_millis(3300),
        "{:?}",
        arrived.elapsed()
    );
    assert!(is_error(&result), "{result}");
    assert_eq!(error_code(&result), "interrupted");
    fs::write(served.dir().join("release"), "").expect("release the commands");
    for id in held {
        served.result(&id).await;
    }

    // With free slots, the command waits all but a second of the time left and answers in time.
    let mut served = waits().await;
    let arrived = Instant::now();
    let result = served
        .call(
            "wait_sessions",
            json!({"sessions": ["slow"], "timeout": "3s"}),
        )
        .await;
    assert!(
        arrived.elapsed() < Duration::from_millis(3300),
        "{:?}",
        arrived.elapsed()
    );
    assert!(!is_error(&result), "{result}");
    let line: Value = serde_json::from_str(text(&result)).expect("a wait document");
    assert_eq!(line["running"], true);
    assert_eq!(
        calls_with(&served, "session wait"),
        ["session wait --json --no-interactive --timeout=1s slow"]
    );
}

#[tokio::test]
async fn a_short_wait_reads_an_ended_session() {
    let mut served = waits().await;
    let result = served
        .call(
            "wait_sessions",
            json!({"sessions": ["ended"], "timeout": "1s"}),
        )
        .await;
    assert!(!is_error(&result), "{result}");
    let line: Value = serde_json::from_str(text(&result)).expect("a wait document");
    assert_eq!(line["running"], false);
    assert_eq!(
        calls_with(&served, "session wait"),
        ["session wait --json --no-interactive --timeout=1s ended"]
    );
}

/// Gives a call that waits for a slot the time to start if it wrongly could: a call that needs no
/// slot is answered, and a short while more passes.
async fn settle(served: &mut Served) {
    let listed = served.client.request("tools/list", json!({})).await;
    served.client.until_response(&listed).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn overlapping_calls_share_the_slots() {
    let mut served = waits().await;
    let mut ids = Vec::new();
    for call in 0..2 {
        let sessions: Vec<String> = (0..8).map(|n| format!("held{call}{n}")).collect();
        ids.push(
            served
                .send("wait_sessions", json!({"sessions": sessions}))
                .await,
        );
    }
    let dir = served.dir().to_owned();
    eventually("both calls run their commands", || {
        count(&dir, "waiting.") == 16
    })
    .await;
    let third = served
        .send("wait_sessions", json!({"sessions": ["ended"]}))
        .await;
    settle(&mut served).await;
    assert_eq!(calls_with(&served, "ended"), Vec::<String>::new());
    fs::write(dir.join("release"), "").expect("release the commands");
    for id in ids {
        served.result(&id).await;
    }
    let result = served.result(&third).await;
    assert!(!is_error(&result), "{result}");
    assert_eq!(calls_with(&served, "ended").len(), 1);
}

#[tokio::test]
async fn at_most_16_commands_run_at_once() {
    let mut served = waits().await;
    let mut ids = hold(&mut served, 16).await;
    ids.push(
        served
            .send("send_message", json!({"session": "S", "prompt": "hi"}))
            .await,
    );
    settle(&mut served).await;
    assert_eq!(count_started(served.dir()), 16);
    fs::write(served.dir().join("release"), "").expect("release the commands");
    for id in ids {
        served.result(&id).await;
    }
    assert_eq!(count_started(served.dir()), 17);
}

/// A script that writes its process's ID to `pid` and sleeps.
const SLEEPS: &str = r#"echo $$ > "$(dirname "$0")/pid.tmp"; mv "$(dirname "$0")/pid.tmp" "$(dirname "$0")/pid"; exec sleep 60
"#;

/// A script that writes its process's ID to `pid` and sleeps, and takes 6 seconds to end after
/// SIGTERM, longer than `rmcp` waits for its handlers.
const LINGERS: &str = r#"trap 'sleep 6; exit 0' TERM
echo $$ > "$(dirname "$0")/pid.tmp"; mv "$(dirname "$0")/pid.tmp" "$(dirname "$0")/pid"
sleep 60 & wait
"#;

/// A server whose `pandra` is `body`, a call of it, and the ID of its process once it runs.
async fn sleeping(body: &str) -> (Served, Value, u32) {
    let temp = TempDir::new();
    script(temp.path(), body);
    let mut served = Served::start(temp, ServeOptions::default()).await;
    let id = served
        .send("stop_sessions", json!({"sessions": ["S"]}))
        .await;
    let pid = served.dir().join("pid");
    eventually("the command starts", || pid.exists()).await;
    let pid = fs::read_to_string(pid)
        .expect("read the ID")
        .trim()
        .parse()
        .expect("a process ID");
    (served, id, pid)
}

#[tokio::test]
async fn a_cancelled_call_stops_its_command() {
    let (mut served, id, pid) = sleeping(SLEEPS).await;
    served
        .client
        .notify("notifications/cancelled", json!({"requestId": id}))
        .await;
    eventually("the command is gone", || !alive(pid)).await;
    let listed = served.client.request("tools/list", json!({})).await;
    let (before, _) = served.client.until_response(&listed).await;
    assert!(
        before.iter().all(|message| message["id"] != id),
        "{before:?}"
    );
}

#[tokio::test]
async fn closing_the_input_stops_commands_and_waits_for_them() {
    // A command that ends at once on SIGTERM ends well before `rmcp`'s 5-second drain.
    let (mut served, _, pid) = sleeping(SLEEPS).await;
    let closed = Instant::now();
    served.client.close_input().await;
    eventually("the command is gone", || !alive(pid)).await;
    assert!(
        closed.elapsed() < Duration::from_secs(2),
        "{:?}",
        closed.elapsed()
    );

    // The server returns only once a command that takes longer to end has ended.
    let (mut served, _, pid) = sleeping(LINGERS).await;
    served.client.close_input().await;
    tokio::time::timeout(Duration::from_secs(20), &mut served.task)
        .await
        .expect("the server ends")
        .expect("the server's task");
    assert!(!alive(pid));
}

#[tokio::test]
async fn task_requests_that_read_nothing_answer_while_the_slots_are_held() {
    let mut served = waits().await;
    let held = hold(&mut served, 16).await;
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {
            "extensions": {"io.modelcontextprotocol/tasks": {}},
        },
    });

    // Answered while every slot is still held: the ID is read before the wait for slots.
    let answer = served
        .answer(
            "tasks/cancel",
            json!({"taskId": "not-a-run", "_meta": meta}),
        )
        .await;

    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    // An update reads no record, so it waits for no slot.
    let answer = served
        .answer(
            "tasks/update",
            json!({"taskId": "00000000000000000000000000000000", "inputResponses": {}, "_meta": meta}),
        )
        .await;
    assert_eq!(
        answer["result"],
        json!({"resultType": "complete"}),
        "{answer}"
    );
    assert_eq!(count_started(served.dir()), 16);
    fs::write(served.dir().join("release"), "").expect("release the commands");
    for id in held {
        served.result(&id).await;
    }
}
