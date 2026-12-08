//! The effort level of an Antigravity CLI TUI: Pandra asks `agy -p /effort` for the model's
//! levels before the launch, in a folder of its own, and passes the level the model offers.

use pandra_protocol::{Effort, HarnessKind, Issue};

use super::*;

/// `agy`'s answer to `/effort` on a model with three levels.
const LEVELS: &str = r#"{"status":"SUCCESS","command":{"name":"effort","data":{"adjustable":true,"current":"medium","available":["low","medium","high"]}}}"#;

/// The effort query's bound on what it reads.
const MAX_ANSWER: usize = 64 * 1024;

/// `agy` answering the query with `printed`, its TUI exiting at once.
fn answering(printed: Vec<Step>) -> Scenario {
    Scenario {
        version: "1.5.24".to_owned(),
        steps: vec![Step::Printed(printed), Step::Exit(0)],
    }
}

/// The query's answer `text`, then its exit.
fn answer(text: String) -> Vec<Step> {
    vec![Step::EmitRaw(text), Step::Exit(0)]
}

/// A TUI run on Antigravity CLI at effort `max`.
fn at_max() -> RunRequest {
    let mut request = tui_request(PromptChoice::Text(String::new()), RemoveOnExit::Keep);
    request.harness = Some(HarnessKind::Antigravity);
    request.options.effort = Some(Effort::Max);
    request
}

/// What the fake started as, the version check left out.
fn starts(f: &Fixture) -> Vec<Invocation> {
    (f.harness.invocations().into_iter())
        .filter(|start| start.argv.get(1).map(String::as_str) != Some("--version"))
        .collect()
}

/// The value after `--effort` in `argv`.
fn effort_of(argv: &[String]) -> Option<&str> {
    let at = argv.iter().position(|arg| arg == "--effort")?;
    argv.get(at + 1).map(String::as_str)
}

/// The run's effort warnings, with their details.
fn effort_warnings(f: &Fixture) -> Vec<Option<serde_json::Value>> {
    (f.events.events().into_iter())
        .filter_map(|event| match event {
            Event::Warning(Issue {
                code: pandra_protocol::IssueCode::EffortAdjusted,
                details,
                ..
            }) => Some(details),
            _ => None,
        })
        .collect()
}

/// The levels the query reads become the TUI's `--effort`: a level the model lacks runs at the
/// nearest, with a warning, and the query runs in a folder of its own beside the run's launch
/// directory, without `agy`'s self-updater, which is gone once the query ends.
#[tokio::test]
async fn the_query_s_levels_choose_the_tui_s_effort() {
    let f = Fixture::with_program("agy", &answering(answer(LEVELS.to_owned()))).await;

    let outcome = run_tui_in(&f.cx, at_max(), f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    let [query, tui] = <[Invocation; 2]>::try_from(starts(&f)).expect("two starts");
    assert_eq!(query.argv[2..5], ["-p", "/effort", "--output-format"]);
    let gemini = query.argv[1]
        .strip_prefix("--gemini_dir=")
        .expect("the query's folder");
    assert_eq!(
        Path::new(gemini).parent(),
        Some(query.cwd.as_path()),
        "the query runs in its folder"
    );
    assert!(
        query.cwd.display().to_string().ends_with(".effort-query"),
        "{}",
        query.cwd.display()
    );
    assert!(!query.cwd.exists(), "the folder is gone");
    assert_eq!(
        query
            .env
            .get("AGY_CLI_DISABLE_AUTO_UPDATE")
            .map(String::as_str),
        Some("true")
    );
    assert_eq!(effort_of(&tui.argv), Some("high"));
    assert_eq!(
        effort_warnings(&f),
        [Some(serde_json::json!({
            "effort": "max", "applied": "high", "levels": ["low", "medium", "high"],
        }))]
    );
}

/// A row's name, what the query prints, the TUI's `--effort`, and the warnings.
type QueryRow<'a> = (
    &'a str,
    Vec<Step>,
    Option<&'a str>,
    Vec<Option<serde_json::Value>>,
);

/// A query that gives no answer Pandra reads leaves the TUI without `--effort`, and the run warns
/// that the level is unconfirmed: one past the bound on what it reads, and one that never ends,
/// which the wait stops; an answer padded to exactly the bound is read.
#[tokio::test]
async fn a_query_without_a_readable_answer_leaves_the_effort_unconfirmed() {
    // The fake ends what it prints with a newline, which the bound counts.
    let padded = format!("{LEVELS}{}", " ".repeat(MAX_ANSWER - 1 - LEVELS.len()));
    let over = format!("{LEVELS}{}", " ".repeat(MAX_ANSWER - LEVELS.len()));
    let unconfirmed = Some(serde_json::json!({"effort": "max", "applied": null, "levels": []}));
    let rows: [QueryRow<'_>; 3] = [
        (
            "at the bound",
            answer(padded),
            Some("high"),
            vec![Some(serde_json::json!({
                "effort": "max", "applied": "high", "levels": ["low", "medium", "high"],
            }))],
        ),
        (
            "past the bound",
            answer(over),
            None,
            vec![unconfirmed.clone()],
        ),
        (
            "never answering",
            vec![Step::WaitSignal],
            None,
            vec![unconfirmed],
        ),
    ];
    for (row, printed, expected, warned) in rows {
        let options = ContextOptions {
            effort_query_wait: Some(Duration::from_millis(300)),
            ..ContextOptions::default()
        };
        let f = Fixture::with_options("agy", &answering(printed), options).await;

        let outcome = run_tui_in(&f.cx, at_max(), f.temp.path()).await;

        assert_eq!(outcome.exit_code, 0, "{row}: {:?}", f.events.events());
        let [query, tui] = <[Invocation; 2]>::try_from(starts(&f)).expect("two starts");
        assert_eq!(effort_of(&tui.argv), expected, "{row}");
        assert_eq!(effort_warnings(&f), warned, "{row}");
        let signalled = std::process::Command::new("kill")
            .args(["-0", &query.pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run kill");
        assert!(!signalled.success(), "{row}: the query's process is gone");
    }
}

/// With a target's credential, Pandra asks nothing, and the TUI starts without `--effort`.
#[tokio::test]
async fn a_target_credential_runs_no_query() {
    let temp = TempDir::new();
    let key = temp.path().join("k");
    fs::write(&key, "AIzaSy-key").expect("write the key");
    let config = temp.path().join("config.toml");
    fs::write(
        &config,
        format!(
            "[defaults]\ntarget = \"g\"\n\n[targets.g]\nharness = \"antigravity\"\nenv.GEMINI_API_KEY = {{ secret = \"k\" }}\n\n[secrets.k]\nfile = \"{}\"\n",
            key.display()
        ),
    )
    .expect("write the configuration");
    let options = ContextOptions {
        config_file: Some(config),
        ..ContextOptions::default()
    };
    let f = Fixture::with_options("agy", &answering(answer(LEVELS.to_owned())), options).await;

    let outcome = run_tui_in(&f.cx, at_max(), f.temp.path()).await;

    assert_eq!(outcome.exit_code, 0, "{:?}", f.events.events());
    let [tui] = <[Invocation; 1]>::try_from(starts(&f)).expect("one start");
    assert_eq!(effort_of(&tui.argv), None);
    assert_eq!(
        effort_warnings(&f),
        [Some(
            serde_json::json!({"effort": "max", "applied": null, "levels": []})
        )]
    );
}
