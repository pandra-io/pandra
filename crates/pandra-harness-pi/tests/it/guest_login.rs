//! Pi's login in a guest: which entry of the host's `auth.json` a guest uses and how, the logins
//! a VM does not get, the files the guest's home holds, and the parser of what Pi prints.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter as _, CredentialBinding, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile,
    HostTokenError, TokenSource,
};
use pandra_harness_pi::Pi;
use pandra_protocol::{HeaderForm, LocalEndpoint, fill_template};
use serde_json::{Value, json};

/// The host's `auth.json`: Anthropic's subscription, `OpenAI`'s key, an `openai-codex` login, and
/// a key of a provider Pandra does not know, each with a refresh token where Pi keeps one.
const AUTH: &[u8] = include_bytes!("../guest_login/auth.json");

/// The fixture's refresh tokens, which nothing may carry.
const REFRESH: [&str; 2] = [
    "sk-ant-ort01-fixture-pi-refresh-7e30",
    "fixture-codex-refresh-51a9",
];

/// The host files of a guest login: `settings`, `auth`, and `models`, each when given.
struct Host {
    settings: Option<&'static [u8]>,
    auth: Option<&'static [u8]>,
    models: Option<&'static [u8]>,
}

/// The guest login for `host` and the run's `provider`.
fn guest_login(
    host: &Host,
    provider: Option<&str>,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    let pi = Pi::new();
    let env = EnvVars::from_vars([("HOME".into(), "/home/u".into())]);
    let ids: Vec<&'static str> = pi
        .host_files(&env, Path::new("/home/u"))
        .iter()
        .map(|file| file.id)
        .collect();
    let [settings, auth, models]: [&'static str; 3] = ids.try_into().expect("three host files");
    let host_files: BTreeMap<&'static str, Vec<u8>> = [
        (settings, host.settings),
        (auth, host.auth),
        (models, host.models),
    ]
    .into_iter()
    .filter_map(|(id, contents)| Some((id, contents?.to_vec())))
    .collect();
    pi.guest_login(&GuestLoginInput {
        host_files: &host_files,
        env: &env,
        provider,
    })
}

/// The host files with only `auth.json`.
fn auth(contents: &'static [u8]) -> Host {
    Host {
        settings: None,
        auth: Some(contents),
        models: None,
    }
}

/// What a guest login holds, but its parser, with each home file filled and read as JSON.
type Fields = (
    Vec<CredentialBinding>,
    Vec<&'static str>,
    &'static str,
    Vec<(String, u32, Value)>,
    Vec<LocalEndpoint>,
    TokenSource,
);

fn fields(login: &GuestLogin) -> Fields {
    let home_files = login
        .home_files
        .iter()
        .map(|file| (file.path.clone(), file.mode, filled(&file.template)))
        .collect();
    (
        login.bindings.clone(),
        login.variables.clone(),
        login.prefix,
        home_files,
        login.local_endpoints.clone(),
        login.token.clone(),
    )
}

/// `template` filled with the placeholder `pandra-ph-0` and read as JSON.
fn filled(template: &str) -> Value {
    serde_json::from_str(&fill_template(template, "pandra-ph-0")).expect("a template fills to JSON")
}

fn command(args: &[&str]) -> TokenSource {
    TokenSource::Command {
        args: args.iter().map(|&arg| arg.to_owned()).collect(),
    }
}

/// The guest login of an API key of `provider` bound as `header` in `form` on `origin`.
fn api_key(provider: &str, header: &'static str, form: HeaderForm, origin: &str) -> Fields {
    (
        vec![CredentialBinding {
            header,
            form,
            origin_url: origin.to_owned(),
        }],
        vec![],
        "",
        vec![(
            "auth.json".to_owned(),
            0o600,
            json!({provider: {"type": "api_key", "key": "pandra-ph-0"}}),
        )],
        vec![],
        command(&["auth", "print-api-key", "--provider", provider]),
    )
}

/// The guest login of `OpenAI`'s API key.
fn openai_key() -> Fields {
    api_key(
        "openai",
        "Authorization",
        HeaderForm::Bearer,
        "https://api.openai.com",
    )
}

