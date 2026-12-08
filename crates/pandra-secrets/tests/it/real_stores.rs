//! Reads through the pinned fnox from real stores: AWS Secrets Manager in AWS Emulator, and
//! Bitwarden in Vaultwarden through the real `bw` CLI. Ignored by default because the stores run
//! outside the test; `cargo xtask stores` starts them (`tests/stores/start`), runs these tests with
//! `PANDRA_TEST_STORES` naming their directory, and stops them. Run with `--ignored` but without
//! the stores, each test fails rather than passing unseen.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};
use pandra_secrets::{
    AwsSecret, KeychainAccess, SecretError, SecretValue, Secrets, SecretsParts, StoreKind,
    StoreState, ValueSource, ensure_fnox,
};
use pandra_test_support::TempDir;

use crate::download_vars;

/// The variable that names the directory `tests/stores/start` wrote.
const STORES: &str = "PANDRA_TEST_STORES";

/// What `tests/stores/start` wrote to its `env` file.
fn stores() -> BTreeMap<String, String> {
    let dir = std::env::var_os(STORES).unwrap_or_else(|| {
        panic!("{STORES} is not set: run `cargo xtask stores`, which starts the real stores")
    });
    let text = std::fs::read_to_string(PathBuf::from(dir).join("env"))
        .expect("the env file of tests/stores/start");
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// `Secrets` over `home` with `vars` and `PATH` of `/usr/bin:/bin` after `path`, after the pinned
/// fnox is downloaded there with this process's proxies. The reads themselves go to loopback, so
/// they run with no proxy: `bw` ignores `NO_PROXY`.
async fn secrets(home: &Path, path: &str, vars: &[(&str, &str)]) -> Secrets {
    let parts = |vars: Vec<(OsString, OsString)>, network| {
        let mut all = vec![
            (OsString::from("HOME"), home.as_os_str().to_owned()),
            (
                OsString::from("PATH"),
                OsString::from(format!("{path}:/usr/bin:/bin")),
            ),
        ];
        all.extend(vars);
        let env = EnvVars::from_vars(all);
        SecretsParts {
            dirs: Dirs::from_env(&env).expect("dirs"),
            env,
            network,
            fnox_path: None,
            command_dir: home.to_path_buf(),
            cancel: CancelToken::new(),
            keychain: KeychainAccess::Unavailable,
        }
    };
    ensure_fnox(
        &parts(download_vars(), NetworkMode::Online),
        StoreKind::Bitwarden,
    )
    .await
    .expect("the pinned fnox downloads");
    let vars = vars
        .iter()
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect();
    Secrets::new(parts(vars, NetworkMode::Offline))
}

/// The variables `bw` needs from `stores`, with `session` as its session.
fn bw_vars<'a>(stores: &'a BTreeMap<String, String>, session: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("BW_SESSION", session),
        (
            "BITWARDENCLI_APPDATA_DIR",
            &stores["BITWARDENCLI_APPDATA_DIR"],
        ),
        ("NODE_EXTRA_CA_CERTS", &stores["NODE_EXTRA_CA_CERTS"]),
    ]
}

fn value(result: Result<SecretValue, SecretError>, source: &ValueSource) -> String {
    result
        .unwrap_or_else(|error| panic!("{source:?}: {error:?}"))
        .expose()
        .to_owned()
}

#[tokio::test]
#[ignore = "needs the stores `cargo xtask stores` starts"]
async fn aws_secrets_manager_in_the_emulator() {
    let stores = stores();
    let home = TempDir::new();
    let vars = [
        ("AWS_ENDPOINT_URL", stores["AWS_ENDPOINT_URL"].as_str()),
        ("SSL_CERT_FILE", stores["PANDRA_TEST_AWS_BUNDLE"].as_str()),
        ("AWS_ACCESS_KEY_ID", "dummy-key-id"),
        ("AWS_SECRET_ACCESS_KEY", "dummy-secret-key"),
        ("AWS_EC2_METADATA_DISABLED", "true"),
    ];
    let secrets = secrets(home.path(), "", &vars).await;
    let arn = |name: &str| AwsSecret::Arn(stores[name].clone());
    let source = |secret, json_key: Option<&str>| ValueSource::AwsSecretsManager {
        secret,
        json_key: json_key.map(str::to_owned),
        profile: None,
    };

    for (source, expected) in [
        (
            source(arn("PANDRA_TEST_AWS_STRING_ARN"), None),
            "dummy-aws-value-13",
        ),
        (
            source(
                AwsSecret::Named {
                    name: "test/greeter".to_owned(),
                    region: "us-east-1".to_owned(),
                },
                None,
            ),
            "dummy-aws-value-13",
        ),
        (
            source(arn("PANDRA_TEST_AWS_JSON_ARN"), Some("password")),
            "dummy-db-pw-14",
        ),
        // A number is used as written.
        (
            source(arn("PANDRA_TEST_AWS_JSON_ARN"), Some("port")),
            "5432",
        ),
    ] {
        assert_eq!(value(secrets.resolve(&source).await, &source), expected);
    }

    let missing = source(
        AwsSecret::Named {
            name: "test/none".to_owned(),
            region: "us-east-1".to_owned(),
        },
        None,
    );
    let error = secrets.resolve(&missing).await.expect_err("no such secret");
    assert!(matches!(error, SecretError::Missing { .. }), "{error:?}");
    for key in ["nokey", "nested"] {
        let source = source(arn("PANDRA_TEST_AWS_JSON_ARN"), Some(key));
        let error = secrets
            .resolve(&source)
            .await
            .expect_err("not a usable key");
        assert!(
            matches!(error, SecretError::Unreadable { .. }),
            "{key}: {error:?}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the stores `cargo xtask stores` starts"]
async fn bitwarden_in_vaultwarden_through_bw() {
    let stores = stores();
    let home = TempDir::new();
    let path = &stores["PANDRA_TEST_BW_PATH"];
    let secrets_ok = secrets(home.path(), path, &bw_vars(&stores, &stores["BW_SESSION"])).await;
    let item = |field: Option<&str>| ValueSource::Bitwarden {
        item: "Greeter".to_owned(),
        field: field.map(str::to_owned),
    };

    for (field, expected) in [
        (None, "dummy-bw-value-15"),
        (Some("username"), "dummy-bw-user-16"),
        (Some("notes"), "dummy-bw-note-17"),
        (Some("api-token"), "dummy-bw-field-18"),
    ] {
        let source = item(field);
        assert_eq!(value(secrets_ok.resolve(&source).await, &source), expected);
    }
    let missing = ValueSource::Bitwarden {
        item: "Nope".to_owned(),
        field: None,
    };
    let error = secrets_ok
        .resolve(&missing)
        .await
        .expect_err("no such item");
    assert!(matches!(error, SecretError::Missing { .. }), "{error:?}");

    // A session that no longer works makes `bw` ask for the master password; Pandra keeps it
    // from asking, so the vault reads as locked instead of as an empty value.
    let secrets_stale = secrets(home.path(), path, &bw_vars(&stores, "dummy-stale-session")).await;
    let error = secrets_stale
        .resolve(&item(None))
        .await
        .expect_err("a stale session");
    assert!(
        matches!(
            error,
            SecretError::StoreUnavailable {
                kind: StoreKind::Bitwarden,
                state: StoreState::Locked
            }
        ),
        "{error:?}"
    );
}
