//! A TUI run of `agy`: its flags, its rules, its hooks and servers, the workspaces it trusts, and
//! the effort it asks for.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter, ConversationStart, EffortLevels, EffortReport, EnvValue, FileRole, HeaderValue,
    HomeUpdate, JsonKey, Launch, LaunchArg, LaunchDescription, LaunchInput, LinkTarget,
    McpLaunchServer, McpLaunchTransport, RemoteKind, RoleRef, WorkspaceItems,
};
use pandra_harness_antigravity::Antigravity;
use pandra_package::ServerName;
use pandra_protocol::{Effort, InstructionsMode, InteractionMode, PermissionMode, SessionId};
use serde_json::{Value, json};

const HOME: &str = "/data/homes/s1";

fn user_env() -> EnvVars {
    EnvVars::from_vars([("HOME".into(), "/home/u".into())])
}

/// A launch of `interaction` in `auto` of a new conversation, in the workspace `/work/app` and
/// the home [`HOME`].
fn input<'a>(
    env: &'a EnvVars,
    host: &'a BTreeMap<&'static str, Vec<u8>>,
    interaction: InteractionMode,
) -> LaunchInput<'a> {
    let mut input = LaunchInput::new(
        ConversationStart::New {
            session: SessionId::from_random_bytes([0x11; 16]),
        },
        interaction,
        PermissionMode::Auto,
        env,
        host,
    );
    input.cwd = Some(Path::new("/work/app"));
    input.home = Some(Path::new(HOME));
    input
}

/// The description and effort report of a TUI launch.
fn tui(input: &LaunchInput<'_>) -> (LaunchDescription, Option<EffortReport>) {
    match Antigravity::new()
        .launch(input)
        .expect("the launch is described")
    {
        Launch::Terminal {
            description,
            effort,
        } => (description, effort),
        other => panic!("not a terminal launch: {other:?}"),
    }
}

fn args(description: &LaunchDescription) -> Vec<String> {
    description
        .args
        .iter()
        .map(|arg| match arg {
            LaunchArg::Text(text) => text.to_string_lossy().into_owned(),
            LaunchArg::Prefixed { prefix, path } => {
                format!(
                    "{}<{:?}:{}>",
                    prefix.to_string_lossy(),
                    path.role,
                    path.path
                )
            }
            LaunchArg::Path(path) => format!("<{:?}:{}>", path.role, path.path),
        })
        .collect()
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// The JSON of the run's file at `path`.
fn file(description: &LaunchDescription, path: &str) -> Value {
    let file = description
        .files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("no file {path}: {:?}", description.files));
    serde_json::from_slice(&file.contents).expect("JSON")
}

fn run_link(path: &str, file: &str) -> HomeUpdate {
    HomeUpdate::Link {
        path: path.to_owned(),
        target: LinkTarget::Role(RoleRef::new(FileRole::Run, file)),
    }
}

fn rules_link(description: &LaunchDescription) -> Option<&LinkTarget> {
    description
        .home_updates
        .iter()
        .find_map(|update| match update {
            HomeUpdate::Link { path, target } if path == ".gemini/config/rules" => Some(target),
            _ => None,
        })
}

/// The keys the launch sets in the home's `settings.json`.
fn settings_keys(description: &LaunchDescription) -> Vec<JsonKey> {
    description
        .home_updates
        .iter()
        .filter_map(|update| match update {
            HomeUpdate::JsonKeys { path, keys }
                if path == ".gemini/antigravity-cli/settings.json" =>
            {
                Some(keys.clone())
            }
            _ => None,
        })
        .flatten()
        .collect()
}

/// A row of the flags: its name, the mode, whether it resumes, the prompt, and the arguments.
type FlagRow<'a> = (&'a str, PermissionMode, bool, Option<&'a str>, Vec<String>);

