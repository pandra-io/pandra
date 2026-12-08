//! `pandra auth login`, `logout`, and `status` against a fake registry and real directories.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, ContextOptions, Interaction, LoginRequest, LogoutRequest, OpError, PasswordInput,
    PullRequest, auth_login, auth_logout, auth_status, pull,
};
use pandra_protocol::ErrorCode;
use pandra_secrets::SecretValue;
use pandra_test_support::{FakeOciRegistry, PlainServer, RegistryAuth, TempDir, hermetic_env};

use crate::scripted_prompter;
use scripted_prompter::ScriptedPrompter;

fn context(temp: &TempDir, options: ContextOptions) -> Context {
    ContextBuilder::new(temp.path())
        .vars(hermetic_env(temp.path()))
        .var("PATH", temp.path().join("bin"))
        .options(options)
        .build()
        .expect("HOME is set")
}

/// A registry that accepts Basic `me`/`tok`, and its host.
fn basic_registry() -> (PlainServer, String) {
    let registry = FakeOciRegistry::new();
    registry.set_auth(RegistryAuth::Basic {
        username: "me".to_owned(),
        password: "tok".to_owned(),
    });
    let server = PlainServer::start(registry.handler());
    let host = server
        .url("")
        .strip_prefix("http://")
        .expect("a plain URL")
        .to_owned();
    (server, host)
}

fn stdin_login(host: &str, username: Option<&str>, password: &str) -> LoginRequest {
    LoginRequest {
        host: host.to_owned(),
        username: username.map(str::to_owned),
        password: PasswordInput::Stdin(SecretValue::new(password.to_owned())),
    }
}

fn credential_file(cx: &Context) -> std::path::PathBuf {
    cx.dirs().data_dir().join("registry-credentials.json")
}

fn code(result: Result<impl std::fmt::Debug, OpError>) -> ErrorCode {
    result.expect_err("the operation fails").code()
}

#[tokio::test]
async fn login_checks_the_credential_then_writes_the_file() {
    let temp = TempDir::new();
    let (server, host) = basic_registry();
    let cx = context(&temp, ContextOptions::default());

    let document = auth_login(&cx, stdin_login(&host, Some("me"), "tok\n"))
        .await
        .expect("the registry accepts me/tok");

    assert_eq!(document.login.host, host);
    assert_eq!(document.login.username, "me");
    let authorizations: Vec<Option<String>> = server
        .requests()
        .iter()
        .map(|request| {
            assert_eq!(request.path, "/v2/");
            request.header("authorization").map(str::to_owned)
        })
        .collect();
    assert_eq!(
        authorizations,
        [None, Some("Basic bWU6dG9r".to_owned())],
        "no credential before the challenge, then exactly the typed one"
    );
    let file = credential_file(&cx);
    let stored: serde_json::Value =
        serde_json::from_slice(&fs::read(&file).expect("the login file")).expect("JSON");
    assert_eq!(
        stored["hosts"][&host],
        serde_json::json!({"username": "me", "password": "tok"})
    );

    let other = TempDir::new();
    let cx = context(&other, ContextOptions::default());
    let error = auth_login(&cx, stdin_login(&host, Some("me"), "wrong"))
        .await
        .expect_err("the registry refuses the password");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::RegistryUnauthorized);
    assert_eq!(
        object.message,
        format!("{host} refused the credentials; nothing was stored")
    );
    assert!(object.remediation.is_empty(), "{:?}", object.remediation);
    assert!(!credential_file(&cx).exists());

    let offline = TempDir::new();
    let prompter = Arc::new(ScriptedPrompter::new(Vec::new(), Vec::new()));
    let shared: Arc<dyn pandra_ops::Prompter> = Arc::<ScriptedPrompter>::clone(&prompter);
    let seen = server.requests().len();
    let cx = context(
        &offline,
        ContextOptions {
            network: NetworkMode::Offline,
            interaction: Interaction::Terminal,
            ..ContextOptions::default()
        },
    )
    .with_prompter(shared);
    let request = LoginRequest {
        host: host.clone(),
        username: None,
        password: PasswordInput::Prompt,
    };
    assert_eq!(
        code(auth_login(&cx, request).await),
        ErrorCode::OfflineUnavailable
    );
    assert!(prompter.asked().is_empty() && prompter.secret_messages().is_empty());
    assert_eq!(
        server.requests().len(),
        seen,
        "nothing reached the registry"
    );
}

