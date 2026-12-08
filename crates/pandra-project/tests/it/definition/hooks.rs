//! `[[hooks]]` entries and a plugin's `hooks` key.

use pandra_package::{HookEvent, Matcher};
use pandra_project::{Definition, HookEntry, Location};
use pandra_protocol::{IssueCode, ReservedEnv};

use super::{at, problems};

/// The two entries of the specification's example.
fn example_entries() -> Vec<HookEntry> {
    let entry = |event, matcher: &str, command: &str, timeout, location| HookEntry {
        event,
        matcher: Matcher::parse(matcher).expect("a matcher"),
        command: command.to_owned(),
        timeout,
        location,
    };
    vec![
        entry(
            HookEvent::PreToolUse,
            "Bash",
            "hooks/deny-force-push.sh",
            None,
            at(3, 1),
        ),
        entry(
            HookEvent::PostToolUse,
            "Edit|Write",
            "hooks/format.sh",
            Some(30),
            at(8, 1),
        ),
    ]
}

#[test]
fn hooks_parse() {
    let headers = r#"name = "a"

[[hooks]]
event = "PreToolUse"
matcher = "Bash"
command = "hooks/deny-force-push.sh"

[[hooks]]
event = "PostToolUse"
matcher = "Edit|Write"
command = "hooks/format.sh"
timeout = 30
"#;
    let inline = r#"name = "a"

hooks = [{ event = "PreToolUse", matcher = "Bash", command = "hooks/deny-force-push.sh" },
         { event = "PostToolUse", matcher = "Edit|Write", command = "hooks/format.sh", timeout = 30 }]
"#;
    let parsed = |text: &str| {
        Definition::parse(text, &ReservedEnv::pandra())
            .expect("a valid definition")
            .hooks()
            .to_vec()
    };
    assert_eq!(parsed(headers), example_entries(), "under headers");
    let mut inline_entries = example_entries();
    inline_entries[0].location = at(3, 10);
    inline_entries[1].location = at(4, 10);
    assert_eq!(parsed(inline), inline_entries, "inline");
}

#[test]
fn hook_problems_are_reported_together() {
    let long = "a".repeat(1025);
    let entries = [
        "event = \"SubagentStart\"\ncommand = \"hooks/a.sh\"\ntimeout = 5",
        "event = \"UserPromptSubmit\"\nmatcher = \"x\"\ncommand = \"hooks/a.sh\"",
        "event = \"PreToolUse\"\nmatcher = \"(?=x)\"\ncommand = \"hooks/a.sh\"",
        "event = \"Stop\"\ncommand = \"scripts/a.sh\"\ntimeout = 5",
        "event = \"Stop\"\ncommand = \"hooks/../a.sh\"\ntimeout = 5",
        "event = \"Stop\"\ncommand = \"/abs/a.sh\"\ntimeout = 5",
        "event = \"Stop\"\ncommand = \"hooks/\"\ntimeout = 5",
        "event = \"Stop\"\ncommand = \"hooks/a.sh\"\ntimeout = 0",
        "event = \"Stop\"\ncommand = \"hooks/a.sh\"\ntimeout = 2147484",
        &format!("event = \"PreToolUse\"\nmatcher = \"{long}\"\ncommand = \"hooks/a.sh\""),
        "event = \"Stop\"\ncommand = \"hooks/a.sh\"\nasync = true",
        "command = \"hooks/a.sh\"\ntimeout = 5\n# no event",
        "event = \"Stop\"\ntimeout = 5\n# no command",
    ];
    let mut text = "name = \"a\"\n".to_owned();
    for entry in entries {
        text.push_str("\n[[hooks]]\n");
        text.push_str(entry);
        text.push('\n');
    }

    let found: Vec<(Location, String, IssueCode)> = problems(&text)
        .into_iter()
        .map(|problem| (problem.location, problem.key.clone(), problem.kind.code()))
        .collect();

    let problem = |line, column, key: &str, code| (at(line, column), key.to_owned(), code);
    assert_eq!(
        found,
        [
            problem(4, 9, "hooks[0].event", IssueCode::ValueInvalid),
            problem(10, 1, "hooks[1].matcher", IssueCode::ValueInvalid),
            problem(15, 11, "hooks[2].matcher", IssueCode::ValueInvalid),
            problem(20, 11, "hooks[3].command", IssueCode::ValueInvalid),
            problem(25, 11, "hooks[4].command", IssueCode::ValueInvalid),
            problem(30, 11, "hooks[5].command", IssueCode::ValueInvalid),
            problem(35, 11, "hooks[6].command", IssueCode::ValueInvalid),
            problem(41, 11, "hooks[7].timeout", IssueCode::ValueInvalid),
            problem(46, 11, "hooks[8].timeout", IssueCode::ValueInvalid),
            problem(50, 11, "hooks[9].matcher", IssueCode::ValueInvalid),
            problem(56, 1, "hooks[10].async", IssueCode::KeyUnknown),
            problem(58, 1, "hooks[11].event", IssueCode::KeyMissing),
            problem(63, 1, "hooks[12].command", IssueCode::KeyMissing),
        ]
    );
}

#[test]
fn a_plugin_table_says_whether_it_takes_the_hooks() {
    let takes = |text: &str| {
        let definition =
            Definition::parse(&format!("name = \"a\"\n{text}"), &ReservedEnv::pandra())
                .expect("a valid definition");
        definition.plugins()[0].takes_hooks()
    };
    let rows = [
        (
            "under a header",
            "[plugins.p]\ngit = \"https://example.test/p.git\"\nhooks = false\n",
            false,
        ),
        (
            "inline",
            "plugins = { p = { git = \"https://example.test/p.git\", hooks = false } }\n",
            false,
        ),
        (
            "true",
            "[plugins.p]\ngit = \"https://example.test/p.git\"\nhooks = true\n",
            true,
        ),
        (
            "no key",
            "[plugins.p]\ngit = \"https://example.test/p.git\"\n",
            true,
        ),
    ];
    for (row, text, expected) in rows {
        assert_eq!(takes(text), expected, "{row}");
    }
    let found = problems(
        "name = \"a\"\n[plugins.p]\ngit = \"https://example.test/p.git\"\nhooks = \"no\"\n",
    );
    let keys: Vec<(&str, IssueCode)> = found
        .iter()
        .map(|problem| (problem.key.as_str(), problem.kind.code()))
        .collect();
    assert_eq!(keys, [("plugins.p.hooks", IssueCode::ValueInvalid)]);
}
