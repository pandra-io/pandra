//! The downloads of the VM backend's parts: the pinned kernel artifact's one file, the guest from
//! its release's archive, and an image's layers unpacked into a root disk, with what their
//! registry, download, and unpack errors become.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use pandra_fs::{Opened, remove_tree};
use pandra_harness::managed::{UnpackError, github, unpack_tar_gz};
use pandra_http::DownloadRequest;
use pandra_image::{
    Compression, DISK_BYTES, ImageError, ImageLimits, Layer, MAX_IMAGE_DOWNLOAD_BYTES,
};
use pandra_oci::{
    ImageManifest, ImageProblem, LayerCompression, OciClient, OciClientError, RegistryHost, Session,
};
use pandra_package::Untrusted;
use pandra_protocol::{ErrorCode, Event, OciReference, Phase};
use pandra_state::{ImageFacts, VmStore};
use pandra_vm::{GuestRelease, VmPins};
use serde_json::json;

use super::beside::{COMMIT, VERSION, verdict};
use super::{BASE_LABEL, KERNEL_FILE, PART_LIMITS, reference_text};
use crate::auth::oci_error;
use crate::net::{Net, naming_source};
use crate::vm::shown_image;
use crate::{Context, OpError};

/// Writes the RAM disk with `guest` as its `/init` to `to`, off the async runtime.
pub(super) async fn write_initrd(guest: &Path, to: &Path) -> Result<(), OpError> {
    let (guest, to) = (guest.to_path_buf(), to.to_path_buf());
    let written = tokio::task::spawn_blocking(move || pandra_image::write_initrd(&guest, &to))
        .await
        .expect("the write does not panic");
    written.map_err(|error| image_error("the guest binary", &error))
}

/// The guest's archive in its release, as `dist/package.sh` names it.
const GUEST_ARCHIVE: &str = "pandra-aarch64-unknown-linux-musl.tar.gz";
/// The guest binary in its unpacked archive.
const GUEST_BINARY: &str = "pandra-aarch64-unknown-linux-musl/pandra";
/// What a refusal of the release's guest tells the user to do instead.
const SET_GUEST: &str = "set [vm] guest to a Linux arm64 build of pandra";

/// Downloads the guest from `release` and writes its RAM disk to `initrd`: the release's
/// `sha256.sum`, then its Linux arm64 archive, checked against the file's line as it arrives,
/// unpacked, and its binary checked to be the running Pandra's build.
///
/// # Errors
///
/// The download's errors, each naming its URL; `vm_asset_missing` for a checksum file without
/// the archive's line, an archive that cannot be unpacked or holds no binary, and a binary of
/// another build; `io_error` for a file that cannot be written or read.
pub(super) async fn fetch_guest(
    cx: &Context,
    net: &Net<'_>,
    store: &VmStore,
    release: &GuestRelease,
    initrd: &Path,
) -> Result<(), OpError> {
    let http = net.http()?;
    // The guest is taken without a pin: a published release's assets never change, so the
    // release's own `sha256.sum` names the archive's bytes.
    let sums_url = format!("{}/sha256.sum", release.url);
    let sums = http
        .download(
            &DownloadRequest {
                url: &sums_url,
                max_bytes: github::MAX_SUMS_BYTES,
                expected: None,
                netrc: None,
            },
            cx.cancel(),
        )
        .await
        .map_err(|error| naming_source(error.into(), &sums_url))?;
    let expected = github::expected(&sums.bytes, GUEST_ARCHIVE).map_err(|why| {
        OpError::new(
            ErrorCode::VmAssetMissing,
            format!(
                "{} cannot be used: {why}; {SET_GUEST}",
                Untrusted(&sums_url)
            ),
        )
    })?;
    let url = format!("{}/{GUEST_ARCHIVE}", release.url);
    let dir = store.claim_layers_dir()?;
    let fetched = async {
        let archive = dir.join(GUEST_ARCHIVE);
        http.download_to_file(
            &DownloadRequest {
                url: &url,
                max_bytes: cx.limits().guest_download_bytes,
                expected: Some(expected.digest),
                netrc: None,
            },
            &archive,
            cx.cancel(),
            &mut transfer(cx),
        )
        .await
        .map_err(|error| naming_source(error.into(), &url))?;
        let unpacked = dir.join("unpacked");
        let binary = unpacked.join(GUEST_BINARY);
        let checked = {
            let (binary, url) = (binary.clone(), url.clone());
            tokio::task::spawn_blocking(move || check_guest(&archive, &unpacked, &binary, &url))
        };
        checked.await.expect("the check does not panic")?;
        // The unpack and the RAM disk's write do not watch the token, so a cancel during either
        // is seen here, before anything is published.
        cx.cancel().check().map_err(|_| cancelled())?;
        write_initrd(&binary, initrd).await?;
        cx.cancel().check().map_err(|_| cancelled())
    }
    .await;
    // Whether it succeeded or failed; best effort, as what is left in `tmp/` is pruned.
    let _ = remove_tree(&dir);
    fetched
}

