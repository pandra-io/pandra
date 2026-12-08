//! The pinned fnox on disk: downloaded once, checked against its built-in digest, taken from its
//! archive, and written whole.

use std::io::{self, Read as _};
use std::path::PathBuf;

use pandra_fs::{CancelToken, Dirs, EnvVars, NetworkMode, write_atomic};
use pandra_http::{
    ArtifactDigest, DownloadRequest, HttpClient, HttpError, NetPolicy, RetryPolicy, TimeoutPolicy,
};

use crate::error::SecretError;
use crate::fnox::pin::{FNOX_VERSION, asset_for_host, download_url};
use crate::fnox::run::unavailable;
use crate::fnox::{FnoxStore, fnox_tool_name};

/// The largest archive accepted: the download's `max_bytes`.
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

/// The name of the binary inside the archive and on disk.
const BINARY: &str = "fnox";

/// What installing the pinned fnox needs.
#[derive(Debug)]
pub(crate) struct FnoxInstall<'a> {
    /// Pandra's directories; the binary goes under the data directory.
    pub(crate) dirs: &'a Dirs,
    /// The context's snapshot, for the network policy.
    pub(crate) env: &'a EnvVars,
    /// Whether a download may happen.
    pub(crate) network: NetworkMode,
    /// Stops a download.
    pub(crate) cancel: &'a CancelToken,
}

impl FnoxInstall<'_> {
    /// Where the pinned binary is: `<data>/tools/fnox/<FNOX_VERSION>/fnox`.
    pub(crate) fn binary(&self) -> PathBuf {
        self.version_dir().join(BINARY)
    }

    /// `<data>/tools/fnox/<FNOX_VERSION>`.
    fn version_dir(&self) -> PathBuf {
        self.dirs.data_dir().join("tools/fnox").join(FNOX_VERSION)
    }

    /// `<data>/tools/fnox/<FNOX_VERSION>/fnox`, downloading and verifying it when missing.
    /// Two first uses at once both download, and one complete file wins.
    pub(crate) async fn ensure(&self, kind: FnoxStore) -> Result<PathBuf, SecretError> {
        let dir = self.version_dir();
        let bin = dir.join(BINARY);
        if bin.is_file() {
            return Ok(bin);
        }
        let tool = fnox_tool_name(kind);
        if self.network == NetworkMode::Offline {
            return Err(SecretError::Offline {
                kind: kind.kind(),
                what: tool.to_owned(),
            });
        }
        let unavailable = |reason: String| unavailable(kind, reason);
        let Some(asset) = asset_for_host() else {
            return Err(unavailable(format!(
                "{tool} is not available for this platform"
            )));
        };
        let failed = |error: HttpError| match error {
            HttpError::Cancelled => SecretError::Cancelled,
            error => unavailable(format!("{tool} could not be downloaded: {error}")),
        };
        // The network policy reads the trust store, so it is built only when a download is needed.
        let policy = NetPolicy::from_env(self.env, self.network).map_err(failed)?;
        let url = download_url(asset);
        let download = HttpClient::new(&policy, TimeoutPolicy::default(), RetryPolicy::default())
            .map_err(failed)?
            .download(
                &DownloadRequest {
                    url: &url,
                    max_bytes: MAX_ARCHIVE_BYTES,
                    expected: Some(ArtifactDigest::Sha256(asset.sha256_bytes())),
                    netrc: None,
                },
                self.cancel,
            )
            .await
            .map_err(failed)?;
        let not_usable = |what: &dyn std::fmt::Display| {
            unavailable(format!(
                "the downloaded archive of {tool} is not usable: {what}"
            ))
        };
        let bytes = extract_fnox(&download.bytes)
            .map_err(|error| not_usable(&error))?
            .ok_or_else(|| not_usable(&"no binary inside"))?;
        let not_written = |error: &dyn std::fmt::Display| {
            unavailable(format!("{tool} could not be installed: {error}"))
        };
        pandra_fs::create_private_dirs(&dir).map_err(|e| not_written(&e))?;
        // A reader sees the whole binary or none: the staging file is renamed in the same directory.
        write_atomic(&bin, &bytes, 0o755).map_err(|e| not_written(&e))?;
        Ok(bin)
    }
}

/// The first regular member whose file name is `fnox`, or `None`; links are not files. Nothing is
/// unpacked to disk.
pub(crate) fn extract_fnox(archive_gz: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive_gz));
    archive.set_preserve_permissions(false);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let is_binary = entry.header().entry_type().is_file()
            && entry.path()?.file_name().is_some_and(|name| name == BINARY);
        if is_binary {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use pandra_test_support::TempDir;

    use super::*;

    enum Member<'a> {
        File(&'a str, &'a [u8]),
        Symlink(&'a str),
    }

    fn archive(members: &[Member<'_>]) -> Vec<u8> {
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        for member in members {
            let mut header = tar::Header::new_gnu();
            match member {
                Member::File(path, bytes) => {
                    header.set_size(u64::try_from(bytes.len()).unwrap());
                    header.set_mode(0o755);
                    header.set_entry_type(tar::EntryType::Regular);
                    builder.append_data(&mut header, path, *bytes).unwrap();
                }
                Member::Symlink(path) => {
                    header.set_size(0);
                    header.set_entry_type(tar::EntryType::Symlink);
                    builder
                        .append_link(&mut header, path, "/usr/bin/true")
                        .unwrap();
                }
            }
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extract_takes_the_fnox_member() {
        let bytes = extract_fnox(&archive(&[Member::File("fnox", b"bin")]))
            .unwrap()
            .unwrap();
        assert_eq!(bytes, b"bin");
        let bytes = extract_fnox(&archive(&[
            Member::File("README.md", b"readme"),
            Member::File("fnox-aarch64-apple-darwin/fnox", b"nested"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(bytes, b"nested");
        assert_eq!(extract_fnox(&archive(&[])).unwrap(), None);
        assert_eq!(
            extract_fnox(&archive(&[Member::Symlink("fnox")])).unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn ensure_reuses_and_reports_offline() {
        let dir = TempDir::new();
        let env = EnvVars::from_vars([
            (OsString::from("HOME"), dir.path().as_os_str().to_owned()),
            (
                OsString::from("XDG_DATA_HOME"),
                dir.path().join("data").into_os_string(),
            ),
        ]);
        let dirs = Dirs::from_env(&env).unwrap();
        let cancel = CancelToken::new();
        let install = FnoxInstall {
            dirs: &dirs,
            env: &env,
            network: NetworkMode::Offline,
            cancel: &cancel,
        };

        let error = install.ensure(FnoxStore::OnePassword).await.unwrap_err();
        assert!(
            matches!(&error, SecretError::Offline { kind: crate::source::StoreKind::OnePassword, what }
                if what == "the tool that reads 1Password" && !what.contains("fnox")),
            "{error:?}"
        );

        let bin = dirs.data_dir().join("tools/fnox/1.48.0/fnox");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(install.ensure(FnoxStore::OnePassword).await.unwrap(), bin);
    }
}
