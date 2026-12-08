//! The package file: an OCI image layout holding one package, archived with the rules of
//! specification section 8 (specification section 10).

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use crate::archive::{ArchiveError, Limits};
use crate::digest::Digest;
use crate::display::Untrusted;
use crate::jcs::{JcsError, MAX_JSON_BYTES, parse_canonical, to_canonical_vec};
use crate::mcp::is_oci_tag;
use crate::oci::{
    MANIFEST_MEDIA_TYPE, MAX_OCI_MANIFEST_BYTES, OciArtifact, OciError, parse_manifest, verify,
};
use crate::package::Package;
use crate::path::PackagePath;
use crate::tree::{File, FileMode, Tree};

/// The exact content of the `oci-layout` file.
const OCI_LAYOUT: &str = r#"{"imageLayoutVersion":"1.0.0"}"#;
/// The media type of `index.json`.
const INDEX_MEDIA_TYPE: &str = "application/vnd.oci.image.index.v1+json";
/// The annotation that carries the tag of a package file.
const REF_NAME: &str = "org.opencontainers.image.ref.name";
/// The most entries of a package file: two directories, three blobs, `index.json`, `oci-layout`.
const ENTRIES: usize = 7;
/// Room for the headers and padding of the seven entries, beyond the blobs themselves.
const HEADROOM: u64 = 16 * 1024;
/// The most bytes of the JSON documents of a package file: the OCI manifest, the config, and
/// `index.json`.
const JSON_BUDGET: usize = MAX_OCI_MANIFEST_BYTES + 2 * MAX_JSON_BYTES;

/// Why a package file could not be written or was rejected.
#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    /// The tag is not a valid OCI tag.
    #[error(
        "\"{}\" is not a valid tag: use 1 to 128 characters from [A-Za-z0-9_.-], not starting with `.` or `-`",
        Untrusted(.tag)
    )]
    Tag {
        /// The tag.
        tag: String,
    },
    /// The outer archive is not a canonical archive within the limits.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// An entry the layout requires is missing.
    #[error("the package file has no `{path}`")]
    Missing {
        /// The path of the entry.
        path: String,
    },
    /// `oci-layout` is not exactly `{"imageLayoutVersion":"1.0.0"}`.
    #[error("`oci-layout` is not exactly {OCI_LAYOUT}")]
    LayoutFile,
    /// `index.json` is longer than [`MAX_JSON_BYTES`].
    #[error("`index.json` is {len} bytes, more than the {max} allowed")]
    IndexTooLarge {
        /// The length of `index.json`.
        len: usize,
        /// The most bytes allowed.
        max: usize,
    },
    /// `index.json` is not the index of a package file.
    #[error("`index.json` is invalid: {}", Untrusted(.0))]
    Index(String),
    /// The package inside is invalid.
    #[error(transparent)]
    Oci(#[from] OciError),
    /// The bytes differ from the package file a producer writes for this package and tag.
    #[error("the package file differs from the canonical package file for its package")]
    NotCanonical,
}

impl From<JcsError> for LayoutError {
    fn from(error: JcsError) -> Self {
        Self::Index(error.to_string())
    }
}

/// A package file read and verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageFile {
    /// The OCI form of the package.
    pub artifact: OciArtifact,
    /// The package.
    pub package: Package,
    /// The tag the file was written with, if any.
    pub tag: Option<String>,
}

/// The index as read; fields beyond these are left to the final comparison.
#[derive(Deserialize)]
struct Index {
    manifests: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    digest: Digest,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

fn blob_path(digest: &Digest) -> PackagePath {
    PackagePath::try_new(&format!("blobs/sha256/{}", digest.hex())).expect("a blob path is valid")
}

fn path(name: &str) -> PackagePath {
    PackagePath::try_new(name).expect("a layout path is valid")
}

/// Writes `artifact` as a package file (`.agent.tar`), with `tag` as the only variation.
///
/// # Errors
///
/// Returns [`LayoutError::Tag`] when `tag` is not a valid OCI tag.
///
/// # Panics
///
/// Never in practice: every path and document is built from fixed names and digests.
pub fn write_package_file(
    artifact: &OciArtifact,
    tag: Option<&str>,
) -> Result<Vec<u8>, LayoutError> {
    if let Some(tag) = tag.filter(|tag| !is_oci_tag(tag)) {
        return Err(LayoutError::Tag { tag: tag.into() });
    }
    let manifest = artifact.manifest_bytes();
    let mut descriptor = json!({
        "digest": artifact.digest(),
        "mediaType": MANIFEST_MEDIA_TYPE,
        "size": manifest.len(),
    });
    if let Some(tag) = tag {
        descriptor["annotations"] = json!({ REF_NAME: tag });
    }
    let index = to_canonical_vec(&json!({
        "manifests": [descriptor],
        "mediaType": INDEX_MEDIA_TYPE,
        "schemaVersion": 2,
    }))
    .expect("a json value serializes");

    let mut tree = Tree::new();
    tree.insert_dir(path("blobs/sha256")).expect("fresh tree");
    let blobs = [manifest, artifact.config(), artifact.layer()];
    let files = blobs
        .map(|blob| (blob_path(&Digest::sha256(blob)), blob))
        .into_iter()
        .chain([
            (path("index.json"), index.as_slice()),
            (path("oci-layout"), OCI_LAYOUT.as_bytes()),
        ]);
    for (path, contents) in files {
        tree.insert_file(path, contents.to_vec(), FileMode::Regular)
            .expect("the manifest, config, and layer differ, so their paths are distinct");
    }
    Ok(tree.to_archive())
}

/// Finds the blob named `digest`. Its contents are not hashed here: [`verify`] hashes the config
/// and the layer, and the final comparison rejects a manifest blob that differs from the one
/// written for the package.
fn blob<'a>(tree: &'a Tree, digest: &Digest) -> Result<&'a [u8], LayoutError> {
    file(tree, blob_path(digest).as_str())
}

