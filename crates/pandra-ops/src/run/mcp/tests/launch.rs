//! The launch of planned servers: what each harness receives, the values it would alter, and
//! how secrets reach the servers.

use super::*;

#[test]
fn launch_servers_expand_the_package_values() {
    let temp = TempDir::new();
    let manifest = manifest([
        time(&["--local-timezone={timezone}"], &[], defaulted("UTC")),
        search(&[("X-Region", "eu")], &[]),
    ]);
    let plan = plan(&manifest, None, &with_npx(&temp));
    let npx = temp
        .path()
        .join("bin/npx")
        .to_str()
        .expect("UTF-8")
        .to_owned();

    let servers = launch(&plan, &BTreeMap::new(), "/w", None, Vec::new())
        .expect("the servers expand")
        .servers;

    assert_eq!(
        servers,
        [
            McpLaunchServer {
                name: "search".parse().expect("a name"),
                transport: McpLaunchTransport::Remote {
                    kind: RemoteKind::StreamableHttp,
                    url: "https://search.example.com/mcp".to_owned(),
                    headers: vec![("X-Region".to_owned(), HeaderValue::Text("eu".to_owned()))],
                },
            },
            McpLaunchServer {
                name: "time".parse().expect("a name"),
                transport: McpLaunchTransport::Stdio {
                    program: npx,
                    args: vec![
                        "-y".to_owned(),
                        "@modelcontextprotocol/server-time@1.0.0".to_owned(),
                        "--local-timezone=UTC".to_owned(),
                    ],
                    env: vec![],
                },
            },
        ],
        "the launch servers in name order"
    );
    assert_eq!(
        mcp_wait(&plan.servers),
        Duration::from_secs(120),
        "a package"
    );
    assert_eq!(
        mcp_wait(&plan.servers[..1]),
        Duration::from_secs(30),
        "remote only"
    );

    let child_env: Vec<(OsString, OsString)> = [
        ("SSL_CERT_FILE", "/b.pem"),
        ("HTTPS_PROXY", "http://p"),
        ("PATH", "/bin"),
    ]
    .map(|(name, value)| (name.into(), value.into()))
    .into();
    let additions = LaunchAdditions {
        files: Vec::new(),
        env: vec![(
            "NO_PROXY".into(),
            pandra_harness::LaunchArg::Text("x".into()),
        )],
        ..LaunchAdditions::default()
    };
    assert_eq!(
        passthrough_names(&child_env, &additions),
        ["HTTPS_PROXY", "NO_PROXY", "SSL_CERT_FILE"],
        "the list's order, from either layer"
    );

    // Through the run's own environment plan: an inherited CODEX_ variable is removed, so it
    // gets no reference; a configured certificate value does.
    let inherited = EnvVars::from_vars(
        [("CODEX_CA_CERTIFICATE", "/codex.pem"), ("PATH", "/bin")]
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    let run_id = crate::run::allocate_run_id().expect("a run ID");
    let adapter = adapter_for(HarnessKind::ClaudeCode).expect("the Claude Code adapter");
    let run = crate::run::env::RunEnv {
        keep: adapter.env_allowlist(),
        host: adapter.host_env(),
        remove: &[],
        configured: vec![("SSL_CERT_FILE".into(), "/configured.pem".into())],
        nested: pandra_backend::Nested {
            run: &run_id,
            parent_run: None,
            agent: None,
            harness: None,
            pandra_bin: Path::new("/usr/bin/pandra"),
            config_file: None,
            no_config: false,
            guild_profile: None,
        },
    };
    let planned = crate::run::env::child_env_of(&inherited, &run, Vec::new());
    assert_eq!(
        passthrough_names(&planned, &LaunchAdditions::default()),
        ["SSL_CERT_FILE"],
        "the removed variable has no reference, the configured one has"
    );
}

/// A bundled server waits as long as a package server only when its first start installs its
/// dependencies, as a `uv` server's does.
#[test]
fn a_bundle_waits_as_its_runtime_needs() {
    use pandra_package::bundle::Runtime;
    for (runtime, wait) in [
        (Runtime::Node, 30),
        (Runtime::Uv, 120),
        (Runtime::Binary, 30),
    ] {
        let plan = plan(&manifest([bundled(runtime)]), None, &EnvVars::default());
        assert_eq!(plan.servers.len(), 1, "{runtime}: {:?}", plan.problems);
        assert_eq!(
            mcp_wait(&plan.servers),
            Duration::from_secs(wait),
            "{runtime}"
        );
    }
}

/// A bundled server whose directory or uv environment has a path the harness cannot take
/// intact does not start.
#[test]
fn a_bundle_path_the_harness_cannot_take_is_refused() {
    use pandra_package::bundle::Runtime;
    use std::os::unix::ffi::OsStrExt as _;
    let binary = plan(
        &manifest([bundled(Runtime::Binary)]),
        None,
        &EnvVars::default(),
    );
    let mut uv = plan(&manifest([bundled(Runtime::Uv)]), None, &EnvVars::default());
    uv.servers[0].uv_environment = Some("/c/${HOME}/mcp-uv/x".into());
    let not_utf8 = Path::new(std::ffi::OsStr::from_bytes(b"/g/\xff"));
    for (name, plan, generation, code, place) in [
        (
            "a directory that is not UTF-8",
            &binary,
            not_utf8,
            IssueCode::McpValueUndeliverable,
            Value::Null,
        ),
        (
            "a directory the harness would expand",
            &binary,
            Path::new("/g/${HOME}"),
            IssueCode::McpValueUnsupported,
            Value::Null,
        ),
        (
            "an environment the harness would expand",
            &uv,
            Path::new("/g"),
            IssueCode::McpValueUnsupported,
            json!("env.UV_PROJECT_ENVIRONMENT"),
        ),
    ] {
        let error = launch_at(plan, &BTreeMap::new(), "/w", generation, None, Vec::new())
            .err()
            .expect(name);
        let issue = &error.issues()[0];
        assert_eq!(
            (
                issue.code,
                issue.details.as_ref().expect("details")["place"].clone()
            ),
            (code, place),
            "{name}"
        );
    }
}

/// A remote `search` at `url` whose `Authorization` is the secret input `token`, and a stdio
/// `tokens` whose `TOKEN` is the same secret, both assigned configurations that give `token`
/// the logical secret `token` (`search`'s with the template `Bearer {}`), with `value` read
/// for it.
fn secret_plan(temp: &TempDir, url: &str) -> McpPlan {
    let (search, remote) = compiled(
        "search",
        NativeForm::Remote {
            url: url.to_owned(),
            transport: pandra_mcp::RemoteKind::StreamableHttp,
            headers: vec![("Authorization".to_owned(), "{token}".to_owned())],
            inputs: BTreeMap::from([("token".to_owned(), required_secret())]),
        },
    );
    let (tokens, package) = compiled(
        "tokens",
        NativeForm::Package {
            kind: PackageKind::Npm,
            name: "@acme/tokens".to_owned(),
            version: "1.0.0".to_owned(),
            args: Vec::new(),
            env: vec![(
                "TOKEN".parse::<EnvVarName>().expect("a variable name"),
                "{token}".to_owned(),
            )],
            inputs: BTreeMap::from([("token".to_owned(), required_secret())]),
        },
    );
    let config = parse_text(
        &temp.path().join("config.toml"),
        "[secrets.token]\nenv = \"TOKEN\"\n\n\
             [mcp.search-work]\ninputs.token = { secret = \"token\", format = \"Bearer {}\" }\n\n\
             [mcp.tokens-work]\ninputs.token = { secret = \"token\" }\n\n\
             [agents.\"/work/demo\"]\nmcp = { search = \"search-work\", tokens = \"tokens-work\" }\n",
        Path::new("/home/u"),
    )
    .expect("the configuration reads");
    let planned = plan(
        &manifest([(search, remote), (tokens, package)]),
        Some(&config),
        &with_npx(temp),
    );
    assert_eq!(codes(&planned), [], "the servers plan");
    planned
}

fn token(value: &str) -> BTreeMap<SecretName, SecretValue> {
    BTreeMap::from([(
        SecretName::try_new("token").expect("a secret name"),
        SecretValue::new(value.to_owned()),
    )])
}

fn header(servers: &[McpLaunchServer]) -> &HeaderValue {
    let McpLaunchTransport::Remote { headers, .. } = &servers[0].transport else {
        panic!("search is remote: {servers:?}");
    };
    &headers[0].1
}

fn variables(additions: &LaunchAdditions) -> Vec<(String, String)> {
    additions
        .env
        .iter()
        .map(|(name, value)| {
            let LaunchArg::Text(text) = value else {
                panic!("a text variable");
            };
            (
                name.to_string_lossy().into_owned(),
                text.to_string_lossy().into_owned(),
            )
        })
        .collect()
}

/// A client stdio server `name` whose environment is `env`.
fn client_stdio_server(name: &str, env: &[(&str, &str)]) -> ClientServer {
    ClientServer {
        name: name.parse().expect("a server name"),
        transport: ClientTransport::Stdio {
            command: "client-mcp".to_owned(),
            args: Vec::new(),
            env: env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), SecretValue::new((*value).to_owned())))
                .collect(),
        },
    }
}

