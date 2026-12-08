use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

use pandra_fs::EnvVars;
use pandra_harness::{
    ConversationStart, EnvValue, FileRole, HeaderValue, HomeUpdate, JsonKey, LaunchArg,
    LaunchDescription, LaunchFile, LaunchInput, LaunchPlace, LinkTarget, McpFile, McpLaunchServer,
    McpLaunchTransport, RemoteKind, RoleRef, WorkspaceItems,
};
use pandra_package::ServerName;
use pandra_protocol::{InstructionsMode, InteractionMode, PermissionMode, SessionId};
use serde_json::{Value, json};

use super::{AcpStart, SessionStart, WorkspaceServers, launch_acp};
use crate::rules::CREDENTIAL_METHODS;

const HOME: &str = "/data/homes/s1";

fn session() -> SessionId {
    SessionId::from_random_bytes([0x11; 16])
}

fn user_env() -> EnvVars {
    EnvVars::from_vars([("HOME".into(), "/home/u".into())])
}

/// A headless launch in `auto` of a new conversation, in the workspace `/work` and the home
/// [`HOME`].
fn input<'a>(env: &'a EnvVars, host: &'a BTreeMap<&'static str, Vec<u8>>) -> LaunchInput<'a> {
    let mut input = LaunchInput::new(
        ConversationStart::New { session: session() },
        InteractionMode::Headless,
        PermissionMode::Auto,
        env,
        host,
    );
    input.cwd = Some(Path::new("/work"));
    input.home = Some(Path::new(HOME));
    input
}

fn launch(input: &LaunchInput<'_>) -> (LaunchDescription, AcpStart) {
    launch_acp(input).expect("the launch is described")
}

fn link(path: &str, target: LinkTarget) -> HomeUpdate {
    HomeUpdate::Link {
        path: path.to_owned(),
        target,
    }
}

fn run_link(path: &str, file: &str) -> HomeUpdate {
    link(path, LinkTarget::Role(RoleRef::new(FileRole::Run, file)))
}

fn server(name: &str) -> ServerName {
    name.parse().expect("a server name")
}

#[test]
fn headless_args_end_with_the_harness_arguments() {
    let env = user_env();
    let host = BTreeMap::new();
    let harness_args: Vec<OsString> = vec!["--add-dir".into(), "/extra".into()];
    let gemini_dir = LaunchArg::Prefixed {
        prefix: "--gemini_dir=".into(),
        path: RoleRef::new(FileRole::Home, ".gemini"),
    };
    let rows = [
        (
            "auto",
            PermissionMode::Auto,
            vec![
                LaunchArg::text("acp"),
                gemini_dir.clone(),
                LaunchArg::text("--add-dir"),
                LaunchArg::text("/extra"),
            ],
        ),
        (
            "bypass",
            PermissionMode::Bypass,
            vec![
                LaunchArg::text("acp"),
                gemini_dir,
                LaunchArg::text("--dangerously-skip-permissions"),
                LaunchArg::text("--add-dir"),
                LaunchArg::text("/extra"),
            ],
        ),
    ];
    for (label, permission, want) in rows {
        let mut input = input(&env, &host);
        input.permission = permission;
        input.harness_args = &harness_args;
        let (description, start) = launch(&input);
        assert_eq!(description.args, want, "{label}");
        assert_eq!(
            description.env,
            [(
                OsString::from("AGY_CLI_DISABLE_AUTO_UPDATE"),
                LaunchArg::text("true")
            )],
            "{label}"
        );
        assert_eq!(start.mode, permission, "{label}");
        assert_eq!(start.session, SessionStart::New, "{label}");
    }
}

#[test]
fn a_resume_names_the_conversation() {
    let env = user_env();
    let host = BTreeMap::new();
    let mut input = input(&env, &host);
    input.conversation = ConversationStart::Resume {
        session: session(),
        native: "9e3ec667-55da-41cf-9deb-0c555f2f22a7".to_owned(),
    };
    let (_, start) = launch(&input);
    assert_eq!(
        start.session,
        SessionStart::Resume("9e3ec667-55da-41cf-9deb-0c555f2f22a7".to_owned())
    );
}

