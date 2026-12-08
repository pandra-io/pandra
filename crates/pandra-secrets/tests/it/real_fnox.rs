//! The pinned fnox, downloaded and verified as a first use does, reading 1Password and Bitwarden
//! through the fake tool playing `op` and `bw`: what the recorded reports alone cannot show, the
//! arguments fnox gives the CLIs for the configuration Pandra writes, and how Pandra classifies
//! what fnox makes of their answers. Ignored by default because the download needs github.com:
//!
//! ```sh
//! cargo test -p pandra-secrets --test it -- --ignored real_fnox
//! ```

use std::ffi::OsString;
use std::path::Path;

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode};
use pandra_secrets::{
    KeychainAccess, SecretError, Secrets, SecretsParts, StoreKind, StoreState, Unreadable,
    ValueSource,
};
use pandra_test_support::{BW_VALUE, FakeTool, OP_VALUE, TempDir, store_tool_scenario};

use crate::download_vars;

/// `Secrets` that download the pinned fnox into `dir` and find the fake CLIs in `bin`, with the
/// proxy and certificate variables of this process so the download works where they are needed.
fn secrets(dir: &Path, bin: &Path, extra: &[(&str, &str)]) -> Secrets {
    let mut vars = download_vars();
    let mut path = bin.as_os_str().to_owned();
    path.push(":/usr/bin:/bin");
    vars.push(("HOME".into(), dir.as_os_str().to_owned()));
    vars.push(("PATH".into(), path));
    vars.extend(
        extra
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    let env = EnvVars::from_vars(vars);
    Secrets::new(SecretsParts {
        dirs: Dirs::from_env(&env).expect("dirs"),
        env,
        network: NetworkMode::Online,
        fnox_path: None,
        command_dir: dir.to_path_buf(),
        cancel: CancelToken::new(),
        keychain: KeychainAccess::Unavailable,
    })
}

fn one_password(account: Option<&str>) -> ValueSource {
    ValueSource::OnePassword {
        reference: "op://Work/Greeter/token".to_owned(),
        account: account.map(str::to_owned),
    }
}

fn bitwarden(field: Option<&str>) -> ValueSource {
    ValueSource::Bitwarden {
        item: "Greeter".to_owned(),
        field: field.map(str::to_owned),
    }
}

/// A check of the error one failure gives.
type Check = fn(&SecretError) -> bool;

/// The arguments of each call the tool received, without the program.
fn arguments(tool: &FakeTool) -> Vec<Vec<String>> {
    tool.calls()
        .into_iter()
        .map(|call| call.argv.into_iter().skip(1).collect())
        .collect()
}

#[tokio::test]
#[ignore = "downloads the pinned fnox from github.com"]
async fn real_fnox_reads_through_the_store_clis() {
    let dir = TempDir::new();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("create bin");
    let op = FakeTool::install(&bin, "op", &store_tool_scenario("op-read"));
    let bw = FakeTool::install(&bin, "bw", &store_tool_scenario("bw-get"));
    let secrets = secrets(
        dir.path(),
        &bin,
        &[
            ("BW_SESSION", "dummy-session"),
            ("OP_SERVICE_ACCOUNT_TOKEN", "ops_dummy"),
        ],
    );

    for (source, value) in [
        (one_password(None), OP_VALUE),
        (one_password(Some("acme.1password.com")), OP_VALUE),
        (bitwarden(None), BW_VALUE),
        (bitwarden(Some("username")), BW_VALUE),
    ] {
        let read = secrets
            .resolve(&source)
            .await
            .unwrap_or_else(|error| panic!("{source:?}: {error:?}"));
        assert_eq!(read.expose(), value, "{source:?}");
    }
    // The download landed where a first use puts it.
    assert!(
        dir.path()
            .join(".local/share/pandra/tools/fnox")
            .join(pandra_secrets::FNOX_VERSION)
            .join("fnox")
            .is_file()
    );
    assert_eq!(
        arguments(&op),
        [
            vec!["read", "--no-newline", "op://Work/Greeter/token"],
            vec![
                "read",
                "--no-newline",
                "op://Work/Greeter/token",
                "--account",
                "acme.1password.com"
            ],
        ]
    );
    assert_eq!(
        arguments(&bw),
        [
            vec!["get", "password", "Greeter", "--session", "dummy-session"],
            vec!["get", "username", "Greeter", "--session", "dummy-session"],
        ]
    );
    // Each CLI gets its own store's credential through fnox.
    assert!(op.calls().iter().all(|call| {
        call.env.get("OP_SERVICE_ACCOUNT_TOKEN").map(String::as_str) == Some("ops_dummy")
    }));
}

#[tokio::test]
#[ignore = "downloads the pinned fnox from github.com"]
async fn real_fnox_failures_are_classified() {
    let dir = TempDir::new();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("create bin");
    let op = FakeTool::install(&bin, "op", &store_tool_scenario("op-read"));
    let bw = FakeTool::install(&bin, "bw", &store_tool_scenario("bw-get"));
    let secrets = secrets(dir.path(), &bin, &[("BW_SESSION", "dummy-session")]);

    let rows: [(&FakeTool, &str, ValueSource, Check); 5] = [
        (&op, "op-not-signed-in", one_password(None), |error| {
            matches!(
                error,
                SecretError::StoreUnavailable {
                    kind: StoreKind::OnePassword,
                    state: StoreState::NeedsSignIn
                }
            )
        }),
        (&op, "op-item-missing", one_password(None), |error| {
            // fnox does not tell a missing item from other `op` failures, so `op`'s words are kept.
            matches!(
                error,
                SecretError::Unreadable {
                    kind: StoreKind::OnePassword,
                    problem: Unreadable::Tool { stderr, .. },
                    ..
                } if stderr.contains("isn't an item")
            )
        }),
        (&bw, "bw-locked", bitwarden(None), |error| {
            matches!(
                error,
                SecretError::StoreUnavailable {
                    kind: StoreKind::Bitwarden,
                    state: StoreState::Locked
                }
            )
        }),
        (&bw, "bw-not-found", bitwarden(None), |error| {
            matches!(
                error,
                SecretError::Missing {
                    kind: StoreKind::Bitwarden,
                    ..
                }
            )
        }),
        (&bw, "bw-not-logged-in", bitwarden(None), |error| {
            matches!(
                error,
                SecretError::StoreUnavailable {
                    kind: StoreKind::Bitwarden,
                    state: StoreState::NeedsSignIn
                }
            )
        }),
    ];
    for (tool, scenario, source, check) in rows {
        tool.set_scenario(&store_tool_scenario(scenario));
        let error = secrets.resolve(&source).await.expect_err("the CLI failed");
        assert!(check(&error), "{scenario}: {error:?}");
    }
}
