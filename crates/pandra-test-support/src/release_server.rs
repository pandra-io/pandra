//! Harness vendors' release stores on one TLS test server, which tests name as every vendor's
//! hosts: Claude Code's bucket (`claude-code-releases/stable`, `<v>/manifest.json`, and
//! `<v>/<platform>/claude`, with manifests that carry the keys of the real one recorded in
//! `pandra-harness-claude/tests/releases/`), GitHub's shape for vendors that publish there
//! (`repos/<owner>/<repo>/releases/latest` and `<owner>/<repo>/releases/download/<tag>/<asset>`),
//! and Antigravity CLI's update server (`manifests/<platform>.json`, naming an archive under
//! `antigravity-public/antigravity-cli/`).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use pandra_package::Digest;

use crate::{HttpRequest, HttpResponse, TlsServer};

/// The path Claude Code's routes are under, as on the real bucket.
const PREFIX: &str = "/claude-code-releases";

/// The body the real bucket sends for a missing key.
const NO_SUCH_KEY: &str = "<?xml version='1.0' encoding='UTF-8'?><Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>";

/// One release the fake bucket serves.
#[derive(Debug, Clone)]
pub struct FakeRelease {
    /// The version, such as `2.1.311`.
    pub version: String,
    /// The platforms it has a build for, such as `linux-x64`.
    pub platforms: Vec<String>,
    /// The binary every platform's build serves.
    pub binary: Vec<u8>,
}

/// Every platform name Claude Code's bucket uses.
const PLATFORMS: [&str; 6] = [
    "darwin-arm64",
    "darwin-x64",
    "linux-x64",
    "linux-arm64",
    "linux-x64-musl",
    "linux-arm64-musl",
];

impl FakeRelease {
    /// `version` with `binary` for every platform, so the machine running the test finds its
    /// build.
    pub fn everywhere(version: &str, binary: Vec<u8>) -> FakeRelease {
        FakeRelease {
            version: version.to_owned(),
            platforms: PLATFORMS.iter().map(|&p| p.to_owned()).collect(),
            binary,
        }
    }
}

/// One release a vendor publishes on GitHub, as the fake serves it.
#[derive(Debug, Clone)]
pub struct FakeGithubRelease {
    /// `<owner>/<repo>`, such as `openai/codex`.
    pub repo: String,
    /// The tag, such as `rust-v0.167.1`.
    pub tag: String,
    /// The assets by name.
    pub assets: Vec<(String, Vec<u8>)>,
}

impl FakeGithubRelease {
    /// Adds an asset `name` listing every asset so far in `sha256sum`'s form.
    #[must_use]
    pub fn with_sums(mut self, name: &str) -> FakeGithubRelease {
        let mut sums = String::new();
        for (asset, bytes) in &self.assets {
            let _ = writeln!(sums, "{}  {asset}", Digest::sha256(bytes).hex());
        }
        self.assets.push((name.to_owned(), sums.into_bytes()));
        self
    }
}

/// One platform's newest release on an update server with a manifest per platform, such as
/// Antigravity CLI's.
#[derive(Debug, Clone)]
pub struct FakeManifestRelease {
    /// The manifest's name, such as `linux_amd64`, served at `manifests/<platform>.json`.
    pub platform: String,
    /// The version the manifest names.
    pub version: String,
    /// The archive the manifest names, with its SHA-512.
    pub archive: Vec<u8>,
}

/// What the knobs changed.
#[derive(Debug, Default)]
struct Flags {
    /// Version served -> version whose manifest is served at its URL.
    replayed: Vec<(String, String)>,
    corrupted: BTreeSet<String>,
    removed: BTreeSet<String>,
    github: Vec<FakeGithubRelease>,
    /// Repository -> the tag `releases/latest` answers.
    github_latest: Vec<(String, String)>,
    /// Path below the base -> body, for the manifests and archives of update servers.
    files: Vec<(String, Vec<u8>)>,
}

/// The state the handler reads per request.
#[derive(Debug)]
struct Bucket {
    stable: String,
    releases: Vec<FakeRelease>,
    flags: Mutex<Flags>,
}

