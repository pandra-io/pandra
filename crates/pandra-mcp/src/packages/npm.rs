//! The `latest` tag of an npm package.

use pandra_package::is_npm_version;
use serde_json::Value;

use super::{PackageError, PackageLookup};
use pandra_package::percent_encode;

/// The most an abbreviated package document may take.
const MAX_NPM_DOCUMENT_BYTES: u64 = 1024 * 1024;

impl PackageLookup<'_> {
    /// The version npm's `latest` tag points at, which must be an exact version npm reads as
    /// one.
    ///
    /// # Errors
    ///
    /// Every [`PackageError`].
    pub async fn npm_latest(&self, name: &str) -> Result<String, PackageError> {
        // No npm package has such a name, and as a path segment a URL parser would remove it.
        if matches!(name, "" | "." | "..") {
            return Err(PackageError::InvalidName {
                name: name.to_owned(),
            });
        }
        // A scoped name keeps its `@`, and its `/` is encoded, so it stays one path segment.
        let encoded = match name.strip_prefix('@') {
            Some(scoped) => format!("@{}", percent_encode(scoped)),
            None => percent_encode(name),
        };
        let url = format!("{}/{encoded}", self.npm_base);
        let document = self
            .get(
                &url,
                "application/vnd.npm.install-v1+json",
                MAX_NPM_DOCUMENT_BYTES,
                name,
            )
            .await?;
        let latest = document
            .get("dist-tags")
            .and_then(|tags| tags.get("latest"))
            .and_then(Value::as_str)
            .ok_or_else(|| PackageError::Body {
                reason: "no dist-tags.latest".to_owned(),
            })?;
        if !is_npm_version(latest) {
            return Err(PackageError::NoVersion {
                name: name.to_owned(),
                reason: "the latest tag is not an exact version",
            });
        }
        Ok(latest.to_owned())
    }
}
