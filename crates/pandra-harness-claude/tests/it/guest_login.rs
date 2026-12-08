//! Claude Code's login in a guest: the subscription it uses through a placeholder, the host logins
//! a VM does not get, the keychain item it is read from, and the parser of that item.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter as _, CredentialBinding, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile,
    HostTokenError, TokenSource,
};
use pandra_harness_claude::ClaudeCode;
use pandra_protocol::HeaderForm;
use serde_json::json;

/// A login as Claude Code stores it, in the keychain item and in `.credentials.json`.
const CREDENTIALS: &[u8] = include_bytes!("../guest_login/credentials.json");

/// The fixture's refresh token, which nothing may carry.
const REFRESH: &str = "sk-ant-ort01-fixture-refresh-9c2e41";

fn env(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        pairs
            .iter()
            .map(|&(name, value)| (name.into(), value.into())),
    )
}

/// The guest login for the host's settings file `settings`, when it has one, and `env`.
fn guest_login(
    settings: Option<serde_json::Value>,
    env: &EnvVars,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    let claude = ClaudeCode::new();
    let [settings_file] = claude
        .host_files(env, Path::new("/home/u"))
        .try_into()
        .expect("one host file");
    let host_files: BTreeMap<&'static str, Vec<u8>> = settings
        .map(|settings| (settings_file.id, settings.to_string().into_bytes()))
        .into_iter()
        .collect();
    claude.guest_login(&GuestLoginInput {
        host_files: &host_files,
        env,
        provider: None,
    })
}

#[test]
fn the_subscription_reaches_the_guest_as_a_placeholder() {
    let env = env(&[("HOME", "/home/u"), ("USER", "u")]);
    let claude = ClaudeCode::new();

    let files = claude.guest_login_files(&env, Path::new("/home/u"));
    let login = guest_login(None, &env)
        .expect("supported")
        .expect("a login");

    let [credentials] = files.as_slice() else {
        panic!("one file: {files:?}");
    };
    assert_eq!(
        credentials,
        &HostFile {
            id: credentials.id,
            path: PathBuf::from("/home/u/.claude/.credentials.json"),
            max_bytes: 0,
        }
    );
    assert_eq!(
        login.bindings,
        [CredentialBinding {
            header: "Authorization",
            form: HeaderForm::Bearer,
            origin_url: "https://api.anthropic.com".to_owned(),
        }]
    );
    assert_eq!(login.variables, ["CLAUDE_CODE_OAUTH_TOKEN"]);
    assert_eq!(login.prefix, "sk-ant-oat01-");
    assert_eq!(login.home_files, []);
    assert_eq!(login.local_endpoints, []);
    assert_eq!(
        login.token,
        TokenSource::KeychainThenFile {
            service: "Claude Code-credentials".to_owned(),
            account: "u".to_owned(),
            file: credentials.id,
        }
    );
}

#[test]
fn a_login_of_the_host_settings_is_not_given_to_a_vm() {
    let helper = "this computer's Claude Code logs in with its settings' apiKeyHelper";
    let variable = "this computer's Claude Code logs in with a variable of its settings' env";
    let rows = [
        (
            "apiKeyHelper",
            json!({"apiKeyHelper": "/bin/key"}),
            Some(helper),
        ),
        (
            "an API key",
            json!({"env": {"ANTHROPIC_API_KEY": "sk-ant-api03-x"}}),
            Some(variable),
        ),
        (
            "a gateway's token",
            json!({"env": {"ANTHROPIC_AUTH_TOKEN": "t"}}),
            Some(variable),
        ),
        (
            "an empty OAuth token",
            json!({"env": {"CLAUDE_CODE_OAUTH_TOKEN": ""}}),
            Some(variable),
        ),
        (
            "Bedrock on",
            json!({"env": {"CLAUDE_CODE_USE_BEDROCK": "1"}}),
            Some(variable),
        ),
        (
            "Vertex on, in another case",
            json!({"env": {"CLAUDE_CODE_USE_VERTEX": "True"}}),
            Some(variable),
        ),
        (
            "Bedrock on, with blanks around the value",
            json!({"env": {"CLAUDE_CODE_USE_BEDROCK": " yes "}}),
            Some(variable),
        ),
        (
            "Bedrock off, beside a model",
            json!({"env": {"CLAUDE_CODE_USE_BEDROCK": "0", "ANTHROPIC_MODEL": "m"}}),
            None,
        ),
        ("not JSON", json!("not an object"), None),
    ];

    for (row, settings, refused) in rows {
        let login = guest_login(Some(settings), &env(&[("HOME", "/home/u")]));

        match refused {
            Some(reason) => assert_eq!(
                login.map(|login| login.is_some()),
                Err(GuestLoginUnsupported { reason }),
                "{row}"
            ),
            None => assert!(matches!(login, Ok(Some(_))), "{row}"),
        }
    }
}