/// Harness vendors' release stores on the TLS test server.
#[derive(Debug)]
pub struct FakeReleaseServer {
    server: TlsServer,
    bucket: Arc<Bucket>,
}

impl FakeReleaseServer {
    /// Starts a bucket whose `stable` pointer names `stable`.
    pub fn start(stable: &str, releases: Vec<FakeRelease>) -> FakeReleaseServer {
        Self::start_observed(stable, releases, |_, _| {})
    }

    /// Like [`start`](Self::start), and calls `observe` with each request and the response it
    /// got, as a server started from a shell logs them.
    pub fn start_observed(
        stable: &str,
        releases: Vec<FakeRelease>,
        observe: impl Fn(&HttpRequest, &HttpResponse) + Send + Sync + 'static,
    ) -> FakeReleaseServer {
        let bucket = Arc::new(Bucket {
            stable: stable.to_owned(),
            releases,
            flags: Mutex::new(Flags::default()),
        });
        let handled = Arc::clone(&bucket);
        let server = TlsServer::start(move |request| {
            let response = handled.answer(request);
            observe(request, &response);
            response
        });
        FakeReleaseServer { server, bucket }
    }

    /// The base URL, which stands for every vendor's hosts.
    pub fn base_url(&self) -> String {
        self.server.url("")
    }

    /// The test certificate authority's PEM file, for `SSL_CERT_FILE`.
    pub fn ca_file(&self) -> PathBuf {
        self.server.ca_file()
    }

    /// The paths requested so far, in order: Claude Code's relative to its bucket
    /// (`2.1.311/manifest.json`), others relative to the base (`repos/openai/codex/releases/latest`).
    pub fn requests(&self) -> Vec<String> {
        self.server
            .requests()
            .into_iter()
            .map(|request| {
                let path = request.path.strip_prefix(PREFIX).unwrap_or(&request.path);
                path.strip_prefix('/').unwrap_or(path).to_owned()
            })
            .collect()
    }

    /// Serves `release` on GitHub's routes.
    pub fn add_github_release(&self, release: FakeGithubRelease) {
        self.bucket.flags().github.push(release);
    }

    /// Makes `releases/latest` of `repo` answer `tag`.
    pub fn set_github_latest(&self, repo: &str, tag: &str) {
        let mut flags = self.bucket.flags();
        flags.github_latest.retain(|(named, _)| named != repo);
        flags.github_latest.push((repo.to_owned(), tag.to_owned()));
    }

    /// Serves `release`'s manifest, which names its archive by a URL on this server, and the
    /// archive; a later release of the same platform replaces the manifest.
    pub fn add_manifest_release(&self, release: FakeManifestRelease) {
        use sha2::Digest as _;
        let archive = format!(
            "antigravity-public/antigravity-cli/{}-1/{}/cli.tar.gz",
            release.version, release.platform
        );
        let sha512 = pandra_fs::to_hex(&sha2::Sha512::digest(&release.archive));
        let manifest = serde_json::json!({
            "version": release.version,
            "url": format!("{}/{archive}", self.base_url()),
            "sha512": sha512,
        });
        let path = format!("manifests/{}.json", release.platform);
        let mut flags = self.bucket.flags();
        flags.files.retain(|(served, _)| *served != path);
        flags.files.push((path, manifest.to_string().into_bytes()));
        flags.files.push((archive, release.archive));
    }

    /// A harness script that prints `<version> (Claude Code)` for `--version`.
    pub fn script_binary(version: &str) -> Vec<u8> {
        format!("#!/bin/sh\ncase \"$1\" in --version) echo \"{version} (Claude Code)\";; esac\n")
            .into_bytes()
    }

    /// Serves the manifest of `manifest_of` at `served_as`'s URL, as a replayed release would.
    pub fn serve_manifest_version(&self, served_as: &str, manifest_of: &str) {
        self.bucket
            .flags()
            .replayed
            .push((served_as.to_owned(), manifest_of.to_owned()));
    }

    /// Serves bytes of the same length whose digest differs from the manifest's for
    /// `platform`'s builds.
    pub fn corrupt_binary(&self, platform: &str) {
        self.bucket.flags().corrupted.insert(platform.to_owned());
    }

