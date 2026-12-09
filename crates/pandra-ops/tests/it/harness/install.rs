//! Installing managed versions: downloads, checks, failures that install nothing, offline, and the pins an install without arguments reads.

use std::fs::{self};
use std::os::unix::fs::PermissionsExt as _;

use pandra_fs::NetworkMode;
use pandra_ops::{ContextOptions, InstallRequest, Platform, harness_install};
use pandra_protocol::{ErrorCode, InstallationSource, IssueCode};
use pandra_test_support::{FakeReleaseServer, TempDir};

use super::{
    Fixture, claude, codex_package_json, codex_release, commands, names, platform, release,
    script_release,
};

#[tokio::test]
async fn install_downloads_checks_and_installs() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    // An interrupted install of another version left its staging directory.
    let leftover = f.data().join("tmp/harness-claude-code-2.1.300-deadbeef");
    fs::create_dir_all(&leftover).expect("create the leftover");
    fs::write(leftover.join("claude"), b"partial").expect("write");

    let document = f
        .install(&f.online(), claude(Some("2.1.311")))
        .await
        .expect("install");

    let entry = f.data().join("harnesses/claude-code/2.1.311/claude");
    assert_eq!(
        (
            document.installed[0].path.as_str(),
            document.installed[0].already_installed
        ),
        (entry.to_str().expect("UTF-8"), false)
    );
    assert_eq!(
        fs::read(&entry).expect("read the entry"),
        FakeReleaseServer::script_binary("2.1.311")
    );
    let mode = fs::metadata(&entry).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o755);
    assert_eq!(
        names(&f.data().join("harnesses/claude-code/2.1.311")),
        ["claude"]
    );
    assert_eq!(f.staging(), Vec::<String>::new(), "no staging left");
    assert_eq!(
        f.server.requests(),
        [
            "2.1.311/manifest.json",
            &format!("2.1.311/{}/claude", platform())
        ]
    );
    assert_eq!(
        (document.uses[0].source, document.uses[0].path.as_str()),
        (InstallationSource::Managed, entry.to_str().expect("UTF-8"))
    );

    let again = f
        .install(&f.online(), claude(Some("2.1.311")))
        .await
        .expect("installed already");
    assert!(again.installed[0].already_installed);
    assert_eq!(f.server.requests().len(), 2, "no request the second time");
}

