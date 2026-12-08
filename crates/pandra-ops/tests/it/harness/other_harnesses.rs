//! Installing Codex and Pi from their GitHub releases.

use pandra_harness::managed::ManagedHarnesses;
use pandra_ops::HarnessTarget;
use pandra_ops::{UseRequest, harness_ls, harness_use};
use pandra_protocol::{ErrorCode, HarnessKind, InUse, InstallationSource};
use pandra_test_support::{FakeGithubRelease, TarEntry, tar_gz};

use super::{
    Fixture, codex, codex_package_json, codex_release, codex_target, listed, platform, read_config,
    v,
};

/// Pi's release `version` for this machine's build: an archive holding `pi/pi`, which prints the
/// version, and `pi/package.json`, with the release's `SHA256SUMS`.
fn pi_release(version: &str) -> FakeGithubRelease {
    let script = format!("#!/bin/sh\necho {version}\n");
    let archive = tar_gz(&[
        TarEntry::File {
            path: "pi/pi",
            mode: 0o755,
            bytes: script.as_bytes(),
        },
        TarEntry::File {
            path: "pi/package.json",
            mode: 0o644,
            bytes: b"{}",
        },
    ]);
    FakeGithubRelease {
        repo: "earendil-works/pi".to_owned(),
        tag: format!("v{version}"),
        assets: vec![(format!("pi-{}.tar.gz", platform()), archive)],
    }
    .with_sums("SHA256SUMS")
}

fn pi(version: Option<&str>) -> Vec<HarnessTarget> {
    vec![HarnessTarget {
        kind: HarnessKind::Pi,
        version: version.map(v),
    }]
}

#[tokio::test]
async fn codex_installs_from_its_github_release_and_is_listed_by_its_entry() {
    let f = Fixture::new(vec![]);
    f.server
        .add_github_release(codex_release("0.167.1", &codex_package_json("0.167.1")));

    let document = f
        .install(&f.online(), codex("0.167.1"))
        .await
        .expect("install");

    let entry = f.data().join("harnesses/codex/0.167.1/bin/codex");
    assert_eq!(document.installed[0].path, entry.to_str().expect("UTF-8"));
    assert_eq!(
        f.server.requests(),
        [
            "openai/codex/releases/download/rust-v0.167.1/codex-package_SHA256SUMS".to_owned(),
            format!(
                "openai/codex/releases/download/rust-v0.167.1/codex-package-{}.tar.gz",
                codex_target()
            ),
        ]
    );
    let document = harness_ls(&f.online()).await.expect("ls");
    let rows = listed(&document);
    assert_eq!(
        rows,
        [(
            HarnessKind::Codex,
            Some("0.167.1"),
            InstallationSource::Managed,
            entry.to_str().expect("UTF-8"),
            true,
            InUse::Yes
        )]
    );
}

#[tokio::test]
async fn codex_before_its_first_checksum_file_is_refused_before_any_request() {
    let f = Fixture::new(vec![]);

    let error = f
        .install(&f.online(), codex("0.132.0"))
        .await
        .expect_err("refused")
        .to_error_object();

    assert_eq!(error.code, ErrorCode::HarnessVersionUnsupported);
    assert_eq!(f.server.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn codex_release_files_past_their_bounds_are_refused() {
    // A checksum file one byte past 64 KiB, its package's line first; and a package whose
    // codex-package.json is one byte past 64 KiB, its fields first.
    let f = Fixture::new(vec![]);
    let mut release = codex_release("0.167.1", &codex_package_json("0.167.1"));
    let sums = &mut release.assets.last_mut().expect("the checksum file").1;
    sums.resize(64 * 1024 + 1, b'\n');
    f.server.add_github_release(release);

    let checksums = f
        .install(&f.online(), codex("0.167.1"))
        .await
        .expect_err("the checksum file is too large")
        .to_error_object();

    let g = Fixture::new(vec![]);
    let mut package_json = codex_package_json("0.167.2");
    package_json.push_str(&" ".repeat(64 * 1024 + 1 - package_json.len()));
    g.server
        .add_github_release(codex_release("0.167.2", &package_json));
    let package = g
        .install(&g.online(), codex("0.167.2"))
        .await
        .expect_err("codex-package.json is too large")
        .to_error_object();

    assert_eq!(checksums.code, ErrorCode::HarnessDownloadFailed);
    assert_eq!(package.code, ErrorCode::HarnessVerificationFailed);
    assert!(
        package.message.contains("codex-package.json"),
        "{}",
        package.message
    );
    assert!(f.staging().is_empty() && g.staging().is_empty());
    assert!(!g.data().join("harnesses/codex/0.167.2").exists());
}

#[tokio::test]
async fn pi_installs_from_its_github_releases() {
    let f = Fixture::new(vec![]);
    f.server.add_github_release(pi_release("1.5.2"));
    f.server.add_github_release(pi_release("1.5.3"));
    f.server.set_github_latest("earendil-works/pi", "v1.5.2");
    let cx = f.online();
    let dirs = cx.dirs().clone();
    let installed = |version: &str| {
        ManagedHarnesses::new(&dirs)
            .installed(HarnessKind::Pi, &v(version), "pi/pi", None)
            .is_some()
    };

    let document = f.install(&cx, pi(None)).await.expect("install the newest");
    assert_eq!(document.installed[0].version, "1.5.2");
    assert!(installed("1.5.2"));

    let requests = f.server.requests().len();
    let error = f
        .install(&cx, pi(Some("0.79.3")))
        .await
        .expect_err("too old to verify")
        .to_error_object();
    assert_eq!(
        error.code,
        ErrorCode::HarnessVersionUnsupported,
        "{error:?}"
    );
    assert!(error.message.contains("0.79.4"), "{}", error.message);
    assert_eq!(f.server.requests().len(), requests, "nothing was requested");

    harness_use(
        &cx,
        &UseRequest::Version {
            harness: HarnessKind::Pi,
            version: v("1.5.3"),
        },
    )
    .await
    .expect("pin");
    assert_eq!(read_config(&f), "[harnesses.pi]\nversion = \"1.5.3\"\n");
    let document = f.install(&cx, Vec::new()).await.expect("install the pin");
    assert_eq!(document.installed[0].version, "1.5.3");
    assert!(installed("1.5.3"));
}