    /// Answers 404 for `version`'s manifest, as for a version the bucket does not have.
    pub fn remove_version(&self, version: &str) {
        self.bucket.flags().removed.insert(version.to_owned());
    }
}

impl Bucket {
    fn flags(&self) -> std::sync::MutexGuard<'_, Flags> {
        self.flags.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn release(&self, version: &str) -> Option<&FakeRelease> {
        self.releases
            .iter()
            .find(|release| release.version == version)
    }

    fn answer(&self, request: &HttpRequest) -> HttpResponse {
        let Some(path) = request.path.strip_prefix(PREFIX) else {
            return self.github(&request.path);
        };
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let flags = self.flags();
        match parts.as_slice() {
            ["stable"] => HttpResponse::new(200).body(format!("{}\n", self.stable)),
            [version, "manifest.json"] if !flags.removed.contains(*version) => {
                let manifest_of = flags
                    .replayed
                    .iter()
                    .find(|(served_as, _)| served_as == version)
                    .map_or(*version, |(_, of)| of.as_str());
                match self.release(manifest_of) {
                    Some(release) => HttpResponse::new(200)
                        .header("Content-Type", "application/json")
                        .body(manifest(release)),
                    None => missing(),
                }
            }
            [version, platform, "claude"] => match self.release(version) {
                Some(release) if release.platforms.iter().any(|p| p == platform) => {
                    let mut binary = release.binary.clone();
                    // Same length, other bytes: the digest check, not the size bound, refuses it.
                    if flags.corrupted.contains(*platform)
                        && let Some(last) = binary.last_mut()
                    {
                        *last ^= 1;
                    }
                    HttpResponse::new(200).body(binary)
                }
                _ => missing(),
            },
            _ => missing(),
        }
    }

    fn github(&self, path: &str) -> HttpResponse {
        let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let flags = self.flags();
        if let Some((_, body)) = flags
            .files
            .iter()
            .find(|(served, _)| served == path.trim_start_matches('/'))
        {
            return HttpResponse::new(200).body(body.clone());
        }
        match parts.as_slice() {
            ["repos", owner, repo, "releases", "latest"] => {
                let repo = format!("{owner}/{repo}");
                match flags.github_latest.iter().find(|(named, _)| *named == repo) {
                    Some((_, tag)) => {
                        HttpResponse::json(200, &serde_json::json!({ "tag_name": tag }))
                    }
                    None => github_missing(),
                }
            }
            [owner, repo, "releases", "download", tag, asset] => {
                let repo = format!("{owner}/{repo}");
                flags
                    .github
                    .iter()
                    .filter(|release| release.repo == repo && release.tag == *tag)
                    .flat_map(|release| &release.assets)
                    .find(|(name, _)| name == asset)
                    .map_or_else(github_missing, |(_, bytes)| {
                        HttpResponse::new(200).body(bytes.clone())
                    })
            }
            _ => github_missing(),
        }
    }
}

/// GitHub's answer for a missing release or asset.
fn github_missing() -> HttpResponse {
    HttpResponse::json(
        404,
        &serde_json::json!({"message": "Not Found", "status": "404"}),
    )
}

fn missing() -> HttpResponse {
    HttpResponse::new(404)
        .header("Content-Type", "application/xml; charset=UTF-8")
        .body(NO_SUCH_KEY)
}

/// The manifest of `release`, with the keys of the real one.
fn manifest(release: &FakeRelease) -> Vec<u8> {
    let entry = serde_json::json!({
        "binary": "claude",
        "checksum": Digest::sha256(&release.binary).hex(),
        "size": release.binary.len(),
    });
    let platforms: serde_json::Map<String, serde_json::Value> = release
        .platforms
        .iter()
        .map(|platform| (platform.clone(), entry.clone()))
        .collect();
    let manifest = serde_json::json!({
        "version": release.version,
        "manifestSignatureEnforcement": "flag",
        "commit": "0000000000000000000000000000000000000000",
        "buildDate": "2026-11-12T00:00:00Z",
        "platforms": platforms,
        "sdkCompat": { "testedWrapperVersions": [], "harnessSchema": 1 },
    });
    serde_json::to_vec_pretty(&manifest).expect("a manifest serializes")
}
