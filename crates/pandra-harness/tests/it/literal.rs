//! Prompts a harness would read as one of its commands.

use pandra_harness::listed_command;

#[test]
fn listed_commands_are_refused_and_paths_are_not() {
    let commands = ["mcp".to_owned(), "skill:review".to_owned()];
    let rows: [(&str, Option<&str>); 5] = [
        ("/mcp x", Some("mcp")),
        // Pi cuts a template's name at JavaScript's `\s`, which has U+FEFF.
        ("/mcp\u{feff}x", Some("mcp")),
        ("/skill:review", Some("skill:review")),
        ("/tmp/a is broken", None),
        ("mcp", None),
    ];
    for (prompt, expected) in rows {
        assert_eq!(listed_command(prompt, &commands), expected, "{prompt}");
    }
}