#[test]
fn client_values_the_harness_would_alter_are_refused() {
    let temp = TempDir::new();
    let on_claude = secret_plan(&temp, "https://search.example.com/mcp");
    let mut on_pi = secret_plan(&temp, "https://search.example.com/mcp");
    on_pi.undeliverable = Undeliverable::of(adapter_for(HarnessKind::Pi).expect("the Pi adapter"));
    on_pi.expanded_by = None;
    let mut on_antigravity = secret_plan(&temp, "https://search.example.com/mcp");
    on_antigravity.undeliverable = Undeliverable::of(
        adapter_for(HarnessKind::Antigravity).expect("the Antigravity CLI adapter"),
    );
    on_antigravity.expanded_by = None;
    let stdio = |command: &str, args: &[&str], env: &[(&str, &str)]| ClientServer {
        name: "notes".parse().expect("a server name"),
        transport: ClientTransport::Stdio {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: env
                .iter()
                .map(|(name, value)| ((*name).to_owned(), SecretValue::new((*value).to_owned())))
                .collect(),
        },
    };
    let http = |url: &str, header: &str| ClientServer {
        name: "notes".parse().expect("a server name"),
        transport: ClientTransport::Http {
            url: url.to_owned(),
            headers: vec![(
                "Authorization".to_owned(),
                SecretValue::new(header.to_owned()),
            )],
        },
    };
    let rows = [
        (
            "${ in a command",
            &on_claude,
            stdio("${HOME}/notes", &[], &[]),
        ),
        (
            "${ in an argument",
            &on_claude,
            stdio("notes", &["${HOME}"], &[]),
        ),
        (
            "${ in a URL",
            &on_claude,
            http("https://${HOST}/mcp", "Bearer 5e1d"),
        ),
        (
            "${ in a header value",
            &on_claude,
            http("https://mcp.example.com", "Bearer ${T}"),
        ),
        (
            "a control character in a header",
            &on_claude,
            http("https://mcp.example.com", "a\r\nb"),
        ),
        (
            "a variable's name",
            &on_claude,
            stdio("notes", &[], &[("NOT A NAME", "5e1d")]),
        ),
        (
            "a ~ argument on Pi",
            &on_pi,
            stdio("notes", &["~/notes"], &[]),
        ),
        ("a ~ command on Pi", &on_pi, stdio("~/bin/notes", &[], &[])),
        (
            "a header on Antigravity CLI",
            &on_antigravity,
            http("https://mcp.example.com", "Bearer 5e1d"),
        ),
    ];
    for (row, plan, server) in rows {
        let Err(error) = launch(plan, &token("packaged-5e1d"), "/w", None, vec![server]) else {
            panic!("{row}: launched");
        };
        assert_eq!(
            error.code(),
            ErrorCode::McpValueUndeliverable,
            "{row}: {error:?}"
        );
        let text = serde_json::to_string(&error.to_error_object()).expect("serializes");
        assert!(
            text.contains("notes") && !text.contains("5e1d"),
            "{row}: {text}"
        );
    }
}

