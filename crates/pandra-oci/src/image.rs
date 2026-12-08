//! Container images: an index or a manifest resolved to the `linux/arm64` image, its
//! configuration read, and its layers streamed to files with their digests checked.

use std::collections::BTreeMap;
use std::path::Path;

use pandra_http::{FileResponse, Method, Redirects, Request};
use pandra_package::{Descriptor, Digest, MANIFEST_MEDIA_TYPE, MAX_OCI_MANIFEST_BYTES};
use pandra_protocol::OciReference;
use serde::Deserialize;

use crate::OciClientError;
use crate::auth::{RequestParts, http_error, send_authorized, too_large};
use crate::client::{MAX_ERROR_BODY, OciClient, Session, pull_scope, status_error};

/// The most variables an image's configuration may set.
pub const MAX_IMAGE_ENV_VARIABLES: usize = 1024;
/// The most bytes of names and values, together, an image's configuration may set.
pub const MAX_IMAGE_ENV_BYTES: usize = 64 * 1024;

const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
/// The four manifest types an image may be served as.
const IMAGE_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";
const CONFIG_TYPES: [&str; 2] = [
    "application/vnd.oci.image.config.v1+json",
    "application/vnd.docker.container.image.v1+json",
];
const GZIP_LAYERS: [&str; 2] = [
    "application/vnd.oci.image.layer.v1.tar+gzip",
    "application/vnd.docker.image.rootfs.diff.tar.gzip",
];
const ZSTD_LAYER: &str = "application/vnd.oci.image.layer.v1.tar+zstd";
/// The bound of an image's manifest, an index, and a configuration: that of a package's
/// manifest.
fn max_image_json_bytes() -> u64 {
    u64::try_from(MAX_OCI_MANIFEST_BYTES).expect("the manifest limit fits u64")
}
/// The one platform a VM has.
const OS: &str = "linux";
const ARCHITECTURE: &str = "arm64";
const VARIANT: &str = "v8";

/// An image's platform manifest, its configuration, and its layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageManifest {
    /// The SHA-256 of the platform manifest's bytes, never of an index.
    pub digest: Digest,
    /// What the configuration says.
    pub config: ImageConfig,
    /// The layers, in the order they are applied.
    pub layers: Vec<LayerDescriptor>,
}

/// What Pandra reads of an image's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageConfig {
    /// `Env`, split at the first `=`, in the image's order; an entry without `=` is skipped.
    pub env: Vec<(String, String)>,
    /// `Labels`.
    pub labels: BTreeMap<String, String>,
    /// The digest of each layer's uncompressed archive, one per layer, in order.
    pub diff_ids: Vec<Digest>,
}

/// One layer of an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerDescriptor {
    /// The digest of the compressed blob.
    pub digest: Digest,
    /// The size the manifest declares for the blob.
    pub size: u64,
    /// How the archive is compressed.
    pub compression: LayerCompression,
}

/// How a layer's archive is compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerCompression {
    /// gzip.
    Gzip,
    /// zstd.
    Zstd,
}

/// Why a manifest or its configuration is not an image Pandra can use; carried by
/// [`OciClientError::ImageUnsupported`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageProblem {
    /// An index without `linux/arm64`, or a configuration that names another platform.
    #[error("it has no linux/arm64 image")]
    NoPlatform,
    /// The manifest's or the configuration's media type is not an image's.
    #[error("it is not an image")]
    NotAnImage {
        /// The media type the registry gave.
        media_type: String,
    },
    /// A layer is neither gzip nor zstd.
    #[error("a layer is neither gzip nor zstd")]
    LayerMediaType {
        /// The layer's media type.
        media_type: String,
    },
    /// JSON that does not parse, or counts that disagree.
    #[error("its {what} is not valid")]
    Malformed {
        /// `index`, `manifest`, or `configuration`.
        what: &'static str,
    },
    /// The configuration's environment is past its bounds.
    #[error(
        "its environment has more than {max_variables} variables or {max_bytes} bytes",
        max_variables = MAX_IMAGE_ENV_VARIABLES,
        max_bytes = MAX_IMAGE_ENV_BYTES
    )]
    EnvironmentTooLarge,
}

