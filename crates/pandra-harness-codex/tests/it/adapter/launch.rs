//! The launch of the app server: its arguments and variables, the project roots, the host's
//! login and provider, MCP servers in the thread's configuration, and strict mode.

use super::*;

/// What a launch row sets up; everything else is empty.
#[derive(Default)]
struct Setup {
    env: Vec<(&'static str, &'static str)>,
    host_config: Option<&'static str>,
    auth_json: bool,
    target_key: bool,
    features: Vec<String>,
    roots: Vec<PathBuf>,
    skills: Vec<PathBuf>,
    mcp: Vec<McpLaunchServer>,
    passthrough: Vec<String>,
    place: LaunchPlace,
    guest_login: bool,
}

/// What a launch gave: its description and the configuration `thread/start` carries.
struct Launched {
    description: LaunchDescription,
    thread_config: Value,
}

fn launch(setup: &Setup) -> Result<Launched, LaunchError> {
    let env = EnvVars::from_vars(
        setup
            .env
            .iter()
            .map(|&(name, value)| (name.into(), value.into())),
    );
    let mut host_files = BTreeMap::new();
    if let Some(config) = setup.host_config {
        host_files.insert("config", config.as_bytes().to_vec());
    }
    if setup.auth_json {
        host_files.insert("auth", Vec::new());
    }
    let methods = CODEX.rules().credential_methods;
    let input = LaunchInput {
        env: &env,
        host_files: &host_files,
        credential: setup.target_key.then(|| &methods[0]),
        features: &setup.features,
        mcp: &setup.mcp,
        mcp_passthrough: &setup.passthrough,
        mcp_wait: Duration::from_secs(30),
        project_roots: &setup.roots,
        foreign_skills: &setup.skills,
        place: setup.place,
        guest_login: setup.guest_login,
        ..LaunchInput::test()
    };
    let (description, mut codec) = CODEX.launch(&input)?.into_driven().expect("driven");
    let mut io = CodecIo::default();
    codec.start(&mut io);
    codec
        .receive(br#"{"id":1,"result":{}}"#, &mut io)
        .expect("an answer to initialize");
    let thread_config = io
        .take_lines()
        .iter()
        .map(|line| serde_json::from_slice::<Value>(line).expect("JSON"))
        .find(|line| line["method"] == "thread/start")
        .expect("thread/start")["params"]["config"]
        .clone();
    Ok(Launched {
        description,
        thread_config,
    })
}

/// A host `config.toml` that selects a provider of its own with a secret.
const HOST_PROVIDER: &str = "model_provider = \"corp\"\n[model_providers.corp]\nname = \"Corp\"\nbase_url = \"https://llm.example/v1\"\nexperimental_bearer_token = \"sk-test\"\n";

/// The run's own provider, and its selection.
const PANDRA_PROVIDER: [&str; 2] = [
    r#"model_providers.pandra-openai={ name = "OpenAI", base_url = "https://api.openai.com/v1", env_key = "PANDRA_CODEX_API_KEY", wire_api = "responses" }"#,
    r#"model_provider="pandra-openai""#,
];

/// The run's provider for the host's ChatGPT login in a guest, and its selection.
const CHATGPT_PROVIDER: [&str; 2] = [
    r#"model_providers.pandra-chatgpt={ name = "ChatGPT", base_url = "https://chatgpt.com/backend-api/codex", env_key = "PANDRA_CODEX_API_KEY", wire_api = "responses", requires_openai_auth = false }"#,
    r#"model_provider="pandra-chatgpt""#,
];

#[test]
fn launch_arguments_untrust_the_project_roots() {
    // A workspace in a repository: its root untrusted.
    let launched = launch(&Setup {
        roots: roots(),
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(args_of(&launched.description), app_server(&[TRUST_W]));
    assert_eq!(env_of(&launched.description), [codex_home()]);
    assert_eq!(launched.thread_config, Value::Null);

    // A linked worktree: the main repository too, and a path with a dot.
    let launched = launch(&Setup {
        roots: vec![PathBuf::from("/w"), PathBuf::from("/src/main.repo")],
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[
            r#"projects={ "/w" = { trust_level = "untrusted" }, "/src/main.repo" = { trust_level = "untrusted" } }"#
        ])
    );
}

#[test]
fn launch_arguments_disable_other_tools_skills() {
    // A skill of another tool in the workspace, and one in the user's home: both disabled. A run
    // that gets the home's skills does not look for them (`run_codex.rs`).
    let skills = vec![
        PathBuf::from("/w/.agents/skills/x/SKILL.md"),
        PathBuf::from("/h/.agents/skills/y/SKILL.md"),
    ];
    let launched = launch(&Setup {
        env: vec![("HOME", "/h")],
        roots: roots(),
        skills,
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[
            TRUST_W,
            r#"skills.config=[{ path = "/w/.agents/skills/x/SKILL.md", enabled = false }, { path = "/h/.agents/skills/y/SKILL.md", enabled = false }]"#
        ])
    );
}

#[test]
fn launch_arguments_keep_imported_secrets_off_the_command_line() {
    // An imported provider: its token and header move into variables.
    let launched = launch(&Setup {
        roots: roots(),
        host_config: Some(
            "model_provider = \"corp\"\n[model_providers.corp]\nname = \"Corp\"\nbase_url = \"https://llm.example/v1\"\nexperimental_bearer_token = \"sk-test\"\nhttp_headers = { \"X-Key\" = \"k1\" }\n",
        ),
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[
            TRUST_W,
            r#"model_providers={ corp = { base_url = "https://llm.example/v1", env_http_headers = { X-Key = "PANDRA_CODEX_P1H1" }, env_key = "PANDRA_CODEX_P1", name = "Corp" } }"#,
            r#"model_provider="corp""#,
        ])
    );
    assert_eq!(
        env_of(&launched.description),
        [
            codex_home(),
            ("PANDRA_CODEX_P1".to_owned(), "sk-test".to_owned()),
            ("PANDRA_CODEX_P1H1".to_owned(), "k1".to_owned()),
        ]
    );

    // A provider with its own variable and a token: Codex reads the variable, so it stays and
    // the token goes nowhere.
    let launched = launch(&Setup {
        roots: roots(),
        host_config: Some(
            "[model_providers.corp]\nname = \"Corp\"\nenv_key = \"CORP_KEY\"\nexperimental_bearer_token = \"sk-test\"\n",
        ),
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[
            TRUST_W,
            r#"model_providers={ corp = { env_key = "CORP_KEY", name = "Corp" } }"#,
        ])
    );
    assert_eq!(env_of(&launched.description), [codex_home()]);

    // A provider Codex has built in, selected by name alone.
    let launched = launch(&Setup {
        roots: roots(),
        host_config: Some("model_provider = \"ollama\"\n"),
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[TRUST_W, r#"model_provider="ollama""#])
    );

    // An imported provider's query parameters: in the thread's configuration only.
    let launched = launch(&Setup {
        roots: roots(),
        host_config: Some(
            "model_provider = \"azure\"\n[model_providers.azure]\nname = \"Azure\"\nbase_url = \"https://a.example/openai\"\nquery_params = { api-version = \"v1\", key = \"sk-test\" }\n",
        ),
        ..Setup::default()
    })
    .expect("launch");
    let args = args_of(&launched.description);
    assert_eq!(
        args,
        app_server(&[
            TRUST_W,
            r#"model_providers={ azure = { base_url = "https://a.example/openai", name = "Azure" } }"#,
            r#"model_provider="azure""#,
        ])
    );
    assert_eq!(
        launched.thread_config,
        json!({"model_providers.azure.query_params": {"api-version": "v1", "key": "sk-test"}})
    );

    // The keys Codex treats as able to hold a credential: in the thread's configuration only.
    let launched = launch(&Setup {
        roots: roots(),
        host_config: Some(
            "[model_providers.corp]\nname = \"Corp\"\nmodel_catalog_url = \"https://c.example/m?key=sk-1\"\nauth = { command = \"tok\", args = [\"sk-2\"] }\naws = { credential_export = { command = \"exp\", args = [\"sk-3\"] } }\ngateway_oauth = { credential_export = { command = \"gw\", args = [\"sk-4\"] } }\n",
        ),
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&launched.description),
        app_server(&[TRUST_W, r#"model_providers={ corp = { name = "Corp" } }"#])
    );
    assert_eq!(
        launched.thread_config,
        json!({
            "model_providers.corp.model_catalog_url": "https://c.example/m?key=sk-1",
            "model_providers.corp.auth": {"command": "tok", "args": ["sk-2"]},
            "model_providers.corp.aws": {"credential_export": {"command": "exp", "args": ["sk-3"]}},
            "model_providers.corp.gateway_oauth": {"credential_export": {"command": "gw", "args": ["sk-4"]}},
        })
    );
}

#[test]
fn launch_arguments_pass_an_api_key_through_pandras_provider() {
    // A target's API key: the run's own provider, under Pandra's variable, and neither the host's
    // provider nor its login.
    let launched = launch(&Setup {
        roots: roots(),
        target_key: true,
        auth_json: true,
        host_config: Some(HOST_PROVIDER),
        env: vec![("HOME", "/h")],
        ..Setup::default()
    })
    .expect("launch");
    let mut expected = vec![TRUST_W];
    expected.extend(PANDRA_PROVIDER);
    assert_eq!(args_of(&launched.description), app_server(&expected));
    assert_eq!(
        launched.description.credential_variable,
        Some("PANDRA_CODEX_API_KEY")
    );
    assert_eq!(launched.description.home_updates, []);
    assert_eq!(env_of(&launched.description), [codex_home()]);

    // The shell's CODEX_API_KEY without a target credential: the same, with its value.
    let launched = launch(&Setup {
        roots: roots(),
        auth_json: true,
        host_config: Some(HOST_PROVIDER),
        env: vec![("HOME", "/h"), ("CODEX_API_KEY", "sk-shell")],
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(args_of(&launched.description), app_server(&expected));
    assert_eq!(launched.description.credential_variable, None);
    assert_eq!(launched.description.home_updates, []);
    assert_eq!(
        env_of(&launched.description),
        [
            codex_home(),
            ("PANDRA_CODEX_API_KEY".to_owned(), "sk-shell".to_owned())
        ]
    );
}

#[test]
fn a_guest_launch_takes_nothing_of_the_host_login() {
    // The shell's key, a provider of the host's config.toml, and auth.json all stay on the host.
    let launched = launch(&Setup {
        roots: roots(),
        auth_json: true,
        host_config: Some(HOST_PROVIDER),
        env: vec![("HOME", "/h"), ("CODEX_API_KEY", "sk-shell")],
        place: LaunchPlace::Guest,
        ..Setup::default()
    })
    .expect("launch");
    assert_eq!(args_of(&launched.description), app_server(&[TRUST_W]));
    assert_eq!(env_of(&launched.description), [codex_home()]);
    assert_eq!(launched.description.home_updates, []);
    assert_eq!(launched.description.sign_in, None);

    // The host's ChatGPT login the run bound: the run's ChatGPT provider, whose variable the run
    // fills with the login's placeholder, and no link to the host's auth.json, also when the
    // guest's own environment, from its image, sets CODEX_API_KEY.
    for (row, env) in [
        ("the login alone", vec![("HOME", "/h")]),
        (
            "an image's CODEX_API_KEY",
            vec![("HOME", "/h"), ("CODEX_API_KEY", "sk-image")],
        ),
    ] {
        let launched = launch(&Setup {
            roots: roots(),
            auth_json: true,
            env,
            place: LaunchPlace::Guest,
            guest_login: true,
            ..Setup::default()
        })
        .expect("launch");
        let mut expected = vec![TRUST_W];
        expected.extend(CHATGPT_PROVIDER);
        assert_eq!(
            args_of(&launched.description),
            app_server(&expected),
            "{row}"
        );
        assert_eq!(env_of(&launched.description), [codex_home()]);
        assert_eq!(launched.description.home_updates, []);
        assert_eq!(launched.description.credential_variable, None);
        assert_eq!(launched.description.sign_in, None);
    }

    // A login in the keyring keeps its sign-in.
    let launched = launch(&Setup {
        host_config: Some("cli_auth_credentials_store = \"keyring\"\n"),
        auth_json: true,
        env: vec![("HOME", "/h")],
        place: LaunchPlace::Guest,
        ..Setup::default()
    })
    .expect("launch");
    let sign_in = launched
        .description
        .sign_in
        .map(|sign_in| sign_in.description);
    assert_eq!(sign_in, Some(KEYRING));
}

/// How a sign-in is described when the host keeps Codex's login in the keyring.
const KEYRING: &str =
    "set cli_auth_credentials_store = \"file\" in ~/.codex/config.toml, then sign in to Codex";

/// A row of `the_host_login_is_linked_unless_it_is_in_the_keyring`: its name, the host's
/// `config.toml`, whether `auth.json` exists, the links, and the sign-in's description.
type LoginRow = (
    &'static str,
    Option<&'static str>,
    bool,
    Vec<HomeUpdate>,
    Option<&'static str>,
);

#[test]
fn the_host_login_is_linked_unless_it_is_in_the_keyring() {
    let rows: [LoginRow; 4] = [
        (
            "auth.json present",
            None,
            true,
            vec![HomeUpdate::Link {
                path: "auth.json".to_owned(),
                target: LinkTarget::Host(PathBuf::from("/h/.codex/auth.json")),
            }],
            None,
        ),
        (
            "auth.json absent",
            None,
            false,
            vec![HomeUpdate::Link {
                path: "auth.json".to_owned(),
                target: LinkTarget::Host(PathBuf::from("/h/.codex/auth.json")),
            }],
            None,
        ),
        (
            "keyring",
            Some("cli_auth_credentials_store = \"keyring\"\n"),
            true,
            vec![],
            Some(KEYRING),
        ),
        (
            "auto without auth.json",
            Some("cli_auth_credentials_store = \"auto\"\n"),
            false,
            vec![],
            Some(KEYRING),
        ),
    ];
    for (name, host_config, auth_json, links, want_sign_in) in rows {
        let launched = launch(&Setup {
            env: vec![("HOME", "/h")],
            host_config,
            auth_json,
            ..Setup::default()
        })
        .expect("launch");

        assert_eq!(launched.description.home_updates, links, "{name}");
        let sign_in = launched
            .description
            .sign_in
            .map(|sign_in| sign_in.description);
        assert_eq!(sign_in, want_sign_in, "{name}");
    }
}

#[test]
fn a_skills_argument_past_its_bound_refuses_the_launch() {
    // A quote, an apostrophe, and a backslash rule out TOML's literal strings, and two of them
    // double in its escapes: 800 paths of 150 bytes are 120 KB as paths and about 180 KB as the
    // argument.
    let skills: Vec<PathBuf> = (0..800)
        .map(|n| {
            PathBuf::from(format!(
                "/w/.agents/skills/{n:03}{}/SKILL.md",
                "'\\\"\\\\".repeat(40)
            ))
        })
        .collect();

    let result = launch(&Setup {
        roots: vec![PathBuf::from("/w")],
        skills,
        ..Setup::default()
    });

    assert_eq!(result.err(), Some(LaunchError::SkillsArgumentTooLong));
}

#[test]
fn mcp_servers_in_thread_config() {
    let stdio = McpLaunchServer {
        name: "files".parse().expect("name"),
        transport: McpLaunchTransport::Stdio {
            program: "/usr/bin/npx".to_owned(),
            args: vec!["-y".to_owned(), "files-server@1.0.0".to_owned()],
            env: vec![
                ("MODE".to_owned(), EnvValue::Text("read-only".to_owned())),
                (
                    "TOKEN".to_owned(),
                    EnvValue::Reference {
                        variable: "TOKEN".to_owned(),
                    },
                ),
            ],
        },
    };
    let remote = McpLaunchServer {
        name: "tickets".parse().expect("name"),
        transport: McpLaunchTransport::Remote {
            kind: RemoteKind::StreamableHttp,
            url: "https://tickets.example/mcp".to_owned(),
            headers: vec![
                ("X-Team".to_owned(), HeaderValue::Text("core".to_owned())),
                (
                    "Authorization".to_owned(),
                    HeaderValue::Placeholder("pandra-ph-1234".to_owned()),
                ),
                (
                    "X-Key".to_owned(),
                    HeaderValue::EnvReference {
                        variable: "PANDRA_MCP_S1".to_owned(),
                    },
                ),
            ],
        },
    };

    let launched = launch(&Setup {
        roots: roots(),
        mcp: vec![stdio, remote],
        passthrough: vec!["HTTPS_PROXY".to_owned(), "SSL_CERT_FILE".to_owned()],
        ..Setup::default()
    })
    .expect("launch");

    assert_eq!(
        launched.thread_config,
        json!({
            "mcp_servers": {
                "files": {
                    "command": "/usr/bin/npx",
                    "args": ["-y", "files-server@1.0.0"],
                    "env": {"MODE": "read-only"},
                    "env_vars": ["HTTPS_PROXY", "SSL_CERT_FILE", "TOKEN"],
                    "startup_timeout_sec": 30.0,
                },
                "tickets": {
                    "url": "https://tickets.example/mcp",
                    "http_headers": {"X-Team": "core", "Authorization": "pandra-ph-1234"},
                    "env_http_headers": {"X-Key": "PANDRA_MCP_S1"},
                    "startup_timeout_sec": 30.0,
                },
            }
        })
    );
}

#[test]
fn an_sse_server_is_refused() {
    let sse = McpLaunchServer {
        name: "events".parse().expect("name"),
        transport: McpLaunchTransport::Remote {
            kind: RemoteKind::Sse,
            url: "https://events.example/sse".to_owned(),
            headers: Vec::new(),
        },
    };

    let refused = launch(&Setup {
        roots: roots(),
        mcp: vec![sse],
        ..Setup::default()
    })
    .err();

    assert_eq!(
        refused,
        Some(LaunchError::Unsupported {
            feature: "an MCP server over server-sent events"
        })
    );
}

#[test]
fn a_skills_argument_one_byte_past_its_bound_refuses_the_launch() {
    // `skills.config=[{ path = "` and `", enabled = false }]` around one path without characters
    // to escape: 46 bytes.
    let at_bound = 120 * 1024 - 46;
    let path = |length: usize| {
        let head = "/w/.agents/skills/x";
        let tail = "/SKILL.md";
        PathBuf::from(format!(
            "{head}{}{tail}",
            "a".repeat(length - head.len() - tail.len())
        ))
    };
    let result = |length| {
        launch(&Setup {
            roots: roots(),
            skills: vec![path(length)],
            ..Setup::default()
        })
        .err()
    };

    assert_eq!(result(at_bound), None, "at the bound");
    assert_eq!(
        result(at_bound + 1),
        Some(LaunchError::SkillsArgumentTooLong),
        "one past it"
    );
}

#[test]
fn strict_mode_rejections() {
    let rows = [
        (
            "a root that is not an object",
            json!({"type": "array", "items": {"type": "string"}}),
            vec!["root at /"],
        ),
        (
            "a root of alternatives",
            json!({"anyOf": [
                {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
                {"type": "object", "properties": {}, "required": [], "additionalProperties": false},
            ]}),
            vec!["root at /"],
        ),
        (
            "an object that allows other properties",
            json!({
                "type": "object",
                "properties": {"a/b": {"type": "object", "properties": {}, "required": []}},
                "required": ["a/b"],
                "additionalProperties": false,
            }),
            vec!["additionalProperties at /properties/a~1b"],
        ),
        (
            "an object among alternatives, under a name with a tilde",
            json!({
                "type": "object",
                "properties": {"a~b": {"anyOf": [
                    {"type": "string"},
                    {"type": "object", "properties": {}, "required": []},
                ]}},
                "required": ["a~b"],
                "additionalProperties": false,
            }),
            vec!["additionalProperties at /properties/a~0b/anyOf/1"],
        ),
        (
            "two objects that allow other properties",
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "object", "properties": {}, "required": []},
                    "b": {"type": "object", "properties": {}, "required": []},
                },
                "required": ["a", "b"],
                "additionalProperties": false,
            }),
            vec![
                "additionalProperties at /properties/a",
                "additionalProperties at /properties/b",
            ],
        ),
        (
            "a property not required",
            json!({
                "type": "object",
                "properties": {"x": {"type": "string"}, "y": {"type": "string"}},
                "required": ["x"],
                "additionalProperties": false,
            }),
            vec!["required at /"],
        ),
        (
            "what the API decides is left to it",
            json!({
                "type": "object",
                "properties": {
                    "link": {"type": "string", "format": "uri"},
                    "node": {"$ref": "#/$defs/node"},
                    "either": {"anyOf": [{"type": "string"}, {"type": "number"}]},
                    "both": {"allOf": [{"type": "string"}]},
                },
                "required": ["link", "node", "either", "both"],
                "additionalProperties": false,
                "$defs": {
                    "node": {
                        "type": "object",
                        "properties": {"children": {"type": "array", "items": {"$ref": "#/$defs/node"}}},
                        "required": ["children"],
                        "additionalProperties": false,
                    },
                },
            }),
            vec![],
        ),
    ];
    for (name, schema, want) in rows {
        assert_eq!(CODEX.check_output_schema(&schema), want, "{name}");
    }
}

/// A headless launch turns Codex's hooks on only when the run has hooks.
#[test]
fn a_launch_with_hooks_turns_them_on() {
    let hooks = package_hooks(json!([
        {"event": "Stop", "path": "hooks/agents/reviewer/stop.sh"},
    ]));
    let rows: [(&str, &[Hook], bool); 2] = [("hooks", &hooks, true), ("no hooks", &[], false)];
    for (name, hooks, on) in rows {
        let input = LaunchInput {
            hooks,
            home: Some(Path::new("/h/home")),
            ..LaunchInput::test()
        };
        let (description, _) = CODEX
            .launch(&input)
            .expect("launched")
            .into_driven()
            .expect("driven");
        let args = args_of(&description);
        let turned_on = args
            .windows(2)
            .any(|pair| pair == ["-c", "features.hooks=true"]);
        assert_eq!(turned_on, on, "{name}: {args:?}");
    }
}
