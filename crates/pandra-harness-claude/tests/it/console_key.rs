//! Claude Code's Console key: which of the user's files hold it, when Claude Code in the user's
//! own shell would use it, as Claude Code reads them, and when a session holds one the user lacks.

#[cfg(not(target_os = "macos"))]
mod on_linux {
    use std::collections::BTreeMap;
    use std::path::Path;

    use pandra_fs::EnvVars;
    use pandra_harness::{
        Adapter as _, HostFile, StoredFile, StoredKeyInput, StoredKeyLookup, UnusableKey,
        UnusableKeyFix,
    };
    use pandra_harness_claude::ClaudeCode;

    /// The user's home in every row.
    const HOME: &str = "/home/u";

    /// What a row expects of the lookup.
    #[derive(Debug, PartialEq, Eq)]
    enum Expected {
        Key(&'static str),
        None,
        Unusable(&'static str, UnusableKeyFix),
    }

    /// One file of a row's file system: its contents, or a file longer than its bound.
    #[derive(Clone, Copy)]
    enum Fixture {
        Text(&'static str),
        PastBound,
    }

    use Fixture::{PastBound, Text};

    struct Row {
        name: &'static str,
        env: &'static [(&'static str, &'static str)],
        files: &'static [(&'static str, Fixture)],
        expected: Expected,
    }

    const KEY: &str = r#"{"primaryApiKey":"sk-ant-api03-global"}"#;
    /// The fixes a warning's steps follow: the key alone in a target, with the user's base URL,
    /// with the proxy off, and with both.
    const TARGET: UnusableKeyFix = UnusableKeyFix {
        base_url: None,
        proxy_off: false,
    };
    const WITH_BASE_URL: UnusableKeyFix = UnusableKeyFix {
        base_url: Some("ANTHROPIC_BASE_URL"),
        proxy_off: false,
    };
    const WITHOUT_PROXY: UnusableKeyFix = UnusableKeyFix {
        base_url: None,
        proxy_off: true,
    };
    const WITHOUT_PROXY_WITH_BASE_URL: UnusableKeyFix = UnusableKeyFix {
        base_url: Some("ANTHROPIC_BASE_URL"),
        proxy_off: true,
    };
    const SUBSCRIPTION: &str =
        r#"{"claudeAiOauth":{"accessToken":"t","scopes":["user:inference","user:profile"]}}"#;

    fn env(pairs: &[(&str, &str)]) -> EnvVars {
        EnvVars::from_vars(
            pairs
                .iter()
                .map(|&(name, value)| (name.into(), value.into())),
        )
    }

    /// The lookup over `files`, a file system of paths and their fixtures, read as the operation
    /// reads the files `stored_key_files` names.
    fn lookup(env: &EnvVars, files: &[(&str, Fixture)]) -> StoredKeyLookup {
        let claude = ClaudeCode::new();
        let listed = claude.stored_key_files(env, env, Path::new(HOME));
        let read = read(&listed, files);
        claude.stored_key(&StoredKeyInput {
            files: &read,
            paths: &listed,
            env,
        })
    }

    /// The files of `listed` that `files`, a file system of paths and their fixtures, holds, as
    /// the operation reads them.
    fn read(listed: &[HostFile], files: &[(&str, Fixture)]) -> BTreeMap<&'static str, StoredFile> {
        listed
            .iter()
            .filter_map(|file| {
                let (_, fixture) = files
                    .iter()
                    .find(|(path, _)| Path::new(path) == file.path)?;
                Some((
                    file.id,
                    match fixture {
                        Text(text) => StoredFile::Contents(text.as_bytes().to_vec()),
                        PastBound => StoredFile::PastBound,
                    },
                ))
            })
            .collect()
    }

    fn expected_of(found: StoredKeyLookup) -> Expected {
        match found {
            StoredKeyLookup::Key(key) => {
                assert_eq!(key.method.variable, "ANTHROPIC_API_KEY", "the method");
                Expected::Key(key.value.leak())
            }
            StoredKeyLookup::None => Expected::None,
            StoredKeyLookup::Unusable(UnusableKey { message, fix }) => {
                Expected::Unusable(message.leak(), fix)
            }
        }
    }