#[derive(Deserialize)]
struct IndexJson {
    manifests: Vec<IndexEntry>,
}

#[derive(Deserialize)]
struct IndexEntry {
    digest: Digest,
    #[serde(default)]
    platform: Option<Platform>,
}

#[derive(Deserialize)]
struct Platform {
    os: String,
    architecture: String,
    #[serde(default)]
    variant: Option<String>,
}

impl Platform {
    /// `linux/arm64`, with variant `v8` or none.
    fn is_ours(&self) -> bool {
        self.os == OS
            && self.architecture == ARCHITECTURE
            && self
                .variant
                .as_deref()
                .is_none_or(|variant| variant == VARIANT)
    }
}

#[derive(Deserialize)]
struct ManifestJson {
    config: DescriptorJson,
    layers: Vec<DescriptorJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DescriptorJson {
    media_type: String,
    digest: Digest,
    size: u64,
}

#[derive(Deserialize)]
struct ConfigJson {
    os: String,
    architecture: String,
    #[serde(default)]
    config: Option<ContainerConfig>,
    rootfs: RootFs,
}

#[derive(Deserialize)]
struct ContainerConfig {
    #[serde(rename = "Env", default)]
    env: Option<Vec<String>>,
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct RootFs {
    #[serde(rename = "type")]
    kind: String,
    diff_ids: Vec<Digest>,
}

fn malformed(what: &'static str) -> OciClientError {
    OciClientError::ImageUnsupported(ImageProblem::Malformed { what })
}

fn not_an_image(media_type: &str) -> OciClientError {
    OciClientError::ImageUnsupported(ImageProblem::NotAnImage {
        media_type: media_type.to_owned(),
    })
}

impl OciClient<'_> {
    /// Resolves `image`, a reference with a tag or a digest, to its `linux/arm64` manifest, the one
    /// platform a VM has: the first such entry of an index, or the manifest itself, with its
    /// configuration.
    ///
    /// # Errors
    ///
    /// [`OciClientError::ImageUnsupported`] for what is not such an image,
    /// [`OciClientError::TooLarge`] for a manifest or configuration past its bound,
    /// [`OciClientError::DigestMismatch`] for bytes that do not hash to the digest they were asked
    /// for, and the status and transport errors of [`OciClient::head_manifest`].
    pub async fn resolve_image(
        &self,
        session: &mut Session,
        image: &OciReference,
    ) -> Result<ImageManifest, OciClientError> {
        debug_assert!(
            image.is_pinned(),
            "an image is resolved by a tag or a digest"
        );
        let repository = image.repository.as_str();
        let reference = image
            .digest
            .map(|digest| digest.to_string())
            .or_else(|| image.tag.clone())
            .unwrap_or_default();
        let (mut media_type, mut bytes) = self
            .image_manifest(session, repository, &reference, image.digest)
            .await?;
        if [OCI_INDEX, DOCKER_LIST].contains(&media_type.as_str()) {
            let index: IndexJson =
                serde_json::from_slice(&bytes).map_err(|_| malformed("index"))?;
            let entry = index
                .manifests
                .iter()
                .find(|entry| entry.platform.as_ref().is_some_and(Platform::is_ours))
                .ok_or(OciClientError::ImageUnsupported(ImageProblem::NoPlatform))?;
            (media_type, bytes) = self
                .image_manifest(
                    session,
                    repository,
                    &entry.digest.to_string(),
                    Some(entry.digest),
                )
                .await?;
        }
        if ![MANIFEST_MEDIA_TYPE, DOCKER_MANIFEST].contains(&media_type.as_str()) {
            return Err(not_an_image(&media_type));
        }
        let manifest: ManifestJson =
            serde_json::from_slice(&bytes).map_err(|_| malformed("manifest"))?;
        if !CONFIG_TYPES.contains(&manifest.config.media_type.as_str()) {
            return Err(not_an_image(&manifest.config.media_type));
        }
        let layers = manifest
            .layers
            .iter()
            .map(layer_descriptor)
            .collect::<Result<Vec<_>, _>>()?;
        let descriptor = Descriptor {
            media_type: manifest.config.media_type,
            digest: manifest.config.digest,
            size: manifest.config.size,
        };
        let config_bytes = self
            .get_blob(session, repository, &descriptor, max_image_json_bytes())
            .await?;
        let config = image_config(&config_bytes, layers.len())?;
        Ok(ImageManifest {
            digest: Digest::sha256(&bytes),
            config,
            layers,
        })
    }

