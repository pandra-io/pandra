//! The latest release of a `PyPI` project.

use pandra_package::is_pep440;
use serde_json::Value;

use super::{PackageError, PackageLookup};
use pandra_package::percent_encode;

/// The most a project's JSON document may take.
const MAX_PYPI_DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;

impl PackageLookup<'_> {
    /// `PyPI`'s own latest release of `project`, which must be a final release in PEP 440's
    /// canonical spelling.
    ///
    /// # Errors
    ///
    /// Every [`PackageError`].
    pub async fn pypi_latest(&self, project: &str) -> Result<String, PackageError> {
        // `PyPI` redirects a name that is not normalized, and `send` follows no redirect.
        let url = format!(
            "{}/pypi/{}/json",
            self.pypi_base,
            percent_encode(&normalize(project))
        );
        let document = self
            .get(&url, "application/json", MAX_PYPI_DOCUMENT_BYTES, project)
            .await?;
        let version = document
            .get("info")
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str)
            .ok_or_else(|| PackageError::Body {
                reason: "no info.version".to_owned(),
            })?;
        // In the canonical spelling, these letters appear only in a pre-release or a development
        // release.
        let prerelease = ["a", "b", "rc", "dev"]
            .iter()
            .any(|label| version.contains(label));
        if !is_pep440(version) || prerelease {
            return Err(PackageError::NoVersion {
                name: project.to_owned(),
                reason: "the latest release is not a final version",
            });
        }
        Ok(version.to_owned())
    }
}

/// The project name as PEP 503 normalizes it: lower case, each run of `-`, `_`, and `.` one `-`.
fn normalize(project: &str) -> String {
    let mut out = String::with_capacity(project.len());
    for c in project.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}
