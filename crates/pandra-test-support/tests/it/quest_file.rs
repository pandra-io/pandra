//! The one-step quest presets write the values they are given, and `write_quest` refuses a quest
//! that the presets could write when a test spells it out by hand.

use std::collections::BTreeMap;
use std::fs;
use std::panic;

use pandra_test_support::{TempDir, one_command_step, one_step, one_step_with_prompt, write_quest};
use proptest::prelude::*;
use toml_edit::{DocumentMut, Item};

/// Whitespace and line endings at the start and the end, the quotes and backslash that end or
/// escape a TOML string, and the control and format characters TOML must escape.
const TRICKY: &[char] = &[
    ' ', '\t', '\n', '\r', '"', '\'', '\\', '\u{0}', '\u{1b}', '\u{7f}', '\u{85}', '\u{feff}',
];

/// The delimiters of TOML's multi-line strings, alone and inside lines of their own, so a text of
/// several lines that holds one is drawn in most runs.
const DELIMITERS: &[&str] = &["'''", "\"\"\"", "\n'''\n", "\n\"\"\"\n", "\r\n"];

fn tricky_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            6 => prop::sample::select(TRICKY.to_vec()).prop_map(String::from),
            3 => prop::sample::select(DELIMITERS.to_vec()).prop_map(str::to_owned),
            1 => any::<char>().prop_map(String::from),
        ],
        0..12,
    )
    .prop_map(|pieces| pieces.concat())
}

/// The top-level keys of a quest file's text, and each table of its `steps` as its keys and
/// string values.
fn read(text: &str) -> (Vec<String>, Vec<BTreeMap<String, String>>) {
    let document: DocumentMut = text
        .parse()
        .unwrap_or_else(|error| panic!("not TOML: {error}\n{text}"));
    let keys = document.iter().map(|(key, _)| key.to_owned()).collect();
    let Some(Item::ArrayOfTables(steps)) = document.get("steps") else {
        panic!("`steps` is not an array of tables:\n{text}");
    };
    let steps = steps
        .iter()
        .map(|step| {
            step.iter()
                .map(|(key, item)| {
                    let value = item
                        .as_str()
                        .unwrap_or_else(|| panic!("`{key}` is not a string:\n{text}"));
                    (key.to_owned(), value.to_owned())
                })
                .collect()
        })
        .collect();
    (keys, steps)
}

fn step(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|&(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

proptest! {
    #[test]
    fn a_preset_s_values_read_back(
        name in tricky_text(),
        member in tricky_text(),
        prompt in tricky_text(),
        script in tricky_text(),
    ) {
        let steps = vec!["steps".to_owned()];
        prop_assert_eq!(
            read(&one_step(&name, &member)),
            (steps.clone(), vec![step(&[("name", &name), ("member", &member)])])
        );
        prop_assert_eq!(
            read(&one_step_with_prompt(&name, &member, &prompt)),
            (
                steps.clone(),
                vec![step(&[("name", &name), ("member", &member), ("prompt", &prompt)])]
            )
        );
        prop_assert_eq!(
            read(&one_command_step(&name, &script)),
            (steps, vec![step(&[("name", &name), ("run", &script)])])
        );
    }
}

/// What `write_quest` did with a text.
#[derive(Debug, PartialEq)]
enum Written {
    /// It panicked; whether the message names the presets, and whether `quests` was created.
    Refused {
        names_one_step: bool,
        made_quests: bool,
    },
    /// It returned `table` and wrote `file`.
    Wrote { table: String, file: String },
}

fn written(text: &str) -> Written {
    let dir = TempDir::new();
    match panic::catch_unwind(|| write_quest(dir.path(), "q", text)) {
        Ok(table) => Written::Wrote {
            table,
            file: fs::read_to_string(dir.path().join("quests/q/quest.toml")).expect("the file"),
        },
        Err(payload) => Written::Refused {
            names_one_step: payload
                .downcast_ref::<String>()
                .is_some_and(|message| message.contains("one_step")),
            made_quests: dir.path().join("quests").exists(),
        },
    }
}

/// `text` without its first line.
fn unmarked(text: &str) -> String {
    text.split_once('\n').expect("a first line").1.to_owned()
}

#[test]
fn write_quest_refuses_only_a_quest_that_one_step_writes() {
    let refused = || Written::Refused {
        names_one_step: true,
        made_quests: false,
    };
    let wrote = |text: &str| Written::Wrote {
        table: "[quests.q]\npath = \"quests/q\"\n".to_owned(),
        file: text.to_owned(),
    };
    let preset = one_step_with_prompt("a", "w", "p");
    let padded = format!("{}# padding\n", one_command_step("a", "true"));
    let two =
        "[[steps]]\nname = \"a\"\nmember = \"w\"\n\n[[steps]]\nname = \"b\"\nmember = \"w\"\n";
    let schema = "[[steps]]\nname = \"a\"\nmember = \"w\"\noutput-schema = \"s.json\"\n";
    let not_text = "[[steps]]\nname = \"a\"\nrun = true\n";
    let description = "description = \"d\"\n\n[[steps]]\nname = \"a\"\nmember = \"w\"\n";
    let rows = [
        (
            "the inline form",
            "steps = [{ name = \"a\", member = \"w\" }]\n".to_owned(),
            refused(),
        ),
        (
            "a step and a comment",
            "# A comment.\n[[steps]]\nname = \"a\"\nrun = \"true\"\n".to_owned(),
            refused(),
        ),
        (
            "one_step's text without its first line",
            unmarked(&one_step("a", "w")),
            refused(),
        ),
        (
            "one_step_with_prompt's text without its first line",
            unmarked(&one_step_with_prompt("a", "w", "p")),
            refused(),
        ),
        (
            "one_command_step's text without its first line",
            unmarked(&one_command_step("a", "true")),
            refused(),
        ),
        ("a preset's own text", preset.clone(), wrote(&preset)),
        (
            "a preset's text with a comment after it",
            padded.clone(),
            wrote(&padded),
        ),
        ("two steps", two.to_owned(), wrote(two)),
        ("an output schema", schema.to_owned(), wrote(schema)),
        ("a description", description.to_owned(), wrote(description)),
        ("not TOML", "[[steps".to_owned(), wrote("[[steps")),
        (
            "a value that is not a string",
            not_text.to_owned(),
            wrote(not_text),
        ),
    ];
    for (row, text, expected) in rows {
        assert_eq!(written(&text), expected, "{row}");
    }
}
