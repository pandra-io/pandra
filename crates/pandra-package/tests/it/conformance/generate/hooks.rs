//! The invalid hooks: the rules of a hook object, of `hooks`, and of the package's `hooks/`.

use pandra_package::{FieldProblem, FileMode, ManifestError, PackageError, Tree};
use serde_json::{Value, json};

use super::{Case, Invalid, Pair, at, field, jcs, manifest, manifests, package_error, shape};
use crate::conformance::{Input, Rejection, package_path};

/// An agent's own hook, as the minimal agent's package writes it.
fn own_hook() -> Value {
    json!({"event": "PreToolUse", "matcher": "Bash", "path": "hooks/agents/minimal/deny.sh"})
}

/// A plugin's hook.
fn plugin_hook() -> Value {
    json!({"command": "node \"${CLAUDE_PLUGIN_ROOT}/x.js\"", "event": "SessionStart", "plugin": "ponytail"})
}

/// The minimal manifest with the hook `hook`, and the same after `change` of the hook.
fn hook_changed(hook: &Value, change: fn(&mut Value)) -> Pair {
    let accepted = manifest(&json!({"hooks": [hook]}));
    let mut rejected = accepted.clone();
    change(at(&mut rejected, "/hooks/0"));
    Pair {
        accepted: Input::Manifest(jcs(&accepted)),
        rejected: Input::Manifest(jcs(&rejected)),
    }
}

/// Reports whether `r` rejects the manifest because `hooks[0]` breaks a rule of section 3.2 whose
/// text holds `words`.
fn hook_rule(r: &Rejection, words: &str) -> bool {
    matches!(r, Rejection::Manifest(ManifestError::Field { field, problem: FieldProblem::Hook(rule) })
        if field == "hooks[0]" && rule.contains(words))
}

/// The cases of a hook's event and matcher.
pub(super) fn hook_manifest_cases() -> Vec<Invalid> {
    let invalid = |name, rule, schema_detects, generate, expect| Invalid {
        name,
        rule,
        schema_detects,
        generate,
        expect,
    };
    vec![
        invalid(
            "hook-unknown-event",
            "3.2 hook events",
            true,
            || hook_changed(&own_hook(), |h| h["event"] = json!("SubagentStart")),
            |r| shape(r, "hooks[0].event"),
        ),
        invalid(
            "hook-matcher-on-stop",
            "3.2 matchers only on SessionStart, PreToolUse, and PostToolUse",
            true,
            || hook_changed(&own_hook(), |h| h["event"] = json!("Stop")),
            |r| hook_rule(r, "Stop does not take"),
        ),
        invalid(
            "hook-matcher-star",
            "3.2 a matcher of every value is omitted",
            true,
            || hook_changed(&own_hook(), |h| h["matcher"] = json!("*")),
            |r| matches!(r, Rejection::Manifest(ManifestError::NotCanonical)),
        ),
        invalid(
            "hook-matcher-empty",
            "3.2 an empty matcher is omitted",
            true,
            || hook_changed(&own_hook(), |h| h["matcher"] = json!("")),
            |r| matches!(r, Rejection::Manifest(ManifestError::NotCanonical)),
        ),
        invalid(
            "hook-matcher-lookahead",
            "3.2 a matcher's regular expression is one Rust's regex crate parses",
            false,
            || hook_changed(&own_hook(), |h| h["matcher"] = json!("(?=Bash)")),
            |r| hook_rule(r, "look-around"),
        ),
        invalid(
            "hook-matcher-too-long",
            "3.2 a matcher is at most 1,024 bytes",
            true,
            || hook_changed(&own_hook(), |h| h["matcher"] = json!("B".repeat(1025))),
            |r| hook_rule(r, "longer than 1024 bytes"),
        ),
    ]
}

/// The cases of what a hook runs.
pub(super) fn hook_run_cases() -> Vec<Invalid> {
    let invalid = |name, rule, schema_detects, generate, expect| Invalid {
        name,
        rule,
        schema_detects,
        generate,
        expect,
    };
    vec![
        invalid(
            "hook-path-and-command",
            "3.2 one of path and command",
            true,
            || {
                hook_changed(&own_hook(), |h| {
                    h["command"] = json!("true");
                    h["plugin"] = json!("ponytail");
                })
            },
            |r| shape(r, "hooks[0]"),
        ),
        invalid(
            "hook-neither-path-nor-command",
            "3.2 one of path and command",
            true,
            || {
                hook_changed(&own_hook(), |h| {
                    h.as_object_mut().expect("an object").remove("path");
                })
            },
            |r| shape(r, "hooks[0]"),
        ),
        invalid(
            "hook-command-without-plugin",
            "3.2 plugin with command",
            true,
            || {
                hook_changed(&plugin_hook(), |h| {
                    h.as_object_mut().expect("an object").remove("plugin");
                })
            },
            |r| shape(r, "hooks[0]"),
        ),
        invalid(
            "hook-plugin-with-path",
            "3.2 plugin only with command",
            true,
            || hook_changed(&own_hook(), |h| h["plugin"] = json!("ponytail")),
            |r| shape(r, "hooks[0]"),
        ),
        invalid(
            "hook-path-under-plugins",
            "3.2 a path lies under hooks/agents/<name>/",
            true,
            || hook_changed(&own_hook(), |h| h["path"] = json!("hooks/plugins/x/a.sh")),
            |r| hook_rule(r, "path must be a file below hooks/agents/<name>/"),
        ),
        invalid(
            "hook-path-under-skills",
            "3.2 a path lies under hooks/agents/<name>/",
            true,
            || hook_changed(&own_hook(), |h| h["path"] = json!("skills/a.sh")),
            |r| hook_rule(r, "path must be a file below hooks/agents/<name>/"),
        ),
    ]
}