/// The guest login of Anthropic's API key.
fn anthropic_key() -> Fields {
    api_key(
        "anthropic",
        "x-api-key",
        HeaderForm::Whole,
        "https://api.anthropic.com",
    )
}

#[test]
fn the_anthropic_subscription_reaches_the_guest_as_a_placeholder() {
    let login = guest_login(&auth(AUTH), None)
        .expect("supported")
        .expect("a login");

    let token_answer = LocalEndpoint {
        origin_url: "https://platform.claude.com".to_owned(),
        path: "/v1/oauth/token",
        body_template: r#"{"token_type":"Bearer","access_token":"@placeholder@","refresh_token":"pandra-placeholder","expires_in":@expires_in@}"#,
    };
    assert_eq!(
        fields(&login),
        (
            vec![CredentialBinding {
                header: "Authorization",
                form: HeaderForm::Bearer,
                origin_url: "https://api.anthropic.com".to_owned(),
            }],
            vec![],
            "sk-ant-oat01-",
            vec![(
                "auth.json".to_owned(),
                0o600,
                json!({"anthropic": {
                    "type": "oauth",
                    "access": "pandra-ph-0",
                    "refresh": "pandra-placeholder",
                    "expires": 4_102_444_800_000_u64,
                }}),
            )],
            vec![token_answer.clone()],
            command(&[
                "auth",
                "print-bearer-token",
                "--provider",
                "anthropic",
                "--min-expiry",
                "30m"
            ]),
        )
    );
    assert_eq!(
        filled(token_answer.body_template),
        json!({
            "token_type": "Bearer",
            "access_token": "pandra-ph-0",
            "refresh_token": "pandra-placeholder",
            "expires_in": 315_360_000,
        })
    );
    let debug = format!("{login:?}");
    for refresh in REFRESH {
        assert!(!debug.contains(refresh), "{debug}");
    }
}