#[test]
fn tui_flags_follow_the_mode_the_conversation_and_the_prompt() {
    let env = user_env();
    let host = BTreeMap::new();
    let harness_args: Vec<OsString> = vec!["--add-dir".into(), "/extra".into()];
    let gemini_dir = "--gemini_dir=<Home:.gemini>";
    let rows: [FlagRow<'_>; 3] = [
        (
            "auto, new, no prompt",
            PermissionMode::Auto,
            false,
            None,
            strings(&[gemini_dir, "--mode", "auto", "--add-dir", "/extra"]),
        ),
        (
            "bypass, with a prompt",
            PermissionMode::Bypass,
            false,
            Some("fix it"),
            strings(&[
                gemini_dir,
                "--dangerously-skip-permissions",
                "-i",
                "fix it",
                "--add-dir",
                "/extra",
            ]),
        ),
        (
            "auto, resumed, with a prompt",
            PermissionMode::Auto,
            true,
            Some("go on"),
            strings(&[
                gemini_dir,
                "--mode",
                "auto",
                "--conversation",
                "5b2a6c31-fbe3-460f-9de0-bc1c2eacce71",
                "-i",
                "go on",
                "--add-dir",
                "/extra",
            ]),
        ),
    ];
    for (row, permission, resumed, prompt, expected) in rows {
        let mut input = input(&env, &host, InteractionMode::Tui);
        input.permission = permission;
        input.prompt = prompt;
        input.harness_args = &harness_args;
        if resumed {
            input.conversation = ConversationStart::Resume {
                session: SessionId::from_random_bytes([0x11; 16]),
                native: "5b2a6c31-fbe3-460f-9de0-bc1c2eacce71".to_owned(),
            };
        }
        let (description, _) = tui(&input);
        assert_eq!(args(&description), expected, "{row}");
        assert_eq!(description.cwd, FileRole::Workspace, "{row}");
        assert!(
            description.env.contains(&(
                "AGY_CLI_DISABLE_AUTO_UPDATE".into(),
                LaunchArg::text("true")
            )),
            "{row}"
        );
    }
}

/// A row of the effort: its name, the level asked, the levels offered, the level passed, and the
/// report.
type EffortRow<'a> = (
    &'a str,
    Option<Effort>,
    Option<&'a EffortLevels>,
    Option<&'a str>,
    EffortReport,
);

#[test]
fn tui_effort_is_a_level_the_model_offers() {
    let env = user_env();
    let host = BTreeMap::new();
    let offered = |names: &[&str], adjustable: bool| EffortLevels {
        adjustable,
        current: Some("medium".to_owned()),
        available: strings(names),
    };
    let three = offered(&["low", "medium", "high"], true);
    let fixed = offered(&[], false);
    let rows: [EffortRow<'_>; 5] = [
        (
            "none asked",
            None,
            Some(&three),
            None,
            EffortReport::NotRequested,
        ),
        (
            "offered",
            Some(Effort::High),
            Some(&three),
            Some("high"),
            EffortReport::Applied(Effort::High),
        ),
        (
            "the nearest",
            Some(Effort::Max),
            Some(&three),
            Some("high"),
            EffortReport::Adjusted {
                requested: Effort::Max,
                applied: Some("high".to_owned()),
                levels: strings(&["low", "medium", "high"]),
            },
        ),
        (
            "no levels known",
            Some(Effort::Low),
            None,
            None,
            EffortReport::Unconfirmed {
                requested: Effort::Low,
            },
        ),
        (
            "not adjustable",
            Some(Effort::Low),
            Some(&fixed),
            None,
            EffortReport::Adjusted {
                requested: Effort::Low,
                applied: None,
                levels: Vec::new(),
            },
        ),
    ];
    for (row, requested, levels, flag, report) in rows {
        let mut input = input(&env, &host, InteractionMode::Tui);
        input.model = Some("gemini-4-neon-medium");
        input.effort = requested;
        input.effort_levels = levels;
        let (description, effort) = tui(&input);
        let mut expected = strings(&[
            "--gemini_dir=<Home:.gemini>",
            "--model",
            "gemini-4-neon-medium",
        ]);
        if let Some(flag) = flag {
            expected.extend(strings(&["--effort", flag]));
        }
        expected.extend(strings(&["--mode", "auto"]));
        assert_eq!(args(&description), expected, "{row}");
        assert_eq!(effort, Some(report), "{row}");
    }
}

#[test]
fn tui_rules_follow_the_interaction() {
    let env = user_env();
    let host = BTreeMap::new();
    let rules = LinkTarget::Role(RoleRef::new(FileRole::Generation, "rules"));
    let none = LinkTarget::Role(RoleRef::new(FileRole::Generation, "no-rules"));
    // A session that alternates: a headless launch, a TUI one, then a headless one again.
    let rows = [
        (
            "headless",
            InteractionMode::Headless,
            Some(InstructionsMode::Append),
            &none,
        ),
        (
            "tui",
            InteractionMode::Tui,
            Some(InstructionsMode::Append),
            &rules,
        ),
        (
            "headless again",
            InteractionMode::Headless,
            Some(InstructionsMode::Append),
            &none,
        ),
        (
            "tui without instructions",
            InteractionMode::Tui,
            None,
            &none,
        ),
    ];
    for (row, interaction, instructions, expected) in rows {
        let mut input = input(&env, &host, interaction);
        input.instructions = instructions;
        input.instructions_text = instructions.map(|_| b"Be brief.".as_slice());
        let description = match Antigravity::new().launch(&input).expect("described") {
            Launch::Terminal { description, .. } | Launch::Driven { description, .. } => {
                description
            }
            Launch::Attached { .. } => panic!("{row}: an attached launch"),
        };
        assert_eq!(rules_link(&description), Some(expected), "{row}");
    }
}

