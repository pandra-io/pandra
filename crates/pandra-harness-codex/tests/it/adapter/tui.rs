//! The TUI launch: the server, the relay that adds the run's settings, and the client.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Command;

use pandra_harness::LaunchPlace;
use pandra_harness_codex::MAX_REWRITTEN_MESSAGE_BYTES;
use pandra_test_support::TempDir;

use super::*;

/// What a TUI launch row varies; the rest is the plain new conversation of `tui_launched`.
#[derive(Clone)]
struct TuiSetup<'a> {
    conversation: ConversationStart,
    permission: PermissionMode,
    model: Option<&'a str>,
    effort: Option<Effort>,
    host_config: Option<&'a str>,
    mcp: Vec<McpLaunchServer>,
    harness_args: Vec<std::ffi::OsString>,
    prompt: Option<&'a str>,
    place: LaunchPlace,
}

impl Default for TuiSetup<'_> {
    fn default() -> Self {
        Self {
            conversation: ConversationStart::New {
                session: SessionId::from_random_bytes([0x11; 16]),
            },
            permission: PermissionMode::Auto,
            model: None,
            effort: None,
            host_config: None,
            mcp: Vec::new(),
            harness_args: Vec::new(),
            prompt: None,
            place: LaunchPlace::Host,
        }
    }
}

/// The TUI launch of `setup` in the workspace `/w`: the description of its server, its relay, and
/// the description of its client.
fn tui_launched(
    setup: &TuiSetup<'_>,
) -> Result<(LaunchDescription, Box<dyn Relay>, LaunchDescription), LaunchError> {
    let mut host_files = BTreeMap::new();
    if let Some(config) = setup.host_config {
        host_files.insert("config", config.as_bytes().to_vec());
    }
    let roots = roots();
    let input = LaunchInput {
        conversation: setup.conversation.clone(),
        interaction: InteractionMode::Tui,
        permission: setup.permission,
        host_files: &host_files,
        model: setup.model,
        effort: setup.effort,
        harness_args: &setup.harness_args,
        mcp: &setup.mcp,
        mcp_wait: Duration::from_secs(30),
        project_roots: &roots,
        prompt: setup.prompt,
        place: setup.place,
        ..LaunchInput::test()
    };
    CODEX.launch(&input).map(attached)
}

/// The server's description, the relay, and the client's description of an attached launch.
fn attached(
    launch: pandra_harness::Launch,
) -> (LaunchDescription, Box<dyn Relay>, LaunchDescription) {
    match launch {
        pandra_harness::Launch::Attached {
            server,
            relay,
            client,
            ..
        } => (server, relay, client),
        pandra_harness::Launch::Driven { .. } | pandra_harness::Launch::Terminal { .. } => {
            panic!("a TUI launch attaches its client to its server")
        }
    }
}

/// Pandra's two hooks, the prompt hook turning every failure of the binary into a block, trusted
/// by the hashes Codex 0.167.2's `hooks/list` reported for them.
const TUI_HOOKS: &str = r#"hooks={ SessionStart = [{ hooks = [{ type = "command", command = '"$PANDRA_BIN" __tui-hook codex session-start', timeout = 15 }] }], UserPromptSubmit = [{ hooks = [{ type = "command", command = "/bin/sh -c '\"$PANDRA_BIN\" __tui-hook codex prompt || { s=$?; [ \"$s\" = 2 ] || echo \"Pandra could not check this conversation (exit status $s)\" >&2; exit 2; }'", timeout = 15 }] }], state = { "/<session-flags>/config.toml:session_start:0:0" = { trusted_hash = "sha256:1d7170229ce638d4e10a12ef6c5a58ac67464c71364278f1749f327c91b973cc", enabled = true }, "/<session-flags>/config.toml:user_prompt_submit:0:0" = { trusted_hash = "sha256:648004446f1979dfa62fd5b791f09eb0d5857a71a57f12387dc2dda4eca1c36f", enabled = true } } }"#;

/// `-c` before each override.
fn with_c(overrides: &[&str]) -> Vec<String> {
    overrides
        .iter()
        .flat_map(|value| ["-c".to_owned(), (*value).to_owned()])
        .collect()
}

/// A host provider whose query parameters, catalog URL, and token command's arguments hold
/// credentials, selected by the host.
const TUI_PROVIDER: &str = "model_provider = \"corp\"\n[model_providers.corp]\nname = \"Corp\"\nbase_url = \"https://llm.example/v1\"\nquery_params = { key = \"qp-5e1d\" }\nmodel_catalog_url = \"https://llm.example/models?key=cat-7a2b\"\nauth = { command = \"corp-token\", args = [\"auth-8b2c\"] }\n";