#[test]
fn the_answer_tool_is_named_for_the_answer_server_only() {
    let env = user_env();
    let host = BTreeMap::new();
    let name = server("pandra-answer-5ab43a2c");
    let servers = [McpLaunchServer {
        name: name.clone(),
        transport: McpLaunchTransport::Stdio {
            program: "/bin/pandra".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
        },
    }];
    let sentence = "When your work is done, call the `submit` tool of the `pandra-answer-5ab43a2c` MCP server once, with your final answer as its arguments. Do not write the answer as text.";
    let rows = [
        (
            "the run's server",
            Some(&name),
            Some("mcp_pandra-answer-5ab43a2c_submit"),
            Some(sentence.to_owned()),
        ),
        ("a client's server of that name", None, None, None),
    ];
    for (label, answer_server, tool, append) in rows {
        let mut input = input(&env, &host);
        input.mcp = &servers;
        input.answer_server = answer_server;
        let (_, start) = launch(&input);
        assert_eq!(start.answer_tool.as_deref(), tool, "{label}");
        assert_eq!(start.append, append, "{label}");
    }
}

#[test]
fn append_holds_the_instructions_then_the_answer_sentence() {
    let env = user_env();
    let host = BTreeMap::new();
    let name = server("pandra-answer-1");
    let mut input = input(&env, &host);
    input.instructions = Some(InstructionsMode::Append);
    input.instructions_text = Some(b"Be brief.");
    input.answer_server = Some(&name);
    let (_, start) = launch(&input);
    assert_eq!(
        start.append.as_deref(),
        Some(
            "Be brief.\n\nWhen your work is done, call the `submit` tool of the `pandra-answer-1` MCP server once, with your final answer as its arguments. Do not write the answer as text."
        )
    );
}

#[test]
fn settings_keys_import_the_sign_in_and_a_credential_sets_gemini() {
    let env = user_env();
    let host_settings = br#"{"modelProvider": "vertex", "gcp": {"project": "p"}, "theme": "dark"}"#;
    let configured: BTreeMap<String, Value> = [("gcp".to_owned(), json!({"project": "q"}))].into();
    let none = BTreeMap::new();
    let key = |key: &str, value: Value| JsonKey {
        pointer: vec![key.to_owned()],
        value,
    };
    let rows = [
        ("nothing to set", false, None, &none, None),
        (
            "the user's sign-in",
            false,
            Some(&host_settings[..]),
            &none,
            Some(vec![
                key("modelProvider", json!("vertex")),
                key("gcp", json!({"project": "p"})),
            ]),
        ),
        (
            "a key the settings set",
            false,
            Some(&host_settings[..]),
            &configured,
            Some(vec![key("modelProvider", json!("vertex"))]),
        ),
        (
            "a credential",
            true,
            Some(&host_settings[..]),
            &none,
            Some(vec![
                key("gcp", json!({"project": "p"})),
                key("modelProvider", json!("gemini")),
            ]),
        ),
    ];
    for (label, credential, settings, harness_settings, want) in rows {
        let host: BTreeMap<&'static str, Vec<u8>> = settings
            .map(|bytes| ("settings", bytes.to_vec()))
            .into_iter()
            .collect();
        let mut input = input(&env, &host);
        input.credential = credential.then_some(&CREDENTIAL_METHODS[0]);
        input.harness_settings = harness_settings;
        let (description, _) = launch(&input);
        let keys: Vec<Vec<JsonKey>> = description
            .home_updates
            .into_iter()
            .filter_map(|update| match update {
                HomeUpdate::JsonKeys { path, keys } => {
                    assert_eq!(path, ".gemini/antigravity-cli/settings.json", "{label}");
                    Some(keys)
                }
                HomeUpdate::Link { .. } => None,
            })
            .collect();
        assert_eq!(keys, want.into_iter().collect::<Vec<_>>(), "{label}");
        assert_eq!(description.credential_variable, None, "{label}");
    }
}