#[test]
fn tui_hooks_report_and_check_and_keep_the_workspace_s_out() {
    let env = user_env();
    let host = BTreeMap::new();
    let items = WorkspaceItems {
        hooks: strings(&["format"]),
        ..WorkspaceItems::NONE
    };
    let mut input = input(&env, &host, InteractionMode::Tui);
    input.workspace = &items;
    let (description, _) = tui(&input);
    assert_eq!(
        file(&description, "hooks.json"),
        json!({
            "format": {"enabled": false},
            "pandra-session-start": {"SessionStart": [{
                "type": "command",
                "command": "\"$PANDRA_BIN\" __tui-hook antigravity session-start",
                "timeout": 15,
            }]},
            "pandra-prompt": {"PreInvocation": [{
                "type": "command",
                "command": "\"$PANDRA_BIN\" __tui-hook antigravity prompt || printf '%s' '{\"terminationBehavior\":\"terminate\",\"errorMessage\":{\"userMessage\":\"Pandra stopped this turn: another process owns this conversation.\"}}'",
                "timeout": 15,
            }]},
        })
    );
    assert!(
        description
            .home_updates
            .contains(&run_link(".gemini/config/hooks.json", "hooks.json")),
        "{:?}",
        description.home_updates
    );
}

#[test]
fn tui_servers_go_to_the_mcp_file() {
    let env = user_env();
    let host = BTreeMap::new();
    let name = |name: &str| name.parse::<ServerName>().expect("a server name");
    let servers = [
        McpLaunchServer {
            name: name("plain"),
            transport: McpLaunchTransport::Stdio {
                program: "/usr/bin/plain".to_owned(),
                args: strings(&["--x"]),
                env: vec![("MODE".to_owned(), EnvValue::Text("fast".to_owned()))],
            },
        },
        McpLaunchServer {
            name: name("db"),
            transport: McpLaunchTransport::Stdio {
                program: "/usr/bin/runner".to_owned(),
                args: Vec::new(),
                env: vec![(
                    "TOKEN".to_owned(),
                    EnvValue::Reference {
                        variable: "PANDRA_MCP_S1".to_owned(),
                    },
                )],
            },
        },
        McpLaunchServer {
            name: name("remote"),
            transport: McpLaunchTransport::Remote {
                kind: RemoteKind::StreamableHttp,
                url: "https://mcp.example/x".to_owned(),
                headers: vec![("X-Team".to_owned(), HeaderValue::Text("t".to_owned()))],
            },
        },
    ];
    let mut input = input(&env, &host, InteractionMode::Tui);
    input.mcp = &servers;
    let (description, _) = tui(&input);
    assert_eq!(
        file(&description, "mcp_config.json"),
        json!({"mcpServers": {
            "plain": {"command": "/usr/bin/plain", "args": ["--x"], "env": {"MODE": "fast"}},
            "db": {"command": "/data/homes/s1/pandra-mcp-1.sh", "args": [], "env": {}},
            "remote": {"serverUrl": "https://mcp.example/x", "headers": {"X-Team": "t"}},
        }})
    );
    for (path, target) in [
        (".gemini/config/mcp_config.json", "mcp_config.json"),
        ("pandra-mcp-1.sh", "mcp-1.sh"),
    ] {
        assert!(
            description.home_updates.contains(&run_link(path, target)),
            "{path}: {:?}",
            description.home_updates
        );
    }
}

#[test]
fn tui_trusts_the_run_s_roots_and_its_workspace() {
    let env = user_env();
    let host = BTreeMap::new();
    // A linked worktree's run in a folder below it: the worktree, the main checkout, and the
    // folder, which `agy` compares with the trusted entries as it is (`agy` 1.5.24).
    let roots = [PathBuf::from("/work/app"), PathBuf::from("/repos/main")];
    let trusted = |interaction, cwd| {
        let mut input = input(&env, &host, interaction);
        input.project_roots = &roots;
        input.cwd = Some(Path::new(cwd));
        let description = match Antigravity::new().launch(&input).expect("described") {
            Launch::Terminal { description, .. } | Launch::Driven { description, .. } => {
                description
            }
            Launch::Attached { .. } => panic!("an attached launch"),
        };
        settings_keys(&description)
            .into_iter()
            .find(|key| key.pointer == ["trustedWorkspaces"])
            .map(|key| key.value)
    };
    assert_eq!(
        trusted(InteractionMode::Tui, "/work/app/sub"),
        Some(json!(["/work/app", "/repos/main", "/work/app/sub"]))
    );
    assert_eq!(
        trusted(InteractionMode::Tui, "/work/app"),
        Some(json!(["/work/app", "/repos/main"])),
        "the workspace is a root"
    );
    assert_eq!(trusted(InteractionMode::Headless, "/work/app/sub"), None);
}