/// A host provider whose query parameters hold a credential, selected by the host.
const QUERY_PROVIDER: &str = "model_provider = \"corp\"\n[model_providers.corp]\nname = \"Corp\"\nquery_params = { key = \"qp-5e1d\" }\n";

/// A row of `relay_adds_the_run_settings`: its name, the client's message, and the server's line,
/// or `None` for a protocol error.
type RelayRow = (&'static str, &'static str, Option<Value>);

/// The run's MCP server `files`, a local `npx` one.
fn files_server() -> McpLaunchServer {
    McpLaunchServer {
        name: "files".parse().expect("name"),
        transport: McpLaunchTransport::Stdio {
            program: "/usr/bin/npx".to_owned(),
            args: vec!["files-server@1.0.0".to_owned()],
            env: Vec::new(),
        },
    }
}

/// What the relay of a launch of `setup` sends its server for the client's `input`, or `None`
/// for a protocol error.
fn relayed(setup: &TuiSetup<'_>, input: &str) -> Option<Value> {
    let (_, mut relay, _) = tui_launched(setup).expect("launch");
    relay.client_message(input.as_bytes()).ok().map(|line| {
        assert!(!line.contains(&b'\n'), "{input}: one line");
        serde_json::from_slice::<Value>(&line).expect("JSON")
    })
}

