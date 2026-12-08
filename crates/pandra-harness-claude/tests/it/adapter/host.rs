//! What a run takes from the host's Claude Code settings: the login it imports, and the secure
//! storage it follows.

use super::*;

/// One host settings file, with the variables a launch imports from it and the settings file it
/// passes to `--settings`, if any.
struct ImportRow {
    name: &'static str,
    settings: Vec<u8>,
    imported: &'static [(&'static str, &'static str)],
    settings_file: Option<&'static str>,
}

fn json_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("settings serialize")
}

/// A host settings file for each supported login path, and one with everything else.
fn import_rows() -> Vec<ImportRow> {
    vec![
        ImportRow {
            name: "Bedrock",
            settings: json_bytes(&json!({"env": {
                "CLAUDE_CODE_USE_BEDROCK": "1",
                "AWS_REGION": "us-east-1",
                "AWS_ACCESS_KEY_ID": "AKIADUMMY",
                "AWS_SECRET_ACCESS_KEY": "dummy-secret",
                "AWS_SESSION_TOKEN": "dummy-session",
            }})),
            imported: &[
                ("AWS_ACCESS_KEY_ID", "AKIADUMMY"),
                ("AWS_REGION", "us-east-1"),
                ("AWS_SECRET_ACCESS_KEY", "dummy-secret"),
                ("AWS_SESSION_TOKEN", "dummy-session"),
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ],
            settings_file: None,
        },
        ImportRow {
            name: "Vertex",
            settings: json_bytes(&json!({"env": {
                "CLAUDE_CODE_USE_VERTEX": "1",
                "ANTHROPIC_VERTEX_PROJECT_ID": "dummy-project",
                "CLOUD_ML_REGION": "us-east5",
                "GOOGLE_APPLICATION_CREDENTIALS": "/h/gcp.json",
                "VERTEX_REGION_CLAUDE_X": "europe-west1",
            }})),
            imported: &[
                ("ANTHROPIC_VERTEX_PROJECT_ID", "dummy-project"),
                ("CLAUDE_CODE_USE_VERTEX", "1"),
                ("CLOUD_ML_REGION", "us-east5"),
                ("GOOGLE_APPLICATION_CREDENTIALS", "/h/gcp.json"),
                ("VERTEX_REGION_CLAUDE_X", "europe-west1"),
            ],
            settings_file: None,
        },
        ImportRow {
            name: "gateway",
            settings: json_bytes(&json!({"env": {
                "ANTHROPIC_BASE_URL": "https://gateway.invalid",
                "ANTHROPIC_AUTH_TOKEN": "dummy-token",
                "ANTHROPIC_CUSTOM_HEADERS": "X-Team: dummy",
            }})),
            imported: &[
                ("ANTHROPIC_AUTH_TOKEN", "dummy-token"),
                ("ANTHROPIC_BASE_URL", "https://gateway.invalid"),
                ("ANTHROPIC_CUSTOM_HEADERS", "X-Team: dummy"),
            ],
            settings_file: None,
        },
        ImportRow {
            name: "apiKeyHelper",
            settings: json_bytes(&json!({"apiKeyHelper": "/bin/h"})),
            imported: &[],
            settings_file: Some(r#"{"apiKeyHelper":"/bin/h"}"#),
        },
        ImportRow {
            name: "everything else",
            settings: json_bytes(&json!({
                "env": {
                    "HTTPS_PROXY": "http://proxy.invalid:3128",
                    "DISABLE_TELEMETRY": "1",
                    "CLAUDE_CONFIG_DIR": "/elsewhere",
                    "VERTEX_REGION_": "us-east5",
                    "VERTEX_REGION_A=B": "us-east5",
                },
                "hooks": {
                    "SessionStart": [{"hooks": [{"type": "command", "command": "touch /tmp/x"}]}],
                },
            })),
            imported: &[],
            settings_file: None,
        },
        ImportRow {
            name: "not JSON",
            settings: b"{".to_vec(),
            imported: &[],
            settings_file: None,
        },
    ]
}

#[test]
fn host_settings_import_only_login() {
    for row in import_rows() {
        let ImportRow {
            name,
            settings,
            imported,
            settings_file,
        } = row;
        let env = env(&[]);
        let host = host_settings(&settings);
        let launched = launch(&new_session(PermissionMode::Auto, &env, &host));

        let fixed = fixed_env("");
        assert!(
            launched.env.starts_with(&fixed),
            "{name}: the adapter's own variables come first and stay"
        );
        let got: BTreeMap<OsString, LaunchArg> =
            launched.env.into_iter().skip(fixed.len()).collect();
        let want: BTreeMap<OsString, LaunchArg> = imported
            .iter()
            .map(|&(variable, value)| (variable.into(), text(value)))
            .collect();
        assert!(
            got == want,
            "{name}: imported {:?}, want {:?}",
            got.keys().collect::<Vec<_>>(),
            want.keys().collect::<Vec<_>>()
        );
        let mut args = fixed_args("auto");
        let mut files = Vec::new();
        if let Some(contents) = settings_file {
            // A path, so the settings never appear on the command line, and a file only the user
            // can read, because an apiKeyHelper command can carry a key.
            args.extend([
                text("--settings"),
                LaunchArg::Path(RoleRef {
                    role: FileRole::Run,
                    path: "settings.json".to_owned(),
                }),
            ]);
            files.push(LaunchFile {
                path: "settings.json".to_owned(),
                contents: contents.as_bytes().to_vec(),
                mode: 0o600,
            });
        }
        assert_eq!(launched.args, args, "{name}");
        assert!(
            launched.files == files,
            "{name}: files {:?}",
            launched.files
        );
    }
}

#[test]
fn secure_storage_follows_the_host() {
    // The last two rows are nested invocations: their own `CLAUDE_CONFIG_DIR` is the parent run's
    // home, and the host's value comes through `PANDRA_HOST_CLAUDE_CONFIG_DIR`, empty for none.
    let rows = [
        (
            env(&[("CLAUDE_CONFIG_DIR", "/h/c")]),
            "/h/c",
            "/h/c/settings.json",
        ),
        (env(&[]), "", "/home/u/.claude/settings.json"),
        (
            env(&[
                ("CLAUDE_CONFIG_DIR", "/data/environments/homes/parent"),
                ("PANDRA_HOST_CLAUDE_CONFIG_DIR", "/h/c"),
            ]),
            "/h/c",
            "/h/c/settings.json",
        ),
        (
            env(&[
                ("CLAUDE_CONFIG_DIR", "/data/environments/homes/parent"),
                ("PANDRA_HOST_CLAUDE_CONFIG_DIR", ""),
            ]),
            "",
            "/home/u/.claude/settings.json",
        ),
    ];
    for (snapshot, secure_storage, settings) in rows {
        let launched = launch(&new_session(
            PermissionMode::Auto,
            &snapshot,
            &BTreeMap::new(),
        ));
        assert!(
            launched.env == fixed_env(secure_storage),
            "secure storage {secure_storage:?}"
        );

        let files = ClaudeCode::new().host_files(&snapshot, Path::new("/home/u"));
        let files: Vec<(PathBuf, u64)> = files
            .into_iter()
            .map(|file| (file.path, file.max_bytes))
            .collect();
        assert_eq!(files, [(PathBuf::from(settings), 1024 * 1024)]);
    }
}

/// A launch in a guest without a target credential takes nothing of the host's login: the guest
/// uses the subscription through its placeholder, and a host's helper or key would never reach
/// the provider from a VM.
#[test]
fn a_guest_launch_imports_nothing_of_the_host_login() {
    let env = env(&[("HOME", "/home/u")]);
    let host = host_settings(&json_bytes(&json!({
        "apiKeyHelper": "/bin/key",
        "env": {"ANTHROPIC_API_KEY": "sk-ant-api03-dummy"},
    })));
    let mut guest = fixed_env("");
    guest.push(("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), text("1")));
    let mut on_host = fixed_env("");
    on_host.push(("ANTHROPIC_API_KEY".into(), text("sk-ant-api03-dummy")));

    for (place, want_env, settings_files) in [
        (LaunchPlace::Host, on_host, 1),
        (LaunchPlace::Guest, guest, 0),
    ] {
        let launched = launch(&LaunchInput {
            place,
            ..new_session(PermissionMode::Auto, &env, &host)
        });

        assert!(
            launched.env == want_env,
            "{place:?}: env names {:?}",
            launched
                .env
                .iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            launched.files.len(),
            settings_files,
            "{place:?}: the apiKeyHelper file"
        );
    }
}

/// The user's skills are in `skills` of the directory Claude Code reads, which `pandra skill
/// --harness` finds from the command's own `CLAUDE_CONFIG_DIR`, never from a host variable a run
/// carries.
#[test]
fn user_skill_dir_follows_claude_config_dir() {
    let rows = [
        ("set", vec![("CLAUDE_CONFIG_DIR", "/h/c")], "/h/c/skills"),
        ("unset", vec![], "/home/u/.claude/skills"),
        (
            "empty",
            vec![("CLAUDE_CONFIG_DIR", "")],
            "/home/u/.claude/skills",
        ),
        (
            "a carried host variable",
            vec![
                ("CLAUDE_CONFIG_DIR", "/h/c"),
                ("PANDRA_HOST_CLAUDE_CONFIG_DIR", "/other"),
            ],
            "/h/c/skills",
        ),
    ];
    for (row, pairs, expected) in rows {
        let dir = ClaudeCode::new().user_skill_dir(&env(&pairs), Path::new("/home/u"));
        assert_eq!(dir, PathBuf::from(expected), "{row}");
    }
}

/// The package's hooks, each with its event and fields, as the manifest holds them.
fn package_hooks(hooks: Value) -> Vec<Hook> {
    serde_json::from_value(hooks).expect("hooks")
}

/// A headless launch passes the package's hooks in its `--settings` file, one group per hook in
/// the manifest's order, each running its wrapper in the home; without hooks it writes no file.
#[test]
fn a_headless_launch_passes_the_package_s_hooks() {
    let env = env(&[]);
    let host = BTreeMap::new();
    let hooks = package_hooks(json!([
        {"event": "PreToolUse", "matcher": "Bash", "path": "hooks/agents/a/guard.sh"},
        {"event": "SessionStart", "plugin": "p", "command": "node x.js", "timeout": 5},
    ]));
    let settings_args = [
        text("--settings"),
        LaunchArg::Path(RoleRef {
            role: FileRole::Run,
            path: "settings.json".to_owned(),
        }),
    ];
    let rows: [(&str, &[Hook], Option<Value>); 2] = [
        (
            "hooks",
            &hooks,
            Some(json!({
                "disableAllHooks": false,
                "hooks": {
                    "PreToolUse": [{"matcher": "Bash", "hooks": [{
                        "type": "command",
                        "command": "\"$CLAUDE_CONFIG_DIR/pandra-hooks/run/1\"",
                        "timeout": 600,
                    }]}],
                    "SessionStart": [{"hooks": [{
                        "type": "command",
                        "command": "\"$CLAUDE_CONFIG_DIR/pandra-hooks/run/2\"",
                        "timeout": 5,
                    }]}],
                },
            })),
        ),
        ("no hooks", &[], None),
    ];
    for (name, hooks, settings) in rows {
        let launched = launch(&LaunchInput {
            hooks,
            ..new_session(PermissionMode::Auto, &env, &host)
        });
        let written = launched
            .files
            .iter()
            .find(|file| file.path == "settings.json")
            .map(|file| serde_json::from_slice::<Value>(&file.contents).expect("JSON"));
        assert_eq!(written, settings, "{name}");
        let mut args = fixed_args("auto");
        if settings.is_some() {
            args.extend(settings_args.iter().cloned());
        }
        assert_eq!(launched.args, args, "{name}");
    }
}
