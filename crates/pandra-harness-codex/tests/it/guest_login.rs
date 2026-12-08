//! Codex's login in a guest: the ChatGPT login it uses through a placeholder, the host logins a
//! VM does not get, and the parser of `auth.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use pandra_fs::EnvVars;
use pandra_harness::{
    Adapter as _, CredentialBinding, GuestLogin, GuestLoginInput, GuestLoginUnsupported, HostFile,
    HostTokenError, TokenSource,
};
use pandra_harness_codex::CODEX;
use pandra_protocol::HeaderForm;

/// A ChatGPT login as Codex 0.167.2 stores it, its access token a JWT with `exp` 1800000000 (500,000
/// hours after the epoch) and a
/// signature that is not valid.
const AUTH: &[u8] = include_bytes!("../guest_login/auth.json");

/// The fixture's access token.
const ACCESS: &str = "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjE4MDAwMDAwMDAsImlhdCI6MTc5OTEzNjAwMCwic3ViIjoiZml4dHVyZSJ9.not-a-valid-signature";

/// The fixture's refresh token, which nothing may carry.
const REFRESH: &str = "rt_fixture-refresh-7d3a51";

fn env(pairs: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        [("HOME", "/h")]
            .iter()
            .chain(pairs)
            .map(|&(name, value)| (name.into(), value.into())),
    )
}

/// The guest login for the shell's `vars`, the host's `config.toml`, and `auth.json`'s contents,
/// each when given.
fn guest_login(
    vars: &[(&str, &str)],
    config: Option<&str>,
    auth: Option<&[u8]>,
) -> Result<Option<GuestLogin>, GuestLoginUnsupported> {
    let env = env(vars);
    let mut files = CODEX.host_files(&env, Path::new("/h"));
    files.extend(CODEX.guest_login_files(&env, Path::new("/h")));
    let id = |name: &str| {
        files
            .iter()
            .rev()
            .find(|file| file.path.file_name().is_some_and(|file| file == name))
            .expect("the file is read")
            .id
    };
    let mut host_files = BTreeMap::new();
    if let Some(config) = config {
        host_files.insert(id("config.toml"), config.as_bytes().to_vec());
    }
    if let Some(auth) = auth {
        host_files.insert(id("auth.json"), auth.to_vec());
    }
    CODEX.guest_login(&GuestLoginInput {
        host_files: &host_files,
        env: &env,
        provider: None,
    })
}

#[test]
fn the_chatgpt_login_reaches_the_guest_as_a_placeholder() {
    let env = env(&[]);

    let files = CODEX.guest_login_files(&env, Path::new("/h"));
    let login = guest_login(&[], None, Some(AUTH))
        .expect("supported")
        .expect("a login");

    let [auth] = files.as_slice() else {
        panic!("one file: {files:?}");
    };
    assert_eq!(
        auth,
        &HostFile {
            id: auth.id,
            path: PathBuf::from("/h/.codex/auth.json"),
            max_bytes: 64 * 1024,
        }
    );
    assert_eq!(
        login.bindings,
        [CredentialBinding {
            header: "authorization",
            form: HeaderForm::Bearer,
            origin_url: "https://chatgpt.com".to_owned(),
        }]
    );
    assert_eq!(login.variables, ["PANDRA_CODEX_API_KEY"]);
    assert_eq!(login.prefix, "");
    assert_eq!(login.home_files, []);
    assert_eq!(login.local_endpoints, []);
    assert_eq!(login.token, TokenSource::HostFile(auth.id));
}

/// A row: its name, the shell's variables, the host's `config.toml`, `auth.json`'s contents, and
/// the refusal's reason, `Ok(false)` for no guest login and `Ok(true)` for one.
type Row = (
    &'static str,
    &'static [(&'static str, &'static str)],
    Option<&'static str>,
    Option<&'static [u8]>,
    Result<bool, &'static str>,
);