/// The cases of a plugin hook's fields, the timeout, unknown fields, and the list of hooks.
pub(super) fn hook_value_cases() -> Vec<Invalid> {
    let invalid = |name, rule, schema_detects, generate, expect| Invalid {
        name,
        rule,
        schema_detects,
        generate,
        expect,
    };
    vec![
        invalid(
            "hook-command-empty",
            "3.2 a command is not empty",
            true,
            || hook_changed(&plugin_hook(), |h| h["command"] = json!("")),
            |r| hook_rule(r, "non-empty string without NUL"),
        ),
        invalid(
            "hook-command-nul",
            "3.2 a command has no NUL",
            true,
            || hook_changed(&plugin_hook(), |h| h["command"] = json!("true\u{0}x")),
            |r| hook_rule(r, "non-empty string without NUL"),
        ),
        invalid(
            "hook-plugin-name",
            "3.2 a plugin's name follows the namespace grammar",
            true,
            || hook_changed(&plugin_hook(), |h| h["plugin"] = json!("-bad")),
            |r| shape(r, "hooks[0]"),
        ),
        invalid(
            "hook-timeout-zero",
            "3.2 a timeout is at least 1 second",
            true,
            || {
                let hook = with(own_hook(), "timeout", json!(30));
                hook_changed(&hook, |h| h["timeout"] = json!(0))
            },
            |r| hook_rule(r, "timeout outside 1 to 2147483"),
        ),
        invalid(
            "hook-timeout-too-long",
            "3.2 a timeout is at most 2147483 seconds",
            true,
            || {
                let hook = with(own_hook(), "timeout", json!(2_147_483));
                hook_changed(&hook, |h| h["timeout"] = json!(2_147_484))
            },
            |r| hook_rule(r, "timeout outside 1 to 2147483"),
        ),
        invalid(
            "hook-unknown-field",
            "3.2 closed hook objects",
            true,
            || hook_changed(&own_hook(), |h| h["async"] = json!(true)),
            |r| shape(r, "hooks[0].async"),
        ),
        invalid(
            "hooks-empty",
            "3 empty hooks omitted",
            true,
            || manifests(&json!({}), |m| m["hooks"] = json!([])),
            |r| matches!(r, Rejection::Manifest(ManifestError::NotCanonical)),
        ),
        invalid(
            "too-many-hooks",
            "3.2 at most 1,000 hooks",
            true,
            || {
                let hooks = vec![own_hook(); 1000];
                manifests(&json!({"hooks": hooks}), |m| {
                    at(m, "/hooks")
                        .as_array_mut()
                        .expect("an array")
                        .push(own_hook());
                })
            },
            |r| field(r, "hooks", &FieldProblem::TooManyHooks),
        ),
    ]
}

/// `object` with the member `key` set to `value`.
fn with(mut object: Value, key: &str, value: Value) -> Value {
    object[key] = value;
    object
}

/// A package of the minimal agent with `hooks` and `files`, each a path, its contents, and
/// whether it is executable.
fn package(hooks: &[Value], files: &[(&str, &[u8], bool)]) -> Input {
    let agent = if hooks.is_empty() {
        jcs(&manifest(&json!({})))
    } else {
        jcs(&manifest(&json!({"hooks": hooks})))
    };
    let mut tree = Tree::new();
    tree.insert_file(package_path("agent.json"), agent, FileMode::Regular)
        .expect("agent.json");
    for (path, contents, executable) in files {
        let mode = if *executable {
            FileMode::Executable
        } else {
            FileMode::Regular
        };
        tree.insert_file(package_path(path), contents.to_vec(), mode)
            .unwrap_or_else(|e| panic!("{e}"));
    }
    Input::Archive(tree.to_archive())
}

/// The files of the package with both hooks, the agent's own and the plugin's.
const HOOK_FILES: [(&str, &[u8], bool); 3] = [
    ("hooks/agents/minimal/deny.sh", b"#!/bin/sh\nexit 0\n", true),
    ("hooks/agents/minimal/lib/common.sh", b"A=1\n", false),
    ("hooks/plugins/ponytail/x.js", b"console.log(1)\n", false),
];

