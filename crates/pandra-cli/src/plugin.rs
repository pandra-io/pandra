//! The lines about plugins: what `add` and `lock` say a plugin brings and leaves out.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use pandra_ops::{SkillNamespaces, not_taken_text};
use pandra_package::{Escaped, ShellCommand, Untrusted};
use pandra_protocol::{LeftOutKind, MarkedHook, PluginReport, PluginVersion};

use crate::project::short_commit;
use crate::render::{KvSection, comma_list};

/// The columns between the longest label of a block and what follows it.
const LABEL_GAP: usize = 4;

/// The columns between the longest server name and what it runs.
const SERVER_GAP: usize = 2;

/// Each plugin's block, each after a blank line: its version, the skills taken and left out,
/// what changed since the previous pin, and what the agent does not take.
pub(crate) fn plugins_text(reports: &[PluginReport]) -> String {
    let mut text = String::new();
    for report in reports {
        plugin_text(&mut text, report);
    }
    text
}

/// One plugin's block.
fn plugin_text(text: &mut String, report: &PluginReport) {
    let name = Untrusted(&report.name).to_string();
    // A report's skills are under the plugin's namespace, as Pandra names a skill everywhere.
    let namespaces: SkillNamespaces = report
        .skills
        .iter()
        .chain(&report.excluded)
        .chain(&report.unlisted)
        .chain(&report.added)
        .chain(&report.changed)
        .chain(&report.removed)
        .map(|skill| (skill.clone(), report.name.clone()))
        .collect();
    let names = |skills: &[String]| -> String {
        comma_list(
            skills
                .iter()
                .map(|skill| Untrusted(namespaces.shown(skill))),
            ", ",
        )
    };
    let _ = writeln!(text, "\n{}", heading(&name, report));
    if report.skills.is_empty() {
        let _ = writeln!(text, "  skills (0)");
    } else {
        let _ = writeln!(
            text,
            "  skills ({}): {}",
            report.skills.len(),
            names(&report.skills)
        );
    }
    // A skill the table's `skills` does not name is listed when it is new, so an upgrade shows
    // what the plugin added without taking it; the rest were left out before.
    let unlisted: BTreeSet<&String> = report.unlisted.iter().collect();
    let (not_taken, added): (Vec<String>, Vec<String>) = report
        .added
        .iter()
        .cloned()
        .partition(|skill| unlisted.contains(skill));
    for (label, skills) in [
        ("left out by exclude-skills", &report.excluded),
        ("added", &added),
        ("not taken, new since the previous pin", &not_taken),
        ("changed", &report.changed),
        ("removed", &report.removed),
    ] {
        if !skills.is_empty() {
            let _ = writeln!(text, "  {label}: {}", names(skills));
        }
    }
    hooks_text(text, report);
    left_out_text(text, &name, report);
    servers_text(text, &name, report);
    if !report.dependencies.is_empty() {
        let _ = writeln!(
            text,
            "\n{name} depends on these plugins, which are not added:"
        );
        for dependency in &report.dependencies {
            let version = dependency
                .version
                .as_deref()
                .map_or_default(|version| format!(" {}", Untrusted(version)));
            let _ = writeln!(text, "  {}{version}", Untrusted(&dependency.name));
        }
        let _ = writeln!(
            text,
            "    If the agent needs one, add it with `pandra add --plugin <source>`."
        );
    }
}

/// `Plugin <name> <current pin>`, or `Plugin <name>` when the pin has nothing to show; what the
/// pin moved from is in the lockfile's lines.
fn heading(name: &str, report: &PluginReport) -> String {
    let side = version_text(&report.now);
    if side.is_empty() {
        format!("Plugin {name}")
    } else {
        format!("Plugin {name} {side}")
    }
}

/// `<version> (<ref>, commit <commit>)`, the ref as `branch <name>` or `tag <name>`; without a
/// version, `commit <commit> (<ref>)`. Each part is left out when the pin lacks it.
fn version_text(pin: &PluginVersion) -> String {
    let commit = pin
        .revision
        .as_deref()
        .map(|revision| format!("commit {}", Untrusted(short_commit(revision))));
    let shown_ref = pin.git_ref.as_deref().map(ref_text);
    match (&pin.version, commit, shown_ref) {
        (Some(version), Some(commit), Some(shown_ref)) => {
            format!("{} ({shown_ref}, {commit})", Untrusted(version))
        }
        (Some(version), Some(commit), None) => format!("{} ({commit})", Untrusted(version)),
        (Some(version), None, _) => Untrusted(version).to_string(),
        (None, Some(commit), Some(shown_ref)) => format!("{commit} ({shown_ref})"),
        (None, Some(commit), None) => commit,
        (None, None, _) => String::new(),
    }
}

