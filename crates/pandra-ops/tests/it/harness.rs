//! `pandra harness`: installing managed versions from a fake release bucket, and the commands
//! that pin, list, and remove them.

use std::fs::{self};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use pandra_harness::managed::{ManagedHarnesses, ReleaseVersion, release_version};
use pandra_ops::testing::ContextBuilder;
use pandra_ops::{
    Context, ContextOptions, HarnessTarget, InstallRequest, OpError, harness_install,
};
use pandra_protocol::{
    HarnessInstallDocument, HarnessKind, HarnessListDocument, InUse, InstallationSource,
};
use pandra_test_support::{
    FakeGithubRelease, FakeRelease, FakeReleaseServer, TarEntry, TempDir, hermetic_env, tar_gz,
};

mod antigravity;
mod install;
mod login;
mod ls;
mod other_harnesses;
mod pin;

fn release(version: &str, binary: Vec<u8>) -> FakeRelease {
    FakeRelease::everywhere(version, binary)
}

fn script_release(version: &str) -> FakeRelease {
    release(version, FakeReleaseServer::script_binary(version))
}

/// A home, an empty `bin` for `PATH`, a configuration file, and a fake release bucket.
struct Fixture {
    temp: TempDir,
    server: FakeReleaseServer,
}

impl Fixture {
    fn new(releases: Vec<FakeRelease>) -> Self {
        let temp = TempDir::new();
        fs::create_dir(temp.path().join("bin")).expect("create bin");
        fs::write(temp.path().join("config.toml"), "").expect("write the configuration");
        let server = FakeReleaseServer::start("2.1.311", releases);
        Self { temp, server }
    }

    fn cx(&self, options: ContextOptions) -> Context {
        ContextBuilder::new(self.temp.path())
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .var("SSL_CERT_FILE", self.server.ca_file())
            .options(ContextOptions {
                config_file: Some(self.temp.path().join("config.toml")),
                harness_releases_base: Some(self.server.base_url()),
                ..options
            })
            .build()
            .expect("HOME is set")
    }

    /// [`Fixture::online`] with `file` as its configuration file.
    fn cx_with_file(&self, file: &Path) -> Context {
        ContextBuilder::new(self.temp.path())
            .vars(hermetic_env(self.temp.path()))
            .var("PATH", self.temp.path().join("bin"))
            .options(ContextOptions {
                config_file: Some(file.to_path_buf()),
                ..ContextOptions::default()
            })
            .build()
            .expect("HOME is set")
    }

    fn online(&self) -> Context {
        self.cx(ContextOptions::default())
    }

    fn config(&self, text: &str) {
        fs::write(self.temp.path().join("config.toml"), text).expect("write the configuration");
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("home/.local/share/pandra")
    }

    fn installed(&self, version: &str) -> bool {
        let dirs = self.online().dirs().clone();
        ManagedHarnesses::new(&dirs)
            .installed(HarnessKind::ClaudeCode, &v(version), "claude", None)
            .is_some()
    }

    /// The staging directories left under `<data>/tmp/`.
    fn staging(&self) -> Vec<String> {
        names(&self.data().join("tmp"))
            .into_iter()
            .filter(|name| name.starts_with("harness-"))
            .collect()
    }

    async fn install(
        &self,
        cx: &Context,
        targets: Vec<HarnessTarget>,
    ) -> Result<HarnessInstallDocument, OpError> {
        harness_install(
            cx,
            &InstallRequest {
                targets,
                platform: None,
            },
        )
        .await
    }
}

fn v(text: &str) -> ReleaseVersion {
    release_version(text).expect("a release")
}

fn claude(version: Option<&str>) -> Vec<HarnessTarget> {
    vec![HarnessTarget {
        kind: HarnessKind::ClaudeCode,
        version: version.map(v),
    }]
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).map_or_default(|entries| {
        entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    });
    names.sort();
    names
}

/// The commands of a warning's steps, as the CLI prints them.
fn commands(issue: &pandra_protocol::Issue) -> Vec<String> {
    issue.details.as_ref().expect("details")["remediation"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| step["command"].as_str().expect("a command").to_owned())
        .collect()
}

fn read_config(f: &Fixture) -> String {
    fs::read_to_string(f.temp.path().join("config.toml")).expect("read the configuration")
}

/// The bucket's name of this machine's build.
fn platform() -> &'static str {
    use pandra_harness::managed::Platform;
    let platform = Platform::detect(Path::new("/")).expect("a supported platform");
    pandra_harness_claude::release::build(platform)
        .expect("a build")
        .name
}

/// A program `claude` in `dir` that prints `output` for `--version` and exits with `status`.
fn script(dir: &Path, output: &str, status: i32) {
    let path = dir.join("claude");
    fs::write(
        &path,
        format!("#!/bin/sh\necho '{output}'\nexit {status}\n"),
    )
    .expect("write");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// What a row of `harness list` says: harness, version, source, path, supported, in use.
type Listed<'a> = (
    HarnessKind,
    Option<&'a str>,
    InstallationSource,
    &'a str,
    bool,
    InUse,
);

/// The rows of `document`.
fn listed(document: &HarnessListDocument) -> Vec<Listed<'_>> {
    document
        .harnesses
        .iter()
        .map(|entry| {
            (
                entry.harness,
                entry.version.as_deref(),
                entry.source,
                entry.path.as_str(),
                entry.support.supported,
                entry.in_use,
            )
        })
        .collect()
}

/// The target of Codex's package for this machine, as its release names it.
fn codex_target() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" if cfg!(target_os = "macos") => "aarch64-apple-darwin",
        _ if cfg!(target_os = "macos") => "x86_64-apple-darwin",
        "aarch64" => "aarch64-unknown-linux-musl",
        _ => "x86_64-unknown-linux-musl",
    }
}

/// The `codex-package.json` of `version` for this machine.
fn codex_package_json(version: &str) -> String {
    format!(
        r#"{{"layoutVersion":1,"version":"{version}","target":"{}","variant":"codex","entrypoint":"bin/codex"}}"#,
        codex_target()
    )
}

/// A Codex release of `version` on the fake GitHub, with this machine's package (whose
/// description is `package_json`) and its checksum file.
fn codex_release(version: &str, package_json: &str) -> FakeGithubRelease {
    let program = format!("#!/bin/sh\necho 'codex-cli {version}'\n");
    let package = tar_gz(&[
        TarEntry::File {
            path: "codex-package.json",
            mode: 0o644,
            bytes: package_json.as_bytes(),
        },
        TarEntry::File {
            path: "bin/codex",
            mode: 0o755,
            bytes: program.as_bytes(),
        },
        TarEntry::File {
            path: "bin/codex-code-mode-host",
            mode: 0o755,
            bytes: b"#!/bin/sh\n",
        },
        TarEntry::File {
            path: "codex-path/rg",
            mode: 0o755,
            bytes: b"#!/bin/sh\n",
        },
    ]);
    FakeGithubRelease {
        repo: "openai/codex".to_owned(),
        tag: format!("rust-v{version}"),
        assets: vec![(format!("codex-package-{}.tar.gz", codex_target()), package)],
    }
    .with_sums("codex-package_SHA256SUMS")
}

fn codex(version: &str) -> Vec<HarnessTarget> {
    vec![HarnessTarget {
        kind: HarnessKind::Codex,
        version: Some(v(version)),
    }]
}
