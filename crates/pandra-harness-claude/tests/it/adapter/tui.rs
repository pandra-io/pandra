//! The TUI launch: Pandra's hooks, the trusted project roots, and the prompts and keys a TUI
//! launch accepts.

use super::*;

/// Pandra's hooks in a TUI launch's `--settings` file, which block the turn when they fail.
fn pandra_hooks() -> Value {
    let hook = |event: &str| {
        json!([{"hooks": [{
            "type": "command",
            "command": format!("\"$PANDRA_BIN\" __tui-hook claude-code {event} || exit 2"),
            "timeout": 15,
            "onFailure": "block",
        }]}])
    };
    json!({
        "SessionStart": hook("session-start"),
        "UserPromptSubmit": hook("prompt"),
    })
}

/// The update of `.claude.json` that marks `roots` trusted, after onboarding.
fn trust_keys(roots: &[&str]) -> HomeUpdate {
    let mut keys = vec![JsonKey {
        pointer: vec!["hasCompletedOnboarding".to_owned()],
        value: json!(true),
    }];
    keys.extend(roots.iter().map(|root| JsonKey {
        pointer: vec![
            "projects".to_owned(),
            (*root).to_owned(),
            "hasTrustDialogAccepted".to_owned(),
        ],
        value: json!(true),
    }));
    HomeUpdate::JsonKeys {
        path: ".claude.json".to_owned(),
        keys,
    }
}

/// One row of [`tui_launch`]: a launch and the command line and settings file it gets.
struct TuiRow<'a> {
    name: &'a str,
    conversation: ConversationStart,
    prompt: Option<&'a str>,
    permission: PermissionMode,
    host_files: &'a BTreeMap<&'static str, Vec<u8>>,
    conversation_args: &'a [&'a str],
    mode: &'a str,
    denied: &'a str,
    prompt_args: &'a [&'a str],
    hooks: &'a [Hook],
    settings: Value,
}

/// Launches `row` in the TUI with the instructions appended, two project roots, and the readable
/// directory `/d/h/skills`, and checks
/// the command line, the environment, the settings file, and the trusted roots.
fn assert_tui_launch(row: TuiRow<'_>) {
    let name = row.name;
    let env = env(&[("HOME", "/home/u")]);
    let roots = [PathBuf::from("/w/repo"), PathBuf::from("/w/main")];
    let input = LaunchInput {
        conversation: row.conversation,
        interaction: InteractionMode::Tui,
        project_roots: &roots,
        instructions: Some(InstructionsMode::Append),
        prompt: row.prompt,
        readable_dirs: &[PathBuf::from("/d/h/skills")],
        hooks: row.hooks,
        ..new_session(row.permission, &env, row.host_files)
    };
    let Launch::Terminal { description, .. } =
        ClaudeCode::new().launch(&input).expect("a TUI launches")
    else {
        panic!("{name}: a TUI launch takes over the terminal");
    };

    let mut args = texts(row.conversation_args);
    args.extend(texts(&[
        "--permission-mode",
        row.mode,
        "--setting-sources",
        "user",
        "--strict-mcp-config",
        "--disallowedTools",
        row.denied,
        "--append-system-prompt-file",
    ]));
    args.extend([
        instructions_file(),
        text("--settings"),
        LaunchArg::Path(RoleRef {
            role: FileRole::Run,
            path: "settings.json".to_owned(),
        }),
    ]);
    args.extend(texts(row.prompt_args));
    assert_eq!(description.args, args, "{name}");
    let mut expected_env = fixed_env("");
    expected_env.push(("CLAUDE_CODE_DISABLE_AGENT_VIEW".into(), text("1")));
    assert!(description.env == expected_env, "{name}: env");
    let [settings] = description.files.as_slice() else {
        panic!("{name}: one launch file: {:?}", description.files);
    };
    assert_eq!(
        (settings.path.as_str(), settings.mode),
        ("settings.json", 0o600),
        "{name}"
    );
    let written: Value = serde_json::from_slice(&settings.contents).expect("JSON");
    assert_eq!(written, row.settings, "{name}");
    assert_eq!(
        description.home_updates,
        [trust_keys(&["/w/repo", "/w/main"])],
        "{name}"
    );
}

