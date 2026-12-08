use std::path::{Path, PathBuf};
use std::time::Duration;

use pandra_test_support::{FakeTool, TempDir, ToolAnswer, ToolScenario};

use super::*;
use crate::source::StoreKind;

const ARN: &str = "arn:aws:secretsmanager:ap-northeast-1:123456789012:secret:prod/db-AbCdEf";

fn recorded(name: &str) -> ToolScenario {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("data/fnox/scenarios")
        .join(format!("{name}.json"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn stderr_of(name: &str) -> String {
    recorded(name).answers[0].stderr.clone()
}

fn one_password(reference: &str) -> ValueSource {
    ValueSource::OnePassword {
        reference: reference.to_owned(),
        account: None,
    }
}

fn aws(secret: AwsSecret, json_key: Option<&str>) -> ValueSource {
    ValueSource::AwsSecretsManager {
        secret,
        json_key: json_key.map(str::to_owned),
        profile: None,
    }
}

#[test]
fn fnox_config_rows() {
    let rows = [
        (
            ValueSource::OnePassword {
                reference: "op://Private/GitHub/token".to_owned(),
                account: Some("my.1password.com".to_owned()),
            },
            &[("type", "1password"), ("account", "my.1password.com")][..],
            "op://Private/GitHub/token",
        ),
        (
            ValueSource::Bitwarden {
                item: "Git\"Hub\\".to_owned(),
                field: Some("username".to_owned()),
            },
            &[("type", "bitwarden")][..],
            "Git\"Hub\\/username",
        ),
        (
            ValueSource::AwsSecretsManager {
                secret: AwsSecret::Named {
                    name: "prod/db".to_owned(),
                    region: "eu-west-1".to_owned(),
                },
                json_key: Some("password".to_owned()),
                profile: Some("work".to_owned()),
            },
            &[
                ("type", "aws-sm"),
                ("region", "eu-west-1"),
                ("profile", "work"),
            ][..],
            "prod/db",
        ),
    ];
    for (source, provider, value) in rows {
        let text = fnox_config(&source).unwrap();
        let document: toml_edit::DocumentMut = text.parse().unwrap();
        let table = document["providers"]["store"].as_table().unwrap();
        let mut keys: Vec<(&str, &str)> = table
            .iter()
            .map(|(key, item)| (key, item.as_str().unwrap()))
            .collect();
        keys.sort_unstable();
        let mut expected = provider.to_vec();
        expected.sort_unstable();
        assert_eq!(keys, expected, "{source:?}");
        let secret = &document["secrets"]["PANDRA_VALUE"];
        assert_eq!(secret["provider"].as_str(), Some("store"), "{source:?}");
        assert_eq!(secret["value"].as_str(), Some(value), "{source:?}");
        assert_eq!(document.len(), 2, "{text}");
    }
}

#[test]
fn reference_validation_rows() {
    let named = |name: &str, region: &str| AwsSecret::Named {
        name: name.to_owned(),
        region: region.to_owned(),
    };
    let rows = [
        (
            "three segments",
            one_password("op://Private/GitHub/token"),
            true,
        ),
        ("a section", one_password("op://a/b/c/d"), true),
        ("no field", one_password("op://a/b"), false),
        ("five segments", one_password("op://a/b/c/d/e"), false),
        ("an empty segment", one_password("op://a//c"), false),
        ("a query", one_password("op://a/b/c?attribute=otp"), false),
        ("another scheme", one_password("https://a/b/c"), false),
        ("an ARN", aws(AwsSecret::Arn(ARN.to_owned()), None), true),
        (
            "an ARN with a stage",
            aws(AwsSecret::Arn(format!("{ARN}:AWSCURRENT")), None),
            false,
        ),
        (
            "an ARN of another service",
            aws(
                AwsSecret::Arn("arn:aws:ssm:us-east-1:1:secret:x".to_owned()),
                None,
            ),
            false,
        ),
        ("a name", aws(named("prod/db", "us-east-1"), None), true),
        ("no region", aws(named("prod/db", ""), None), false),
        (
            "an empty json-key",
            aws(named("db", "us-east-1"), Some("")),
            false,
        ),
        (
            "a Bitwarden field",
            ValueSource::Bitwarden {
                item: "GitHub".to_owned(),
                field: Some("api-token".to_owned()),
            },
            true,
        ),
        (
            "a Bitwarden item with a slash",
            ValueSource::Bitwarden {
                item: "Git/Hub".to_owned(),
                field: None,
            },
            false,
        ),
    ];
    for (name, source, ok) in rows {
        let result = validate_reference(&source);
        assert_eq!(result.is_ok(), ok, "{name}: {result:?}");
        if let Err(error) = result {
            assert!(
                matches!(error, SecretError::InvalidReference { .. }),
                "{name}: {error:?}"
            );
        }
    }
    let error =
        validate_reference(&aws(AwsSecret::Arn(format!("{ARN}:AWSCURRENT")), None)).unwrap_err();
    assert!(
        matches!(error, SecretError::InvalidReference { reason, .. }
            if reason == "a version stage or id is not allowed; use the secret's ARN alone"),
        "{error:?}"
    );
}

#[test]
fn failure_classification_rows() {
    let rows = [
        (FnoxStore::Aws, "aws-secret-not-found", FnoxFailure::Missing),
        (
            FnoxStore::OnePassword,
            "onepassword-auth-failed",
            FnoxFailure::Store(StoreState::NeedsSignIn),
        ),
        (
            FnoxStore::Bitwarden,
            "bitwarden-not-found",
            FnoxFailure::Missing,
        ),
        (
            FnoxStore::Bitwarden,
            "bitwarden-vault-locked",
            FnoxFailure::Store(StoreState::Locked),
        ),
        (
            FnoxStore::Bitwarden,
            "bitwarden-not-logged-in",
            FnoxFailure::Store(StoreState::NeedsSignIn),
        ),
        (
            FnoxStore::Aws,
            "aws-auth-failed",
            FnoxFailure::Store(StoreState::NoCredentials),
        ),
        (
            FnoxStore::OnePassword,
            "onepassword-cli-not-found",
            FnoxFailure::Store(StoreState::NotInstalled { program: "op" }),
        ),
        (
            FnoxStore::Bitwarden,
            "bitwarden-cli-not-found",
            FnoxFailure::Store(StoreState::NotInstalled { program: "bw" }),
        ),
        (
            FnoxStore::OnePassword,
            "onepassword-item-missing",
            FnoxFailure::Other,
        ),
        (
            FnoxStore::OnePassword,
            "onepassword-quoted-reference",
            FnoxFailure::Other,
        ),
    ];
    for (store, name, expected) in rows {
        assert_eq!(
            classify_failure(store, &stderr_of(name)),
            expected,
            "{name}"
        );
    }
    // A Bitwarden item the user named after a locked vault, echoed in an authentication
    // report, still reads as a sign-in failure only when the words are outside the quotes.
    let quoted = "Error: fnox::provider::auth_failed (https://example)\n\n  × Bitwarden: \
                      authentication failed: no item 'op://vault is locked/x/y'\n";
    assert_eq!(
        classify_failure(FnoxStore::Bitwarden, quoted),
        FnoxFailure::Store(StoreState::NeedsSignIn)
    );
}

#[test]
fn json_key_rows() {
    let json = r#"{"password":"p","port":5432,"on":true,"obj":{},"nil":null}"#;
    let read = |key: &str| apply_json_key(SecretValue::new(json.to_owned()), key);
    assert_eq!(read("password").unwrap().expose(), "p");
    assert_eq!(read("port").unwrap().expose(), "5432");
    assert_eq!(read("on").unwrap().expose(), "true");
    for key in ["obj", "nil"] {
        assert!(
            matches!(read(key), Err(Unreadable::Other(text))
                if text == format!("the key \"{key}\" holds no string, number, or boolean")),
            "{key}"
        );
    }
    assert!(matches!(read("missing"), Err(Unreadable::Other(text))
        if text == "the secret has no key \"missing\""));
    for input in ["[]", "not json"] {
        assert!(
            matches!(apply_json_key(SecretValue::new(input.to_owned()), "k"), Err(Unreadable::Other(text))
                if text == "the secret is not a JSON object"),
            "{input}"
        );
    }
}

#[test]
fn aws_region_rows() {
    assert_eq!(
        aws_region(&AwsSecret::Arn(ARN.to_owned())),
        Ok("ap-northeast-1")
    );
}

struct Fixture {
    _dir: TempDir,
    fnox: FakeTool,
    runner: FnoxRunner,
    bin: PathBuf,
}

fn fixture(tools: &[&str]) -> Fixture {
    let dir = TempDir::new();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    for tool in tools {
        FakeTool::install(&bin, tool, &ToolScenario::default());
    }
    let fnox = FakeTool::install(dir.path(), "fnox", &ToolScenario::default());
    let runner = FnoxRunner {
        program: fnox.path.clone(),
        tmp_dir: dir.path().join("tmp"),
        timeout: Duration::from_secs(30),
    };
    Fixture {
        _dir: dir,
        fnox,
        runner,
        bin,
    }
}

fn env(bin: &Path, extra: &[(&str, &str)]) -> EnvVars {
    EnvVars::from_vars(
        [("PATH".into(), bin.as_os_str().to_owned())]
            .into_iter()
            .chain(extra.iter().map(|(k, v)| ((*k).into(), (*v).into()))),
    )
}

#[tokio::test]
async fn reads_map_fnox_results() {
    let cancel = CancelToken::new();
    let source = one_password("op://Private/GitHub/token");

    let f = fixture(&["op"]);
    let env1 = env(&f.bin, &[]);
    f.fnox.set_scenario(&ToolScenario::new([ToolAnswer::ok(
        &["get", "PANDRA_VALUE"],
        "tok\n",
    )]));
    let value = read_fnox_store(&f.runner, FnoxStore::OnePassword, &source, &env1, &cancel)
        .await
        .unwrap();
    assert_eq!(value.expose(), "tok");
    f.fnox.set_scenario(&recorded("onepassword-auth-failed"));
    let error = read_fnox_store(&f.runner, FnoxStore::OnePassword, &source, &env1, &cancel)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            SecretError::StoreUnavailable {
                kind: StoreKind::OnePassword,
                state: StoreState::NeedsSignIn
            }
        ),
        "{error:?}"
    );

    f.fnox.set_scenario(&recorded("onepassword-item-missing"));
    let error = read_fnox_store(&f.runner, FnoxStore::OnePassword, &source, &env1, &cancel)
        .await
        .unwrap_err();
    let SecretError::Unreadable {
        problem: Unreadable::Tool { program, stderr },
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*program, "the tool that reads 1Password");
    assert_eq!(
        stderr,
        "1Password: command failed: \"GitHub\" isn't an item in the \"Private\" vault. Specify the item with its UUID, name, or domain."
    );
    assert!(!error.to_string().contains("fnox"), "{error}");
}

#[test]
fn prerequisites_are_the_tool_and_the_session() {
    let without_op = fixture(&[]);
    let error = check_prerequisites(
        FnoxStore::OnePassword,
        &one_password("op://Private/GitHub/token"),
        &env(&without_op.bin, &[]),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            SecretError::StoreUnavailable {
                state: StoreState::NotInstalled { program: "op" },
                ..
            }
        ),
        "{error:?}"
    );

    let bw = fixture(&["bw"]);
    let item = ValueSource::Bitwarden {
        item: "GitHub".to_owned(),
        field: None,
    };
    let error = check_prerequisites(FnoxStore::Bitwarden, &item, &env(&bw.bin, &[])).unwrap_err();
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
    check_prerequisites(
        FnoxStore::Bitwarden,
        &item,
        &env(&bw.bin, &[("BW_SESSION", "s")]),
    )
    .unwrap();
}

#[tokio::test]
async fn aws_reads_apply_json_key_and_map_missing() {
    let cancel = CancelToken::new();

    let f = fixture(&[]);
    let secret = aws(AwsSecret::Arn(ARN.to_owned()), Some("password"));
    f.fnox.set_scenario(&ToolScenario::new([ToolAnswer::ok(
        &["get", "PANDRA_VALUE"],
        "{\"password\":\"p\"}\n",
    )]));
    let value = read_fnox_store(
        &f.runner,
        FnoxStore::Aws,
        &secret,
        &env(&f.bin, &[]),
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(value.expose(), "p");
    f.fnox.set_scenario(&recorded("aws-secret-not-found"));
    let error = read_fnox_store(
        &f.runner,
        FnoxStore::Aws,
        &secret,
        &env(&f.bin, &[]),
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, SecretError::Missing { kind: StoreKind::AwsSecretsManager, reference } if reference == ARN),
        "{error:?}"
    );
}