#[test]
fn a_stdio_server_with_a_reference_runs_a_wrapper() {
    let env = user_env();
    let host = BTreeMap::new();
    let servers = [
        McpLaunchServer {
            name: server("plain"),
            transport: McpLaunchTransport::Stdio {
                program: "/usr/bin/plain".to_owned(),
                args: vec!["--x".to_owned()],
                env: vec![("MODE".to_owned(), EnvValue::Text("fast".to_owned()))],
            },
        },
        McpLaunchServer {
            name: server("db"),
            transport: McpLaunchTransport::Stdio {
                program: "/usr/bin/runner".to_owned(),
                args: vec!["it's".to_owned(), "$HOME".to_owned()],
                env: vec![
                    ("LEVEL".to_owned(), EnvValue::Text("a'b".to_owned())),
                    (
                        "TOKEN".to_owned(),
                        EnvValue::Reference {
                            variable: "PANDRA_MCP_S1".to_owned(),
                        },
                    ),
                ],
            },
        },
        McpLaunchServer {
            name: server("remote"),
            transport: McpLaunchTransport::Remote {
                kind: RemoteKind::StreamableHttp,
                url: "https://mcp.example/x".to_owned(),
                headers: vec![("X-Team".to_owned(), HeaderValue::Text("t".to_owned()))],
            },
        },
    ];
    let mut input = input(&env, &host);
    input.mcp = &servers;
    let (description, start) = launch(&input);
    assert_eq!(
        start.servers,
        json!([
            {"name": "plain", "command": "/usr/bin/plain", "args": ["--x"], "env": [{"name": "MODE", "value": "fast"}]},
            {"name": "db", "command": "/data/homes/s1/pandra-mcp-1.sh", "args": [], "env": [{"name": "LEVEL", "value": "a'b"}]},
            {"type": "http", "name": "remote", "url": "https://mcp.example/x", "headers": [{"name": "X-Team", "value": "t"}]},
        ])
    );
    assert_eq!(
        description.files,
        [LaunchFile {
            path: "mcp-1.sh".to_owned(),
            contents: b"#!/bin/sh\nexport LEVEL='a'\\''b'\nexport TOKEN=\"${PANDRA_MCP_S1}\"\nexec '/usr/bin/runner' 'it'\\''s' '$HOME'\n".to_vec(),
            mode: 0o700,
        }]
    );
    assert!(
        description
            .home_updates
            .contains(&run_link("pandra-mcp-1.sh", "mcp-1.sh")),
        "{:?}",
        description.home_updates
    );
}

#[test]
fn the_manifests_exclude_each_workspace_name() {
    let env = user_env();
    let host = BTreeMap::new();
    let items = WorkspaceItems {
        skills: vec!["lint".to_owned(), "deploy".to_owned()],
        rules: vec!["style".to_owned()],
        hooks: vec!["format".to_owned()],
        ..WorkspaceItems::NONE
    };
    let mut input = input(&env, &host);
    input.workspace = &items;
    let (description, _) = launch(&input);
    let files: Vec<(String, Value)> = description
        .files
        .iter()
        .map(|file| {
            assert_eq!(file.mode, 0o600, "{}", file.path);
            let value = serde_json::from_slice(&file.contents).expect("JSON");
            (file.path.clone(), value)
        })
        .collect();
    assert_eq!(
        files,
        [
            (
                "skills.json".to_owned(),
                json!({"exclude": ["lint", "deploy"]})
            ),
            (
                "rules.json".to_owned(),
                json!({"exclude": ["style", "style.md"]})
            ),
            (
                "hooks.json".to_owned(),
                json!({"format": {"enabled": false}})
            ),
        ]
    );
    for (path, file) in [
        (".gemini/config/skills.json", "skills.json"),
        (".gemini/config/rules.json", "rules.json"),
        (".gemini/config/hooks.json", "hooks.json"),
    ] {
        assert!(
            description.home_updates.contains(&run_link(path, file)),
            "{path}: {:?}",
            description.home_updates
        );
    }
}