#[test]
fn client_servers_on_codex() {
    let temp = TempDir::new();
    let mut planned = secret_plan(&temp, "https://search.example.com/mcp");
    planned.delivery = Delivery::of(adapter_for(HarnessKind::Codex).expect("the Codex adapter"));
    let resolved = token("packaged-5e1d");
    let launch = |client| launch(&planned, &resolved, "/w", None, vec![client]);

    // by_name: the client's variable reaches the harness under its own name.
    let LaunchedServers {
        servers, additions, ..
    } = launch(client_stdio_server(
        "notes",
        &[("NOTES_KEY", "client-5e1d")],
    ))
    .expect("launches");
    let McpLaunchTransport::Stdio { env, .. } = &servers[2].transport else {
        panic!("notes is stdio");
    };
    let reference = EnvValue::Reference {
        variable: "NOTES_KEY".to_owned(),
    };
    assert_eq!(env, &[("NOTES_KEY".to_owned(), reference)], "by_name");
    assert!(
        variables(&additions).contains(&("NOTES_KEY".to_owned(), "client-5e1d".to_owned())),
        "by_name: {:?}",
        variables(&additions)
    );

    // Refused, with no value in the error: the packaged server's name with another value,
    // a variable that places or loads every program, and a NUL in a value.
    let rows = [
        ("packaged_collision", "TOKEN", "client-5e1d"),
        ("path", "PATH", "/opt/node/bin"),
        ("loader", "LD_PRELOAD", "/tmp/x.so"),
        ("nul", "NOTES_KEY", "client\u{0}5e1d"),
    ];
    for (row, variable, value) in rows {
        let Err(error) = launch(client_stdio_server("notes", &[(variable, value)])) else {
            panic!("{row}: launched");
        };
        assert_eq!(
            error.code(),
            ErrorCode::McpValueUndeliverable,
            "{row}: {error:?}"
        );
        let text = serde_json::to_string(&error.to_error_object()).expect("serializes");
        assert!(
            text.contains("notes") && text.contains(variable),
            "{row}: {text}"
        );
        assert!(
            !text.contains("5e1d") && !text.contains(value),
            "{row}: {text}"
        );
        assert!(
            !text.contains("--prompt"),
            "{row}: no step that runs a prompt: {text}"
        );
    }
}

