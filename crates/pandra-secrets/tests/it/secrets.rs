//! The public `Secrets`: dispatch over every kind but the keychain, `resolve_all`'s order, and the
//! keychain items it refuses to delete.

use std::ffi::OsString;

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};
use pandra_secrets::{
    AwsSecret, KeychainAccess, SecretError, Secrets, SecretsParts, StoreKind, StoreState,
    ValueSource,
};
use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario};

#[tokio::test]
async fn resolve_all_keeps_order_and_reports_each() {
    let dir = TempDir::new();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("create bin");
    for tool in ["op", "bw"] {
        FakeTool::install(&bin, tool, &ToolScenario::default());
    }
    let fnox = FakeTool::install(
        dir.path(),
        "fnox",
        &ToolScenario::new([
            ToolAnswer::ok(&["--version"], "fnox 1.48.0\n"),
            ToolAnswer::ok(&["get", "PANDRA_VALUE"], "v\n"),
        ]),
    );
    std::fs::write(dir.path().join("secret.txt"), "f\n").expect("write the file");
    let mut path = bin.into_os_string();
    path.push(":/usr/bin:/bin");
    let env = EnvVars::from_vars([
        (OsString::from("HOME"), dir.path().as_os_str().to_owned()),
        (OsString::from("PATH"), path),
        (OsString::from("BW_SESSION"), OsString::from("session")),
    ]);
    let secrets = Secrets::new(SecretsParts {
        dirs: Dirs::from_env(&env).expect("dirs"),
        env,
        network: NetworkMode::Offline,
        fnox_path: Some(fnox.path.clone()),
        command_dir: dir.path().to_path_buf(),
        cancel: CancelToken::new(),
        keychain: KeychainAccess::Unavailable,
    });
    let sources = [
        ValueSource::File {
            path: dir.path().join("secret.txt"),
        },
        ValueSource::Env {
            var: "UNSET_TOKEN".to_owned(),
        },
        ValueSource::Command {
            command: "printf c".to_owned(),
        },
        ValueSource::OnePassword {
            reference: "op://Private/GitHub/token".to_owned(),
            account: None,
        },
        ValueSource::Bitwarden {
            item: "GitHub".to_owned(),
            field: None,
        },
        ValueSource::AwsSecretsManager {
            secret: AwsSecret::Named {
                name: "prod/db".to_owned(),
                region: "us-east-1".to_owned(),
            },
            json_key: None,
            profile: None,
        },
    ];
    let results = secrets
        .resolve_all(&sources.iter().collect::<Vec<_>>())
        .await;

    let values: Vec<Option<&str>> = results
        .iter()
        .map(|result| {
            result
                .as_ref()
                .ok()
                .map(pandra_secrets::SecretValue::expose)
        })
        .collect();
    assert_eq!(
        values,
        [Some("f"), None, Some("c"), Some("v"), Some("v"), Some("v")]
    );
    assert!(
        matches!(&results[1], Err(SecretError::Missing { kind: StoreKind::Env, reference }) if reference == "UNSET_TOKEN"),
        "{:?}",
        results[1]
    );
    // Each fnox kind reached fnox with its own provider, not another kind's reader.
    let configs: Vec<String> = fnox
        .calls()
        .into_iter()
        .filter_map(|call| call.config)
        .collect();
    for provider in [
        "type = \"1password\"",
        "type = \"bitwarden\"",
        "type = \"aws-sm\"",
    ] {
        assert!(
            configs.iter().any(|config| config.contains(provider)),
            "no fnox call with {provider}: {configs:?}"
        );
    }
}

#[tokio::test]
async fn store_prerequisites_are_refused_before_the_tool_is_obtained() {
    let dir = TempDir::new();
    let empty_bin = dir.path().join("bin");
    std::fs::create_dir(&empty_bin).expect("create bin");
    let env = EnvVars::from_vars([
        (OsString::from("HOME"), dir.path().as_os_str().to_owned()),
        (OsString::from("PATH"), empty_bin.into_os_string()),
    ]);
    // Offline with no fnox installed: obtaining the tool would fail as Offline, so these errors
    // show the checks ran first.
    let secrets = Secrets::new(SecretsParts {
        dirs: Dirs::from_env(&env).expect("dirs"),
        env,
        network: NetworkMode::Offline,
        fnox_path: None,
        command_dir: dir.path().to_path_buf(),
        cancel: CancelToken::new(),
        keychain: KeychainAccess::Unavailable,
    });

    let no_op = secrets
        .resolve(&ValueSource::OnePassword {
            reference: "op://Private/GitHub/token".to_owned(),
            account: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            no_op,
            SecretError::StoreUnavailable {
                state: StoreState::NotInstalled { program: "op" },
                ..
            }
        ),
        "{no_op:?}"
    );
    let bad_reference = secrets
        .resolve(&ValueSource::AwsSecretsManager {
            secret: AwsSecret::Arn(
                "arn:aws:secretsmanager:us-east-1:1:secret:x:AWSCURRENT".to_owned(),
            ),
            json_key: None,
            profile: None,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(bad_reference, SecretError::InvalidReference { .. }),
        "{bad_reference:?}"
    );
}

#[tokio::test]
async fn only_pandras_own_keychain_items_are_deleted() {
    let dir = TempDir::new();
    let security = FakeTool::install(
        dir.path(),
        "security",
        &ToolScenario::new([ToolAnswer::ok(&["delete-generic-password"], "")]),
    );
    let env = EnvVars::from_vars([(OsString::from("HOME"), dir.path().as_os_str().to_owned())]);
    let secrets = Secrets::new(SecretsParts {
        dirs: Dirs::from_env(&env).expect("dirs"),
        env,
        network: NetworkMode::Offline,
        fnox_path: None,
        command_dir: dir.path().to_path_buf(),
        cancel: CancelToken::new(),
        keychain: KeychainAccess::Program(security.path.clone()),
    });
    for service in ["gh:github.com", "Pandra", "pandra "] {
        let error = secrets
            .delete_keychain(service, "me")
            .await
            .expect_err(service);
        assert!(
            matches!(
                error,
                SecretError::InvalidReference {
                    kind: StoreKind::Keychain,
                    ..
                }
            ),
            "{service}: {error:?}"
        );
    }
    assert!(security.calls().is_empty(), "security ran");
    assert!(
        secrets
            .delete_keychain("pandra", "me")
            .await
            .expect("deleted")
    );
    assert_eq!(security.calls().len(), 1);
}
