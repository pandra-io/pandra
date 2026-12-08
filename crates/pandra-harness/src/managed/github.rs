//! What vendors that publish their releases on GitHub share: GitHub's hosts, the newest stable
//! version from the API's `releases/latest` answer, where a release's assets are, and an asset's
//! digest from the release's checksum file.

use pandra_http::ArtifactDigest;
use pandra_package::{Digest, Untrusted};

use super::{Expected, ReleaseHosts, ReleaseVersion, release_version};

/// GitHub's API, where the newest release is read.
const API: &str = "https://api.github.com";

/// GitHub, where release assets are downloaded.
const DOWNLOADS: &str = "https://github.com";

/// The largest `releases/latest` answer read: the release's notes make it a few kilobytes.
pub const MAX_LATEST_BYTES: u64 = 1024 * 1024;

/// The largest checksum file read: one line per asset of a release, a few dozen.
pub const MAX_SUMS_BYTES: u64 = 64 * 1024;

/// GitHub's official hosts.
#[must_use]
pub fn hosts() -> ReleaseHosts {
    ReleaseHosts {
        api: API.to_owned(),
        downloads: DOWNLOADS.to_owned(),
    }
}

/// The URL of the newest release of the repository `repo` (`owner/name`) on `hosts`' API.
#[must_use]
pub fn latest_url(hosts: &ReleaseHosts, repo: &str) -> String {
    format!("{}/repos/{repo}/releases/latest", hosts.api)
}

/// The URL under `downloads` that the assets of `repo`'s release tagged `prefix` and `version`
/// are below.
#[must_use]
pub fn download_base(
    downloads: &str,
    repo: &str,
    prefix: &str,
    version: &ReleaseVersion,
) -> String {
    format!(
        "{downloads}/{repo}/releases/download/{prefix}{}",
        version.as_str()
    )
}

/// The version of a `releases/latest` answer: its `tag_name` without `prefix`.
///
/// # Errors
///
/// Why the body is refused, for a message: over [`MAX_LATEST_BYTES`], not a JSON object with a
/// string `tag_name`, or a tag that is not `prefix` followed by `MAJOR.MINOR.PATCH`.
pub fn latest_tag(body: &[u8], prefix: &str) -> Result<ReleaseVersion, String> {
    if u64::try_from(body.len()).map_or(true, |len| len > MAX_LATEST_BYTES) {
        return Err(format!(
            "the newest release's answer is larger than {MAX_LATEST_BYTES} bytes"
        ));
    }
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| "the newest release's answer is not JSON".to_owned())?;
    let tag = value["tag_name"]
        .as_str()
        .ok_or_else(|| "the newest release's answer has no tag_name".to_owned())?;
    tag.strip_prefix(prefix)
        .and_then(|version| release_version(version).ok())
        .ok_or_else(|| {
            format!(
                "the newest release's tag {} is not {prefix}MAJOR.MINOR.PATCH",
                Untrusted(tag)
            )
        })
}

/// What the checksum file `sums` says about `asset`: its SHA-256, and no size. The file is in the
/// form `sha256sum` writes: one `<64 hex digits>  <name>` line per file, a `*` before the name for
/// binary mode.
///
/// # Errors
///
/// Why no digest is found, naming `asset`: the file is not UTF-8, has no line for it, or its line
/// holds no valid digest.
pub fn expected(sums: &[u8], asset: &str) -> Result<Expected, String> {
    let text =
        std::str::from_utf8(sums).map_err(|_| "the checksum file is not UTF-8".to_owned())?;
    let line = text
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(_, name)| {
            let name = name.strip_prefix(' ').or_else(|| name.strip_prefix('*'));
            name == Some(asset)
        })
        .ok_or_else(|| format!("the checksum file has no line for {asset}"))?;
    let digest: Digest = format!("sha256:{}", line.0)
        .parse()
        .map_err(|_| format!("the checksum file's line for {asset} holds no SHA-256"))?;
    Ok(Expected {
        digest: ArtifactDigest::Sha256(*digest.as_bytes()),
        size: None,
        artifact_url: None,
    })
}