    /// Each row's files and variables, and what Claude Code in the user's shell would use.
    const ROWS: &[Row] = &[
        Row {
            name: "the global file",
            env: &[],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "a non-empty .config.json wins",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/.config.json",
                    Text(r#"{"primaryApiKey":"sk-ant-api03-config"}"#),
                ),
            ],
            expected: Expected::Key("sk-ant-api03-config"),
        },
        Row {
            name: "an empty .config.json gives way",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                ("/home/u/.claude/.config.json", Text("")),
            ],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "an oversized .config.json beside a key",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                ("/home/u/.claude/.config.json", PastBound),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: /home/u/.claude/.config.json is longer than the 16 MiB Pandra reads",
                TARGET,
            ),
        },
        Row {
            name: "an oversized global file",
            env: &[],
            files: &[("/home/u/.claude.json", PastBound)],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: /home/u/.claude.json is longer than the 16 MiB Pandra reads",
                TARGET,
            ),
        },
        Row {
            name: "an oversized global file beside a subscription",
            env: &[],
            files: &[
                ("/home/u/.claude.json", PastBound),
                ("/home/u/.claude/.credentials.json", Text(SUBSCRIPTION)),
            ],
            expected: Expected::None,
        },
        Row {
            name: "CLAUDE_CONFIG_DIR moves the files",
            env: &[("CLAUDE_CONFIG_DIR", "/cfg")],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/cfg/.claude.json",
                    Text(r#"{"primaryApiKey":"sk-ant-api03-moved"}"#),
                ),
                ("/home/u/.claude/.credentials.json", Text(SUBSCRIPTION)),
            ],
            expected: Expected::Key("sk-ant-api03-moved"),
        },
        Row {
            name: "the host's configuration directory in a nested run",
            env: &[
                ("CLAUDE_CONFIG_DIR", "/parent-home"),
                ("PANDRA_HOST_CLAUDE_CONFIG_DIR", "/cfg"),
            ],
            files: &[
                ("/parent-home/.claude.json", Text(KEY)),
                (
                    "/cfg/.config.json",
                    Text(r#"{"primaryApiKey":"sk-ant-api03-host"}"#),
                ),
            ],
            expected: Expected::Key("sk-ant-api03-host"),
        },
        Row {
            name: "a custom OAuth URL",
            env: &[("CLAUDE_CODE_CUSTOM_OAUTH_URL", "https://oauth.example.test")],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude-custom-oauth.json",
                    Text(r#"{"primaryApiKey":"sk-ant-api03-custom"}"#),
                ),
            ],
            expected: Expected::Key("sk-ant-api03-custom"),
        },
        Row {
            name: "ANTHROPIC_API_KEY in the shell",
            env: &[("ANTHROPIC_API_KEY", "sk-shell")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::None,
        },
        Row {
            name: "CLAUDE_CODE_OAUTH_TOKEN in the shell",
            env: &[("CLAUDE_CODE_OAUTH_TOKEN", "sk-ant-oat01-x")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::None,
        },
        Row {
            name: "CLAUDE_CODE_USE_BEDROCK=1 in the shell",
            env: &[("CLAUDE_CODE_USE_BEDROCK", "1")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::None,
        },
        Row {
            name: "a disabled provider switch",
            env: &[("CLAUDE_CODE_USE_BEDROCK", "0")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "a provider's skip switch",
            env: &[("CLAUDE_CODE_SKIP_BEDROCK_AUTH", "1")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "an empty variable counts as unset",
            env: &[("ANTHROPIC_API_KEY", "")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "an apiKeyHelper",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"apiKeyHelper":"print-key"}"#),
                ),
            ],
            expected: Expected::None,
        },
        Row {
            name: "a credential variable in the settings' env",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"t"}}"#),
                ),
            ],
            expected: Expected::None,
        },
        Row {
            name: "a setting that chooses no login",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"env":{"ANTHROPIC_MODEL":"claude-verify-model"}}"#),
                ),
            ],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "a base URL in the settings' env",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"env":{"ANTHROPIC_BASE_URL":"https://gateway.example.test"}}"#),
                ),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: /home/u/.claude/settings.json sets ANTHROPIC_BASE_URL, where Pandra's proxy does not send the key",
                WITH_BASE_URL,
            ),
        },
        Row {
            name: "a base URL in the settings' env and no key",
            env: &[],
            files: &[(
                "/home/u/.claude/settings.json",
                Text(r#"{"env":{"ANTHROPIC_BASE_URL":"https://gateway.example.test"}}"#),
            )],
            expected: Expected::None,
        },
        Row {
            name: "a subscription login beside the key",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                ("/home/u/.claude/.credentials.json", Text(SUBSCRIPTION)),
            ],
            expected: Expected::None,
        },
        Row {
            name: "a Console sign-in's OAuth entry",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/.credentials.json",
                    Text(
                        r#"{"claudeAiOauth":{"accessToken":"t","scopes":["org:create_api_key","user:profile"]}}"#,
                    ),
                ),
            ],
            expected: Expected::Key("sk-ant-api03-global"),
        },
        Row {
            name: "an oversized credentials file",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                ("/home/u/.claude/.credentials.json", PastBound),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: /home/u/.claude/.credentials.json is longer than the 64 KiB Pandra reads",
                TARGET,
            ),
        },
        Row {
            name: "an oversized settings file",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                ("/home/u/.claude/settings.json", PastBound),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: /home/u/.claude/settings.json is longer than the 1 MiB Pandra reads",
                TARGET,
            ),
        },
        Row {
            name: "a client certificate in the environment",
            env: &[("CLAUDE_CODE_CLIENT_CERT", "/c.pem")],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: CLAUDE_CODE_CLIENT_CERT is set, and Pandra's proxy cannot present a client certificate",
                WITHOUT_PROXY,
            ),
        },
        Row {
            name: "a client certificate in the settings' env",
            env: &[],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"env":{"CLAUDE_CODE_CLIENT_CERT":"/c.pem"}}"#),
                ),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: CLAUDE_CODE_CLIENT_CERT is set, and Pandra's proxy cannot present a client certificate",
                WITHOUT_PROXY,
            ),
        },
        Row {
            name: "a client certificate beside a base URL in the shell",
            env: &[
                ("CLAUDE_CODE_CLIENT_CERT", "/c.pem"),
                ("ANTHROPIC_BASE_URL", "https://gateway.example.test"),
            ],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: CLAUDE_CODE_CLIENT_CERT is set, and Pandra's proxy cannot present a client certificate",
                WITHOUT_PROXY_WITH_BASE_URL,
            ),
        },
        Row {
            name: "a client certificate beside a base URL in the settings' env",
            env: &[("CLAUDE_CODE_CLIENT_CERT", "/c.pem")],
            files: &[
                ("/home/u/.claude.json", Text(KEY)),
                (
                    "/home/u/.claude/settings.json",
                    Text(r#"{"env":{"ANTHROPIC_BASE_URL":"https://gateway.example.test"}}"#),
                ),
            ],
            expected: Expected::Unusable(
                "the Claude Code Console key is not used: CLAUDE_CODE_CLIENT_CERT is set, and Pandra's proxy cannot present a client certificate",
                WITHOUT_PROXY_WITH_BASE_URL,
            ),
        },
        Row {
            name: "a client certificate beside a shell key",
            env: &[
                ("CLAUDE_CODE_CLIENT_CERT", "/c.pem"),
                ("ANTHROPIC_API_KEY", "sk-shell"),
            ],
            files: &[("/home/u/.claude.json", Text(KEY))],
            expected: Expected::None,
        },
        Row {
            name: "a client certificate and no key",
            env: &[("CLAUDE_CODE_CLIENT_CERT", "/c.pem")],
            files: &[],
            expected: Expected::None,
        },
        Row {
            name: "a key that is not a string",
            env: &[],
            files: &[("/home/u/.claude.json", Text(r#"{"primaryApiKey":7}"#))],
            expected: Expected::None,
        },
        Row {
            name: "an empty key",
            env: &[],
            files: &[("/home/u/.claude.json", Text(r#"{"primaryApiKey":""}"#))],
            expected: Expected::None,
        },
        Row {
            name: "a key that is not at the top level",
            env: &[],
            files: &[(
                "/home/u/.claude.json",
                Text(r#"{"projects":{"/p":{"primaryApiKey":"sk-ant-api03-nested"}}}"#),
            )],
            expected: Expected::None,
        },
        Row {
            name: "a file that is not JSON",
            env: &[],
            files: &[(
                "/home/u/.claude.json",
                Text(r#"{"primaryApiKey":"sk-ant-api03-global"} trailing"#),
            )],
            expected: Expected::None,
        },
    ];

    #[test]
    fn claude_code_uses_the_console_key_as_it_reads_it() {
        for row in ROWS {
            let found = expected_of(lookup(&env(row.env), row.files));
            assert_eq!(found, row.expected, "{}", row.name);
        }
    }

    #[test]
    fn a_login_in_the_run_leaves_no_file_to_read() {
        let claude = ClaudeCode::new();
        let shell = env(&[]);
        let listed = |run: &[(&str, &str)]| {
            claude
                .stored_key_files(&shell, &env(run), Path::new(HOME))
                .len()
        };
        assert_eq!(listed(&[]), 4, "no login in the run");
        assert_eq!(listed(&[("ANTHROPIC_API_KEY", "sk-shell")]), 0, "a key");
    }

    #[test]
    fn a_stored_key_and_its_files_hide_their_text_in_debug() {
        let found = lookup(&env(&[]), &[("/home/u/.claude.json", Text(KEY))]);
        let shown = format!("{found:?}");
        assert!(!shown.contains("sk-ant-api03-global"), "{shown}");
        assert!(shown.contains("ANTHROPIC_API_KEY"), "{shown}");
        let file = format!("{:?}", StoredFile::Contents(KEY.as_bytes().to_vec()));
        assert_eq!(file, "Contents(39 bytes)");
    }

    /// Whether a sign-in in a session's `.claude.json` holds only for that session, by what the
    /// user's own files hold.
    #[test]
    fn a_session_key_the_user_lacks_holds_only_for_the_session() {
        const SESSION_KEY: &str = r#"{"primaryApiKey":"sk-ant-api03-session"}"#;
        /// A row's name, the session's file, the user's files, and the answer.
        type SessionRow = (
            &'static str,
            &'static str,
            &'static [(&'static str, Fixture)],
            bool,
        );
        let rows: [SessionRow; 5] = [
            ("a key only in the session", SESSION_KEY, &[], true),
            (
                "the user's file has a key",
                SESSION_KEY,
                &[("/home/u/.claude.json", Text(KEY))],
                false,
            ),
            (
                "the session has none",
                r#"{"primaryApiKey":""}"#,
                &[],
                false,
            ),
            (
                "the user's .config.json has a key",
                SESSION_KEY,
                &[
                    ("/home/u/.claude.json", Text("{}")),
                    ("/home/u/.claude/.config.json", Text(KEY)),
                ],
                false,
            ),
            (
                "the user's .config.json is past its bound",
                SESSION_KEY,
                &[("/home/u/.claude/.config.json", PastBound)],
                false,
            ),
        ];
        let claude = ClaudeCode::new();
        let listed = claude.stored_key_files(&env(&[]), &env(&[]), Path::new(HOME));
        for (name, session, files, expected) in rows {
            let user = read(&listed, files);
            assert_eq!(
                claude.session_only_login(session.as_bytes(), &user),
                expected,
                "{name}"
            );
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn no_files_on_macos() {
    use std::path::Path;

    use pandra_fs::EnvVars;
    use pandra_harness::Adapter as _;
    use pandra_harness_claude::ClaudeCode;

    let env = EnvVars::from_vars(Vec::<(std::ffi::OsString, std::ffi::OsString)>::new());
    let claude = ClaudeCode::new();
    let files = claude.stored_key_files(&env, &env, Path::new("/home/u"));
    assert_eq!(files, []);
    assert_eq!(claude.session_login_file(Path::new("/home/u")), None);
}