#[tokio::test]
async fn another_missing_pin_only_warns() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    f.config("[harnesses.claude-code]\nversion = \"2.1.300\"\n");
    let document = f
        .install(&f.online(), claude(Some("2.1.311")))
        .await
        .expect("the install succeeds");
    assert!(f.installed("2.1.311"));
    assert!(document.uses.is_empty(), "{:?}", document.uses);
    let warning = &document.warnings[0];
    assert_eq!(warning.code, IssueCode::HarnessVersionNotInstalled);
    // The pin's file and line, and what the next run does, from the lookup a run uses.
    let file = f.temp.path().join("config.toml");
    assert_eq!(
        warning.message,
        format!(
            "{}:2 pins claude-code 2.1.300, which is not installed; the next run downloads it",
            file.display()
        )
    );
    // The steps edit the file the command was given, as `--config-file` named it.
    assert_eq!(
        commands(warning),
        [
            format!(
                "pandra --config-file {} harness install claude-code@2.1.300",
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
async fn install_without_a_version_reads_stable() {
    let f = Fixture::new(vec![script_release("2.1.310"), script_release("2.1.311")]);
    let document = f.install(&f.online(), claude(None)).await.expect("install");
    assert_eq!(document.installed[0].version, "2.1.311");
    assert!(f.installed("2.1.311") && !f.installed("2.1.310"));
    // The manifest read to learn the newest release is the one the download is checked against.
    assert_eq!(
        f.server.requests(),
        [
            "stable",
            "2.1.311/manifest.json",
            &format!("2.1.311/{}/claude", platform())
        ]
    );
}

/// A change to what the fake bucket serves.
type Break = fn(&FakeReleaseServer);

#[tokio::test]
async fn check_failures_install_nothing() {
    let replayed: fn(&FakeReleaseServer) =
        |server| server.serve_manifest_version("2.1.311", "2.1.310");
    let corrupted: fn(&FakeReleaseServer) = |server| server.corrupt_binary(platform());
    let rows: [(&str, Break, &str); 2] = [
        (
            "a replayed manifest",
            replayed,
            "for version 2.1.310, not 2.1.311",
        ),
        ("a binary with another digest", corrupted, "digest"),
    ];
    for (name, break_it, expected) in rows {
        let f = Fixture::new(vec![script_release("2.1.310"), script_release("2.1.311")]);
        break_it(&f.server);
        let error = f
            .install(&f.online(), claude(Some("2.1.311")))
            .await
            .expect_err(name);
        let object = error.to_error_object();
        assert_eq!(object.code, ErrorCode::HarnessVerificationFailed, "{name}");
        assert!(
            object.message.contains(expected),
            "{name}: {}",
            object.message
        );
        assert!(!f.installed("2.1.311"), "{name}");
        assert_eq!(f.staging(), Vec::<String>::new(), "{name}: no staging left");
    }
}

#[tokio::test]
async fn missing_release_is_a_download_failure() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    f.server.remove_version("2.1.311");
    let error = f
        .install(&f.online(), claude(Some("2.1.311")))
        .await
        .expect_err("not in the bucket")
        .to_error_object();
    assert_eq!(error.code, ErrorCode::HarnessDownloadFailed);
    let details = error.details.expect("details");
    assert_eq!(details["status"], 404);
    assert!(
        error
            .message
            .starts_with("claude-code 2.1.311 was not found at localhost:"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn policy_is_checked_before_requests() {
    let f = Fixture::new(vec![script_release("2.1.100")]);
    let document = f
        .install(&f.online(), claude(Some("2.1.100")))
        .await
        .expect("an old version installs");
    assert!(f.installed("2.1.100"));
    let warning = &document.warnings[0];
    assert_eq!(warning.code, IssueCode::HarnessVersionUnsupported);
    assert_eq!(
        warning.message,
        "claude-code 2.1.100 is older than 2.1.285, the oldest version Pandra supports; runs will refuse it"
    );
}

#[tokio::test]
async fn post_install_check_rolls_back() {
    for (name, script, reason) in [
        ("fails", "#!/bin/sh\nexit 3\n", "exit status 3"),
        // The program exits 0 at once; a child it leaves writes past the bound only once that
        // exit closed the pipe it reads, so the status is 0 when the overflow is read. Only
        // builtins run, since the fixture's `PATH` holds none of the system's tools.
        (
            "too_long",
            "#!/bin/bash\nexec 3> >(read -r _; printf '%070000d' 0)\nexit 0\n",
            "printed more than 64 KiB",
        ),
    ] {
        let f = Fixture::new(vec![release("2.1.311", script.as_bytes().to_vec())]);
        let error = f
            .install(&f.online(), claude(Some("2.1.311")))
            .await
            .expect_err(name)
            .to_error_object();
        assert_eq!(error.code, ErrorCode::HarnessPlatformUnsupported, "{name}");
        assert!(error.message.contains(reason), "{name}: {}", error.message);
        assert!(!f.installed("2.1.311"), "{name}");
        assert_eq!(f.staging(), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn offline_installs_request_nothing() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    let offline = f.cx(ContextOptions {
        network: NetworkMode::Offline,
        ..ContextOptions::default()
    });
    // A version installed by hand is reported as installed.
    let dir = f.data().join("harnesses/claude-code/2.1.310");
    fs::create_dir_all(&dir).expect("create");
    fs::write(
        dir.join("claude"),
        FakeReleaseServer::script_binary("2.1.310"),
    )
    .expect("write");
    let document = f
        .install(&offline, claude(Some("2.1.310")))
        .await
        .expect("installed already");
    assert!(document.installed[0].already_installed);

    for (name, targets) in [
        ("a missing version", claude(Some("2.1.311"))),
        ("the newest release", claude(None)),
    ] {
        let error = f
            .install(&offline, targets)
            .await
            .expect_err(name)
            .to_error_object();
        assert_eq!(error.code, ErrorCode::OfflineUnavailable, "{name}");
        assert!(
            error.remediation[0]
                .command
                .as_deref()
                .unwrap_or_default()
                .starts_with(&format!(
                    "pandra --config-file {} harness install claude-code@",
                    f.temp.path().join("config.toml").display()
                )),
            "{name}: {:?}",
            error.remediation
        );
    }
    assert_eq!(f.server.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn install_without_arguments_uses_the_pins() {
    let f = Fixture::new(vec![script_release("2.1.311")]);
    f.server
        .add_github_release(codex_release("0.167.1", &codex_package_json("0.167.1")));
    f.config(
        "[harnesses.claude-code]\nversion = \"2.1.311\"\n\n[harnesses.codex]\nversion = \"0.167.1\"\n",
    );
    let document = f.install(&f.online(), Vec::new()).await.expect("install");
    let installed: Vec<(&str, &str)> = document
        .installed
        .iter()
        .map(|entry| (entry.harness.as_str(), entry.version.as_str()))
        .collect();
    assert_eq!(
        installed,
        [("claude-code", "2.1.311"), ("codex", "0.167.1")]
    );
    assert!(document.warnings.is_empty(), "{:?}", document.warnings);

    f.config("");
    let document = f
        .install(&f.online(), Vec::new())
        .await
        .expect("nothing to install");
    assert!(document.installed.is_empty() && document.warnings.is_empty());
}

/// Two versions of one harness, with no pin and nothing on `PATH`: runs use the newer, and the
/// document says so once.
#[tokio::test]
async fn install_of_two_versions_reports_the_one_runs_use() {
    let f = Fixture::new(vec![script_release("2.1.311"), script_release("2.1.317")]);
    let mut targets = claude(Some("2.1.311"));
    targets.extend(claude(Some("2.1.317")));
    let document = f.install(&f.online(), targets).await.expect("install");
    let uses: Vec<(Option<&str>, InstallationSource)> = document
        .uses
        .iter()
        .map(|uses| (uses.version.as_deref(), uses.source))
        .collect();
    assert_eq!(uses, [(Some("2.1.317"), InstallationSource::Managed)]);
}

#[tokio::test]
async fn install_for_linux_arm64() {
    // The program writes a marker when it is started, which an install for another platform
    // never does.
    let scratch = TempDir::new();
    let marker = scratch.path().join("started");
    let binary = format!("#!/bin/sh\ntouch '{}'\n", marker.display()).into_bytes();
    let f = Fixture::new(vec![release("2.1.327", binary)]);
    let request = InstallRequest {
        targets: claude(Some("2.1.327")),
        platform: Some(Platform::LINUX_ARM64),
    };

    let document = harness_install(&f.online(), &request)
        .await
        .expect("installed");

    let entry = f
        .data()
        .join("harnesses/claude-code/2.1.327-linux-arm64/claude");
    assert_eq!(
        document.installed[0].path,
        entry.to_str().expect("UTF-8"),
        "{document:?}"
    );
    assert_eq!(
        document.installed[0].platform.as_deref(),
        Some("linux-arm64")
    );
    assert!(document.uses.is_empty(), "{:?}", document.uses);
    // Nothing is said of the host's installation, which runs never take from it.
    assert!(document.warnings.is_empty(), "{:?}", document.warnings);
    assert!(!marker.exists(), "the program never ran");
    assert_eq!(
        f.server.requests(),
        ["2.1.327/manifest.json", "2.1.327/linux-arm64/claude"]
    );
}

#[tokio::test]
async fn install_for_linux_arm64_corrupt() {
    let f = Fixture::new(vec![script_release("2.1.327")]);
    f.server.corrupt_binary("linux-arm64");
    let request = InstallRequest {
        targets: claude(Some("2.1.327")),
        platform: Some(Platform::LINUX_ARM64),
    };

    let error = harness_install(&f.online(), &request)
        .await
        .expect_err("the digest differs");

    assert_eq!(
        error.code(),
        ErrorCode::HarnessVerificationFailed,
        "{error:?}"
    );
    assert_eq!(
        names(&f.data().join("harnesses/claude-code")),
        Vec::<String>::new()
    );
    assert_eq!(f.staging(), Vec::<String>::new(), "no staging left");
}