#[test]
fn an_api_key_reaches_the_guest_as_a_placeholder() {
    let rows = [
        (
            "OpenAI, the run's provider",
            auth(AUTH),
            Some("openai"),
            openai_key(),
        ),
        (
            "Anthropic's key",
            auth(br#"{"anthropic":{"type":"api_key","key":"sk-ant-api03-fixture"}}"#),
            None,
            anthropic_key(),
        ),
        (
            "OpenAI, the host settings' default provider",
            Host {
                settings: Some(br#"{"defaultProvider":"openai"}"#),
                auth: Some(AUTH),
                models: None,
            },
            None,
            openai_key(),
        ),
        (
            "a models.json for another provider, with a URL and a comment",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(
                    br#"{"providers":{"ollama":{"baseUrl":"http://localhost:11434/v1"}}} // local"#,
                ),
            },
            Some("openai"),
            openai_key(),
        ),
        (
            "a models.json Pi cannot parse, which Pi ignores",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(br#"{"providers":{"openai":"#),
            },
            Some("openai"),
            openai_key(),
        ),
        (
            "an auth.json whose provider's last entry is the login, after ones that are not objects",
            auth(
                br#"{"anthropic":null,"anthropic":1e400,"anthropic":{"type":"api_key","key":"k"}}"#,
            ),
            None,
            anthropic_key(),
        ),
        (
            "an auth.json with a byte order mark",
            auth(b"\xef\xbb\xbf{\"anthropic\":{\"type\":\"api_key\",\"key\":\"k\"}}"),
            None,
            anthropic_key(),
        ),
        (
            "an auth.json with an entry Pandra cannot read for another provider",
            auth(br#"{"other":{"key":"x"},"anthropic":{"type":"api_key","key":"k"}}"#),
            None,
            anthropic_key(),
        ),
    ];

    for (row, host, provider, expected) in rows {
        let login = guest_login(&host, provider)
            .expect(row)
            .unwrap_or_else(|| panic!("{row}: no login"));

        assert_eq!(fields(&login), expected, "{row}");
    }
}

#[test]
fn a_login_a_placeholder_cannot_serve_is_not_given_to_a_vm() {
    let rows = [
        (
            "openai-codex's subscription",
            auth(AUTH),
            Some("openai-codex"),
            "only Pi's Anthropic subscription can be used",
        ),
        (
            "a key of a provider Pandra does not know",
            auth(AUTH),
            Some("groq"),
            "Pandra does not know where this provider's key goes",
        ),
        (
            "a models.json for the run's provider",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(br#"{"providers":{"anthropic":{"baseUrl":"https://gw.example"}}}"#),
            },
            None,
            "this computer's models.json configures the provider",
        ),
        (
            "a commented models.json with a trailing comma for the run's provider",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(
                    b"// my gateway\n{\"providers\":{\"anthropic\":{\"baseUrl\":\"https://gw.example\"},},}",
                ),
            },
            None,
            "this computer's models.json configures the provider",
        ),
        (
            "a models.json with a byte order mark for the run's provider",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(b"\xef\xbb\xbf{\"providers\":{\"anthropic\":{}}}"),
            },
            None,
            "this computer's models.json configures the provider",
        ),
        (
            "a models.json whose last providers key names the run's provider, after one that is not an object",
            Host {
                settings: None,
                auth: Some(AUTH),
                models: Some(br#"{"providers":null,"providers":1e400,"providers":{"anthropic":{}}}"#),
            },
            None,
            "this computer's models.json configures the provider",
        ),
    ];

    for (row, host, provider, reason) in rows {
        let refused = guest_login(&host, provider).map(|login| login.is_some());

        assert_eq!(refused, Err(GuestLoginUnsupported { reason }), "{row}");
    }
}

#[test]
fn no_entry_for_the_provider_is_no_login() {
    let rows = [
        (
            "no auth.json",
            Host {
                settings: None,
                auth: None,
                models: None,
            },
            None,
        ),
        ("not JSON", auth(b"{"), None),
        ("another provider's entries", auth(AUTH), Some("openrouter")),
        (
            "an entry of a type Pi does not write",
            auth(br#"{"anthropic":{"type":"aws"}}"#),
            None,
        ),
    ];

    for (row, host, provider) in rows {
        let login = guest_login(&host, provider).map(|login| login.is_some());

        assert_eq!(login, Ok(false), "{row}");
    }
}

#[test]
fn the_login_files_are_read_whole_in_the_agent_directory() {
    let env = EnvVars::from_vars([
        ("HOME".into(), "/home/u".into()),
        ("PI_CODING_AGENT_DIR".into(), "/pi".into()),
    ]);
    let pi = Pi::new();
    let host_ids: Vec<&'static str> = pi
        .host_files(&env, Path::new("/home/u"))
        .iter()
        .map(|file| file.id)
        .collect();

    let files = pi.guest_login_files(&env, Path::new("/home/u"));

    let [auth, models] = files.as_slice() else {
        panic!("two files: {files:?}");
    };
    assert_eq!(
        (auth, models),
        (
            &HostFile {
                id: host_ids[1],
                path: PathBuf::from("/pi/auth.json"),
                max_bytes: 64 * 1024,
            },
            &HostFile {
                id: host_ids[2],
                path: PathBuf::from("/pi/models.json"),
                max_bytes: 1024 * 1024,
            }
        )
    );
}

#[test]
fn the_parser_takes_the_one_line_pi_printed() {
    let login = guest_login(&auth(AUTH), None)
        .expect("supported")
        .expect("a login");

    let token = (login.parse)(b"sk-ant-oat01-printed\n").expect("a token");

    assert_eq!(token.expires, None);
    assert_eq!(token.into_access(), "sk-ant-oat01-printed");
    let rows: [(&str, &[u8], &str); 4] = [
        ("empty", b"", "Pi printed no token"),
        ("blank", b" \n", "Pi printed no token"),
        ("two lines", b"a\nb\n", "Pi printed more than one line"),
        ("not UTF-8", b"\xff\n", "Pi printed text that is not UTF-8"),
    ];
    for (row, bytes, reason) in rows {
        assert_eq!(
            (login.parse)(bytes).map(|token| token.expires),
            Err(HostTokenError { reason }),
            "{row}"
        );
    }
}
