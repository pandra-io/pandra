//! `pandra quest inspect`: the rows of one quest, its document, and the step for a quest's name.

use serde_json::Value;

use super::detached::carried_out;
use super::{fixture, quest};
use crate::common::{assert_valid, text};

#[test]
fn inspect_prints_the_record_rows() {
    let fixture = fixture();
    let (failed, _, id) = carried_out(&fixture, &["quest", "run", "strict", "--prompt", "x"]);
    assert_eq!(failed.status.code(), Some(1), "{}", text(&failed.stderr));

    let out = quest(&fixture, &["quest", "inspect", &id[..8]]);

    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let shown = text(&out.stdout);
    let labels: Vec<&str> = shown
        .lines()
        .map(|line| line.get(..13).unwrap_or(line).trim_end())
        .collect();
    assert_eq!(
        labels,
        [
            "Quest",
            "Name",
            "Guild",
            "Profile",
            "Started",
            "Workspace",
            "Status",
            "Step"
        ],
        "{shown}"
    );
    let rows: Vec<&str> = shown.lines().collect();
    assert_eq!(rows[0], format!("Quest        {id}"));
    assert_eq!(rows[1], "Name         strict");
    assert_eq!(rows[3], "Profile      none");
    assert_eq!(rows[6], "Status       failed");
    assert_eq!(rows[7], "Step         implement");

    let out = quest(&fixture, &["quest", "inspect", "--json", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_valid("quest-inspect.schema.json", &document);
    assert_eq!(document["outcome"], "failed");
    assert_eq!(document["history"], Value::Null);

    let inspected = quest(&fixture, &["quest", "inspect", "--json", "--history", &id]);
    let waited = quest(&fixture, &["quest", "wait", "--json", "--history", &id]);
    let inspected: Value = serde_json::from_slice(&inspected.stdout).expect("one document");
    let waited: Value = serde_json::from_slice(&waited.stdout).expect("one document");
    assert!(inspected["history"].is_array(), "{inspected}");
    assert_eq!(inspected["history"], waited["history"]);
}

#[test]
fn the_step_for_a_quest_s_name_runs() {
    let fixture = fixture();

    let out = quest(&fixture, &["--json", "quest", "inspect", "change"]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let document: Value = serde_json::from_slice(&out.stdout).expect("one document");
    assert_eq!(
        document["error"]["code"], "quest_id_not_found",
        "{document}"
    );
    let command = document["error"]["remediation"][0]["command"]
        .as_str()
        .expect("a step");
    assert_eq!(command, "pandra guild list --json");
    let words: Vec<&str> = command.split(' ').skip(1).collect();
    let out = quest(&fixture, &words);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}