#[test]
fn the_user_s_login_and_skills_are_linked_only_on_the_host() {
    let env = user_env();
    let token = link(
        ".gemini/antigravity-cli/antigravity-oauth-token",
        LinkTarget::Host("/home/u/.gemini/antigravity-cli/antigravity-oauth-token".into()),
    );
    let skills = link(
        ".agents/skills",
        LinkTarget::Host("/home/u/.agents/skills".into()),
    );
    let rows = [
        (
            "the user's login",
            true,
            false,
            false,
            LaunchPlace::Host,
            vec![&token],
        ),
        ("a credential", true, true, false, LaunchPlace::Host, vec![]),
        ("no login", false, false, false, LaunchPlace::Host, vec![]),
        (
            "the user's skills",
            false,
            false,
            true,
            LaunchPlace::Host,
            vec![&skills],
        ),
        ("in a guest", true, false, true, LaunchPlace::Guest, vec![]),
    ];
    for (label, login, credential, home_skills, place, linked) in rows {
        let host: BTreeMap<&'static str, Vec<u8>> =
            login.then(|| ("token", Vec::new())).into_iter().collect();
        let mut input = input(&env, &host);
        input.credential = credential.then_some(&CREDENTIAL_METHODS[0]);
        input.home_skills = home_skills;
        input.place = place;
        let (description, _) = launch(&input);
        let found: Vec<&HomeUpdate> = [&token, &skills]
            .into_iter()
            .filter(|wanted| description.home_updates.contains(wanted))
            .collect();
        assert_eq!(found, linked, "{label}: {:?}", description.home_updates);
    }
}

#[test]
fn a_headless_launch_links_the_empty_rules_folder() {
    let env = user_env();
    let host = BTreeMap::new();
    let (description, _) = launch(&input(&env, &host));
    assert_eq!(
        description.home_updates,
        [link(
            ".gemini/config/rules",
            LinkTarget::Role(RoleRef::new(FileRole::Generation, "no-rules"))
        )]
    );
}

#[test]
fn the_workspace_servers_are_complete_only_from_a_whole_scan() {
    let file = |path: &str, servers: Option<&[&str]>| McpFile {
        path: path.into(),
        servers: servers.map(|names| names.iter().map(|name| (*name).to_owned()).collect()),
    };
    let servers = |names: &[&str], complete: bool| WorkspaceServers {
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        complete,
    };
    let rows: [(&str, Vec<McpFile>, bool, WorkspaceServers); 4] = [
        (
            "every file read",
            vec![
                file(".mcp.json", Some(&["a"])),
                file("mcp.json", Some(&["b", "c"])),
            ],
            true,
            servers(&["a", "b", "c"], true),
        ),
        ("no file", Vec::new(), true, servers(&[], true)),
        (
            "a file not read",
            vec![file(".mcp.json", Some(&["a"])), file("mcp.json", None)],
            true,
            servers(&["a"], false),
        ),
        (
            "a scan that stopped",
            vec![file(".mcp.json", Some(&["a"]))],
            false,
            servers(&["a"], false),
        ),
    ];
    let env = user_env();
    let host = BTreeMap::new();
    for (row, mcp_files, complete, expected) in rows {
        let items = WorkspaceItems {
            mcp_files,
            complete,
            ..WorkspaceItems::NONE
        };
        let mut input = input(&env, &host);
        input.workspace = &items;
        let (_, start) = launch(&input);
        assert_eq!(start.workspace_servers, expected, "{row}");
    }
}