/// The package with both hooks and their files, and the same with `files` added.
fn with_files(files: &[(&str, &[u8], bool)]) -> Pair {
    let hooks = [own_hook(), plugin_hook()];
    Pair {
        accepted: package(&hooks, &HOOK_FILES),
        rejected: package(&hooks, &[&HOOK_FILES[..], files].concat()),
    }
}

/// Reports whether `r` rejects the entry `at` under `hooks/`.
fn hooks_entry(r: &Rejection, at: &str) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::HooksEntry { path } if path == at),
    )
}

/// The package with the agent's own hook and its file, and the same with `file` in place of it.
fn own_file(file: (&'static str, &'static [u8], bool)) -> Pair {
    let hooks = [own_hook()];
    Pair {
        accepted: package(&hooks, &HOOK_FILES[..1]),
        rejected: package(&hooks, &[file]),
    }
}

/// The cases of where `hooks` may be and what `hooks/` may hold.
pub(super) fn hook_layout_cases() -> Vec<Case> {
    vec![
        Case {
            name: "hooks-json",
            rule: "3.2 hooks/ holds only agents/ and plugins/",
            generate: || with_files(&[("hooks/hooks.json", b"{\"hooks\":{}}", false)]),
            expect: |r| hooks_entry(r, "hooks/hooks.json"),
        },
        Case {
            name: "hooks-file",
            rule: "3 hooks is a directory",
            generate: || Pair {
                accepted: package(&[], &[]),
                rejected: package(&[], &[("hooks", b"x", false)]),
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::NotDirectory { path } if path == "hooks"),
                )
            },
        },
        Case {
            name: "hooks-agent-file",
            rule: "3.2 hooks/agents/ holds only directories",
            generate: || {
                let hooks = [own_hook()];
                let file = ("hooks/agents/reviewer", &b"x"[..], false);
                Pair {
                    accepted: package(&hooks, &HOOK_FILES[..1]),
                    rejected: package(&hooks, &[HOOK_FILES[0], file]),
                }
            },
            expect: |r| hooks_entry(r, "hooks/agents/reviewer"),
        },
        Case {
            name: "hooks-other-directory",
            rule: "3.2 hooks/ holds only agents/ and plugins/",
            generate: || with_files(&[("hooks/other/a.sh", b"#!/bin/sh\n", true)]),
            expect: |r| hooks_entry(r, "hooks/other"),
        },
    ]
}

/// The cases of the files a package's hooks run.
pub(super) fn hook_content_cases() -> Vec<Case> {
    vec![
        Case {
            name: "hook-file-missing",
            rule: "3.2 a hook's path is a file",
            generate: || own_file(("hooks/agents/minimal/other.sh", b"#!/bin/sh\n", true)),
            expect: |r| hook_file(r),
        },
        Case {
            name: "hook-file-directory",
            rule: "3.2 a hook's path is a regular file",
            generate: || own_file(("hooks/agents/minimal/deny.sh/x", b"#!/bin/sh\n", true)),
            expect: |r| hook_file(r),
        },
        Case {
            name: "hook-file-not-executable",
            rule: "3.2 a hook's file is executable",
            generate: || {
                own_file((
                    "hooks/agents/minimal/deny.sh",
                    b"#!/bin/sh\nexit 0\n",
                    false,
                ))
            },
            expect: |r| hook_file(r),
        },
        Case {
            name: "hook-agent-directory-unused",
            rule: "3.2 every directory under hooks/agents/ has a hook",
            generate: || with_files(&[("hooks/agents/old/a.sh", b"#!/bin/sh\n", true)]),
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::HookDirectoryUnused { path } if path == "hooks/agents/old"),
                )
            },
        },
        Case {
            name: "hook-plugin-directory-unused",
            rule: "3.2 every directory under hooks/plugins/ has a hook",
            generate: || {
                let hooks = [own_hook()];
                Pair {
                    accepted: package(&hooks, &HOOK_FILES[..2]),
                    rejected: package(&hooks, &HOOK_FILES),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::HookDirectoryUnused { path } if path == "hooks/plugins/ponytail"),
                )
            },
        },
        Case {
            name: "hook-plugin-directory-missing",
            rule: "3.2 a plugin's hook has its directory",
            generate: || {
                let hooks = [own_hook(), plugin_hook()];
                Pair {
                    accepted: package(&hooks, &HOOK_FILES),
                    rejected: package(&hooks, &HOOK_FILES[..2]),
                }
            },
            expect: |r| {
                package_error(
                    r,
                    |e| matches!(e, PackageError::HookDirectoryMissing { plugin } if plugin.as_str() == "ponytail"),
                )
            },
        },
    ]
}

/// Reports whether `r` rejects the file of the agent's own hook.
fn hook_file(r: &Rejection) -> bool {
    package_error(
        r,
        |e| matches!(e, PackageError::HookFile { path } if path == "hooks/agents/minimal/deny.sh"),
    )
}