/// A full ref name as people read it, `branch <name>` or `tag <name>` with the name inert and
/// whole, so that two refs a diff compares never show alike, or the commit of a `rev` as
/// `rev <first 12 characters>`, as other commits are shown.
pub(crate) fn ref_text(full: &str) -> String {
    if let Some(branch) = full.strip_prefix("refs/heads/") {
        format!("branch {}", Escaped(branch))
    } else if let Some(tag) = full.strip_prefix("refs/tags/") {
        format!("tag {}", Escaped(tag))
    } else {
        format!("rev {}", Escaped(short_commit(full)))
    }
}

/// The hooks the agent takes, each with `(new)` when it is new since the previous pin, and a line
/// when the plugin's files changed since then.
fn hooks_text(text: &mut String, report: &PluginReport) {
    marked_hooks_text(text, &report.hooks);
    if report.hook_files_changed {
        let _ = writeln!(
            text,
            "  hooks: the plugin's files changed since the previous pin"
        );
    }
}

/// The `hooks (N):` group of a plugin's or a base's block: each hook on its own line, marked
/// `(new)` when it is new since the previous pin.
pub(crate) fn marked_hooks_text(text: &mut String, hooks: &[MarkedHook]) {
    if !hooks.is_empty() {
        let _ = writeln!(text, "  hooks ({}):", hooks.len());
    }
    for marked in hooks {
        let new = if marked.new { "  (new)" } else { "" };
        let _ = writeln!(text, "    {}{new}", ShellCommand(&marked.hook.line()));
    }
}