#[test]
fn tui_launch() {
    let no_login = BTreeMap::new();
    let helper = host_settings(br#"{"apiKeyHelper":"/bin/h"}"#);
    let start_hook: Vec<Hook> = serde_json::from_value(
        json!([{"event": "SessionStart", "path": "hooks/agents/a/start.sh"}]),
    )
    .expect("hooks");
    let rows = [
        TuiRow {
            name: "a new session with a prompt",
            conversation: ConversationStart::New { session: session() },
            prompt: Some("hello"),
            permission: PermissionMode::Auto,
            host_files: &no_login,
            conversation_args: &["--session-id", SESSION_UUID],
            mode: "auto",
            denied: "ListAgents,SendMessage",
            prompt_args: &["--", "hello"],
            hooks: &[],
            settings: json!({
                "disableAgentView": true,
                "disableAllHooks": false,
                "respondToBashCommands": false,
                "hooks": pandra_hooks(),
            }),
        },
        TuiRow {
            name: "bypass, with the host's key helper",
            conversation: ConversationStart::New { session: session() },
            prompt: None,
            permission: PermissionMode::Bypass,
            host_files: &helper,
            conversation_args: &["--session-id", SESSION_UUID],
            mode: "bypassPermissions",
            denied: "ListAgents,SendMessage",
            prompt_args: &[],
            hooks: &[],
            settings: json!({
                "apiKeyHelper": "/bin/h",
                "disableAgentView": true,
                "disableAllHooks": false,
                "respondToBashCommands": false,
                "skipDangerousModePermissionPrompt": true,
                "hooks": pandra_hooks(),
            }),
        },
        TuiRow {
            name: "read-only, with the directories of its skills",
            conversation: ConversationStart::New { session: session() },
            prompt: None,
            permission: PermissionMode::ReadOnly,
            host_files: &no_login,
            conversation_args: &["--session-id", SESSION_UUID],
            mode: "dontAsk",
            denied: "Edit,Write,NotebookEdit,RemoteTrigger,SendToProject,EnterPlanMode,ExitPlanMode,EnterWorktree,ExitWorktree,Agent(isolation:*),CronCreate,CronDelete,ListAgents,SendMessage",
            prompt_args: &[],
            hooks: &[],
            settings: json!({
                "disableAgentView": true,
                "disableAllHooks": false,
                "respondToBashCommands": false,
                "hooks": pandra_hooks(),
                "permissions": {"allow": ["Read(//d/h/skills/**)"]},
            }),
        },
        TuiRow {
            name: "a SessionStart hook, after Pandra's",
            conversation: ConversationStart::New { session: session() },
            prompt: None,
            permission: PermissionMode::Auto,
            host_files: &no_login,
            conversation_args: &["--session-id", SESSION_UUID],
            mode: "auto",
            denied: "ListAgents,SendMessage",
            prompt_args: &[],
            hooks: &start_hook,
            settings: json!({
                "disableAgentView": true,
                "disableAllHooks": false,
                "respondToBashCommands": false,
                "hooks": {
                    "SessionStart": [
                        pandra_hooks()["SessionStart"][0].clone(),
                        {"hooks": [{
                            "type": "command",
                            "command": "\"$CLAUDE_CONFIG_DIR/pandra-hooks/run/1\"",
                            "timeout": 600,
                        }]},
                    ],
                    "UserPromptSubmit": pandra_hooks()["UserPromptSubmit"].clone(),
                },
            }),
        },
    ];
    for row in rows {
        assert_tui_launch(row);
    }
}

#[test]
fn a_tui_prompt_that_is_a_command_is_refused() {
    let adapter = ClaudeCode::new();
    assert_eq!(
        adapter.terminal_command("  /clear now"),
        Some("/clear".to_owned())
    );
    assert_eq!(adapter.terminal_command("!ls"), Some("!ls".to_owned()));
    assert_eq!(
        adapter.terminal_command("\u{feff}/clear"),
        Some("/clear".to_owned())
    );
    assert_eq!(adapter.terminal_command("review /src"), None);
}

#[test]
fn a_tui_key_is_approved_by_its_last_20_characters() {
    let adapter = ClaudeCode::new();
    let key = "sk-ant-api03-0123456789abcdefghijKLMNOPQRST".to_owned();
    let env = |key: &str| vec![("ANTHROPIC_API_KEY".into(), key.into())];
    let approved = HomeUpdate::JsonKeys {
        path: ".claude.json".to_owned(),
        keys: vec![JsonKey {
            pointer: vec!["customApiKeyResponses".to_owned(), "approved".to_owned()],
            value: json!(["abcdefghijKLMNOPQRST"]),
        }],
    };
    let rows = [
        (
            "the TUI with a key",
            InteractionMode::Tui,
            env(&key),
            Some(approved.clone()),
        ),
        (
            "a key with a trailing newline, which Claude Code trims",
            InteractionMode::Tui,
            env(&format!("{key}\n")),
            Some(approved),
        ),
        (
            "headless, which never asks",
            InteractionMode::Headless,
            env(&key),
            None,
        ),
        (
            "the TUI without a key",
            InteractionMode::Tui,
            Vec::new(),
            None,
        ),
    ];
    for (name, interaction, env, expected) in rows {
        assert_eq!(
            adapter.credential_approval(interaction, &env),
            expected,
            "{name}"
        );
    }
}
