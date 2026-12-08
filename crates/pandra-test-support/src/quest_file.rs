//! Writing a quest file and the guild file's table that names it, and the text of a quest of one
//! step for a test whose quest is only setup.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use toml_edit::Value;

/// The line that opens every text the presets return; `write_quest` takes a quest that the presets
/// could write only after it.
const ONE_STEP_MARKER: &str = "# Written by pandra_test_support::one_step.";

/// Writes `text` to `guild_dir/quests/<name>/quest.toml`, creating the directory, and returns the
/// `[quests.<name>]` table that names it, for the caller to add to its guild file.
///
/// # Panics
///
/// When `text` is a quest that [`one_step`], [`one_step_with_prompt`], or [`one_command_step`]
/// could write and does not start with the line they open it with, before anything is created;
/// and when the directory or the file cannot be written.
pub fn write_quest(guild_dir: &Path, name: &str, text: &str) -> String {
    assert!(
        !written_by_hand(text),
        "the quest `{name}` is one step that `one_step`, `one_step_with_prompt`, or \
         `one_command_step` writes: write its text with one of them, or, when the test depends on \
         the text as written, write it with `fs::write` after a comment that says why"
    );
    let dir = guild_dir.join("quests").join(name);
    fs::create_dir_all(&dir).expect("the quest's directory");
    fs::write(dir.join("quest.toml"), text).expect("the quest file");
    format!("[quests.{name}]\npath = \"quests/{name}\"\n")
}

/// Whether `text` is a quest that the presets could write, without the line that opens theirs.
fn written_by_hand(text: &str) -> bool {
    !text.starts_with(ONE_STEP_MARKER)
        && toml_edit::de::from_str::<PresetQuest>(text).is_ok_and(|quest| quest.steps.len() == 1)
}

/// A quest of the keys the presets write, under `[[steps]]` or inline.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetQuest {
    steps: Vec<PresetStep>,
}

/// A step of one of the presets' forms, each key a string.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
#[expect(
    dead_code,
    reason = "the fields are only parsed: their keys and types decide a step's form"
)]
enum PresetStep {
    Member {
        name: String,
        member: String,
        prompt: Option<String>,
    },
    Command {
        name: String,
        run: String,
    },
}

/// The text of a quest file whose one step `name` is carried out by `member`, with no prompt, for
/// a test whose quest is only setup.
#[must_use]
pub fn one_step(name: &str, member: &str) -> String {
    one_step_of(&[("name", name), ("member", member)])
}

/// The text of a quest file whose one step `name` is carried out by `member` with `prompt`, for a
/// test whose quest is only setup.
#[must_use]
pub fn one_step_with_prompt(name: &str, member: &str, prompt: &str) -> String {
    one_step_of(&[("name", name), ("member", member), ("prompt", prompt)])
}

/// The text of a quest file whose one step `name` runs `script`, for a test whose quest is only
/// setup.
#[must_use]
pub fn one_command_step(name: &str, script: &str) -> String {
    one_step_of(&[("name", name), ("run", script)])
}

fn one_step_of(keys: &[(&str, &str)]) -> String {
    let mut text = format!("{ONE_STEP_MARKER}\n[[steps]]\n");
    for (key, value) in keys {
        writeln!(text, "{key} = {}", Value::from(*value)).expect("writing to a string");
    }
    text
}
