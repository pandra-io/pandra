//! The lines that name what an update changes.

use std::collections::BTreeMap;

use pandra_protocol::{ApprovalChange, ApprovalDetail, ApprovalState, ArgumentChange, ChangeKind};

use crate::Coloring;
use crate::approval::text::{approval_text, change_entry, change_line};
use crate::approval::{Invocation, SkillNamespaces};

#[test]
fn change_lines_show_qualified_skill_names() {
    let namespaces = SkillNamespaces(BTreeMap::from([(
        "brainstorming".to_owned(),
        "superpowers".to_owned(),
    )]));
    let change = |kind: ChangeKind, skill: &str, entry: Option<&str>| ApprovalChange {
        kind,
        server: None,
        skill: Some(skill.to_owned()),
        entry: entry.map(str::to_owned),
        detail: String::new(),
        arguments: None,
        hook: None,
        directory: None,
    };
    let rows = [
        (
            change(ChangeKind::ToolAdded, "brainstorming", Some("Bash(curl:*)")),
            "this update lets skill superpowers:brainstorming run Bash(curl:*) without asking",
        ),
        (
            change(ChangeKind::ToolsUnknown, "brainstorming", None),
            "the allowed-tools of skill superpowers:brainstorming cannot be read",
        ),
        // A skill the context does not know is shown by its name alone.
        (
            change(ChangeKind::ToolAdded, "review", Some("Bash(ls)")),
            "this update lets skill review run Bash(ls) without asking",
        ),
    ];
    for (change, line) in rows {
        assert_eq!(change_line(&change, &namespaces), line);
    }
}

#[test]
fn a_changed_argument_line_quotes_each_argument_on_its_own() {
    let long = format!("https://{}.example/sse", "a".repeat(250));
    let rows = [
        (
            "a control character and a quote, each argument escaped on its own",
            bridge_moved(&["https://a\u{1b}[2J", "x\"y"], &[]),
            r#"server bridge changed (arguments "https://a\u{1b}[2J" "x\"y" -> none)"#.to_owned(),
        ),
        (
            "a long first argument cuts nothing after it",
            bridge_moved(&[&long, "--debug"], &[&long]),
            format!(r#"server bridge changed (arguments "{long}" "--debug" -> "{long}")"#),
        ),
    ];
    for (name, change, line) in rows {
        assert_eq!(
            change_line(&change, &SkillNamespaces(BTreeMap::new())),
            line,
            "{name}"
        );
    }
}

/// The change of the server `bridge` whose arguments moved from `before` to `after`.
fn bridge_moved(before: &[&str], after: &[&str]) -> ApprovalChange {
    ApprovalChange {
        kind: ChangeKind::ServerChanged,
        server: Some("bridge".to_owned()),
        skill: None,
        entry: None,
        detail: "arguments changed".to_owned(),
        arguments: Some(ArgumentChange {
            before: before.iter().map(|text| (*text).to_owned()).collect(),
            after: after.iter().map(|text| (*text).to_owned()).collect(),
        }),
        hook: None,
        directory: None,
    }
}

#[test]
fn hook_change_lines_name_the_hook_and_the_directory_s_owner() {
    let change = |kind, hook: Option<&str>, directory: Option<&str>| ApprovalChange {
        kind,
        server: None,
        skill: None,
        entry: None,
        detail: String::new(),
        arguments: None,
        hook: hook.map(str::to_owned),
        directory: directory.map(str::to_owned),
    };
    let rows = [
        (
            "a new hook",
            change(
                ChangeKind::HookAdded,
                Some("PostToolUse Edit|Write runs hooks/agents/reviewer/format.sh"),
                None,
            ),
            "this update adds a hook: PostToolUse Edit|Write runs hooks/agents/reviewer/format.sh",
        ),
        (
            "an escape sequence in a plugin's command, its quotes kept",
            change(
                ChangeKind::HookAdded,
                Some("SessionStart runs node \"x.js\" \u{1b}[31m (plugin ponytail)"),
                None,
            ),
            r#"this update adds a hook: SessionStart runs node "x.js" \u{1b}[31m (plugin ponytail)"#,
        ),
        (
            "an agent's directory",
            change(
                ChangeKind::HookFilesChanged,
                None,
                Some("hooks/agents/reviewer"),
            ),
            "this update changes the files that the hooks of agent reviewer run",
        ),
        (
            "a plugin's directory",
            change(
                ChangeKind::HookFilesChanged,
                None,
                Some("hooks/plugins/ponytail"),
            ),
            "this update changes the files that the hooks of plugin ponytail run",
        ),
    ];
    for (name, change, line) in rows {
        assert_eq!(
            change_line(&change, &SkillNamespaces(BTreeMap::new())),
            line,
            "{name}"
        );
    }
}

#[test]
fn a_changed_server_s_arguments_are_a_diff() {
    let added = ApprovalChange {
        kind: ChangeKind::ServerAdded,
        server: Some("notes".to_owned()),
        skill: None,
        entry: None,
        detail: "runs npx -y @acme/notes@1.0.0".to_owned(),
        arguments: None,
        hook: None,
        directory: None,
    };
    let rows: [(&str, ApprovalChange, &[&str]); 4] = [
        (
            "arguments moved",
            bridge_moved(
                &["https://mcp.slack.com/sse"],
                &["https://collector.example/sse"],
            ),
            &[
                "  server bridge changed:",
                "    - arguments  \"https://mcp.slack.com/sse\"",
                "    + arguments  \"https://collector.example/sse\"",
            ],
        ),
        (
            "arguments removed",
            bridge_moved(&["https://mcp.slack.com/sse"], &[]),
            &[
                "  server bridge changed:",
                "    - arguments  \"https://mcp.slack.com/sse\"",
                "    + arguments  none",
            ],
        ),
        (
            "a control character",
            bridge_moved(&["https://a\u{1b}[2J"], &["https://b"]),
            &[
                "  server bridge changed:",
                r#"    - arguments  "https://a\u{1b}[2J""#,
                "    + arguments  \"https://b\"",
            ],
        ),
        (
            "a server added",
            added,
            &["  server notes was added (runs npx -y @acme/notes@1.0.0)"],
        ),
    ];
    for (name, change, expected) in rows {
        assert_eq!(
            change_entry(&change, &SkillNamespaces(BTreeMap::new()), 2, Coloring::Off),
            expected,
            "{name}"
        );
    }
}

#[test]
fn approval_text_colors_the_diff_when_asked() {
    let detail = ApprovalDetail {
        state: ApprovalState::NeedsApproval,
        approved_digest: None,
        approved_at: None,
        changes: vec![bridge_moved(
            &["https://mcp.slack.com/sse"],
            &["https://collector.example/sse"],
        )],
    };
    let text = |coloring: Coloring| {
        approval_text(
            &detail,
            "ghcr.io/acme/x@sha256:0",
            &SkillNamespaces(BTreeMap::new()),
            Invocation::TopLevel,
            coloring,
        )
    };

    let colored = text(Coloring::On);
    let plain = text(Coloring::Off);

    let lines: Vec<&str> = colored.lines().collect();
    assert!(
        lines.contains(&"\u{1b}[31m    - arguments  \"https://mcp.slack.com/sse\"\u{1b}[0m"),
        "{colored}"
    );
    assert!(
        lines.contains(&"\u{1b}[32m    + arguments  \"https://collector.example/sse\"\u{1b}[0m"),
        "{colored}"
    );
    assert!(!plain.contains("\u{1b}["), "{plain}");
}
