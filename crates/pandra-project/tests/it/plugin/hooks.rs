//! Reading a plugin's hooks: what is taken, what is not, and the files' bound.

use pandra_package::HookEvent;
use pandra_project::{
    NotTaken, NotTakenReason, PluginError, PluginHook, PluginHookProblem, PluginHooks, read_plugin,
    read_plugin_hooks,
};

use super::{AGENT_PLUGINS, CC, tree};

/// A tree's files, each a path and its contents.
type Files<'a> = Vec<(&'a str, &'a str)>;

/// The bound of a plugin's hooks files together, 1 MiB (`MAX_MANIFEST_BYTES`).
const HOOKS_BOUND: usize = 1 << 20;

fn hook(event: HookEvent, matcher: &str, command: &str, timeout: Option<u32>) -> PluginHook {
    PluginHook {
        event,
        matcher: matcher.to_owned(),
        command: command.to_owned(),
        timeout,
    }
}

fn not_taken(event: &str, reason: NotTakenReason) -> NotTaken {
    NotTaken {
        event: event.to_owned(),
        reason,
    }
}

/// A hooks file with one `command` handler running `command` on `event` with `matcher`.
fn one_hook(event: &str, matcher: &str, command: &str) -> String {
    format!(
        r#"{{"hooks":{{"{event}":[{{"matcher":"{matcher}","hooks":[{{"type":"command","command":"{command}"}}]}}]}}}}"#
    )
}