#[test]
fn the_keychain_item_is_the_one_claude_code_reads() {
    let rows = [
        (
            "the default directory",
            vec![("USER", "u")],
            "Claude Code-credentials",
            "u",
        ),
        (
            "a directory of its own",
            vec![("USER", "u"), ("CLAUDE_CONFIG_DIR", "/Users/u/work")],
            "Claude Code-credentials-4ea71c28",
            "u",
        ),
        (
            "a directory written in NFD, hashed in NFC",
            vec![("USER", "u"), ("CLAUDE_CONFIG_DIR", "/Users/u/cafe\u{301}")],
            "Claude Code-credentials-27bcdf80",
            "u",
        ),
        (
            "a user name with a space",
            vec![("USER", "a b")],
            "Claude Code-credentials",
            "claude-code-user",
        ),
        (
            "no user",
            vec![],
            "Claude Code-credentials",
            "claude-code-user",
        ),
    ];

    for (row, pairs, service, account) in rows {
        let login = guest_login(None, &env(&pairs))
            .expect("supported")
            .expect("a login");

        let TokenSource::KeychainThenFile {
            service: got_service,
            account: got_account,
            ..
        } = login.token
        else {
            panic!("{row}: {:?}", login.token);
        };
        assert_eq!(
            (got_service.as_str(), got_account.as_str()),
            (service, account),
            "{row}"
        );
    }
}

#[test]
fn the_parser_reads_the_access_token_and_its_expiry() {
    let login = guest_login(None, &env(&[]))
        .expect("supported")
        .expect("a login");

    let token = (login.parse)(CREDENTIALS).expect("a token");

    assert_eq!(
        token.expires,
        Some(UNIX_EPOCH + Duration::from_millis(1_767_225_600_123))
    );
    let debug = format!("{token:?}");
    assert!(!debug.contains("fixture"), "{debug}");
    let access = token.into_access();
    assert_eq!(access, "sk-ant-oat01-fixture-access-0f3a7c");
    assert!(!format!("{login:?}").contains(REFRESH));
}

#[test]
fn a_login_without_a_token_is_an_error() {
    let login = guest_login(None, &env(&[]))
        .expect("supported")
        .expect("a login");
    let rows: [(&str, &[u8], &str); 5] = [
        ("empty", b"", "the login is not the JSON Claude Code writes"),
        (
            "not JSON",
            b"{",
            "the login is not the JSON Claude Code writes",
        ),
        ("no subscription", b"{}", "the login has no subscription"),
        (
            "no access token",
            br#"{"claudeAiOauth":{"refreshToken":"r"}}"#,
            "the login has no access token",
        ),
        (
            "an empty access token",
            br#"{"claudeAiOauth":{"accessToken":""}}"#,
            "the login has no access token",
        ),
    ];

    for (row, bytes, reason) in rows {
        let error = (login.parse)(bytes).expect_err(row);

        assert_eq!(error, HostTokenError { reason }, "{row}");
    }
}