fn file<'a>(tree: &'a Tree, name: &str) -> Result<&'a [u8], LayoutError> {
    tree.file(name)
        .map(File::contents)
        .ok_or_else(|| LayoutError::Missing { path: name.into() })
}

/// The most bytes a package file read under `limits` can have: `limits.max_bytes` plus room for
/// the OCI manifest, the config, `index.json`, and the archive's headers. [`read_package_file`]
/// rejects a longer file, so a caller can refuse one from its size before reading it.
///
/// # Panics
///
/// Never in practice: the size budget fits in 64 bits.
pub fn max_package_file_bytes(limits: &Limits) -> u64 {
    let json_budget = u64::try_from(JSON_BUDGET).expect("the budget fits in 64 bits");
    limits
        .max_bytes
        .saturating_add(json_budget)
        .saturating_add(HEADROOM)
}

/// Reads and verifies a package file from an untrusted source.
///
/// The outer archive is read with at most seven entries and `limits.max_bytes` plus room for the
/// OCI manifest, the config, `index.json`, and the headers, so every package accepted under
/// `limits` can also be exported and loaded under them; the package inside is verified under
/// `limits` itself.
/// The last check compares `bytes` with [`write_package_file`] for the package and tag found,
/// which rejects every other difference: index fields, annotations, directory entries, modes,
/// and order. Peak memory is a small multiple of `limits.max_bytes`: the input, the outer tree,
/// the package inside, and the rewrite for the final comparison.
///
/// # Errors
///
/// Returns the [`LayoutError`] of the first check that fails.
///
/// # Panics
///
/// Never in practice: the size budget fits in 64 bits.
pub fn read_package_file(bytes: &[u8], limits: &Limits) -> Result<PackageFile, LayoutError> {
    let outer = Limits {
        max_entries: ENTRIES,
        max_bytes: max_package_file_bytes(limits),
    };
    let tree = Tree::from_archive(bytes, &outer)?;
    if file(&tree, "oci-layout")? != OCI_LAYOUT.as_bytes() {
        return Err(LayoutError::LayoutFile);
    }
    let index_bytes = file(&tree, "index.json")?;
    if index_bytes.len() > MAX_JSON_BYTES {
        return Err(LayoutError::IndexTooLarge {
            len: index_bytes.len(),
            max: MAX_JSON_BYTES,
        });
    }
    let index: Index = serde_json::from_value(parse_canonical(index_bytes)?)
        .map_err(|e| LayoutError::Index(e.to_string()))?;
    let [entry] = <[Entry; 1]>::try_from(index.manifests).map_err(|m| {
        LayoutError::Index(format!("expected exactly one manifest, found {}", m.len()))
    })?;
    let tag = entry.annotations.get(REF_NAME).cloned();
    if let Some(tag) = tag.as_deref().filter(|tag| !is_oci_tag(tag)) {
        return Err(LayoutError::Tag { tag: tag.into() });
    }

    let manifest_bytes = blob(&tree, &entry.digest)?;
    let manifest = parse_manifest(manifest_bytes)?;
    let config = blob(&tree, &manifest.config.digest)?;
    let layer = blob(&tree, &manifest.layer.digest)?;
    let (artifact, package) = verify(manifest_bytes, config, layer, limits)?;

    if write_package_file(&artifact, tag.as_deref())? != bytes {
        return Err(LayoutError::NotCanonical);
    }
    Ok(PackageFile {
        artifact,
        package,
        tag,
    })
}
