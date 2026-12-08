//! The OCI artifact form of a package: an image manifest, a config blob, and one layer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::archive::Limits;
use crate::digest::Digest;
use crate::display::Untrusted;
use crate::jcs::{JcsError, MAX_JSON_BYTES, parse_canonical, to_canonical_vec};
use crate::package::{Package, PackageError};
use crate::uri::{Authority, GIT_PREFIX, HTTPS_PREFIX, SSH_PREFIX, UriHost};

/// The `artifactType` of a package manifest.
pub const ARTIFACT_TYPE: &str = "application/vnd.agentpackage.agent.v1";
/// The media type of the config blob, which holds `agent.json`.
pub const CONFIG_MEDIA_TYPE: &str = "application/vnd.agentpackage.agent.config.v1+json";
/// The media type of the one layer, the content archive.
pub const LAYER_MEDIA_TYPE: &str = "application/vnd.agentpackage.agent.content.v1.tar";
/// The media type of the OCI image manifest.
pub const MANIFEST_MEDIA_TYPE: &str = "application/vnd.oci.image.manifest.v1+json";

/// The most bytes of an OCI manifest: [`MAX_JSON_BYTES`] and 4 KiB more.
///
/// The annotations copy at most `name`, `version`, `description`, `license`, and the source
/// revision, and derive the source annotation from the source URI, which it is never longer than;
/// `agent.json` holds each of these fields once with the same JSON escaping, so their values fit in
/// [`MAX_JSON_BYTES`]; the 4 KiB hold the annotation keys, the descriptors, and the other fields,
/// which take less than 1 KiB. So the manifest of every package whose `agent.json` is accepted fits.
pub const MAX_OCI_MANIFEST_BYTES: usize = MAX_JSON_BYTES + 4 * 1024;

/// The only `schemaVersion` of an OCI image manifest.
const SCHEMA_VERSION: u64 = 2;

const TITLE: &str = "org.opencontainers.image.title";
const VERSION: &str = "org.opencontainers.image.version";
const DESCRIPTION: &str = "org.opencontainers.image.description";
const LICENSES: &str = "org.opencontainers.image.licenses";
const SOURCE: &str = "org.opencontainers.image.source";
const REVISION: &str = "org.opencontainers.image.revision";

/// The suffix a repository path may end with, which a repository URL leaves out.
const GIT_SUFFIX: &str = ".git";
/// The Git hosts whose repository URLs have a known shape, in lowercase, to be compared without
/// regard to ASCII case.
///
/// The source annotation writes their `ssh://` URIs as `https://` repository URLs (specification
/// section 9), and the path of an scp-like address on them starts at the root.
pub const RECOGNIZED_GIT_HOSTS: [&str; 4] =
    ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/// Why an OCI artifact was rejected.
#[derive(Debug, thiserror::Error)]
pub enum OciError {
    /// The manifest is longer than [`MAX_OCI_MANIFEST_BYTES`], or the config than
    /// [`MAX_JSON_BYTES`].
    #[error("{what} is {len} bytes, more than the {max} allowed")]
    TooLarge {
        /// `manifest` or `config`.
        what: &'static str,
        /// The size of the document.
        len: usize,
        /// The most bytes it may have.
        max: usize,
    },
    /// The manifest is not canonical JSON; the reason is the source.
    #[error("manifest is not canonical JSON")]
    Json(#[from] JcsError),
    /// A field has the wrong type or is missing.
    #[error(
        "manifest field `{}` is invalid: {}",
        Untrusted(.path),
        Untrusted(.message)
    )]
    Shape {
        /// The path of the field.
        path: String,
        /// What is wrong with it.
        message: String,
    },
    /// A field has a value that no package manifest has.
    #[error("manifest field `{field}` has an unexpected value")]
    Field {
        /// The field's name.
        field: &'static str,
    },
    /// The manifest does not have exactly one layer.
    #[error("manifest must have exactly one layer, found {found}")]
    LayerCount {
        /// The number of layers.
        found: usize,
    },
    /// A blob is not as long as its descriptor says.
    #[error("the {blob} blob does not match the size in its descriptor")]
    SizeMismatch {
        /// `config` or `layer`.
        blob: &'static str,
    },
    /// A blob does not hash to the digest in its descriptor.
    #[error("the {blob} blob does not match the digest in its descriptor")]
    DigestMismatch {
        /// `config` or `layer`.
        blob: &'static str,
    },
    /// The layer is not a valid package.
    #[error(transparent)]
    Package(#[from] PackageError),
    /// The config blob is not byte-identical to `agent.json` in the layer.
    #[error("the config blob differs from agent.json in the layer")]
    ConfigDiffers,
    /// The manifest differs from the one a conforming producer writes for this package.
    #[error("manifest differs from the manifest derived from the package")]
    NotDerived,
}