/// What of the plugin's hooks is not taken, as one line: each part with why, or what leaves them
/// all out.
fn hooks_left_out(report: &PluginReport) -> Option<String> {
    if let Some(cause) = &report.hooks_left_out {
        return Some(format!("all, by {}", Untrusted(cause)));
    }
    let parts: Vec<String> = report.hooks_not_taken.iter().map(not_taken_text).collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// The parts of the plugin the agent does not take, one kind a line, its hooks first.
fn left_out_text(text: &mut String, name: &str, report: &PluginReport) {
    let hooks = hooks_left_out(report);
    if report.left_out.is_empty() && hooks.is_none() {
        return;
    }
    let _ = writeln!(
        text,
        "\nPandra takes only the skills and hooks of a plugin. These parts of {name} are not in the agent:"
    );
    let mut section = KvSection::new("  ", LABEL_GAP);
    if let Some(hooks) = hooks {
        section.push("hooks", hooks);
    }
    for part in &report.left_out {
        let paths: Vec<String> = part
            .paths
            .iter()
            .map(|path| Untrusted(path).to_string())
            .collect();
        let more = if part.more > 0 {
            format!(", and {} more", part.more)
        } else {
            String::new()
        };
        section.push(kind_label(part.kind), format!("{}{more}", paths.join(", ")));
    }
    section.write_to(text);
}

/// The plugin's MCP servers with what each runs or connects to.
fn servers_text(text: &mut String, name: &str, report: &PluginReport) {
    if report.mcp_servers.is_empty() {
        return;
    }
    let _ = writeln!(
        text,
        "\n{name} defines MCP servers, which a plugin cannot bring:"
    );
    let mut section = KvSection::new("  ", SERVER_GAP);
    for server in &report.mcp_servers {
        let runs = if server.runs.is_empty() {
            "has no command".to_owned()
        } else if server.runs.starts_with("https://") || server.runs.starts_with("http://") {
            format!("connects to {}", Untrusted(&server.runs))
        } else {
            format!("runs `{}`", Untrusted(&server.runs))
        };
        section.push(Untrusted(&server.name).to_string(), runs);
    }
    section.write_to(text);
    if report.more_servers > 0 {
        let _ = writeln!(
            text,
            "  and {} more, which are not listed",
            report.more_servers
        );
    }
    let _ = writeln!(
        text,
        "    If the agent needs one, add it as its own with `pandra add --mcp`."
    );
}

/// A kind of part as people read it.
fn kind_label(kind: LeftOutKind) -> &'static str {
    match kind {
        LeftOutKind::Commands => "commands",
        LeftOutKind::Subagents => "subagents",
        LeftOutKind::OutputStyles => "output styles",
        LeftOutKind::Workflows => "workflows",
        LeftOutKind::Themes => "themes",
        LeftOutKind::Monitors => "monitors",
        LeftOutKind::Bin => "bin",
        LeftOutKind::Lsp => "LSP servers",
        LeftOutKind::Settings => "settings",
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::{
        ErrorCode, ErrorObject, HookSummary, Issue, IssueCode, LeftOutKind, LeftOutPart,
        MarkedHook, NotTakenHook, Origin, PluginDependency, PluginReport, PluginServerReport,
        PluginVersion,
    };
    use serde_json::json;

    use super::{plugins_text, version_text};
    use crate::render::{Coloring, error_text};

    /// A report whose every plugin-chosen string holds an escape and a carriage return.
    fn hostile_report() -> PluginReport {
        let hostile = |text: &str| format!("{text}\u{1b}[2J\r");
        PluginReport {
            name: "demo".to_owned(),
            now: PluginVersion {
                version: Some(hostile("1.0")),
                revision: None,
                git_ref: None,
            },
            previous: None,
            skills: vec!["a".to_owned()],
            excluded: Vec::new(),
            unlisted: Vec::new(),
            added: Vec::new(),
            changed: Vec::new(),
            removed: Vec::new(),
            left_out: vec![LeftOutPart {
                kind: LeftOutKind::Commands,
                paths: vec![hostile("commands/x.md")],
                more: 0,
            }],
            mcp_servers: vec![PluginServerReport {
                name: hostile("srv"),
                runs: hostile("node x.js"),
            }],
            more_servers: 0,
            dependencies: vec![PluginDependency {
                name: hostile("dep"),
                version: Some(hostile("2")),
            }],
            refers_outside: Vec::new(),
            hooks: vec![MarkedHook {
                hook: HookSummary {
                    event: "PreToolUse".to_owned(),
                    matcher: None,
                    runs: hostile("sh x.sh"),
                    plugin: None,
                },
                new: false,
            }],
            hooks_not_taken: vec![
                NotTakenHook {
                    event: hostile("Sub"),
                    reason: hostile("why"),
                    file: None,
                },
                NotTakenHook {
                    event: "modules".to_owned(),
                    reason: "a key Pandra does not read".to_owned(),
                    file: Some(hostile("hooks/h.json")),
                },
            ],
            hook_files_changed: false,
            hooks_left_out: None,
        }
    }

    #[test]
    fn plugin_text_reaches_the_terminal_escaped() {
        let text = plugins_text(&[hostile_report()]);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\r'), "{text:?}");
        for escaped in [
            "1.0\\u{1b}[2J\\r",
            "commands/x.md\\u{1b}[2J\\r",
            "srv\\u{1b}[2J\\r",
            "node x.js\\u{1b}[2J\\r",
            "dep\\u{1b}[2J\\r 2\\u{1b}[2J\\r",
            "Sub\\u{1b}[2J\\r (why\\u{1b}[2J\\r)",
            "modules in hooks/h.json\\u{1b}[2J\\r",
        ] {
            assert!(text.contains(escaped), "{escaped} in {text}");
        }
    }

    /// A new skill the table does not name is listed apart from the ones it adds; one it never
    /// named before is not listed again.
    #[test]
    fn a_new_skill_not_taken_is_listed_apart() {
        let report = PluginReport {
            skills: vec!["a".to_owned(), "d".to_owned()],
            unlisted: vec!["b".to_owned(), "c".to_owned()],
            added: vec!["c".to_owned(), "d".to_owned()],
            ..hostile_report()
        };
        let text = plugins_text(&[report]);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.contains(&"  added: demo:d"), "{text}");
        assert!(
            lines.contains(&"  not taken, new since the previous pin: demo:c"),
            "{text}"
        );
        assert!(!text.contains("demo:b"), "{text}");
    }

    /// The hooks taken follow the skills, each marked when new, and what is not taken heads the
    /// parts left out, or a table's `hooks = false` stands for all of them.
    #[test]
    fn a_plugin_s_hooks_are_listed() {
        let hook = |runs: &str, new| MarkedHook {
            hook: HookSummary {
                event: "SessionStart".to_owned(),
                matcher: Some("startup".to_owned()),
                runs: runs.to_owned(),
                plugin: None,
            },
            new,
        };
        let taken = PluginReport {
            hooks: vec![hook("node a.js", false), hook("node b.js", true)],
            hooks_not_taken: vec![NotTakenHook {
                event: "SubagentStart".to_owned(),
                reason: "an event Pandra does not deliver".to_owned(),
                file: None,
            }],
            hook_files_changed: true,
            ..hostile_report()
        };
        let left_out = PluginReport {
            hooks: Vec::new(),
            hooks_not_taken: Vec::new(),
            hooks_left_out: Some("hooks = false (pandra.toml:8)".to_owned()),
            ..hostile_report()
        };
        let rows = [
            (
                "taken",
                taken,
                "  skills (1): demo:a\n  hooks (2):\n    SessionStart startup runs node a.js\n    SessionStart startup runs node b.js  (new)\n  hooks: the plugin's files changed since the previous pin\n\nPandra takes only the skills and hooks of a plugin. These parts of demo are not in the agent:\n  hooks       SubagentStart (an event Pandra does not deliver)\n  commands    ",
            ),
            (
                "left out",
                left_out,
                "  skills (1): demo:a\n\nPandra takes only the skills and hooks of a plugin. These parts of demo are not in the agent:\n  hooks       all, by hooks = false (pandra.toml:8)\n  commands    ",
            ),
        ];
        for (label, report, expected) in rows {
            let text = plugins_text(&[report]);
            assert!(text.contains(expected), "{label}: {text}");
        }
    }

    #[test]
    fn a_dotted_plugin_header_is_shown_as_written() {
        let error = ErrorObject {
            code: ErrorCode::SourceInvalid,
            origin: Origin::Pandra,
            message: "two skills are named `x`".to_owned(),
            issues: vec![
                Issue {
                    code: IssueCode::PluginNameMismatch,
                    message: "rename".to_owned(),
                    details: Some(json!({"rename_to": "[plugins.\"a.b\"]"})),
                },
                Issue {
                    code: IssueCode::SkillDuplicate,
                    message: "x from [plugins.\"c.d\"]".to_owned(),
                    details: None,
                },
            ],
            details: Some(json!({"exclude": {
                "owner": "c.d",
                "table": "[plugins.\"c.d\"]\npath = \"../q\"\nexclude-skills = [\"x\"]",
                "other": {"owner": "a.b", "header": "[plugins.\"a.b\"]"},
            }})),
            remediation: Vec::new(),
        };

        let text = error_text(&error, Coloring::Off);

        assert!(
            text.contains("\nRename the table to:\n  [plugins.\"a.b\"]\n"),
            "{text}"
        );
        assert!(text.contains("\n  [plugins.\"c.d\"]\n"), "{text}");
        assert!(
            text.contains("add the same line to [plugins.\"a.b\"]."),
            "{text}"
        );
    }

    #[test]
    fn a_pin_shows_the_ref_it_was_resolved_from() {
        let pin = |version: Option<&str>, git_ref: Option<&str>| PluginVersion {
            version: version.map(str::to_owned),
            revision: Some("9".repeat(40)),
            git_ref: git_ref.map(str::to_owned),
        };
        let rows = [
            (
                Some("5.3.3"),
                Some("refs/heads/main"),
                "5.3.3 (branch main, commit 999999999999)",
            ),
            (
                Some("5.3.3"),
                Some("refs/tags/v5.3.3"),
                "5.3.3 (tag v5.3.3, commit 999999999999)",
            ),
            (Some("5.3.3"), None, "5.3.3 (commit 999999999999)"),
            (
                None,
                Some("refs/heads/master"),
                "commit 999999999999 (branch master)",
            ),
            (None, None, "commit 999999999999"),
        ];
        for (version, git_ref, shown) in rows {
            assert_eq!(version_text(&pin(version, git_ref)), shown);
        }
        let hostile = pin(Some("1"), Some("refs/heads/a\u{1b}[2J"));
        assert_eq!(
            version_text(&hostile),
            "1 (branch a\\u{1b}[2J, commit 999999999999)"
        );
    }
}