#[test]
fn relay_adds_the_run_settings() {
    // The messages that open a run's thread, which a guest's relay writes with network for the
    // sandbox's commands.
    let opening: [RelayRow; 3] = [
        (
            "a thread/start gets the permission and the configuration, the run's keys winning",
            r#"{"id":7,"method":"thread/start","params":{"cwd":"/w","ephemeral":false,"approvalPolicy":"untrusted","approvalsReviewer":"user","sandbox":"read-only","permissions":"workspace","config":{"features.x":true,"mcp_servers":{"tui":{}},"model_providers.corp.query_params":{"key":"tui"}}}}"#,
            Some(
                json!({"id": 7, "method": "thread/start", "params": {"cwd": "/w", "ephemeral": false, "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"features.x": true, "model_providers.corp.query_params": {"key": "qp-5e1d"}, "mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}}}}),
            ),
        ),
        (
            "a thread/resume gets everything",
            r#"{"id":7,"method":"thread/resume","params":{"threadId":"t1","sandbox":"read-only"}}"#,
            Some(
                json!({"id": 7, "method": "thread/resume", "params": {"threadId": "t1", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"model_providers.corp.query_params": {"key": "qp-5e1d"}, "mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}}}}),
            ),
        ),
        (
            "an ephemeral thread/fork, as /side opens, gets everything",
            r#"{"id":7,"method":"thread/fork","params":{"threadId":"t1","ephemeral":true,"config":null}}"#,
            Some(
                json!({"id": 7, "method": "thread/fork", "params": {"threadId": "t1", "ephemeral": true, "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"model_providers.corp.query_params": {"key": "qp-5e1d"}, "mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}}}}),
            ),
        ),
    ];
    let passing: [RelayRow; 5] = [
        (
            "an ephemeral thread/start gets only the provider's keys",
            r#"{"id":7,"method":"thread/start","params":{"ephemeral":true,"approvalPolicy":"never","sandbox":"read-only","config":{"features.x":true}}}"#,
            Some(
                json!({"id": 7, "method": "thread/start", "params": {"ephemeral": true, "approvalPolicy": "never", "sandbox": "read-only", "config": {"features.x": true, "model_providers.corp.query_params": {"key": "qp-5e1d"}}}}),
            ),
        ),
        (
            "other messages pass as they are",
            r#"{"id":8,"method":"turn/start","params":{"threadId":"t1","sandboxPolicy":null}}"#,
            Some(
                json!({"id": 8, "method": "turn/start", "params": {"threadId": "t1", "sandboxPolicy": null}}),
            ),
        ),
        (
            "line breaks between tokens",
            "{\n\"id\": 9,\r\n\"result\": {}\n}",
            Some(json!({"id": 9, "result": {}})),
        ),
        (
            "params that are not an object",
            r#"{"id":7,"method":"thread/start","params":[]}"#,
            None,
        ),
        ("a message that is not JSON", "not json", None),
    ];
    // Refused in a guest, where the relay reads only the head of a message it does not rewrite:
    // the server must read the method the relay read, and only an object has one.
    let guest_rows: [RelayRow; 2] = [
        (
            "a method named twice",
            r#"{"id":8,"method":"turn/start","method":"thread/start","params":{}}"#,
            None,
        ),
        (
            "an array whose first item is a method",
            r#"["turn/start"]"#,
            None,
        ),
    ];
    let setup = TuiSetup {
        host_config: Some(QUERY_PROVIDER),
        mcp: vec![files_server()],
        ..TuiSetup::default()
    };
    for (name, input, want) in opening.iter().chain(&passing) {
        assert_eq!(&relayed(&setup, input), want, "{name}");
    }
    // A guest's relay writes what a host's does, without the host's provider, which a guest
    // never imports, and with network for the commands of the threads it opens in `auto`; it also
    // refuses what makes its server read another method than it did.
    let host = TuiSetup {
        host_config: None,
        ..setup
    };
    let guest = TuiSetup {
        place: LaunchPlace::Guest,
        ..host.clone()
    };
    for (name, input, _) in &passing {
        assert_eq!(relayed(&guest, input), relayed(&host, input), "{name}");
    }
    let guest_opened = [
        json!({"id": 7, "method": "thread/start", "params": {"cwd": "/w", "ephemeral": false, "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"features.x": true, "model_providers.corp.query_params": {"key": "tui"}, "mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}, "sandbox_workspace_write.network_access": true}}}),
        json!({"id": 7, "method": "thread/resume", "params": {"threadId": "t1", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}, "sandbox_workspace_write.network_access": true}}}),
        json!({"id": 7, "method": "thread/fork", "params": {"threadId": "t1", "ephemeral": true, "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "config": {"mcp_servers": {"files": {"args": ["files-server@1.0.0"], "command": "/usr/bin/npx", "env": {}, "env_vars": [], "startup_timeout_sec": 30.0}}, "sandbox_workspace_write.network_access": true}}}),
    ];
    for ((name, input, _), want) in opening.iter().zip(guest_opened) {
        assert_eq!(relayed(&guest, input), Some(want), "{name} in a guest");
    }
    for (name, input, want) in &guest_rows {
        assert_eq!(&relayed(&guest, input), want, "{name}");
    }
}

/// A guest's relay passes a message it does not rewrite as the client's bytes, so its keys keep
/// their order, a number its form, and an escape its text, where writing it anew would change
/// them.
#[test]
fn a_guest_relay_passes_what_it_does_not_rewrite_as_its_bytes() {
    let setup = TuiSetup {
        place: LaunchPlace::Guest,
        ..TuiSetup::default()
    };
    let message = r#"{"params":{"threadId":"t1","temperature":1.0,"text":"caf\u00e9"},"method":"turn/start","id":8}"#;
    let (_, mut relay, _) = tui_launched(&setup).expect("launch");

    let line = relay.client_message(message.as_bytes()).expect("relayed");

    assert_eq!(String::from_utf8(line).expect("UTF-8"), message);
}

/// The longest message a guest's relay rewrites, and that a host's relay has no such bound.
#[test]
fn rewrite_bounds() {
    // A message of `len` bytes with `method`, padded in its params.
    let sized = |method: &str, len: usize| {
        let head = format!(r#"{{"id":7,"method":"{method}","params":{{"pad":""#);
        let tail = r#""}}"#;
        format!("{head}{}{tail}", "x".repeat(len - head.len() - tail.len()))
    };
    // What the server reads: `Ok(true)` for the client's bytes, `Ok(false)` for a line the relay
    // wrote, `Err` for a refusal.
    let rows = [
        (
            "a guest's thread/start at the bound is rewritten",
            LaunchPlace::Guest,
            PermissionMode::Auto,
            sized("thread/start", MAX_REWRITTEN_MESSAGE_BYTES),
            Ok(false),
        ),
        (
            "a guest's thread/start one byte past it is refused",
            LaunchPlace::Guest,
            PermissionMode::Auto,
            sized("thread/start", MAX_REWRITTEN_MESSAGE_BYTES + 1),
            Err(()),
        ),
        (
            "a guest's turn/start past it passes in auto",
            LaunchPlace::Guest,
            PermissionMode::Auto,
            sized("turn/start", MAX_REWRITTEN_MESSAGE_BYTES + 1),
            Ok(true),
        ),
        (
            "a guest's turn/start past it is refused in read-only",
            LaunchPlace::Guest,
            PermissionMode::ReadOnly,
            sized("turn/start", MAX_REWRITTEN_MESSAGE_BYTES + 1),
            Err(()),
        ),
        (
            "a host's thread/start past it is rewritten",
            LaunchPlace::Host,
            PermissionMode::Auto,
            sized("thread/start", MAX_REWRITTEN_MESSAGE_BYTES + 1),
            Ok(false),
        ),
    ];
    for (name, place, permission, message, want) in rows {
        let setup = TuiSetup {
            permission,
            place,
            ..TuiSetup::default()
        };
        let (_, mut relay, _) = tui_launched(&setup).expect("launch");

        let got = relay
            .client_message(message.as_bytes())
            .map(|line| line == message.as_bytes())
            .map_err(drop);

        assert_eq!(got, want, "{name}");
    }
}

/// A guest's client is held to Codex's own frame bound, a host's to the run's.
#[test]
fn a_guest_client_has_a_bound_of_its_own() {
    let bound = |place| {
        let setup = TuiSetup {
            place,
            ..TuiSetup::default()
        };
        tui_launched(&setup).expect("launch").1.max_message()
    };

    assert_eq!(
        (bound(LaunchPlace::Host), bound(LaunchPlace::Guest)),
        (None, Some(16 << 20))
    );
}

#[test]
fn a_bypass_relay_sends_no_reviewer() {
    let setup = TuiSetup {
        permission: PermissionMode::Bypass,
        ..TuiSetup::default()
    };
    let message = r#"{"id":7,"method":"thread/start","params":{"approvalPolicy":"untrusted","approvalsReviewer":"user","sandbox":"read-only"}}"#;

    let (_, mut relay, _) = tui_launched(&setup).expect("launch");
    let line = relay.client_message(message.as_bytes()).expect("relayed");

    let got: Value = serde_json::from_slice(&line).expect("JSON");
    assert_eq!(
        got["params"],
        json!({"approvalPolicy": "never", "sandbox": "danger-full-access", "config": {}})
    );
}

#[test]
fn a_read_only_relay_keeps_every_turn_read_only() {
    let turn = r#"{"id":8,"method":"turn/start","params":{"threadId":"t1","input":[],"approvalPolicy":"on-request","approvalsReviewer":"user","sandboxPolicy":{"type":"workspaceWrite"},"permissions":{"id":"p"}}}"#;
    let update = r#"{"id":9,"method":"thread/settings/update","params":{"threadId":"t1","approvalPolicy":"untrusted","approvalsReviewer":"auto_review","sandboxPolicy":{"type":"dangerFullAccess"},"permissions":{"id":"p"}}}"#;
    let open = r#"{"id":7,"method":"thread/start","params":{"approvalPolicy":"untrusted","approvalsReviewer":"user","sandbox":"workspace-write"}}"#;
    let profile = r#"{"id":7,"method":"thread/start","params":{"permissions":"workspace"}}"#;
    let read_only_thread = json!({"id": 7, "method": "thread/start", "params": {"approvalPolicy": "never", "sandbox": "read-only", "config": {}}});
    let rows = [
        (
            "a read-only thread",
            PermissionMode::ReadOnly,
            open,
            read_only_thread.clone(),
        ),
        (
            "a read-only thread opened with a profile",
            PermissionMode::ReadOnly,
            profile,
            read_only_thread,
        ),
        (
            "a read-only turn",
            PermissionMode::ReadOnly,
            turn,
            json!({"id": 8, "method": "turn/start", "params": {"threadId": "t1", "input": [], "approvalPolicy": "never"}}),
        ),
        (
            "a read-only settings update",
            PermissionMode::ReadOnly,
            update,
            json!({"id": 9, "method": "thread/settings/update", "params": {"threadId": "t1", "approvalPolicy": "never"}}),
        ),
        (
            "a bypass turn passes as it is",
            PermissionMode::Bypass,
            turn,
            serde_json::from_str(turn).expect("JSON"),
        ),
    ];
    for (name, permission, message, want) in rows {
        let setup = TuiSetup {
            permission,
            ..TuiSetup::default()
        };
        let (_, mut relay, _) = tui_launched(&setup).expect("launch");

        let line = relay.client_message(message.as_bytes()).expect("relayed");

        let got: Value = serde_json::from_slice(&line).expect("JSON");
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn tui_launch() {
    // A new conversation with a model, an effort, a server, the user's argument, and a prompt.
    let stdio = McpLaunchServer {
        name: "files".parse().expect("name"),
        transport: McpLaunchTransport::Stdio {
            program: "/usr/bin/npx".to_owned(),
            args: vec!["files-server@1.0.0".to_owned()],
            env: vec![("MODE".to_owned(), EnvValue::Text("read-only".to_owned()))],
        },
    };
    let (server, _, client) = tui_launched(&TuiSetup {
        model: Some("gpt-5.5"),
        effort: Some(Effort::High),
        mcp: vec![stdio],
        harness_args: vec!["--search".into()],
        prompt: Some("fix the bug"),
        ..TuiSetup::default()
    })
    .expect("launch");
    // The server is the headless app server with Pandra's hooks, on standard input and output.
    assert_eq!(
        args_of(&server),
        app_server(&[TRUST_W, "features.hooks=true", TUI_HOOKS])
    );
    assert_eq!(env_of(&server), [codex_home()]);
    assert_eq!(server.files, []);
    // The client attaches to the run's socket and keeps only its model and effort.
    let mut expected = vec!["--remote".to_owned(), "unix://<Socket>/".to_owned()];
    expected.extend(with_c(&[
        r#"model="gpt-5.5""#,
        r#"model_reasoning_effort="high""#,
    ]));
    expected.extend(["--search", "--", "fix the bug"].map(str::to_owned));
    assert_eq!(args_of(&client), expected);
    assert_eq!(env_of(&client), [codex_home()]);

    // A resumed thread, bypassing permissions, with no prompt: the thread after `--`, and no
    // permission flag, which the TUI refuses when it resumes through `--remote`.
    let (server, _, client) = tui_launched(&TuiSetup {
        conversation: ConversationStart::Resume {
            session: SessionId::from_random_bytes([0x11; 16]),
            native: "019a-thread".to_owned(),
        },
        permission: PermissionMode::Bypass,
        ..TuiSetup::default()
    })
    .expect("launch");
    assert_eq!(
        args_of(&server),
        app_server(&[TRUST_W, "features.hooks=true", TUI_HOOKS])
    );
    assert_eq!(
        args_of(&client),
        [
            "resume",
            "--remote",
            "unix://<Socket>/",
            "--",
            "019a-thread"
        ]
    );

    // An imported provider's keys that can hold a credential reach neither command line nor
    // the relay's Debug.
    let (server, relay, client) = tui_launched(&TuiSetup {
        host_config: Some(TUI_PROVIDER),
        ..TuiSetup::default()
    })
    .expect("not refused");
    let shown = format!("{relay:?}");
    for credential in ["qp-5e1d", "cat-7a2b", "auth-8b2c"] {
        for args in [args_of(&server), args_of(&client)] {
            assert!(
                args.iter().all(|arg| !arg.contains(credential)),
                "{credential} in {args:?}"
            );
        }
        assert!(!shown.contains(credential), "{credential} in {shown}");
    }

    // A first prompt that Codex would run in the shell.
    let rows: [(&str, &str, Option<&str>); 3] = [
        ("a shell command", "!rm -rf build", Some("!rm")),
        ("after blanks", "  \n!ls", Some("!ls")),
        ("a slash is text in a first prompt", "/new", None),
    ];
    for (name, prompt, want) in rows {
        assert_eq!(CODEX.terminal_command(prompt).as_deref(), want, "{name}");
    }
}

/// The prompt hook's command from the `hooks=` override among a server's arguments.
fn prompt_hook_command(server: &LaunchDescription) -> String {
    let args = args_of(server);
    let hooks = args
        .iter()
        .find_map(|arg| arg.strip_prefix("hooks="))
        .expect("the hooks override");
    let document: toml_edit::DocumentMut =
        format!("hooks = {hooks}").parse().expect("TOML override");
    document["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        .as_str()
        .expect("a command")
        .to_owned()
}

#[test]
fn the_prompt_hook_blocks_when_the_binary_fails() {
    // Codex stops a turn only for exit 2 with a reason on standard error, so the command keeps the
    // binary's own answer and turns any other exit into that, whatever the shell Codex runs it in
    // writes or not.
    let (server, _, _) = tui_launched(&TuiSetup::default()).expect("launch");
    let command = prompt_hook_command(&server);
    let dir = TempDir::new();
    // Each row: its name, the stand-in binary's script (`None`: no binary at that path), and the
    // hook's exit status and last line on standard error.
    let rows: [(&str, Option<&str>, i32, &str); 5] = [
        ("an allowed turn", Some("exit 0"), 0, ""),
        (
            "the owner's refusal",
            Some("echo 'session 1 is in use' >&2; exit 2"),
            2,
            "session 1 is in use",
        ),
        (
            "a missing binary",
            None,
            2,
            "Pandra could not check this conversation (exit status 127)",
        ),
        (
            "a failure that writes nothing",
            Some("exit 1"),
            2,
            "Pandra could not check this conversation (exit status 1)",
        ),
        (
            "a death by a signal",
            Some("kill -KILL $$"),
            2,
            "Pandra could not check this conversation (exit status 137)",
        ),
    ];
    for (index, (name, script, status, reason)) in rows.into_iter().enumerate() {
        let binary = dir.path().join(format!("pandra-{index}"));
        if let Some(script) = script {
            fs::write(&binary, format!("#!/bin/sh\n{script}\n")).expect("write");
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .env("PANDRA_BIN", &binary)
            .output()
            .expect("run the hook");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            (output.status.code(), stderr.lines().last().unwrap_or("")),
            (Some(status), reason),
            "{name}"
        );
    }
}

/// The setup of a TUI launch, with `hooks`, and the arguments of its server.
fn tui_setup(hooks: &[Hook]) -> (Vec<String>, Option<Box<dyn Codec>>) {
    let input = LaunchInput {
        interaction: InteractionMode::Tui,
        hooks,
        home: Some(Path::new("/h/home")),
        ..LaunchInput::test()
    };
    match CODEX.launch(&input).expect("launched") {
        pandra_harness::Launch::Attached { server, setup, .. } => (args_of(&server), setup),
        pandra_harness::Launch::Driven { .. } | pandra_harness::Launch::Terminal { .. } => {
            panic!("a TUI launch attaches its client to its server")
        }
    }
}

/// The hook of the TUI rows as Codex lists it from the home's `config.toml`.
fn listed_hook(trust: &str) -> Value {
    json!({"result": {"data": [{"cwd": "/w", "warnings": [], "errors": [], "hooks": [{
        "key": "/h/home/config.toml:stop:0:0",
        "eventName": "stop",
        "handlerType": "command",
        "command": "\"$CODEX_HOME/pandra-hooks/run/1\"",
        "matcher": null,
        "timeoutSec": 600,
        "sourcePath": "/h/home/config.toml",
        "source": "user",
        "enabled": true,
        "isManaged": false,
        "currentHash": "sha256:aa",
        "trustStatus": trust,
    }]}]}})
}

/// A TUI launch with hooks keeps Pandra's own hooks as its only `hooks=` override and trusts the
/// agent's in a setup, which opens no thread; without hooks it has no setup.
#[test]
fn a_tui_launch_trusts_its_hooks_in_a_setup() {
    let hooks = package_hooks(json!([
        {"event": "Stop", "path": "hooks/agents/reviewer/stop.sh"},
    ]));
    let (args, _) = tui_setup(&hooks);
    let overrides: Vec<&String> = args
        .iter()
        .filter(|arg| arg.starts_with("hooks="))
        .collect();
    assert_eq!(
        overrides,
        [TUI_HOOKS],
        "the agent's hooks are in config.toml"
    );

    let rows = [
        ("trusted", "trusted", "ready"),
        ("untrusted", "untrusted", "failed HookTrust"),
    ];
    for (name, trust, want) in rows {
        let (_, setup) = tui_setup(&hooks);
        let mut codec = setup.expect("a setup");
        let mut io = CodecIo::default();
        codec.start(&mut io);
        let answers = [
            json!({"result": {"userAgent": "codex"}}),
            listed_hook("untrusted"),
            json!({"result": {"status": "ok"}}),
            listed_hook(trust),
        ];
        for (answer, id) in answers.into_iter().zip(1..) {
            let mut line = answer;
            line["id"] = json!(id);
            codec
                .receive(line.to_string().as_bytes(), &mut io)
                .expect("Codex's line is read");
        }
        let methods: Vec<String> = io
            .take_lines()
            .iter()
            .map(|line| {
                let line: Value = serde_json::from_slice(line).expect("JSON");
                line["method"].as_str().expect("a method").to_owned()
            })
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "initialized",
                "hooks/list",
                "config/batchWrite",
                "hooks/list",
            ],
            "{name}"
        );
        let events: Vec<String> = io
            .take_events()
            .iter()
            .map(|event| match event {
                CodecEvent::Ready(_) => "ready".to_owned(),
                CodecEvent::HarnessFailed(failure) => format!("failed {:?}", failure.kind),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(events, [want], "{name}");
    }

    let (_, setup) = tui_setup(&[]);
    assert!(setup.is_none(), "no hooks, no setup");
}