#[tokio::test]
async fn login_input_rules() {
    let temp = TempDir::new();
    let (server, host) = basic_registry();
    let cx = context(&temp, ContextOptions::default());
    let rows = [
        ("empty stdin", stdin_login(&host, Some("me"), "")),
        ("only a newline", stdin_login(&host, Some("me"), "\n")),
        (
            "a prompt without a terminal",
            LoginRequest {
                host: host.clone(),
                username: Some("me".to_owned()),
                password: PasswordInput::Prompt,
            },
        ),
    ];
    for (name, request) in rows {
        let error = auth_login(&cx, request).await.expect_err(name);
        assert_eq!(error.code(), ErrorCode::UsageError, "{name}");
    }
    let no_user = auth_login(&cx, stdin_login(&host, None, "tok"))
        .await
        .expect_err("stdin without -u");
    assert_eq!(
        no_user.to_error_object().message,
        "--password-stdin needs -u USERNAME"
    );
    let neither = auth_login(
        &cx,
        LoginRequest {
            host: host.clone(),
            username: None,
            password: PasswordInput::Prompt,
        },
    )
    .await
    .expect_err("no -u and no terminal");
    assert_eq!(
        neither.to_error_object().message,
        "give the username with -u USERNAME and the password on standard input with --password-stdin when standard input is not a terminal"
    );
    let git = auth_login(&cx, stdin_login("github.com", Some("me"), "tok"))
        .await
        .expect_err("a Git host");
    assert_eq!(git.code(), ErrorCode::UsageError);
    assert!(
        git.to_error_object()
            .message
            .contains("Git credentials come from your Git and SSH setup")
    );
    assert!(
        server.requests().is_empty(),
        "every row fails before the check"
    );

    auth_login(&cx, stdin_login(&host, Some("me"), "tok\r\n"))
        .await
        .expect("one CRLF is removed");
    let sent = server
        .requests()
        .iter()
        .filter_map(|request| request.header("authorization").map(str::to_owned))
        .collect::<Vec<_>>();
    assert_eq!(sent, ["Basic bWU6dG9r"]);
}

#[tokio::test]
async fn logout_reports_what_existed() {
    let temp = TempDir::new();
    let (_server, host) = basic_registry();
    let cx = context(&temp, ContextOptions::default());
    auth_login(&cx, stdin_login(&host, Some("me"), "tok"))
        .await
        .expect("logged in");

    let removed = auth_logout(&cx, LogoutRequest { host: host.clone() })
        .await
        .expect("logged out");
    assert!(removed.logout.removed);
    assert!(!removed.logout.docker_still_applies && !removed.logout.docker_may_apply);
    assert!(
        !credential_file(&cx).exists(),
        "the last login takes the file"
    );

    let none = auth_logout(&cx, LogoutRequest { host: host.clone() })
        .await
        .expect("nothing to remove is fine");
    assert!(!none.logout.removed);

    let docker = temp.path().join("home/.docker");
    fs::create_dir_all(&docker).expect("docker directory");
    auth_login(&cx, stdin_login(&host, Some("me"), "tok"))
        .await
        .expect("logged in again");
    fs::write(docker.join("config.json"), "{damaged").expect("damaged docker config");
    let damaged = auth_logout(&cx, LogoutRequest { host: host.clone() })
        .await
        .expect_err("a damaged Docker configuration");
    assert_eq!(damaged.code(), ErrorCode::IoError);
    assert!(
        credential_file(&cx).exists(),
        "a refused logout changes nothing"
    );
    fs::remove_file(credential_file(&cx)).expect("start without a login");
    fs::write(
        docker.join("config.json"),
        format!(r#"{{"auths":{{"{host}":{{"auth":"b3RoZXI6cHc="}}}}}}"#),
    )
    .expect("docker config");
    let docker_login = auth_logout(&cx, LogoutRequest { host: host.clone() })
        .await
        .expect("logged out");
    assert!(!docker_login.logout.removed);
    assert!(docker_login.logout.docker_still_applies);

    fs::write(docker.join("config.json"), r#"{"credsStore":"desktop"}"#).expect("docker config");
    let store = auth_logout(&cx, LogoutRequest { host })
        .await
        .expect("logged out");
    assert!(!store.logout.docker_still_applies);
    assert!(store.logout.docker_may_apply);
}

#[tokio::test]
async fn status_reports_a_damaged_login_file() {
    let temp = TempDir::new();
    let cx = context(&temp, ContextOptions::default());
    let file = credential_file(&cx);
    fs::create_dir_all(file.parent().expect("the data directory")).expect("data directory");
    fs::write(&file, "{not json").expect("damaged file");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).expect("mode");

    let error = auth_status(&cx)
        .await
        .expect_err("a damaged file is an error");
    let object = error.to_error_object();
    assert_eq!(object.code, ErrorCode::IoError);
    assert!(
        object.message.contains(file.display().to_string().as_str()),
        "{}",
        object.message
    );
}

#[tokio::test]
async fn a_missing_helper_names_its_key() {
    let (_server, host) = basic_registry();
    let rows = [
        (
            "a credHelpers entry",
            format!(r#"{{"credHelpers":{{"{host}":"gone"}}}}"#),
            format!("credHelpers.\"{host}\""),
        ),
        (
            "the store",
            r#"{"credsStore":"gone"}"#.to_owned(),
            "credsStore".to_owned(),
        ),
    ];
    for (row, docker, key) in rows {
        let temp = TempDir::new();
        fs::create_dir_all(temp.path().join("home/.docker")).expect("mkdir");
        fs::write(temp.path().join("home/.docker/config.json"), docker).expect("write");
        let cx = context(&temp, ContextOptions::default());

        let error = pull(
            &cx,
            PullRequest {
                reference: format!("{host}/acme/agent:1.0.0"),
            },
        )
        .await
        .expect_err(row)
        .to_error_object();

        assert_eq!(error.code, ErrorCode::CredentialHelperMissing, "{row}");
        assert_eq!(
            error.message,
            format!(
                "credential helper docker-credential-gone is not installed ({key} in ~/.docker/config.json); to stop using it instead, remove {key} from ~/.docker/config.json"
            ),
            "{row}"
        );
    }
}