/// Unpacks the checked `archive` from `url` into `unpacked` and checks that its `binary` is a
/// regular file, reached through no link and with no other name, of the running Pandra's build.
fn check_guest(archive: &Path, unpacked: &Path, binary: &Path, url: &str) -> Result<(), OpError> {
    let io_error = |operation: &'static str, path: &Path, source: std::io::Error| {
        OpError::from(pandra_fs::FsError::Io {
            operation,
            path: path.to_path_buf(),
            source,
        })
    };
    fs::create_dir(unpacked)
        .map_err(|source| io_error("create the directory", unpacked, source))?;
    unpack_tar_gz(archive, unpacked).map_err(|error| {
        let shown = format!(
            "the archive at {} cannot be unpacked: {error}",
            Untrusted(url)
        );
        // Nothing is missing from a fresh directory but what the archive itself names, such as
        // the target of a hard link it lacks.
        let content = match &error {
            UnpackError::Format(_) => true,
            UnpackError::Io { cause, .. } => cause.kind() == std::io::ErrorKind::NotFound,
        };
        if content {
            OpError::new(ErrorCode::VmAssetMissing, format!("{shown}; {SET_GUEST}"))
        } else {
            OpError::new(ErrorCode::IoError, shown)
        }
    })?;
    let missing = || {
        OpError::new(
            ErrorCode::VmAssetMissing,
            format!("{} holds no {GUEST_BINARY}; {SET_GUEST}", Untrusted(url)),
        )
    };
    // No link is followed below `unpacked`, and a hard link's second name is refused, as the spec
    // refuses a link: the binary is the archive's own file.
    let Opened::File(file) = pandra_fs::open_regular_below(unpacked, binary)? else {
        return Err(missing());
    };
    let metadata = file
        .metadata()
        .map_err(|source| io_error("read the metadata of", binary, source))?;
    if metadata.nlink() != 1 {
        return Err(missing());
    }
    match verdict(file).map_err(|source| io_error("read", binary, source))? {
        None => Ok(()),
        Some(why) => Err(OpError::new(
            ErrorCode::VmAssetMissing,
            format!(
                "the pandra in {} {why}; this pandra is {VERSION} ({COMMIT}); {SET_GUEST} of this commit",
                Untrusted(url)
            ),
        )),
    }
}