/// An OCI descriptor: the three fields a package manifest allows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Descriptor {
    /// The media type of the blob.
    pub media_type: String,
    /// The digest of the blob.
    pub digest: Digest,
    /// The length of the blob in bytes.
    pub size: u64,
}

impl Descriptor {
    fn of(media_type: &str, bytes: &[u8]) -> Self {
        Self {
            media_type: media_type.into(),
            digest: Digest::sha256(bytes),
            size: len(bytes),
        }
    }
}

/// The parts of a package manifest a client needs to fetch its blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciManifest {
    /// The config blob, the bytes of `agent.json`.
    pub config: Descriptor,
    /// The one layer, the content archive.
    pub layer: Descriptor,
}

/// A package as an OCI image: manifest, config blob, and layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciArtifact {
    manifest: Vec<u8>,
    config: Vec<u8>,
    layer: Vec<u8>,
}

impl OciArtifact {
    /// Returns the package digest, the digest of the manifest bytes.
    pub fn digest(&self) -> Digest {
        Digest::sha256(&self.manifest)
    }

    /// Returns the canonical bytes of the OCI manifest.
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.manifest
    }

    /// Returns the config blob, the bytes of `agent.json`.
    pub fn config(&self) -> &[u8] {
        &self.config
    }

    /// Returns the layer, the content archive.
    pub fn layer(&self) -> &[u8] {
        &self.layer
    }
}

impl Package {
    /// Represents the package as an OCI image manifest, config blob, and layer.
    ///
    /// # Panics
    ///
    /// Never in practice: the manifest is built from strings and numbers.
    pub fn to_oci(&self) -> OciArtifact {
        self.oci_with_layer(self.to_archive())
    }

    /// Represents the package as [`Package::to_oci`] does once `check` accepts its archive, which
    /// is written once and hashed only after the check.
    ///
    /// # Errors
    ///
    /// The error of `check`.
    ///
    /// # Panics
    ///
    /// Never in practice: the manifest is built from strings and numbers.
    pub fn to_oci_checked<E>(
        &self,
        check: impl FnOnce(&[u8]) -> Result<(), E>,
    ) -> Result<OciArtifact, E> {
        let layer = self.to_archive();
        check(&layer)?;
        Ok(self.oci_with_layer(layer))
    }

    /// The artifact of this package with `layer`, the bytes of its own archive, as its layer.
    fn oci_with_layer(&self, layer: Vec<u8>) -> OciArtifact {
        let config = self.manifest_bytes().to_vec();
        let mut manifest = json!({
            "schemaVersion": SCHEMA_VERSION,
            "mediaType": MANIFEST_MEDIA_TYPE,
            "artifactType": ARTIFACT_TYPE,
            "config": Descriptor::of(CONFIG_MEDIA_TYPE, &config),
            "layers": [Descriptor::of(LAYER_MEDIA_TYPE, &layer)],
        });
        let annotations = self.annotations();
        if !annotations.is_empty() {
            manifest["annotations"] = json!(annotations);
        }
        OciArtifact {
            manifest: to_canonical_vec(&manifest).expect("a json value serializes"),
            config,
            layer,
        }
    }

    /// Derives the annotations, each set exactly when its source field is present.
    fn annotations(&self) -> BTreeMap<&'static str, String> {
        let manifest = self.manifest();
        let source = manifest
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.source.as_ref());
        let entries = [
            (TITLE, Some(manifest.name.as_str().to_owned())),
            (VERSION, manifest.version.clone()),
            (DESCRIPTION, manifest.description.clone()),
            (LICENSES, manifest.license.clone()),
            (SOURCE, source.map(|s| repository_url(&s.uri))),
            (REVISION, source.map(|s| s.revision.clone())),
        ];
        entries
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?)))
            .collect()
    }
}

/// Returns the repository URL of a provenance source URI, the value of the source annotation.
///
/// Registries link a package to its repository through this annotation, which neither a `git+`
/// URI nor an SSH URL is, so `git+` is removed, an `ssh://` URI on a recognized Git host is written
/// as that repository's `https://` URL, and every other URI is otherwise kept as recorded.
fn repository_url(uri: &str) -> String {
    let url = uri.trim_prefix(GIT_PREFIX);
    url.strip_prefix(SSH_PREFIX)
        .and_then(Authority::split)
        .and_then(|(authority, rest)| {
            let UriHost::Name(host) = authority.host else {
                return None;
            };
            // The host is written as the lowercase recognized name, and a repository URL has no
            // user name, port, query, or fragment.
            let known = RECOGNIZED_GIT_HOSTS
                .iter()
                .find(|known| host.eq_ignore_ascii_case(known))?;
            let path = rest.find(['?', '#']).map_or(rest, |end| &rest[..end]);
            let path = path.trim_suffix(GIT_SUFFIX);
            Some(format!("{HTTPS_PREFIX}{known}{path}"))
        })
        .unwrap_or_else(|| url.to_owned())
}

