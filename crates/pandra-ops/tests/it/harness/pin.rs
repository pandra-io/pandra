//! `harness use` and `harness unuse`: the configuration they write, a pin not installed, a nested
//! run, and unchanged pins.

use std::fs::{self, FileTimes};
use std::path::PathBuf;
use std::time::SystemTime;

use pandra_fs::NetworkMode;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{ContextOptions, UseRequest, harness_unuse, harness_use};
use pandra_protocol::{ErrorCode, HarnessKind, HarnessPinRecord, IssueCode};

use super::{Fixture, claude, commands, read_config, script_release, v};
use pandra_test_support::hermetic_env;

#[tokio::test]
async fn using_a_version_that_is_not_installed_warns() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    // Offline: a pin is a configuration edit and never needs the network.
    let offline = f.cx(ContextOptions {
        network: NetworkMode::Offline,
        ..ContextOptions::default()
    });
    let pin = |version: &str| UseRequest::Version {
        harness: HarnessKind::ClaudeCode,
        version: v(version),
    };
    let messages = |document: &pandra_protocol::HarnessUseDocument| -> Vec<String> {
        document
            .warnings
            .iter()
            .map(|w| w.message.clone())
            .collect()
    };

    let written = harness_use(&offline, &pin("2.1.299"))
        .await
        .expect("pinned");
    assert_eq!(
        messages(&written),
        ["claude-code 2.1.299 is not installed; the next run downloads it"]
    );
    assert_eq!(
        commands(&written.warnings[0]),
        [format!(
            "pandra --config-file {} harness install claude-code@2.1.299",
            f.temp.path().join("config.toml").display()
        )]
    );
    assert_eq!(
        read_config(&f),
        "[harnesses.claude-code]\nversion = \"2.1.299\"\n",
        "the pin is written all the same"
    );

    f.config("[harnesses]\ndownloads = \"manual\"\n");
    let written = harness_use(&offline, &pin("2.1.299"))
        .await
        .expect("pinned");
    assert_eq!(
        messages(&written),
        ["claude-code 2.1.299 is not installed; the next run fails until you install it"]
    );

    f.config("");
    f.install(&f.online(), claude(Some("2.1.311")))
        .await
        .expect("installed");
    let written = harness_use(&offline, &pin("2.1.311"))
        .await
        .expect("pinned");
    assert!(written.warnings.is_empty(), "{:?}", written.warnings);
}

#[tokio::test]
async fn use_and_unuse_change_the_file() {
    let f = Fixture::new(vec![]);
    let cx = f.online();
    let file = f.temp.path().join("config.toml");
    let claude = HarnessKind::ClaudeCode;

    let pinned = "[harnesses.claude-code]\nversion = \"2.1.317\"\n";
    let used = harness_use(
        &cx,
        &UseRequest::Version {
            harness: claude,
            version: v("2.1.317"),
        },
    )
    .await
    .expect("use a version");
    assert_eq!(read_config(&f), pinned);
    assert_eq!(
        used.pin,
        Some(HarnessPinRecord {
            version: Some("2.1.317".to_owned()),
            path: None,
            file: file.to_string_lossy().into_owned(),
            line: 2,
        })
    );

    // A path that is not an executable file is written, with a warning.
    let written = harness_use(
        &cx,
        &UseRequest::Path {
            harness: claude,
            path: PathBuf::from("/nonexistent/claude"),
        },
    )
    .await
    .expect("use a path");
    assert_eq!(
        read_config(&f),
        "[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n"
    );
    let codes: Vec<IssueCode> = written.warnings.iter().map(|issue| issue.code).collect();
    assert_eq!(codes, [IssueCode::HarnessPathMissing]);

    let removed = harness_unuse(&cx, claude).await.expect("unuse");
    assert_eq!(read_config(&f), "");
    assert_eq!(
        removed.removed,
        Some(HarnessPinRecord {
            version: None,
            path: Some("/nonexistent/claude".to_owned()),
            file: file.to_string_lossy().into_owned(),
            line: 2,
        })
    );
    let none = harness_unuse(&cx, claude).await.expect("no pin to remove");
    assert_eq!(none.removed, None);

    // `unuse` of an inline table, and of a table that holds more than the pin.
    let rows = [
        (
            "an inline table",
            "harnesses = { claude-code = { version = \"2.1.317\" } }\n",
            "",
        ),
        (
            "a table with env",
            "[harnesses.claude-code]\nversion = \"2.1.317\"\n\n[harnesses.claude-code.env]\nX = \"1\"\n",
            "[harnesses.claude-code]\n\n[harnesses.claude-code.env]\nX = \"1\"\n",
        ),
    ];
    for (name, before, after) in rows {
        f.config(before);
        harness_unuse(&cx, claude).await.expect(name);
        assert_eq!(read_config(&f), after, "{name}");
    }

    // A named file that does not exist yet holds no pin, and `use` creates it.
    fs::remove_file(&file).expect("remove the configuration");
    let none = harness_unuse(&cx, claude)
        .await
        .expect("no file, no pin to remove");
    assert_eq!(none.removed, None);
    assert!(!file.exists(), "unuse creates no file");
    harness_use(
        &cx,
        &UseRequest::Version {
            harness: claude,
            version: v("2.1.317"),
        },
    )
    .await
    .expect("use creates the named file");
    assert_eq!(
        read_config(&f),
        "#:schema https://pandra.io/schemas/config/v0.schema.json\n\n[harnesses.claude-code]\nversion = \"2.1.317\"\n"
    );
}