/// Fetches the kernel's one file of the artifact `pin` names to `to`, with the manifest, the
/// layer, and its `diff_id` checked against the pinned digest's chain.
pub(super) async fn fetch_kernel(
    cx: &Context,
    net: &Net<'_>,
    store: &VmStore,
    pin: &OciReference,
    to: &Path,
) -> Result<(), OpError> {
    let host = RegistryHost::of(pin);
    let text = reference_text(pin);
    let client = net.registry()?;
    let mut session = Session::new(host.clone());
    let manifest = client
        .resolve_image(&mut session, pin)
        .await
        .map_err(|error| resolve_error(cx, error, &host, &text))?;
    let not_artifact = |reason: String| {
        OpError::new(
            ErrorCode::VmImageUnsupported,
            format!(
                "{} is not a kernel artifact pandra can use: {reason}",
                Untrusted(&text),
            ),
        )
    };
    let ([layer], [diff_id]) = (
        manifest.layers.as_slice(),
        manifest.config.diff_ids.as_slice(),
    ) else {
        return Err(not_artifact(format!(
            "it has {} layers, not one",
            manifest.layers.len()
        )));
    };
    let dir = store.claim_layers_dir()?;
    let path = dir.join("layer");
    let fetched = async {
        client
            .fetch_layer(
                &mut session,
                &pin.repository,
                layer,
                &path,
                &mut transfer(cx),
            )
            .await
            .map_err(|error| layer_error(cx, error, &host, &text))?;
        let (layer_path, to, compression, diff_id) = (
            path.clone(),
            to.to_path_buf(),
            compression(layer.compression),
            *diff_id,
        );
        let cancel = cx.cancel().clone();
        let extracted = tokio::task::spawn_blocking(move || {
            let layer = Layer {
                path: &layer_path,
                compression,
                diff_id,
            };
            pandra_image::extract_file(&layer, KERNEL_FILE, &to, &PART_LIMITS, &cancel)
        })
        .await
        .expect("the extraction does not panic");
        extracted.map_err(|error| match error {
            ImageError::DiffIdMismatch { .. } => digest_mismatch(&text, &error.to_string()),
            ImageError::Cancelled => cancelled(),
            ImageError::Io { .. } => image_error(&text, &error),
            other => not_artifact(shown_image_error(&other)),
        })
    }
    .await;
    // Best effort: what is left in `tmp/` is pruned.
    let _ = remove_tree(&dir);
    fetched
}

/// An image resolved and checked, ready for [`fetch_image`].
pub(super) struct ResolvedImage<'net> {
    client: OciClient<'net>,
    session: Session,
    host: RegistryHost,
    image: OciReference,
    text: String,
    manifest: ImageManifest,
    /// Whether the store holds the image unpacked already.
    unpacked: bool,
}

/// Resolves `image` to its `linux/arm64` manifest and checks it before anything is downloaded:
/// the label of Pandra's base image, the sum of its layers' declared sizes, and the image the
/// store holds unpacked under that manifest, if any.
///
/// # Errors
///
/// `vm_image_unsupported` for an image Pandra cannot use, the store's errors for an unpacked
/// image that cannot be read, and the registry's errors.
pub(super) async fn resolve_image<'net>(
    cx: &Context,
    net: &'net Net<'_>,
    store: &VmStore,
    image: &OciReference,
    pins: &VmPins,
) -> Result<ResolvedImage<'net>, OpError> {
    let host = RegistryHost::of(image);
    let text = reference_text(image);
    let client = net.registry()?;
    let mut session = Session::new(host.clone());
    let manifest = client
        .resolve_image(&mut session, image)
        .await
        .map_err(|error| resolve_error(cx, error, &host, &text))?;
    let (label, value) = BASE_LABEL;
    if manifest.config.labels.get(label).map(String::as_str) != Some(value) {
        return Err(OpError::new(
            ErrorCode::VmImageUnsupported,
            format!(
                "{} is not built from pandra's base image; build it FROM {}",
                Untrusted(&text),
                pins.base_image
            ),
        ));
    }
    let total = manifest
        .layers
        .iter()
        .try_fold(0_u64, |sum, layer| sum.checked_add(layer.size))
        .filter(|total| *total <= MAX_IMAGE_DOWNLOAD_BYTES);
    if total.is_none() {
        return Err(OpError::new(
            ErrorCode::VmImageUnsupported,
            format!("{} is past a limit: download size", Untrusted(&text)),
        )
        .with_details(json!({ "limit": "download_bytes" })));
    }
    let unpacked = store.image(&manifest.digest)?.is_some();
    Ok(ResolvedImage {
        unpacked,
        client,
        session,
        host,
        image: image.clone(),
        text,
        manifest,
    })
}