/// A hooks file with one `PreToolUse` group of `count` handlers under `matcher`.
fn group(matcher: &str, count: usize) -> String {
    let handlers = vec![r#"{"type":"command","command":"x"}"#; count].join(",");
    format!(r#"{{"hooks":{{"PreToolUse":[{{"matcher":"{matcher}","hooks":[{handlers}]}}]}}}}"#)
}

/// The ponytail plugin's `hooks/hooks.json`, shortened.
const PONYTAIL: &str = r#"{
  "description": "ponytail",
  "hooks": {
    "SessionStart": [{"matcher": "startup|resume", "hooks": [{"type": "command", "command": "node a.js", "timeout": 10, "statusMessage": "loading"}]}],
    "SubagentStart": [{"hooks": [{"type": "command", "command": "node c.js"}]}],
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "node b.js", "timeout": 5, "statusMessage": "reading"}]}]
  },
  "modules": ["band"]
}"#;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one row per form a plugin's hooks take"
)]
fn plugin_hooks_are_read() {
    let more = one_hook("PostToolUse", "Edit|Write", "b");
    let first = one_hook("PreToolUse", "Bash", "a");
    let inline = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"c"}]}]}}"#;
    let array = format!(r#"{{"name":"cc","hooks":["./more/hooks.json",{inline}]}}"#);
    let object = format!(r#"{{"name":"cc","hooks":{inline}}}"#);
    let handlers = r#"{"hooks":{"PreToolUse":[{"hooks":[
        {"type":"prompt","prompt":"x"},
        {"type":"command","command":"y","async":true}
    ]}]}}"#;
    let matchers = r#"{"hooks":{"PostToolUse":[
        {"matcher":"*","hooks":[{"type":"command","command":"a"}]},
        {"matcher":"Edit|Write","hooks":[{"type":"command","command":"b"}]}
    ]}}"#;
    let rows: [(&str, Files<'_>, PluginHooks); 6] = [
        (
            "ponytail's shape",
            vec![(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", PONYTAIL)],
            PluginHooks {
                taken: vec![
                    hook(
                        HookEvent::SessionStart,
                        "startup|resume",
                        "node a.js",
                        Some(10),
                    ),
                    hook(HookEvent::UserPromptSubmit, "", "node b.js", Some(5)),
                ],
                not_taken: vec![
                    not_taken("SubagentStart", NotTakenReason::Event),
                    not_taken(
                        "modules",
                        NotTakenReason::FileKey("hooks/hooks.json".to_owned()),
                    ),
                ],
            },
        ),
        (
            "the manifest's path and object, after hooks/hooks.json",
            vec![
                (CC, &array),
                ("hooks/hooks.json", &first),
                ("more/hooks.json", &more),
            ],
            PluginHooks {
                taken: vec![
                    hook(HookEvent::PreToolUse, "Bash", "a", None),
                    hook(HookEvent::PostToolUse, "Edit|Write", "b", None),
                    hook(HookEvent::Stop, "", "c", None),
                ],
                not_taken: Vec::new(),
            },
        ),
        (
            "the manifest's object alone",
            vec![(CC, &object)],
            PluginHooks {
                taken: vec![hook(HookEvent::Stop, "", "c", None)],
                not_taken: Vec::new(),
            },
        ),
        (
            "a prompt handler and a command handler with async",
            vec![(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", handlers)],
            PluginHooks {
                taken: Vec::new(),
                not_taken: vec![
                    not_taken(
                        "PreToolUse",
                        NotTakenReason::HandlerType("prompt".to_owned()),
                    ),
                    not_taken("PreToolUse", NotTakenReason::HandlerKey("async".to_owned())),
                ],
            },
        ),
        (
            "matchers as written",
            vec![(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", matchers)],
            PluginHooks {
                taken: vec![
                    hook(HookEvent::PostToolUse, "*", "a", None),
                    hook(HookEvent::PostToolUse, "Edit|Write", "b", None),
                ],
                not_taken: Vec::new(),
            },
        ),
        (
            "an Agent Plugins plugin's hooks/hooks.json",
            vec![("plugin.json", AGENT_PLUGINS), ("hooks/hooks.json", &first)],
            PluginHooks {
                taken: vec![hook(HookEvent::PreToolUse, "Bash", "a", None)],
                not_taken: Vec::new(),
            },
        ),
    ];
    for (label, files, expected) in rows {
        let tree = tree(&files);
        let plugin = read_plugin(&tree, None).expect(label);
        assert!(plugin.has_hooks, "{label}");
        let hooks = read_plugin_hooks(&tree, &plugin).expect(label);
        assert_eq!(hooks, expected, "{label}");
    }
}

#[test]
fn a_plugin_without_hooks_has_none() {
    let tree = tree(&[
        (CC, r#"{"name":"cc"}"#),
        ("skills/a/SKILL.md", &super::skill("a")),
    ]);
    let plugin = read_plugin(&tree, None).expect("a plugin");
    assert!(!plugin.has_hooks);
    assert_eq!(plugin.whole_digest, None);
    assert_eq!(
        read_plugin_hooks(&tree, &plugin).expect("no hooks"),
        PluginHooks::default()
    );
}

#[test]
fn hooks_that_cannot_be_read_fail_only_their_read() {
    // Valid JSON padded with spaces to `len` bytes.
    let padded = |len: usize| {
        let mut text = r#"{"hooks":{}}"#.to_owned();
        text.push_str(&" ".repeat(len - text.len()));
        text
    };
    let too_large = padded(HOOKS_BOUND + 1);
    let half = padded(HOOKS_BOUND / 2 + 1);
    let named = r#"{"name":"cc","hooks":"./more/hooks.json"}"#;
    // A path of about 4 KB that each of 1,000 unknown keys would copy, 4 MB in all.
    let long = format!("{}/hooks.json", vec!["d".repeat(200); 20].join("/"));
    let long_named = format!(r#"{{"name":"cc","hooks":"./{long}"}}"#);
    let keys: Vec<String> = (0..1000).map(|i| format!(r#""k{i}":0"#)).collect();
    let many_keys = format!(r#"{{"hooks":{{}},{}}}"#, keys.join(","));
    let rows: [(&str, Files<'_>, &str); 6] = [
        (
            "a file past the bound",
            vec![(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", &too_large)],
            "hooks/hooks.json",
        ),
        (
            "two files that fit one by one",
            vec![
                (CC, named),
                ("hooks/hooks.json", &half),
                ("more/hooks.json", &half),
            ],
            "more/hooks.json",
        ),
        (
            "a file that is not JSON",
            vec![(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", "{")],
            "hooks/hooks.json",
        ),
        (
            "a file not in the format",
            vec![
                (CC, r#"{"name":"cc"}"#),
                ("hooks/hooks.json", r#"{"hooks":[]}"#),
            ],
            "hooks/hooks.json",
        ),
        (
            "a path outside the plugin",
            vec![(CC, r#"{"name":"cc","hooks":"./../x.json"}"#)],
            "./../x.json",
        ),
        (
            "a long path copied for each unknown key",
            vec![(CC, &long_named), (&long, &many_keys)],
            &long,
        ),
    ];
    for (label, files, path) in rows {
        let tree = tree(&files);
        let plugin = read_plugin(&tree, None).expect(label);
        assert!(plugin.has_hooks, "{label}");
        assert_eq!(plugin.whole_digest, Some(tree.digest()), "{label}");
        let error = read_plugin_hooks(&tree, &plugin).expect_err(label);
        assert!(
            matches!(&error, PluginError::Manifest { path: at, .. } if at == path),
            "{label}: {error:?}"
        );
    }
}

#[test]
fn plugin_hooks_are_checked_when_taken() {
    let many: Vec<String> = (0..1001)
        .map(|i| format!(r#"{{"type":"command","command":"c{i}"}}"#))
        .collect();
    let many = format!(
        r#"{{"hooks":{{"Stop":[{{"hooks":[{}]}}]}}}}"#,
        many.join(",")
    );
    let late =
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"c","timeout":2147484}]}]}}"#;
    let long = "a".repeat(2000);
    // About 15,000 handlers under a 500 KB matcher fit the 1 MiB bound; copying the matcher into
    // each would take about 7 GiB before the check.
    let huge = "a".repeat(500_000);
    let rows: [(&str, String, &str, PluginHookProblem); 5] = [
        (
            "a matcher only JavaScript reads",
            one_hook("PreToolUse", "(?!x)", "c"),
            "(?!x)",
            PluginHookProblem::Matcher(pandra_package::MatcherError::Regex(String::new())),
        ),
        (
            "one hook past the bound",
            many,
            "",
            PluginHookProblem::TooMany,
        ),
        (
            "a timeout past the bound",
            late.to_owned(),
            "",
            PluginHookProblem::Timeout,
        ),
        (
            "a matcher past the bound in a group of hooks",
            group(&long, 3),
            &long,
            PluginHookProblem::Matcher(pandra_package::MatcherError::TooLong),
        ),
        (
            "a long matcher over many hooks",
            group(&huge, 15_000),
            &huge,
            PluginHookProblem::TooMany,
        ),
    ];
    for (label, file, matcher, problem) in rows {
        let tree = tree(&[(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", &file)]);
        let plugin = read_plugin(&tree, None).expect(label);
        let hooks = read_plugin_hooks(&tree, &plugin).expect(label);
        let error = hooks.check().expect_err(label);
        let PluginError::Hook {
            matcher: at,
            problem: found,
            ..
        } = &error
        else {
            panic!("{label}: {error:?}");
        };
        assert_eq!(at, matcher, "{label}");
        assert_eq!(
            std::mem::discriminant(found),
            std::mem::discriminant(&problem),
            "{label}: {found:?}"
        );
    }
}

/// The read of a crafted group, a 500 KB matcher over 15,000 handlers within the files' bound,
/// keeps of the matchers at most twice that bound, instead of a copy for each handler.
#[test]
fn a_long_matcher_over_many_hooks_is_not_copied_into_each() {
    let file = group(&"a".repeat(500_000), 15_000);
    let tree = tree(&[(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", &file)]);
    let plugin = read_plugin(&tree, None).expect("the plugin");

    let hooks = read_plugin_hooks(&tree, &plugin).expect("the hooks");

    let kept: usize = hooks.taken.iter().map(|hook| hook.matcher.len()).sum();
    assert!(kept <= 2 * HOOKS_BOUND, "{kept} bytes of matchers kept");
}

#[test]
fn a_matcher_that_matches_every_value_passes_the_check() {
    for matcher in ["*", ""] {
        let file = one_hook("PreToolUse", matcher, "c");
        let tree = tree(&[(CC, r#"{"name":"cc"}"#), ("hooks/hooks.json", &file)]);
        let plugin = read_plugin(&tree, None).expect(matcher);
        let hooks = read_plugin_hooks(&tree, &plugin).expect(matcher);
        assert!(hooks.check().is_ok(), "{matcher:?}: {:?}", hooks.check());
    }
}