/// `version` and `path` replace each other, keeping the table, its place, its comments, and an
/// inline form.
#[tokio::test]
async fn use_switches_between_a_version_and_a_path() {
    let f = Fixture::new(vec![]);
    let cx = f.online();
    let claude = HarnessKind::ClaudeCode;

    // Switching between a version and a path keeps the table, its place, and its comments.
    f.config("# my harness\n[harnesses.claude-code]\nversion = \"2.1.317\"\n\n[harnesses]\ndownloads = \"manual\"\n");
    harness_use(
        &cx,
        &UseRequest::Path {
            harness: claude,
            path: PathBuf::from("/opt/c"),
        },
    )
    .await
    .expect("switch to a path");
    assert_eq!(
        read_config(&f),
        "# my harness\n[harnesses.claude-code]\npath = \"/opt/c\"\n\n[harnesses]\ndownloads = \"manual\"\n"
    );

    // Inline, as `config set` may have written it.
    f.config("harnesses = { claude-code = { version = \"2.1.317\" } }\n");
    harness_use(
        &cx,
        &UseRequest::Path {
            harness: claude,
            path: PathBuf::from("/opt/c"),
        },
    )
    .await
    .expect("use a path over an inline table");
    assert_eq!(
        read_config(&f),
        "harnesses = { claude-code = { path = \"/opt/c\" } }\n"
    );
    // And back to a version, which clears the path.
    harness_use(
        &cx,
        &UseRequest::Version {
            harness: claude,
            version: v("2.1.317"),
        },
    )
    .await
    .expect("use a version over an inline path");
    assert_eq!(
        read_config(&f),
        "harnesses = { claude-code = { version = \"2.1.317\" } }\n"
    );
}

#[tokio::test]
async fn use_and_unuse_under_a_nested_run_are_refused() {
    let f = Fixture::new(vec![]);
    let pinned = "[harnesses.claude-code]\nversion = \"2.1.317\"\n";
    f.config(pinned);
    let cx = ContextBuilder::new(f.temp.path())
        .vars(hermetic_env(f.temp.path()))
        .var("PANDRA_RUN_ID", "0123456789abcdef0123456789abcdef")
        .options(ContextOptions {
            config_file: Some(f.temp.path().join("config.toml")),
            ..ContextOptions::default()
        })
        .build()
        .expect("HOME is set");
    let claude = HarnessKind::ClaudeCode;
    for request in [
        UseRequest::Version {
            harness: claude,
            version: v("2.1.311"),
        },
        UseRequest::Path {
            harness: claude,
            path: PathBuf::from("/opt/c"),
        },
    ] {
        let error = harness_use(&cx, &request).await.expect_err("nested");
        assert_eq!(error.code(), ErrorCode::NestedRefused, "{request:?}");
    }
    let error = harness_unuse(&cx, claude).await.expect_err("nested");
    assert_eq!(error.code(), ErrorCode::NestedRefused, "unuse");
    assert_eq!(read_config(&f), pinned, "unchanged byte for byte");
}

/// The operation a row of [`unchanged_pins_write_nothing`] calls.
#[derive(Debug)]
enum Call {
    Use(UseRequest),
    Unuse(HarnessKind),
}

/// A pin already as asked, or no pin to remove, leaves the file as it is: same file and same
/// modification time, with nothing created in the data directory. A pin that selects no
/// installation still warns.
#[tokio::test]
async fn unchanged_pins_write_nothing() {
    let f = Fixture::new(vec![]);
    let cx = f.online();
    let file = f.temp.path().join("config.toml");
    let claude = HarnessKind::ClaudeCode;
    let version = || {
        Call::Use(UseRequest::Version {
            harness: claude,
            version: v("2.1.317"),
        })
    };
    let path = || {
        Call::Use(UseRequest::Path {
            harness: claude,
            path: PathBuf::from("/opt/c"),
        })
    };
    let not_installed = [IssueCode::HarnessVersionNotInstalled];
    let not_executable = [IssueCode::HarnessPathMissing];
    let rows: [(&str, Call, &[IssueCode]); 5] = [
        (
            "[harnesses.claude-code]\nversion = \"2.1.317\"\n",
            version(),
            &not_installed,
        ),
        (
            "harnesses = { claude-code = { version = \"2.1.317\" } }\n",
            version(),
            &not_installed,
        ),
        (
            "[harnesses.claude-code]\npath = \"/opt/c\"\n",
            path(),
            &not_executable,
        ),
        (
            "harnesses = { claude-code = { path = \"/opt/c\" } }\n",
            path(),
            &not_executable,
        ),
        (
            "[harnesses]\ndownloads = \"manual\"\n",
            Call::Unuse(claude),
            &[],
        ),
    ];
    let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    for (text, call, warnings) in rows {
        f.config(text);
        fs::set_times(&file, FileTimes::new().set_modified(old)).expect("age the file");
        let before = fs::metadata(&file).expect("metadata");
        let issues = match &call {
            Call::Use(request) => harness_use(&cx, request).await.expect("use").warnings,
            Call::Unuse(harness) => harness_unuse(&cx, *harness).await.expect("unuse").warnings,
        };
        let codes: Vec<IssueCode> = issues.iter().map(|issue| issue.code).collect();
        assert_eq!(codes, warnings, "{call:?}");
        let after = fs::metadata(&file).expect("metadata");
        assert_eq!(
            (
                read_config(&f).as_str(),
                std::os::unix::fs::MetadataExt::ino(&after),
                after.modified().ok()
            ),
            (
                text,
                std::os::unix::fs::MetadataExt::ino(&before),
                Some(old)
            ),
            "{call:?}"
        );
    }

    // Nothing was locked or created in the data directory either.
    assert!(!f.data().exists());
}
