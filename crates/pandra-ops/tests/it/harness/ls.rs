//! Listing installations and what a run uses, and removing one.

use std::fs::{self};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use pandra_ops::{Platform, harness_ls, harness_rm};
use pandra_protocol::{
    ErrorCode, HarnessKind, InUse, InstallationSource, IssueCode, SupportReason,
};

use super::{Fixture, commands, listed, read_config, script, v};

/// A hand-made managed harness of `version`.
fn hand_made(f: &Fixture, version: &str) -> PathBuf {
    let dir = f.data().join("harnesses/claude-code").join(version);
    fs::create_dir_all(&dir).expect("create");
    script(&dir, &format!("{version} (Claude Code)"), 0);
    dir.join("claude")
}

#[tokio::test]
async fn ls_warns_about_a_pin_that_is_not_installed() {
    let f = Fixture::new(vec![]);
    f.config("[harnesses.claude-code]\nversion = \"2.1.299\"\n");

    let document = harness_ls(&f.online()).await.expect("ls");

    let file = f.temp.path().join("config.toml");
    let [warning] = document.warnings.as_slice() else {
        panic!("one warning: {:?}", document.warnings);
    };
    assert_eq!(warning.code, IssueCode::HarnessVersionNotInstalled);
    assert_eq!(
        warning.message,
        format!(
            "{}:2 pins claude-code 2.1.299, which is not installed; the next run downloads it",
            file.display()
        )
    );
    assert_eq!(
        commands(warning),
        [
            format!(
                "pandra --config-file {} harness install claude-code@2.1.299",
                file.display()
            ),
            format!(
                "pandra --config-file {} harness unuse claude-code",
                file.display()
            ),
        ]
    );
}

#[tokio::test]
async fn ls_lists_managed_and_path_entries() {
    let f = Fixture::new(vec![]);
    let managed = hand_made(&f, "2.1.317");
    let bin = f.temp.path().join("bin");
    script(&bin, "2.1.285 (Claude Code)", 0);
    let codex = bin.join("codex");
    fs::write(&codex, "#!/bin/sh\necho 'codex-cli 0.167.0'\n").expect("write");
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).expect("chmod");
    let agy = bin.join("agy");
    fs::write(&agy, "#!/bin/sh\necho '1.5.24'\n").expect("write");
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o755)).expect("chmod");
    f.config("[harnesses.claude-code]\nversion = \"2.1.317\"\n");

    let document = harness_ls(&f.online()).await.expect("ls");
    assert!(document.warnings.is_empty(), "{:?}", document.warnings);
    let rows = listed(&document);
    let on_path = bin.join("claude");
    assert_eq!(
        rows,
        [
            (
                HarnessKind::ClaudeCode,
                Some("2.1.317"),
                InstallationSource::Managed,
                managed.to_str().expect("UTF-8"),
                true,
                InUse::Pinned
            ),
            (
                HarnessKind::ClaudeCode,
                Some("2.1.285"),
                InstallationSource::SearchPath,
                on_path.to_str().expect("UTF-8"),
                true,
                InUse::No
            ),
            (
                HarnessKind::Codex,
                Some("0.167.0"),
                InstallationSource::SearchPath,
                codex.to_str().expect("UTF-8"),
                true,
                InUse::Yes
            ),
            (
                HarnessKind::Antigravity,
                Some("1.5.24"),
                InstallationSource::SearchPath,
                agy.to_str().expect("UTF-8"),
                true,
                InUse::Yes
            ),
        ]
    );
}

/// A run passes over an unsupported `claude` on `PATH` for a supported managed one, so the
/// listing marks the managed one.
#[tokio::test]
async fn ls_marks_what_a_run_uses_over_an_unsupported_path_program() {
    let f = Fixture::new(vec![]);
    hand_made(&f, "2.1.311");
    script(&f.temp.path().join("bin"), "2.1.100 (Claude Code)", 0);

    let document = harness_ls(&f.online()).await.expect("ls");
    let rows: Vec<(InstallationSource, InUse)> = document
        .harnesses
        .iter()
        .map(|entry| (entry.source, entry.in_use))
        .collect();
    assert_eq!(
        rows,
        [
            (InstallationSource::Managed, InUse::Yes),
            (InstallationSource::SearchPath, InUse::No),
        ]
    );
}

#[tokio::test]
async fn ls_lists_a_path_setting_as_in_use() {
    let f = Fixture::new(vec![]);
    let bin = f.temp.path().join("bin");
    script(&bin, "2.1.285 (Claude Code)", 0);
    let pinned_dir = f.temp.path().join("pinned");
    fs::create_dir(&pinned_dir).expect("create");
    script(&pinned_dir, "2.1.285 (Claude Code)", 0);
    let pinned = pinned_dir.join("claude");
    f.config(&format!(
        "[harnesses.claude-code]\npath = \"{}\"\n",
        pinned.display()
    ));

    let document = harness_ls(&f.online()).await.expect("ls");
    let rows: Vec<(InstallationSource, InUse)> = document
        .harnesses
        .iter()
        .map(|entry| (entry.source, entry.in_use))
        .collect();
    assert_eq!(
        rows,
        [
            (InstallationSource::SearchPath, InUse::No),
            (InstallationSource::PinnedPath, InUse::Yes),
        ]
    );

    f.config("[harnesses.claude-code]\npath = \"/nonexistent/claude\"\n");
    let document = harness_ls(&f.online()).await.expect("ls");
    assert_eq!(document.harnesses.len(), 1, "only the PATH row");
    assert_eq!(document.warnings[0].code, IssueCode::HarnessPathMissing);
}