/// The manifest as read from the registry; other fields, the annotations among them, are left to
/// the final comparison in [`verify`].
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Raw {
    schema_version: u64,
    media_type: String,
    artifact_type: String,
    config: Descriptor,
    layers: Vec<Descriptor>,
}

/// Reads the descriptors of a package manifest, so a client knows which blobs to fetch before
/// fetching them.
///
/// This checks only what makes the bytes a package manifest at all; [`verify`] checks the rest.
/// The descriptor sizes are not bounded here: before fetching, a client checks `config.size`
/// against [`MAX_JSON_BYTES`] and `layer.size` against the [`Limits::max_bytes`] it will verify
/// with, and fetches no more bytes than the size, so that a hostile manifest cannot make it
/// download or allocate without bound.
///
/// # Errors
///
/// Returns an [`OciError`] naming the field when the bytes are not canonical JSON, a field has
/// the wrong type, `schemaVersion`, `mediaType`, or `artifactType` has another value, or the
/// manifest does not have exactly one layer.
pub fn parse_manifest(bytes: &[u8]) -> Result<OciManifest, OciError> {
    if bytes.len() > MAX_OCI_MANIFEST_BYTES {
        return Err(OciError::TooLarge {
            what: "manifest",
            len: bytes.len(),
            max: MAX_OCI_MANIFEST_BYTES,
        });
    }
    let value = parse_canonical(bytes)?;
    let raw: Raw = serde_path_to_error::deserialize(value).map_err(|e| OciError::Shape {
        path: e.path().to_string(),
        message: e.inner().to_string(),
    })?;
    for (field, ok) in [
        ("schemaVersion", raw.schema_version == SCHEMA_VERSION),
        ("mediaType", raw.media_type == MANIFEST_MEDIA_TYPE),
        ("artifactType", raw.artifact_type == ARTIFACT_TYPE),
    ] {
        if !ok {
            return Err(OciError::Field { field });
        }
    }
    let [layer] =
        <[Descriptor; 1]>::try_from(raw.layers).map_err(|layers| OciError::LayerCount {
            found: layers.len(),
        })?;
    Ok(OciManifest {
        config: raw.config,
        layer,
    })
}

/// Returns the length of `bytes` as the unsigned size a descriptor holds.
fn len(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).expect("a length fits in 64 bits")
}

/// Checks a blob against its descriptor.
fn check_blob(blob: &'static str, bytes: &[u8], descriptor: &Descriptor) -> Result<(), OciError> {
    if len(bytes) != descriptor.size {
        return Err(OciError::SizeMismatch { blob });
    }
    if Digest::sha256(bytes) != descriptor.digest {
        return Err(OciError::DigestMismatch { blob });
    }
    Ok(())
}

/// Verifies an artifact fetched from an untrusted registry and returns it with its package.
///
/// The checks run in this order: the JSON sizes, the manifest's shape ([`parse_manifest`]), each
/// blob against its descriptor, the layer as a package, the config against the package's
/// `agent.json`, and last the manifest bytes against the manifest a producer writes for that
/// package. That last comparison rejects extra fields, a `subject`, more layers, other media
/// types, annotations not derived from the manifest, and non-canonical bytes in one step.
///
/// # Errors
///
/// Returns the [`OciError`] of the first check that fails.
pub fn verify(
    manifest_bytes: &[u8],
    config: &[u8],
    layer: &[u8],
    limits: &Limits,
) -> Result<(OciArtifact, Package), OciError> {
    if config.len() > MAX_JSON_BYTES {
        return Err(OciError::TooLarge {
            what: "config",
            len: config.len(),
            max: MAX_JSON_BYTES,
        });
    }
    let manifest = parse_manifest(manifest_bytes)?;
    check_blob("config", config, &manifest.config)?;
    check_blob("layer", layer, &manifest.layer)?;
    let package = Package::from_archive(layer, limits)?;
    if package.manifest_bytes() != config {
        return Err(OciError::ConfigDiffers);
    }
    let artifact = package.to_oci();
    if artifact.manifest_bytes() != manifest_bytes {
        return Err(OciError::NotDerived);
    }
    Ok((artifact, package))
}