    /// Reads the manifest or index `reference` names, at most [`MAX_OCI_MANIFEST_BYTES`], with
    /// its media type; with `expected`, the bytes must hash to it.
    async fn image_manifest(
        &self,
        session: &mut Session,
        repository: &str,
        reference: &str,
        expected: Option<Digest>,
    ) -> Result<(String, Vec<u8>), OciClientError> {
        let max = max_image_json_bytes();
        let url = session
            .registry
            .url(&format!("/v2/{repository}/manifests/{reference}"));
        let response = self
            .read(
                session,
                repository,
                url,
                Method::Get,
                max,
                Redirects::None,
                IMAGE_ACCEPT,
            )
            .await
            .map_err(too_large("manifest", max))?;
        if response.status != 200 {
            return Err(status_error(&response, session.auth.source()));
        }
        let media_type = response
            .header("content-type")
            .map_or_default(|value| value.split(';').next().unwrap_or_default().trim())
            .to_owned();
        if let Some(expected) = expected {
            let actual = Digest::sha256(&response.body);
            if actual != expected {
                return Err(OciClientError::DigestMismatch { expected, actual });
            }
        }
        check_shape(&media_type, &response.body)?;
        Ok((media_type, response.body))
    }

    /// Streams the layer to `to`, created new, its body cut at the declared size and its length
    /// and digest checked; returns its length. On every error `to` does not exist afterwards.
    /// `progress` gets the bytes received so far and the declared size as each chunk arrives.
    ///
    /// # Errors
    ///
    /// [`OciClientError::TooLarge`] for a body past the declared size,
    /// [`OciClientError::SizeMismatch`] for a shorter one, [`OciClientError::DigestMismatch`],
    /// and the status and transport errors of [`OciClient::head_manifest`].
    pub async fn fetch_layer(
        &self,
        session: &mut Session,
        repository: &str,
        layer: &LayerDescriptor,
        to: &Path,
        progress: &mut (dyn FnMut(u64, Option<u64>) + Send),
    ) -> Result<u64, OciClientError> {
        let url = session
            .registry
            .url(&format!("/v2/{repository}/blobs/{}", layer.digest));
        // The HEAD answers the registry's challenge, so the GET below carries what it left.
        let head = RequestParts {
            method: Method::Head,
            redirects: Redirects::Follow,
            ..RequestParts::get(url.clone())
        };
        let response = send_authorized(self, session, Some(pull_scope(repository)), head).await?;
        if response.status != 200 {
            return Err(status_error(&response, session.auth.source()));
        }
        let request = Request {
            redirects: Redirects::Follow,
            authorization: session.auth.authorization(Some(&pull_scope(repository))),
            ..Request::get(url.as_str(), layer.size)
        };
        let answer = self
            .http
            .send_to_file(&request, MAX_ERROR_BODY, to, self.cancel, &mut |received| {
                progress(received, Some(layer.size));
            })
            .await
            .map_err(|error| too_large("layer", layer.size)(http_error(error)))?;
        let (sha256, len) = match answer {
            FileResponse::Written { sha256, len, .. } => (sha256, len),
            FileResponse::Refused(response) if response.status == 401 => {
                return Err(OciClientError::Unauthorized {
                    credential_source: session.auth.source(),
                });
            }
            FileResponse::Refused(response) => {
                return Err(status_error(&response, session.auth.source()));
            }
        };
        let actual = Digest::from_bytes(sha256);
        let error = if len < layer.size {
            OciClientError::SizeMismatch { what: "layer" }
        } else if actual != layer.digest {
            OciClientError::DigestMismatch {
                expected: layer.digest,
                actual,
            }
        } else {
            return Ok(len);
        };
        // The error is the one reported; the file lies in the caller's private directory.
        let _ = std::fs::remove_file(to);
        Err(error)
    }
}

/// The fields that tell an index from a manifest, whatever the body is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shape {
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    manifests: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    config: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    layers: Option<serde::de::IgnoredAny>,
}

