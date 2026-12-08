//! The settings a TUI launch passes with `--settings`, in a file of the run's private directory:
//! nothing of the TUI's reaches the home, so headless runs of the same home keep their settings.
//! A `read-only` launch, headless included, passes its `Read` allow rules in the same file when it
//! has any.
//!
//! Background sessions are off (`disableAgentView`), since their supervisor would outlive the run,
//! and Pandra's hooks report each conversation's start and check each prompt with the run's owner
//! through `pandra __tui-hook`. A hook that fails blocks the turn: the hook exits 2 when it cannot
//! reach the run's owner, and the shell turns any other failure of the command, such as a Pandra
//! binary that is gone or that crashed, into exit 2, which every supported version reads as a
//! block. From 2.1.295, `onFailure: "block"` also blocks a hook that times out; older versions
//! ignore the key and let that turn through. These settings win over the home's, so
//! `disableAllHooks` there cannot turn Pandra's hooks off. The model does not answer a `!` shell
//! command on its own (`respondToBashCommands`), since that turn runs no `UserPromptSubmit` hook
//! and would pass the turn check. A run that bypasses permissions skips the TUI's warning about
//! it, which every new home would show again: the user chose the mode for Pandra's run.

use std::path::PathBuf;

use pandra_harness::DeliveredHook;
use pandra_protocol::PermissionMode;
use serde_json::{Map, Value, json};

/// The longest a hook runs, in seconds, before Claude Code cancels it and, from 2.1.295, blocks
/// the turn.
const HOOK_TIMEOUT_SECONDS: u32 = 15;

/// The hook command for `event`, which the shell runs with the Pandra binary the run named. Any
/// exit but 0 and 2 is a non-blocking error to Claude Code, so the command turns it into 2.
fn hook(event: &str) -> Value {
    json!([{
        "hooks": [{
            "type": "command",
            "command": format!("\"$PANDRA_BIN\" __tui-hook claude-code {event} || exit 2"),
            "timeout": HOOK_TIMEOUT_SECONDS,
            "onFailure": "block",
        }],
    }])
}

/// The settings of a TUI launch in `permission`, with `extra` (such as the host login's
/// `apiKeyHelper`) beside them.
pub(crate) fn tui_settings(
    extra: Map<String, Value>,
    permission: PermissionMode,
) -> Map<String, Value> {
    let mut settings = extra;
    settings.insert("disableAgentView".to_owned(), json!(true));
    settings.insert("disableAllHooks".to_owned(), json!(false));
    settings.insert("respondToBashCommands".to_owned(), json!(false));
    if permission == PermissionMode::Bypass {
        settings.insert("skipDangerousModePermissionPrompt".to_owned(), json!(true));
    }
    settings.insert(
        "hooks".to_owned(),
        json!({
            "SessionStart": hook("session-start"),
            "UserPromptSubmit": hook("prompt"),
        }),
    );
    settings
}

/// Adds the package's `hooks` to `settings`, each as a group of its own after the groups of its
/// event already there, so Pandra's TUI hooks run first, and turns `disableAllHooks` off so the
/// home's settings cannot.
pub(crate) fn add_package_hooks(settings: &mut Map<String, Value>, hooks: &[DeliveredHook]) {
    if hooks.is_empty() {
        return;
    }
    settings.insert("disableAllHooks".to_owned(), json!(false));
    let events = settings
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("the settings' hooks are an object");
    for hook in hooks {
        let mut group = Map::new();
        if let Some(matcher) = &hook.matcher {
            group.insert("matcher".to_owned(), json!(matcher));
        }
        group.insert(
            "hooks".to_owned(),
            json!([{"type": "command", "command": hook.command, "timeout": hook.timeout}]),
        );
        events
            .entry(hook.event.as_str())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("an event's groups are a list")
            .push(Value::Object(group));
    }
}

/// The rules that let a `read-only` agent read `dirs`: one `Read(/<path>/**)` per directory, in
/// order, whose path starts with `/` so that the rule names an absolute path. The path is escaped
/// twice, as Claude Code reads it twice: the characters a gitignore pattern reads (`\`, `*`, `?`,
/// `[`, and `]`) get a `\`, so a rule matches only its directory, and then `\`, `(`, and `)` get
/// a `\` for the rule's text, which Claude Code unescapes before it reads the pattern. A directory
/// whose path is not UTF-8, or holds a control character such as a newline that would split the
/// pattern, gets no rule.
pub(crate) fn read_rules(dirs: &[PathBuf]) -> Vec<String> {
    dirs.iter()
        .filter_map(|dir| dir.to_str())
        .filter(|dir| !dir.chars().any(char::is_control))
        .map(|dir| {
            let mut rule = String::from("Read(/");
            for c in dir.chars() {
                match c {
                    '\\' => rule.push_str("\\\\\\\\"),
                    '*' | '?' | '[' | ']' => rule.extend(['\\', '\\', c]),
                    '(' | ')' => rule.extend(['\\', c]),
                    _ => rule.push(c),
                }
            }
            rule.push_str("/**)");
            rule
        })
        .collect()
}
