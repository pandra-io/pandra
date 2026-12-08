//! Adding strings to a list key and removing them in place.

use pandra_config::{EditError, Emptied};
use pandra_test_support::TempDir;

use super::{key, open_with};

fn items(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// A row of a change: its name, the file before, the key, the values, what the change returns,
/// and the file after.
type Row<'a> = (&'a str, &'a str, &'a str, &'a [&'a str], usize, &'a str);

/// What `append_strings` returns and leaves in the file, for each file before it.
#[test]
fn appends_keep_the_list_and_its_layout() {
    let rows: [Row<'_>; 5] = [
        (
            "no table yet",
            "",
            "policy.allow-hosts",
            &["a.test"],
            1,
            "[policy]\nallow-hosts = [\"a.test\"]\n",
        ),
        (
            "a list over several lines with a comment per entry",
            "[policy]\nallow-hosts = [\n  \"x.test\", # zero\n  \"a.test\", # one\n]\n",
            "policy.allow-hosts",
            &["b.test"],
            1,
            "[policy]\nallow-hosts = [\n  \"x.test\", # zero\n  \"a.test\", # one\n  \"b.test\",\n]\n",
        ),
        (
            "a value already there, and one given twice",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            "policy.allow-hosts",
            &["a.test", "c.test", "c.test"],
            1,
            "[policy]\nallow-hosts = [\"a.test\", \"c.test\"]\n",
        ),
        (
            "nothing new",
            "[policy]\nallow-hosts = [\"a.test\"]\n",
            "policy.allow-hosts",
            &["a.test"],
            0,
            "[policy]\nallow-hosts = [\"a.test\"]\n",
        ),
        (
            "an agent's inline table",
            "[agents.\"x\"]\npolicy = { allow-hosts = [\"a.test\"] }\n",
            "agents.\"x\".policy.allow-hosts",
            &["b.test"],
            1,
            "[agents.\"x\"]\npolicy = { allow-hosts = [\"a.test\", \"b.test\"] }\n",
        ),
    ];
    for (name, before, at, values, added, after) in rows {
        let temp = TempDir::new();
        let (_file, _lock, mut editor) = open_with(&temp, before);

        let count = editor.append_strings(&key(at), &items(values));

        assert_eq!(count, Ok(added), "{name}");
        assert_eq!(editor.text(), after, "{name}");
    }
}

/// What `remove_strings` returns and leaves in the file, for each file before it.
#[test]
fn removals_take_equal_entries_and_what_empties() {
    let rows: [(&str, &str, &[&str], usize, &str); 10] = [
        (
            "the last entry, with the bracket on its line",
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n  \"b.test\"]\n",
            &["b.test"],
            1,
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n]\n",
        ),
        (
            "an entry with the next on its line",
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n  \"b.test\", \"c.test\"]\n",
            &["b.test"],
            1,
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n \"c.test\"]\n",
        ),
        (
            "an empty list",
            "[policy]\nallow-hosts = []\n",
            &["a.test"],
            0,
            "[policy]\nallow-hosts = []\n",
        ),
        (
            "the middle entry, each comment kept with its own entry",
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n  \"b.test\", # two\n  \"c.test\", # three\n]\n",
            &["b.test"],
            1,
            "[policy]\nallow-hosts = [\n  \"a.test\", # one\n  \"c.test\", # three\n]\n",
        ),
        (
            "both of two equal entries",
            "[policy]\nallow-hosts = [\"a.test\", \"b.test\", \"a.test\"]\n",
            &["a.test"],
            2,
            "[policy]\nallow-hosts = [\"b.test\"]\n",
        ),
        (
            "an entry that only looks the same",
            "[policy]\nallow-hosts = [\"a.test:443\"]\n",
            &["a.test"],
            0,
            "[policy]\nallow-hosts = [\"a.test:443\"]\n",
        ),
        (
            "the last entry, with the table",
            "[defaults]\ntarget = \"w\"\n\n[policy]\nallow-hosts = [\"a.test\"]\n",
            &["a.test"],
            1,
            "[defaults]\ntarget = \"w\"\n",
        ),
        (
            "the last entry, the table kept for its preset",
            "[policy]\nnetwork-preset = \"open\"\nallow-hosts = [\"a.test\"]\n",
            &["a.test"],
            1,
            "[policy]\nnetwork-preset = \"open\"\n",
        ),
        (
            "a missing key",
            "[policy]\nnetwork-preset = \"open\"\n",
            &["a.test"],
            0,
            "[policy]\nnetwork-preset = \"open\"\n",
        ),
        (
            "the first entry",
            "[policy]\nallow-hosts = [\"a.test\", \"b.test\"]\n",
            &["a.test"],
            1,
            "[policy]\nallow-hosts = [\"b.test\"]\n",
        ),
    ];
    for (name, before, values, removed, after) in rows {
        let temp = TempDir::new();
        let (_file, _lock, mut editor) = open_with(&temp, before);

        let count = editor.remove_strings(
            &key("policy.allow-hosts"),
            &items(values),
            Emptied::RemoveKey,
        );

        assert_eq!(count, Ok(removed), "{name}");
        assert_eq!(editor.text(), after, "{name}");
    }
}

/// A key that holds a string is not a list, and neither change touches it.
#[test]
fn a_value_that_is_not_a_list_is_refused() {
    let temp = TempDir::new();
    let text = "[policy]\nallow-hosts = \"a.test\"\n";
    let (_file, _lock, mut editor) = open_with(&temp, text);
    let not_a_list = Err(EditError::NotAList {
        key: "policy.allow-hosts".to_owned(),
    });

    assert_eq!(
        editor.append_strings(&key("policy.allow-hosts"), &items(&["b.test"])),
        not_a_list
    );
    assert_eq!(
        editor.remove_strings(
            &key("policy.allow-hosts"),
            &items(&["a.test"]),
            Emptied::RemoveKey
        ),
        not_a_list
    );
    assert_eq!(editor.text(), text);
}

/// A list a removal empties is kept as `[]` when asked, and `push_strings` keeps repeats.
#[test]
fn an_emptied_list_can_stay_and_repeats_can_be_pushed() {
    let temp = TempDir::new();
    let (_file, _lock, mut editor) =
        open_with(&temp, "[agents.\"x\"]\nskill-sources = [\"pandra\"]\n");
    let kept = editor.remove_strings(
        &key("agents.\"x\".skill-sources"),
        &items(&["pandra"]),
        Emptied::KeepList,
    );
    assert_eq!(kept, Ok(1));
    assert_eq!(editor.text(), "[agents.\"x\"]\nskill-sources = []\n");

    let temp = TempDir::new();
    let (_file, _lock, mut editor) = open_with(
        &temp,
        "[targets.w]\nharness = \"claude-code\"\nargs = [\"--add-dir\", \"/a\"] # mine\n",
    );
    let pushed = editor.push_strings(&key("targets.w.args"), &items(&["--add-dir", "/b"]));
    assert_eq!(pushed, Ok(2));
    assert_eq!(
        editor.text(),
        "[targets.w]\nharness = \"claude-code\"\nargs = [\"--add-dir\", \"/a\", \"--add-dir\", \"/b\"] # mine\n"
    );
}