#[test]
fn launch_servers_bind_headers_and_reference_secrets() {
    let temp = TempDir::new();
    let planned = secret_plan(&temp, "https://search.example.com/mcp");
    let resolved = token("tok");

    // header_through_the_proxy
    let mut proxy = ProxyPlan::new();
    let LaunchedServers {
        servers, additions, ..
    } = launch(&planned, &resolved, "/w", Some(&mut proxy), Vec::new()).expect("launches");
    assert!(
        matches!(header(&servers), HeaderValue::Placeholder(text) if text.starts_with("pandra-ph-")),
        "header_through_the_proxy: {servers:?}"
    );
    assert_eq!(
        proxy.hosts().into_iter().collect::<Vec<_>>(),
        ["search.example.com"],
        "header_through_the_proxy: bound for the server's host"
    );
    assert_eq!(
        variables(&additions),
        [("PANDRA_MCP_S1".to_owned(), "tok".to_owned())],
        "stdio_secret: the stdio value is a variable even with the proxy on, without the template"
    );
    let McpLaunchTransport::Stdio { env, .. } = &servers[1].transport else {
        panic!("tokens is stdio");
    };
    assert_eq!(
        env,
        &[(
            "TOKEN".to_owned(),
            EnvValue::Reference {
                variable: "PANDRA_MCP_S1".to_owned()
            }
        )],
        "stdio_secret"
    );

    // header_in_the_environment and one_secret_two_servers
    let LaunchedServers {
        servers, additions, ..
    } = launch(&planned, &resolved, "/w", None, Vec::new()).expect("launches");
    assert_eq!(
        header(&servers),
        &HeaderValue::EnvReference {
            variable: "PANDRA_MCP_S1".to_owned()
        },
        "header_in_the_environment"
    );
    assert_eq!(
        variables(&additions),
        [
            ("PANDRA_MCP_S1".to_owned(), "Bearer tok".to_owned()),
            ("PANDRA_MCP_S2".to_owned(), "tok".to_owned()),
        ],
        "one_secret_two_servers: the template applied to the header only"
    );
    assert!(
        resolved.contains_key(&SecretName::try_new("token").expect("a name")),
        "one_secret_two_servers: the map is borrowed, not drained"
    );

    // control_character
    let error = launch(&planned, &token("a\r\nb"), "/w", None, Vec::new())
        .map(|_| ())
        .expect_err("control_character: refused");
    let object = error.to_error_object();
    assert_eq!(
        object.issues[0].code,
        IssueCode::InputInvalid,
        "control_character"
    );
    assert!(
        object.issues[0].message.contains("header Authorization"),
        "control_character: {}",
        object.issues[0].message
    );
    assert!(
        !serde_json::to_string(&object)
            .expect("serializes")
            .contains("a\\r\\nb"),
        "control_character: no value in the error"
    );

    // loopback_http
    let loopback = secret_plan(&temp, "http://127.0.0.1:3000/mcp");
    let mut proxy = ProxyPlan::new();
    let servers = launch(&loopback, &resolved, "/w", Some(&mut proxy), Vec::new())
        .expect("launches")
        .servers;
    assert!(
        matches!(header(&servers), HeaderValue::Placeholder(_)),
        "loopback_http: {servers:?}"
    );
}

#[test]
fn secret_headers_with_the_proxy_off() {
    let temp = TempDir::new();
    let planned = secret_plan(&temp, "https://search.example.com/mcp");
    let resolved = token("tok${x}");

    let error = launch(&planned, &resolved, "/w", None, Vec::new())
        .map(|_| ())
        .expect_err("refused");
    let object = error.to_error_object();
    assert_eq!(object.issues[0].code, IssueCode::McpValueUnsupported);
    assert_eq!(
        object.issues[0].details.as_ref().expect("details")["place"],
        json!("headers.Authorization")
    );
    assert!(
        !serde_json::to_string(&object)
            .expect("serializes")
            .contains("tok${x}"),
        "no value in the error"
    );

    let mut proxy = ProxyPlan::new();
    let servers = launch(&planned, &resolved, "/w", Some(&mut proxy), Vec::new())
        .expect("the proxy is on")
        .servers;
    assert!(matches!(header(&servers), HeaderValue::Placeholder(_)));
}