/// Refuses a document of one of the four image types whose body says it is another kind: a
/// `mediaType` other than the registry's, an index with a manifest's fields, or a manifest with an
/// index's. The digest covers the body, not the `Content-Type`, so one digest then names one
/// image whatever type a registry serves it as.
fn check_shape(media_type: &str, bytes: &[u8]) -> Result<(), OciClientError> {
    let index = [OCI_INDEX, DOCKER_LIST].contains(&media_type);
    if !index && ![MANIFEST_MEDIA_TYPE, DOCKER_MANIFEST].contains(&media_type) {
        return Ok(());
    }
    let what = if index { "index" } else { "manifest" };
    let shape: Shape = serde_json::from_slice(bytes).map_err(|_| malformed(what))?;
    let contradicts = shape
        .media_type
        .is_some_and(|declared| declared != media_type)
        || if index {
            shape.config.is_some() || shape.layers.is_some()
        } else {
            shape.manifests.is_some()
        };
    if contradicts {
        return Err(not_an_image(media_type));
    }
    Ok(())
}

/// A layer of a manifest, by its media type.
fn layer_descriptor(layer: &DescriptorJson) -> Result<LayerDescriptor, OciClientError> {
    let media_type = layer.media_type.as_str();
    let compression = if GZIP_LAYERS.contains(&media_type) {
        LayerCompression::Gzip
    } else if media_type == ZSTD_LAYER {
        LayerCompression::Zstd
    } else {
        return Err(OciClientError::ImageUnsupported(
            ImageProblem::LayerMediaType {
                media_type: media_type.to_owned(),
            },
        ));
    };
    Ok(LayerDescriptor {
        digest: layer.digest,
        size: layer.size,
        compression,
    })
}

/// What Pandra reads of a configuration for an image of `layers` layers.
fn image_config(bytes: &[u8], layers: usize) -> Result<ImageConfig, OciClientError> {
    let config: ConfigJson =
        serde_json::from_slice(bytes).map_err(|_| malformed("configuration"))?;
    if config.os != OS || config.architecture != ARCHITECTURE {
        return Err(OciClientError::ImageUnsupported(ImageProblem::NoPlatform));
    }
    let (entries, labels) = config.config.map_or_default(|config| {
        (
            config.env.unwrap_or_default(),
            config.labels.unwrap_or_default(),
        )
    });
    let mut env = Vec::new();
    let mut env_bytes = 0;
    for entry in &entries {
        let Some((name, value)) = entry.split_once('=') else {
            continue;
        };
        env_bytes += name.len() + value.len();
        if env.len() == MAX_IMAGE_ENV_VARIABLES || env_bytes > MAX_IMAGE_ENV_BYTES {
            return Err(OciClientError::ImageUnsupported(
                ImageProblem::EnvironmentTooLarge,
            ));
        }
        env.push((name.to_owned(), value.to_owned()));
    }
    if config.rootfs.kind != "layers" || config.rootfs.diff_ids.len() != layers {
        return Err(malformed("configuration"));
    }
    Ok(ImageConfig {
        env,
        labels,
        diff_ids: config.rootfs.diff_ids,
    })
}