/// Unpacks `resolved` into the store unless its manifest is unpacked already, and records its
/// reference.
///
/// # Errors
///
/// `digest_mismatch`, `vm_image_unsupported`, and the registry's and the store's errors.
pub(super) async fn fetch_image(
    cx: &Context,
    store: &VmStore,
    mut resolved: ResolvedImage<'_>,
) -> Result<(), OpError> {
    if !resolved.unpacked {
        unpack(cx, store, &mut resolved).await?;
    }
    Ok(store.record_reference(&resolved.text, &resolved.manifest.digest)?)
}

/// Downloads the layers of `resolved`, whose total [`resolve_image`] checked, and unpacks them
/// into a published image.
async fn unpack(
    cx: &Context,
    store: &VmStore,
    resolved: &mut ResolvedImage<'_>,
) -> Result<(), OpError> {
    let ResolvedImage {
        client,
        session,
        host,
        image,
        text,
        manifest,
        ..
    } = resolved;
    let (host, text, manifest) = (&*host, text.as_str(), &*manifest);
    let dir = store.claim_layers_dir()?;
    let count = manifest.layers.len();
    let unpacked = async {
        let mut paths = Vec::with_capacity(count);
        for (index, layer) in manifest.layers.iter().enumerate() {
            cx.emit(Event::Progress {
                phase: Phase::Fetching,
                subject: Some(format!(
                    "image {}, layer {} of {count}",
                    shown_image(text),
                    index + 1
                )),
            });
            let path = dir.join(format!("layer-{index}"));
            client
                .fetch_layer(session, &image.repository, layer, &path, &mut transfer(cx))
                .await
                .map_err(|error| layer_error(cx, error, host, text))?;
            paths.push((path, compression(layer.compression)));
        }
        let staged = store.stage_image(&manifest.digest)?;
        cx.emit(Event::Progress {
            phase: Phase::Preparing,
            subject: Some(format!("image {}", shown_image(text))),
        });
        let disk = staged.dir().join("disk.img");
        let diff_ids = manifest.config.diff_ids.clone();
        let cancel = cx.cancel().clone();
        let written = tokio::task::spawn_blocking(move || {
            let layers: Vec<Layer<'_>> = paths
                .iter()
                .zip(diff_ids)
                .map(|((path, compression), diff_id)| Layer {
                    path,
                    compression: *compression,
                    diff_id,
                })
                .collect();
            pandra_image::write_root_disk(
                &layers,
                &disk,
                DISK_BYTES,
                &ImageLimits::default(),
                &cancel,
            )
        })
        .await
        .expect("the unpack does not panic");
        written.map_err(|error| match error {
            ImageError::DiffIdMismatch { .. } => digest_mismatch(text, &error.to_string()),
            ImageError::Cancelled => cancelled(),
            ImageError::Io { .. } => image_error(text, &error),
            other => {
                let limit = match &other {
                    ImageError::LimitExceeded { limit } => Some(limit.as_str()),
                    _ => None,
                };
                let error = OpError::new(
                    ErrorCode::VmImageUnsupported,
                    format!(
                        "{} cannot be unpacked: {}",
                        Untrusted(text),
                        shown_image_error(&other)
                    ),
                );
                match limit {
                    Some(limit) => error.with_details(json!({ "limit": limit })),
                    None => error,
                }
            }
        })?;
        store.write_image_facts(
            &staged,
            &ImageFacts {
                env: manifest.config.env.clone(),
            },
        )?;
        staged.publish()?;
        Ok(())
    }
    .await;
    // Whether it succeeded or failed; best effort, as what is left in `tmp/` is pruned.
    let _ = remove_tree(&dir);
    unpacked
}

