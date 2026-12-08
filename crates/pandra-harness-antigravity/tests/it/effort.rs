//! The query a TUI run makes before its launch for the efforts a model offers: how `agy` is
//! asked, and how its answer is read.

use std::path::{Path, PathBuf};

use pandra_harness::{Adapter, EffortLevels, EffortQuery, HomeEntry};
use pandra_harness_antigravity::Antigravity;
use pandra_protocol::InteractionMode;

/// What `agy -p /effort --output-format json --model gemini-4-neon-medium` printed with `agy`
/// 1.5.24.
const RECORDED: &str = r#"{"conversation_id":"","status":"SUCCESS","response":"medium\n","duration_seconds":0,"num_turns":0,"usage":{"input_tokens":0,"output_tokens":0,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":0},"command":{"name":"effort","data":{"adjustable":true,"current":"medium","available":["low","medium","high","xhigh"]}}}"#;

fn query(
    home: &[HomeEntry],
    model: Option<&str>,
    interaction: InteractionMode,
) -> Option<EffortQuery> {
    Antigravity::new().effort_query(
        Path::new("/q"),
        home,
        Path::new("/home/u"),
        model,
        interaction,
    )
}

fn settings(contents: &str) -> HomeEntry {
    HomeEntry::File {
        path: ".gemini/antigravity-cli/settings.json".to_owned(),
        contents: contents.as_bytes().to_vec(),
        mode: 0o600,
    }
}

fn parser() -> fn(&[u8]) -> Result<EffortLevels, String> {
    query(&[], None, InteractionMode::Tui)
        .expect("a TUI query")
        .parse
}

#[test]
fn the_answer_gives_the_levels() {
    let levels = |available: &[&str]| available.iter().map(|level| (*level).to_owned()).collect();
    let rows = [
        (
            "the recorded answer",
            RECORDED.to_owned(),
            EffortLevels {
                adjustable: true,
                current: Some("medium".to_owned()),
                available: levels(&["low", "medium", "high", "xhigh"]),
            },
        ),
        (
            "a model whose effort is fixed",
            r#"{"status":"SUCCESS","command":{"name":"effort","data":{"adjustable":false}}}"#
                .to_owned(),
            EffortLevels {
                adjustable: false,
                current: None,
                available: Vec::new(),
            },
        ),
    ];
    for (row, answer, expected) in rows {
        assert_eq!(parser()(answer.as_bytes()), Ok(expected), "{row}");
    }
}

#[test]
fn an_answer_without_the_levels_is_refused() {
    let rows = [
        ("a cut answer", &RECORDED[..RECORDED.len() - 40]),
        (
            "another command's answer",
            r#"{"status":"SUCCESS","command":{"name":"model","data":{"adjustable":true}}}"#,
        ),
        (
            "no command",
            r#"{"status":"SUCCESS","response":"medium\n"}"#,
        ),
    ];
    for (row, answer) in rows {
        assert!(parser()(answer.as_bytes()).is_err(), "{row}");
    }
}

#[test]
fn a_tui_query_runs_in_its_folder_with_the_generated_settings_and_a_link_to_the_login() {
    let rule = HomeEntry::File {
        path: ".gemini/config/rules/style.md".to_owned(),
        contents: b"Be brief.".to_vec(),
        mode: 0o644,
    };
    let home = [rule, settings(r#"{"modelProvider": "vertex"}"#)];
    let found = query(&home, Some("gemini-4-neon-medium"), InteractionMode::Tui).expect("a query");

    assert_eq!(
        found.args,
        [
            "--gemini_dir=/q/.gemini",
            "-p",
            "/effort",
            "--output-format",
            "json",
            "--model",
            "gemini-4-neon-medium",
        ]
    );
    assert_eq!(
        found.env,
        [("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned())]
    );
    assert_eq!(
        found.files,
        [(
            PathBuf::from("/q/.gemini/antigravity-cli/settings.json"),
            br#"{"modelProvider": "vertex"}"#.to_vec()
        )]
    );
    assert_eq!(
        found.links,
        [(
            PathBuf::from("/q/.gemini/antigravity-cli/antigravity-oauth-token"),
            PathBuf::from("/home/u/.gemini/antigravity-cli/antigravity-oauth-token")
        )]
    );
}

#[test]
fn a_query_without_a_model_or_settings_names_neither() {
    let found = query(&[], None, InteractionMode::Tui).expect("a query");

    assert_eq!(
        found.args,
        [
            "--gemini_dir=/q/.gemini",
            "-p",
            "/effort",
            "--output-format",
            "json"
        ]
    );
    assert_eq!(found.files, []);
}

#[test]
fn only_a_tui_run_queries() {
    for interaction in [InteractionMode::Headless, InteractionMode::Acp] {
        assert!(query(&[], None, interaction).is_none(), "{interaction:?}");
    }
}