#[tokio::test]
async fn ls_reports_unreadable_versions() {
    // Each row: the `claude` program's body, which prints a version it supports.
    let rows = [
        ("fails", "echo '2.1.285 (Claude Code)'\nexit 1\n"),
        // The version, then 2,000 lines of 40 bytes, more than the 64 KiB a probe reads, and a
        // clean exit; the script's `PATH` holds no tools, so it uses builtins alone.
        (
            "too_long",
            "echo '2.1.285 (Claude Code)'\ni=0\nwhile [ $i -lt 2000 ]; do echo 'padding padding padding padding padding'; i=$((i+1)); done\nexit 0\n",
        ),
    ];
    for (name, body) in rows {
        let f = Fixture::new(vec![]);
        let path = f.temp.path().join("bin/claude");
        fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        let document = harness_ls(&f.online()).await.expect("ls");
        let entry = &document.harnesses[0];
        assert_eq!(entry.version, None, "{name}");
        assert_eq!(
            (entry.support.supported, entry.support.reason),
            (false, Some(SupportReason::VersionUnknown)),
            "{name}"
        );
    }
}

#[tokio::test]
async fn rm_removes_and_warns_about_the_pin() {
    let rows: [(&str, &str); 2] = [
        ("", "the next run downloads it again"),
        (
            "[harnesses]\ndownloads = \"manual\"\n\n",
            "the next run fails until you install it again",
        ),
    ];
    for (before, next) in rows {
        let f = Fixture::new(vec![]);
        hand_made(&f, "2.1.317");
        let config = format!("{before}[harnesses.claude-code]\nversion = \"2.1.317\"\n");
        f.config(&config);
        let file = f.temp.path().join("config.toml");

        let document = harness_rm(&f.online(), HarnessKind::ClaudeCode, &v("2.1.317"), None)
            .await
            .expect("remove");
        assert_eq!(
            (document.harness, document.version.as_str()),
            (HarnessKind::ClaudeCode, "2.1.317")
        );
        let line = config
            .lines()
            .position(|l| l.starts_with("version"))
            .expect("a version line")
            + 1;
        assert_eq!(
            document.warnings[0].message,
            format!(
                "{}:{line} still pins claude-code 2.1.317; {next}",
                file.display()
            )
        );
        assert_eq!(
            commands(&document.warnings[0]),
            [format!(
                "pandra --config-file {} harness unuse claude-code",
                file.display()
            )]
        );
        assert_eq!(read_config(&f), config, "the pin stays");
        assert!(!f.installed("2.1.317"));

        let error = harness_rm(&f.online(), HarnessKind::ClaudeCode, &v("2.1.317"), None)
            .await
            .expect_err("gone")
            .to_error_object();
        assert_eq!(error.code, ErrorCode::HarnessInstallationNotFound);
        assert_eq!(
            error.message,
            "claude-code 2.1.317 is not a managed harness"
        );
        assert_eq!(
            error
                .remediation
                .iter()
                .map(|step| step.command.clone().unwrap_or_default())
                .collect::<Vec<_>>(),
            [format!(
                "pandra --config-file {} harness list",
                file.display()
            )]
        );
    }
}

#[tokio::test]
async fn rm_escapes_the_pins_file_in_its_warning() {
    let f = Fixture::new(vec![]);
    hand_made(&f, "2.1.317");
    // A file name a terminal would act on.
    let file = f.temp.path().join("pin\u{1b}[31m.toml");
    fs::write(&file, "[harnesses.claude-code]\nversion = \"2.1.317\"\n").expect("write the file");
    let cx = f.cx_with_file(&file);

    let document = harness_rm(&cx, HarnessKind::ClaudeCode, &v("2.1.317"), None)
        .await
        .expect("remove");

    let message = &document.warnings[0].message;
    assert!(!message.contains('\u{1b}'), "{message:?}");
    assert!(
        message.contains(".toml:2 still pins claude-code 2.1.317"),
        "{message:?}"
    );
}

#[tokio::test]
async fn linux_rows_are_listed_and_removed() {
    let f = Fixture::new(vec![]);
    f.config("[harnesses.claude-code]\nversion = \"2.1.327\"\n");
    hand_made(&f, "2.1.327");
    let linux = f.data().join("harnesses/claude-code/2.1.327-linux-arm64");
    fs::create_dir_all(&linux).expect("create");
    script(&linux, "2.1.327 (Claude Code)", 0);

    let document = harness_ls(&f.online()).await.expect("ls");

    let rows: Vec<(Option<&str>, Option<&str>, InUse)> = document
        .harnesses
        .iter()
        .filter(|entry| entry.harness == HarnessKind::ClaudeCode)
        .map(|entry| {
            (
                entry.version.as_deref(),
                entry.platform.as_deref(),
                entry.in_use,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (Some("2.1.327"), None, InUse::Pinned),
            (Some("2.1.327"), Some("linux-arm64"), InUse::No),
        ]
    );

    let removed = harness_rm(
        &f.online(),
        HarnessKind::ClaudeCode,
        &v("2.1.327"),
        Some(Platform::LINUX_ARM64),
    )
    .await
    .expect("rm");
    assert_eq!(removed.platform.as_deref(), Some("linux-arm64"));
    assert!(removed.warnings.is_empty(), "{:?}", removed.warnings);
    assert!(!linux.exists());
    assert!(f.installed("2.1.327"), "the host's installation stays");
}
