//! Installing Antigravity CLI from its update server, whose manifest per platform names only the
//! newest version.

use std::path::Path;

use pandra_fs::EnvVars;

use pandra_harness::managed::{ManagedHarnesses, Platform, Releases as _};
use pandra_harness_antigravity::release::ANTIGRAVITY_RELEASES;
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{Context, ContextOptions, HarnessTarget, InstallRequest, harness_install};
use pandra_protocol::{ErrorCode, ErrorObject, HarnessKind};
use pandra_test_support::{
    FakeManifestRelease, FakeReleaseServer, TarEntry, TempDir, hermetic_env, tar_gz, workspace_bin,
};

use super::v;
use crate::common::command_with_env;

/// An update server and a home, with a configuration file named by `PANDRA_CONFIG_FILE`, so a
/// step names no path of the test's.
struct Fixture {
    temp: TempDir,
    server: FakeReleaseServer,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new();
        std::fs::create_dir(temp.path().join("bin")).expect("create bin");
        std::fs::write(temp.path().join("config.toml"), "").expect("write the configuration");
        Self {
            temp,
            server: FakeReleaseServer::start("2.1.311", Vec::new()),
        }
    }

    /// A context whose release hosts are `base`.
    fn cx(&self, base: String) -> Context {
        ContextBuilder::new(self.temp.path())
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .var("SSL_CERT_FILE", self.server.ca_file())
            .var("PANDRA_CONFIG_FILE", self.temp.path().join("config.toml"))
            .options(ContextOptions {
                harness_releases_base: Some(base),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
    }

    async fn install(
        &self,
        version: Option<&str>,
        platform: Option<Platform>,
    ) -> Result<pandra_protocol::HarnessInstallDocument, ErrorObject> {
        harness_install(
            &self.cx(self.server.base_url()),
            &InstallRequest {
                targets: vec![HarnessTarget {
                    kind: HarnessKind::Antigravity,
                    version: version.map(v),
                }],
                platform,
            },
        )
        .await
        .map_err(|error| error.to_error_object())
    }

    /// Runs `step` as printed with the built `pandra` first on `PATH`, against the update server.
    fn run(&self, step: &str) {
        let bin = workspace_bin("pandra");
        let dir = bin.parent().expect("the binary's directory");
        let env = EnvVars::from_vars(hermetic_env(self.temp.path()).into_iter().chain([
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", dir.display()).into(),
            ),
            ("SSL_CERT_FILE".into(), self.server.ca_file().into()),
            (
                "PANDRA_CONFIG_FILE".into(),
                self.temp.path().join("config.toml").into(),
            ),
            (
                "PANDRA_TEST_HARNESS_RELEASES".into(),
                self.server.base_url().into(),
            ),
        ]));
        let status = command_with_env("sh", &env)
            .arg("-c")
            .arg(step)
            .current_dir(self.temp.path())
            .status()
            .expect("run the step");
        assert!(status.success(), "{step}");
    }

    fn installed(&self, version: &str, platform: Option<Platform>) -> bool {
        let dirs = self.cx(self.server.base_url()).dirs().clone();
        ManagedHarnesses::new(&dirs)
            .installed(
                HarnessKind::Antigravity,
                &v(version),
                "antigravity",
                platform,
            )
            .is_some()
    }
}

/// The update server's manifest name of `platform`'s build, this machine's when `None`.
fn manifest_name(platform: Option<Platform>) -> String {
    let platform = platform
        .or_else(|| Platform::detect(Path::new("/")))
        .expect("a supported platform");
    ANTIGRAVITY_RELEASES
        .build(platform)
        .expect("a build")
        .name
        .to_owned()
}

/// `version` for `platform`: an archive holding `antigravity`, which prints the version.
fn release(version: &str, platform: Option<Platform>) -> FakeManifestRelease {
    let script = format!("#!/bin/sh\necho {version}\n");
    FakeManifestRelease {
        platform: manifest_name(platform),
        version: version.to_owned(),
        archive: tar_gz(&[TarEntry::File {
            path: "antigravity",
            mode: 0o755,
            bytes: script.as_bytes(),
        }]),
    }
}

fn arm64() -> Platform {
    "linux-arm64".parse().expect("a platform")
}

/// The one step's command of `error`.
fn step(error: &ErrorObject) -> String {
    let [step] = error.remediation.as_slice() else {
        panic!("{error:?}");
    };
    step.command.clone().expect("a command")
}

#[tokio::test]
async fn the_newest_installs_without_a_warning() {
    let f = Fixture::new();
    f.server.add_manifest_release(release("1.5.25", None));

    let document = f.install(None, None).await.expect("install");

    assert_eq!(document.installed[0].version, "1.5.25");
    assert_eq!(document.warnings, Vec::new());
    assert!(f.installed("1.5.25", None));
}

#[tokio::test]
async fn another_version_is_not_offered_and_the_step_installs_the_newest() {
    let f = Fixture::new();
    f.server.add_manifest_release(release("1.5.25", None));

    let error = f
        .install(Some("1.5.24"), None)
        .await
        .expect_err("not offered");

    assert_eq!(error.code, ErrorCode::HarnessDownloadFailed, "{error:?}");
    assert!(error.message.contains("1.5.25"), "{}", error.message);
    assert_eq!(step(&error), "pandra harness install antigravity");
    assert!(!f.installed("1.5.24", None));
    f.run(&step(&error));
    assert!(f.installed("1.5.25", None));
}

#[tokio::test]
async fn another_platform_s_step_keeps_its_platform() {
    let f = Fixture::new();
    f.server
        .add_manifest_release(release("1.5.25", Some(arm64())));

    let error = f
        .install(Some("1.5.24"), Some(arm64()))
        .await
        .expect_err("not offered");

    assert_eq!(error.code, ErrorCode::HarnessDownloadFailed, "{error:?}");
    assert_eq!(
        step(&error),
        "pandra harness install antigravity --platform linux-arm64"
    );
    f.run(&step(&error));
    assert!(f.installed("1.5.25", Some(arm64())));
}

#[tokio::test]
async fn an_archive_on_another_host_is_refused_before_it_is_fetched() {
    let f = Fixture::new();
    f.server.add_manifest_release(release("1.5.25", None));
    // The manifest names its archive under `https://localhost:PORT`; the hosts are the same
    // server by its address, so the archive's URL lies outside them.
    let port = f
        .server
        .base_url()
        .rsplit_once(':')
        .expect("a port")
        .1
        .to_owned();
    let cx = f.cx(format!("https://127.0.0.1:{port}"));

    let error = harness_install(
        &cx,
        &InstallRequest {
            targets: vec![HarnessTarget {
                kind: HarnessKind::Antigravity,
                version: None,
            }],
            platform: None,
        },
    )
    .await
    .expect_err("refused")
    .to_error_object();

    assert_eq!(
        error.code,
        ErrorCode::HarnessVerificationFailed,
        "{error:?}"
    );
    assert_eq!(
        f.server.requests(),
        [
            format!("manifests/{}.json", manifest_name(None)),
            format!("manifests/{}.json", manifest_name(None)),
        ]
    );
}