#[test]
fn the_host_login_is_refused_or_absent() {
    let api_key = br#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-host"}"#;
    let not_chatgpt = "only Codex's ChatGPT login can be used";
    let rows: [Row; 12] = [
        (
            "the shell's CODEX_API_KEY",
            &[("CODEX_API_KEY", "sk-shell")],
            None,
            Some(AUTH),
            Err("this computer's CODEX_API_KEY is not given to a VM"),
        ),
        (
            "a provider of config.toml",
            &[],
            Some("model_provider = \"ollama\"\n"),
            Some(AUTH),
            Err("this computer's Codex uses a provider of its config.toml"),
        ),
        (
            "OpenAI's provider and the ChatGPT login",
            &[],
            Some("model_provider = \"openai\"\n"),
            Some(AUTH),
            Ok(true),
        ),
        (
            "a blank CODEX_API_KEY and the ChatGPT login",
            &[("CODEX_API_KEY", " ")],
            None,
            Some(AUTH),
            Ok(true),
        ),
        (
            "an API key in auth.json",
            &[],
            None,
            Some(api_key),
            Err(not_chatgpt),
        ),
        (
            "a kind that is not a string",
            &[],
            None,
            Some(br#"{"auth_mode":5,"tokens":{"access_token":"t"}}"#),
            Err(not_chatgpt),
        ),
        (
            "a null kind",
            &[],
            None,
            Some(br#"{"auth_mode":null,"tokens":{"access_token":"t"}}"#),
            Err(not_chatgpt),
        ),
        (
            "auth.json that is not JSON",
            &[],
            None,
            Some(b"{"),
            Ok(true),
        ),
        ("no auth.json", &[], None, None, Ok(false)),
        (
            "the keyring",
            &[],
            Some("cli_auth_credentials_store = \"keyring\"\n"),
            Some(AUTH),
            Ok(false),
        ),
        (
            "auto without auth.json",
            &[],
            Some("cli_auth_credentials_store = \"auto\"\n"),
            None,
            Ok(false),
        ),
        (
            "auto with the ChatGPT login",
            &[],
            Some("cli_auth_credentials_store = \"auto\"\n"),
            Some(AUTH),
            Ok(true),
        ),
    ];

    for (row, vars, config, auth, expected) in rows {
        let login = guest_login(vars, config, auth).map(|login| login.is_some());

        let expected = expected.map_err(|reason| GuestLoginUnsupported { reason });
        assert_eq!(login, expected, "{row}");
    }
}

#[test]
fn the_parser_reads_the_access_token_and_its_exp() {
    let login = guest_login(&[], None, Some(AUTH))
        .expect("supported")
        .expect("a login");

    let token = (login.parse)(AUTH).expect("a token");

    assert_eq!(
        token.expires,
        Some(UNIX_EPOCH + Duration::from_hours(500_000))
    );
    let debug = format!("{token:?}");
    assert!(
        !debug.contains("eyJ") && !debug.contains(REFRESH),
        "{debug}"
    );
    assert_eq!(token.into_access(), ACCESS);
    assert!(!format!("{login:?}").contains(REFRESH));
}

#[test]
fn a_token_whose_exp_cannot_be_read_has_no_expiry() {
    let login = guest_login(&[], None, Some(AUTH))
        .expect("supported")
        .expect("a login");
    let rows = [
        ("not a JWT", "opaque-token"),
        ("a payload that is not base64url", "h.!!!.s"),
        ("a payload that is not JSON", "h.bm90IGpzb24.s"),
        (
            "a payload without exp",
            "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJpYXQiOjE3OTkxMzYwMDAsInN1YiI6ImZpeHR1cmUifQ.s",
        ),
        (
            "an exp past what the clock holds",
            "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJleHAiOjE4NDQ2NzQ0MDczNzA5NTUxNjE1fQ.s",
        ),
    ];

    for (row, access) in rows {
        let auth = format!(r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{access}"}}}}"#);

        let token = (login.parse)(auth.as_bytes()).expect(row);

        assert_eq!(token.expires, None, "{row}");
        assert_eq!(token.into_access(), access, "{row}");
    }
}

#[test]
fn a_login_without_a_token_is_an_error() {
    let login = guest_login(&[], None, Some(AUTH))
        .expect("supported")
        .expect("a login");
    let rows: [(&str, &[u8], &str); 8] = [
        ("empty", b"", "the login is not the JSON Codex writes"),
        ("not JSON", b"{", "the login is not the JSON Codex writes"),
        (
            "no tokens",
            br#"{"auth_mode":"chatgpt"}"#,
            "the login has no access token",
        ),
        (
            "no access token",
            br#"{"tokens":{"refresh_token":"r"}}"#,
            "the login has no access token",
        ),
        (
            "an empty access token",
            br#"{"tokens":{"access_token":""}}"#,
            "the login has no access token",
        ),
        // A file the host changed to another kind after the preflight read it.
        (
            "an API key on a later read",
            br#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-x","tokens":{"access_token":"t"}}"#,
            "the login is not a ChatGPT login",
        ),
        (
            "a kind that is not a string",
            br#"{"auth_mode":5,"tokens":{"access_token":"t"}}"#,
            "the login is not a ChatGPT login",
        ),
        (
            "a null kind",
            br#"{"auth_mode":null,"tokens":{"access_token":"t"}}"#,
            "the login is not a ChatGPT login",
        ),
    ];

    for (row, bytes, reason) in rows {
        let error = (login.parse)(bytes).expect_err(row);

        assert_eq!(error, HostTokenError { reason }, "{row}");
    }
}