/// Shows a download's bytes in `cx` as they arrive.
fn transfer(cx: &Context) -> impl FnMut(u64, Option<u64>) + Send + '_ {
    |received, total| cx.emit(Event::Transfer { received, total })
}

fn compression(compression: LayerCompression) -> Compression {
    match compression {
        LayerCompression::Gzip => Compression::Gzip,
        LayerCompression::Zstd => Compression::Zstd,
    }
}

/// An unpack's error as a message shows it: a layer's entry name and the writer's text escaped.
fn shown_image_error(error: &ImageError) -> String {
    match error {
        ImageError::PathEscapes { layer, path } | ImageError::EntryInvalid { layer, path, .. } => {
            format!("{error} (layer {layer}, {})", Untrusted(path))
        }
        ImageError::Writer(source) => Untrusted(&source.to_string()).to_string(),
        other => other.to_string(),
    }
}

/// An error of writing a part's file: `io_error` for a file, else the part cannot be used.
fn image_error(subject: &str, error: &ImageError) -> OpError {
    let text = pandra_fs::error_chain(error);
    let code = match error {
        ImageError::Io { .. } => ErrorCode::IoError,
        _ => ErrorCode::VmImageUnsupported,
    };
    OpError::new(
        code,
        format!("{}: {}", Untrusted(subject), Untrusted(&text)),
    )
}

fn cancelled() -> OpError {
    OpError::new(ErrorCode::Interrupted, "cancelled")
}

fn digest_mismatch(subject: &str, reason: &str) -> OpError {
    OpError::new(
        ErrorCode::DigestMismatch,
        format!(
            "{} differs from its pinned or declared digest: {}",
            Untrusted(subject),
            Untrusted(reason)
        ),
    )
}

/// A registry error of resolving an image or an artifact.
fn resolve_error(
    cx: &Context,
    error: OciClientError,
    host: &RegistryHost,
    subject: &str,
) -> OpError {
    let unsupported = |message: String, reason: &str| {
        OpError::new(ErrorCode::VmImageUnsupported, message)
            .with_details(json!({ "reason": reason }))
    };
    let shown = Untrusted(subject);
    match error {
        OciClientError::DigestMismatch { .. } | OciClientError::SizeMismatch { .. } => {
            digest_mismatch(subject, &error.to_string())
        }
        OciClientError::ImageUnsupported(ImageProblem::NoPlatform) => OpError::new(
            ErrorCode::VmImageUnsupported,
            format!("{shown} has no linux/arm64 image"),
        ),
        OciClientError::ImageUnsupported(problem) => {
            let reason = match &problem {
                ImageProblem::NotAnImage { .. } => "not_an_image",
                ImageProblem::LayerMediaType { .. } => "layer_media_type",
                ImageProblem::EnvironmentTooLarge => "environment_too_large",
                ImageProblem::Malformed { .. } | ImageProblem::NoPlatform => "malformed",
            };
            unsupported(
                format!("{shown} is not an image pandra can unpack: {problem}"),
                reason,
            )
        }
        OciClientError::TooLarge { .. } => unsupported(
            format!("{shown} is not an image pandra can unpack: {error}"),
            "too_large",
        ),
        other => oci_error(cx, other, host, subject),
    }
}

/// A registry error of fetching a layer: one longer or shorter than its descriptor, or with
/// another digest, is a digest mismatch.
fn layer_error(cx: &Context, error: OciClientError, host: &RegistryHost, subject: &str) -> OpError {
    match error {
        OciClientError::DigestMismatch { .. }
        | OciClientError::SizeMismatch { .. }
        | OciClientError::TooLarge { .. } => digest_mismatch(subject, &error.to_string()),
        other => oci_error(cx, other, host, subject),
    }
}
