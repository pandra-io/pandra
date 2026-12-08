//! What a VM run needs: the kernel and the guest binary by this build's pins, the image, and the
//! harness's Linux build. Each is found without the network; [`ensure_vm_assets`] downloads and
//! verifies what is missing, and [`vm_assets_missing`] says what a start would fetch and what
//! blocks it.
//!
//! The kernel and the guest binary are images of one gzip layer with one file, fetched by digest
//! through the registry client and read by the layer reader the image uses, so the manifest, the
//! layer, and its `diff_id` are each checked against the pinned digest's chain. Every refusal of
//! a part that is missing or cannot be used, and every check of the image's manifest and
//! configuration, comes before the first download; the harness's own checks come in its install,
//! after the other parts. Nothing unverified is kept: a part is built in `tmp/` and published by
//! one rename.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use pandra_config::HarnessDownloads;
use pandra_fs::{LockDir, NetworkMode};
use pandra_harness::managed::{ManagedHarness, ManagedHarnesses, Platform, ReleaseVersion};
use pandra_image::ImageLimits;
use pandra_package::{Digest, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, Event, HarnessKind, Issue, IssueCode, LockKind, OciReference, Phase,
};
use pandra_state::{StoreError, UnpackedImage, VmStore, VmStoreError};
use pandra_vm::{OciPin, VmPins};
use serde_json::json;

use self::fetch::{fetch_image, fetch_part, resolve_image, write_initrd};
use super::VM_ASSETS_LOCK;
use crate::config::load::load;
use crate::harness::adapter_for;
use crate::harness::install::install_version;
use crate::net::{LOCKS_DIR, Net};
use crate::pull::without_tag;
use crate::remedy::pandra_command;
use crate::run::installation::{MissingReason, downloads_of, linux_entry, missing_reason};
use crate::{Context, OpError, Remediation};

mod beside;
mod fetch;
#[cfg(test)]
mod tests;

/// The guest binary's file at the root of its artifact's layer.
const GUEST_FILE: &str = "pandra";

/// The kernel's file at the root of its artifact's layer.
const KERNEL_FILE: &str = "Image";

/// The label every image built `FROM` Pandra's base image has, and the one value this Pandra
/// supports.
const BASE_LABEL: (&str, &str) = ("io.pandra.vm-base", "1");

/// The bounds of a kernel's or a guest binary's layer, each far above what a release publishes.
const PART_LIMITS: ImageLimits = ImageLimits {
    decompressed_bytes: 1 << 30,
    content_bytes: 512 << 20,
    file_bytes: 512 << 20,
    entries: 16,
    metadata_bytes: 512 << 20,
    path_bytes: 4096,
    path_components: 128,
    header_bytes: 1 << 20,
    writer_bytes: 2 << 30,
};

/// What a VM run needs, as its plan names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VmAssets {
    /// The image; `None` on a resume, whose disk exists, so the image is neither checked nor
    /// fetched.
    pub image: Option<OciReference>,
    /// The harness.
    pub harness: HarnessKind,
    /// Its version; `None` only in a dry run that cannot know it, whose harness is then neither
    /// looked for nor fetched.
    pub harness_version: Option<ReleaseVersion>,
    /// Where the version comes from.
    pub harness_version_by: HarnessVersionBy,
    /// `[vm] kernel`.
    pub kernel_override: Option<PathBuf>,
    /// `[vm] guest`.
    pub guest_override: Option<PathBuf>,
    /// The `pandra sync ... --backend vm` that fetches what this run needs.
    pub sync: CommandLine,
}

impl VmAssets {
    /// The version of the kernel this build pins; `None` with `[vm] kernel`, a local file.
    pub(crate) fn pinned_kernel(&self) -> Option<String> {
        self.kernel_override
            .is_none()
            .then(|| pandra_vm::pins().kernel.version.to_owned())
    }

    /// The harness's Linux build, as documents name it.
    pub(crate) fn harness_document(&self) -> pandra_protocol::VmHarnessDocument {
        pandra_protocol::VmHarnessDocument {
            name: self.harness,
            version: self
                .harness_version
                .as_ref()
                .map(|version| version.as_str().to_owned()),
        }
    }
}

/// Where the harness version comes from, which decides the step for a missing Linux
/// installation: `Flag` is `--harness-version`, which a sync does not take; `Selection` is the
/// configuration's pin or the host's harness, which a sync selects the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HarnessVersionBy {
    Flag,
    Selection,
}

/// What a VM run starts from.
#[derive(Debug, Clone)]
pub(crate) struct ReadyAssets {
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// `Some` exactly when the run asked for an image.
    pub image: Option<UnpackedImage>,
    pub harness: ManagedHarness,
}

/// What blocks a VM run, each with the steps that fix it, and what its start would fetch, by
/// name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct MissingAssets {
    pub blocking: Vec<(Issue, Vec<Remediation>)>,
    pub at_start: Vec<String>,
}

/// Downloads and verifies what `want` lacks, as the module documentation says.
///
/// # Errors
///
/// `vm_asset_missing` with an issue for each part that cannot be had, before any download;
/// `reference_without_tag`, `vm_image_unsupported`, `digest_mismatch`, and the registry's,
/// the store's, and the harness install's errors.
pub(crate) async fn ensure_vm_assets(
    cx: &Context,
    want: &VmAssets,
) -> Result<ReadyAssets, OpError> {
    ensure_with(cx, want, pandra_vm::pins()).await
}

/// What blocks a run of `want` and what its start would fetch, without the network or a lock.
pub(crate) fn vm_assets_missing(cx: &Context, want: &VmAssets) -> MissingAssets {
    missing_with(cx, want, pandra_vm::pins())
}

/// The parts, as messages and issues name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Kernel,
    Guest,
    Image,
    Harness,
}

impl Part {
    fn as_str(self) -> &'static str {
        match self {
            Self::Kernel => "kernel",
            Self::Guest => "guest",
            Self::Image => "image",
            Self::Harness => "harness",
        }
    }
}

/// How one part was found.
#[derive(Debug)]
enum Find<T> {
    Present(T),
    /// Missing; a start downloads it.
    Fetch,
    /// Missing, and made without the network: a guest override's RAM disk, from that file.
    Write {
        from: PathBuf,
        key: Digest,
    },
    /// Missing in a way no download fixes, in any network mode.
    Blocked(Issue),
    /// Nothing to find: a resume's image, or a dry run's harness.
    Skipped,
}

impl<T> Find<T> {
    fn is_present(&self) -> bool {
        matches!(self, Self::Present(_) | Self::Skipped)
    }

    fn is_fetch(&self) -> bool {
        matches!(self, Self::Fetch)
    }

    fn blocked(&self) -> Option<&Issue> {
        match self {
            Self::Blocked(issue) => Some(issue),
            _ => None,
        }
    }
}

/// The pins as references by digest.
struct Pinned {
    kernel: (OciReference, Digest),
    guest: Option<(OciReference, Digest)>,
}

impl Pinned {
    fn of(pins: &VmPins) -> Result<Self, OpError> {
        let guest = pins.guest.as_ref().map(pinned).transpose()?;
        Ok(Self {
            kernel: pinned(&pins.kernel)?,
            guest,
        })
    }
}

/// The reference by digest `pin` names.
///
/// # Errors
///
/// `vm_asset_missing` for a pin that is not one, which the pins' own test rules out.
fn pinned(pin: &OciPin) -> Result<(OciReference, Digest), OpError> {
    super::pinned(pin.reference).ok_or_else(|| bad_pin(pin))
}

fn bad_pin(pin: &OciPin) -> OpError {
    OpError::new(
        ErrorCode::VmAssetMissing,
        format!(
            "this build of pandra pins {}, which is not a reference by digest",
            Untrusted(pin.reference)
        ),
    )
}

/// Every part of `want`, as found now.
struct Found {
    kernel: Find<PathBuf>,
    guest: Find<PathBuf>,
    image: Find<UnpackedImage>,
    harness: Find<ManagedHarness>,
}

impl Found {
    fn is_complete(&self) -> bool {
        self.kernel.is_present()
            && self.guest.is_present()
            && self.image.is_present()
            && self.harness.is_present()
    }
}

/// Whether [`find`] reads a guest override to find its RAM disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuestKey {
    /// Hash the file, so a stored RAM disk counts as present and a missing one is written.
    Hash,
    /// Count a regular file as present: a listing reports no part a sync writes without the
    /// network, and reads no guest binary once per agent.
    Skip,
}

/// Finds every part of `want` without the network; `key` decides whether a guest override is
/// hashed to find its stored RAM disk or counts as present when it is a regular file.
fn find(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
    (pinned, store): (&Pinned, &VmStore),
    key: GuestKey,
) -> Found {
    let kernel = if let Some(path) = &want.kernel_override {
        local_file(path, Part::Kernel)
    } else {
        let (_, digest) = &pinned.kernel;
        stored(
            store.kernel(pins.kernel.version, digest),
            Part::Kernel,
            Find::Fetch,
        )
    };
    let guest = match (&want.guest_override, &pinned.guest) {
        (Some(path), _) => local_guest(path, store, key, u64::MAX),
        (None, Some((_, digest))) => stored(store.initrd(digest), Part::Guest, Find::Fetch),
        (None, None) => match beside::guest_beside(cx.pandra_bin()) {
            Ok(path) => local_guest(&path, store, key, beside::MAX_GUEST_BYTES),
            Err(issue) => Find::Blocked(issue),
        },
    };
    let image = match &want.image {
        None => Find::Skipped,
        // The same refusal as a start's, so the report and the start agree.
        Some(image) if !image.is_pinned() => Find::Blocked(Issue {
            code: IssueCode::ValueInvalid,
            message: without_tag(&reference_text(image)).to_string(),
            details: Some(json!({ "part": Part::Image.as_str() })),
        }),
        Some(image) => {
            let text = reference_text(image);
            match store.image_for(&text) {
                // A record that is not one: the step is to remove it.
                Err(
                    error @ VmStoreError::Record(
                        StoreError::InvalidRecord { .. }
                        | StoreError::NotRegular { .. }
                        | StoreError::OlderForm(_)
                        | StoreError::Newer { .. },
                    ),
                ) => Find::Blocked(record_issue(&text, error)),
                lookup => stored(lookup, Part::Image, Find::Fetch),
            }
        }
    };
    let harness = match &want.harness_version {
        None => Find::Skipped,
        Some(version) => ManagedHarnesses::new(cx.dirs())
            .installed(
                want.harness,
                version,
                linux_entry(adapter_for(want.harness).expect("every harness has an adapter")),
                Some(Platform::LINUX_ARM64),
            )
            .map_or(Find::Fetch, Find::Present),
    };
    Found {
        kernel,
        guest,
        image,
        harness,
    }
}

/// A guest binary on the host's disk: present as it is under [`GuestKey::Skip`], else hashed to
/// find its stored RAM disk, reading at most `bound` bytes.
fn local_guest(path: &Path, store: &VmStore, key: GuestKey, bound: u64) -> Find<PathBuf> {
    match local_file(path, Part::Guest) {
        Find::Present(path) if key == GuestKey::Skip => Find::Present(path),
        Find::Present(path) => match file_sha256(&path, bound) {
            Ok(key) => stored(
                store.initrd(&key),
                Part::Guest,
                Find::Write { from: path, key },
            ),
            Err(error) => Find::Blocked(issue(
                IssueCode::VmAssetMissing,
                format!("{} cannot be read: {error}", Untrusted(path.display())),
                Part::Guest,
            )),
        },
        other => other,
    }
}

/// What a lookup of a stored part found: the part, `missing` when it is not stored, or an issue
/// when the lookup failed, which no download replaces.
fn stored<T>(lookup: Result<Option<T>, VmStoreError>, part: Part, missing: Find<T>) -> Find<T> {
    match lookup {
        Ok(Some(found)) => Find::Present(found),
        Ok(None) => missing,
        Err(error) => Find::Blocked(lookup_issue(part, error)),
    }
}

/// The issue of a lookup of `part` that failed with `error`, which names the path it failed on.
fn lookup_issue(part: Part, error: VmStoreError) -> Issue {
    issue(
        IssueCode::IoError,
        format!(
            "the {} cannot be looked up: {}",
            part.as_str(),
            OpError::from(error)
        ),
        part,
    )
}

/// An override's file, used as it is when it is a regular file.
fn local_file(path: &Path, part: Part) -> Find<PathBuf> {
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        Find::Present(path.to_path_buf())
    } else {
        Find::Blocked(issue(
            IssueCode::VmAssetMissing,
            format!("{} is not a file", Untrusted(path.display())),
            part,
        ))
    }
}

/// The SHA-256 of the file at `path`, read as it is hashed: a local guest's key. It reads at most
/// `bound` bytes, and refuses a file that is larger by the time it is read.
fn file_sha256(path: &Path, bound: u64) -> io::Result<Digest> {
    let mut file = File::open(path)?.take(bound.saturating_add(1));
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 64 << 10];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    if file.limit() == 0 {
        return Err(io::Error::other("it is larger than a guest binary may be"));
    }
    let bytes: [u8; 32] = context
        .finish()
        .as_ref()
        .try_into()
        .expect("SHA-256 has 32 bytes");
    Ok(Digest::from_bytes(bytes))
}

/// The reference as a run names it and its record is keyed: the registry and repository, then
/// the tag and the digest it has.
pub(super) fn reference_text(image: &OciReference) -> String {
    let mut text = format!("{}/{}", image.registry, image.repository);
    if let Some(tag) = &image.tag {
        text.push(':');
        text.push_str(tag);
    }
    if let Some(digest) = &image.digest {
        text.push('@');
        text.push_str(&digest.to_string());
    }
    text
}

fn issue(code: IssueCode, message: String, part: Part) -> Issue {
    Issue {
        code,
        message,
        details: Some(json!({ "part": part.as_str() })),
    }
}

/// The issue of a reference record of `reference` that `image_for` refuses, which names the
/// record's file, and says to remove it unless it is a directory, which Pandra did not write, or a
/// newer Pandra wrote it.
fn record_issue(reference: &str, error: VmStoreError) -> Issue {
    let (path, removable) = match &error {
        VmStoreError::Record(
            StoreError::InvalidRecord { record, .. }
            | StoreError::NotRegular {
                record,
                directory: false,
            },
        ) => (Some(record.clone()), true),
        VmStoreError::Record(StoreError::OlderForm(older)) => (Some(older.path.clone()), true),
        VmStoreError::Record(
            StoreError::NotRegular { record, .. } | StoreError::Newer { record, .. },
        ) => (Some(record.clone()), false),
        _ => (None, false),
    };
    let remove = match &path {
        Some(path) if removable => format!("; remove {}", Untrusted(path.display())),
        _ => String::new(),
    };
    Issue {
        code: IssueCode::RecordInvalid,
        message: format!(
            "the record of {} cannot be used: {}{remove}",
            Untrusted(reference),
            OpError::from(error)
        ),
        details: Some(json!({ "part": Part::Image.as_str(), "record": path })),
    }
}

/// The names of the parts as messages give them.
fn part_name(part: Part, want: &VmAssets, pins: &VmPins) -> String {
    match part {
        Part::Kernel => format!("kernel {}", pins.kernel.version),
        Part::Guest => format!(
            "guest pandra {}",
            pins.guest.as_ref().map_or("", |guest| guest.version)
        ),
        Part::Image => format!(
            "image {}",
            want.image.as_ref().map_or_else(String::new, reference_text)
        ),
        Part::Harness => format!(
            "harness {} {} (linux-arm64)",
            want.harness.as_str(),
            want.harness_version
                .as_ref()
                .map_or("", ReleaseVersion::as_str)
        ),
    }
}

/// The step a blocking issue needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// `want.sync`, while online.
    Sync,
    /// `pandra harness install`, while online: the run named the version with a flag.
    HarnessFlag,
    /// `pandra harness install`: downloads are manual.
    HarnessManual,
}

/// What blocks `found` and what its start would fetch, with the step each blocking issue needs.
struct Assessed {
    blocking: Vec<(Issue, Option<Step>)>,
    at_start: Vec<String>,
}

fn assess(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
    found: &Found,
    downloads: HarnessDownloads,
) -> Assessed {
    let mut assessed = Assessed {
        blocking: Vec::new(),
        at_start: Vec::new(),
    };
    let online = cx.network() != NetworkMode::Offline;
    let parts = [
        (
            Part::Kernel,
            found.kernel.blocked(),
            found.kernel.is_fetch(),
        ),
        (Part::Guest, found.guest.blocked(), found.guest.is_fetch()),
        (Part::Image, found.image.blocked(), found.image.is_fetch()),
        (
            Part::Harness,
            found.harness.blocked(),
            found.harness.is_fetch(),
        ),
    ];
    for (part, blocked, fetch) in parts {
        if let Some(issue) = blocked {
            assessed.blocking.push((issue.clone(), None));
            continue;
        }
        if !fetch {
            continue;
        }
        let name = part_name(part, want, pins);
        let reason = if part == Part::Harness {
            missing_reason(cx, downloads)
        } else {
            (!online).then_some(MissingReason::Offline)
        };
        match reason {
            None => assessed.at_start.push(name),
            Some(MissingReason::Manual) => assessed.blocking.push((
                issue(
                    IssueCode::VmAssetMissing,
                    format!("{name} is not installed, and downloads are manual"),
                    part,
                ),
                Some(Step::HarnessManual),
            )),
            Some(_) => {
                let step =
                    if part == Part::Harness && want.harness_version_by == HarnessVersionBy::Flag {
                        Step::HarnessFlag
                    } else {
                        Step::Sync
                    };
                assessed.blocking.push((
                    issue(
                        IssueCode::VmAssetMissing,
                        format!("{name} is not downloaded"),
                        part,
                    ),
                    Some(step),
                ));
            }
        }
    }
    assessed
}

/// The downloads setting, automatic when the configuration cannot be read: the run reports that
/// itself.
fn downloads(cx: &Context) -> HarnessDownloads {
    load(cx).map_or(HarnessDownloads::Automatic, |read| {
        downloads_of(read.configuration())
    })
}

fn missing_with(cx: &Context, want: &VmAssets, pins: &VmPins) -> MissingAssets {
    let pinned = match Pinned::of(pins) {
        Ok(pinned) => pinned,
        Err(error) => {
            return MissingAssets {
                blocking: vec![(pins_unreadable(&error), Vec::new())],
                at_start: Vec::new(),
            };
        }
    };
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    let found = find(cx, want, pins, (&pinned, &store), GuestKey::Hash);
    let assessed = assess(cx, want, pins, &found, downloads(cx));
    MissingAssets {
        blocking: assessed
            .blocking
            .into_iter()
            .map(|(issue, step)| {
                (
                    issue,
                    step.map(|step| remediation(cx, want, step))
                        .into_iter()
                        .collect(),
                )
            })
            .collect(),
        at_start: assessed.at_start,
    }
}

/// The issues that block a run of `want` in the current network mode and under `downloads`, as
/// [`vm_assets_missing`] finds them, for a listing: the configuration's downloads setting is the
/// listing's own, and a guest override counts when it is a regular file.
pub(crate) fn listed_assets_missing(
    cx: &Context,
    want: &VmAssets,
    downloads: HarnessDownloads,
) -> Vec<Issue> {
    let pins = pandra_vm::pins();
    let pinned = match Pinned::of(pins) {
        Ok(pinned) => pinned,
        Err(error) => return vec![pins_unreadable(&error)],
    };
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    let found = find(cx, want, pins, (&pinned, &store), GuestKey::Skip);
    assess(cx, want, pins, &found, downloads)
        .blocking
        .into_iter()
        .map(|(issue, _)| issue)
        .collect()
}

/// The `vm_asset_missing` issue of pins that do not parse, which a run and a listing both report.
fn pins_unreadable(error: &OpError) -> Issue {
    Issue {
        code: IssueCode::VmAssetMissing,
        message: error.to_string(),
        details: None,
    }
}

/// Refuses with the blocking issues of `found`, before anything is downloaded.
///
/// # Errors
///
/// `vm_asset_missing` when a part blocks the run.
fn refuse_blocked(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
    found: &Found,
    downloads: HarnessDownloads,
) -> Result<(), OpError> {
    let assessed = assess(cx, want, pins, found, downloads);
    if assessed.blocking.is_empty() {
        Ok(())
    } else {
        Err(missing_error(cx, want, assessed))
    }
}

/// The error of the blocking issues of `assessed`, with the steps they need.
fn missing_error(cx: &Context, want: &VmAssets, assessed: Assessed) -> OpError {
    let count = assessed.blocking.len();
    let parts = if count == 1 { "part" } else { "parts" };
    let message = if cx.network() == NetworkMode::Offline {
        format!("the VM backend is missing {count} {parts} and cannot download them offline")
    } else {
        format!("the VM backend is missing {count} {parts} it cannot download")
    };
    let steps: Vec<Step> = assessed
        .blocking
        .iter()
        .filter_map(|(_, step)| *step)
        .collect();
    let mut error = OpError::new(ErrorCode::VmAssetMissing, message)
        .with_issues(assessed.blocking.into_iter().map(|(issue, _)| issue));
    // A sync refuses while the harness it needs is missing and downloads are manual.
    for step in [Step::HarnessManual, Step::Sync, Step::HarnessFlag] {
        if steps.contains(&step) {
            error = error.with_remediation(remediation(cx, want, step));
        }
    }
    error
}

/// The command of `step` for `want`.
fn remediation(cx: &Context, want: &VmAssets, step: Step) -> Remediation {
    let harness_step = |description: &str| Remediation {
        command: pandra_command(
            cx,
            [
                "harness".to_owned(),
                "install".to_owned(),
                format!(
                    "{}@{}",
                    want.harness.as_str(),
                    want.harness_version
                        .as_ref()
                        .map_or("", ReleaseVersion::as_str)
                ),
                "--platform".to_owned(),
                "linux-arm64".to_owned(),
            ],
        ),
        needs_user: false,
        description: description.to_owned(),
    };
    match step {
        Step::HarnessManual => harness_step("Install the harness for the VM"),
        Step::Sync => Remediation {
            command: want.sync.clone(),
            needs_user: false,
            description: "Download what the VM needs, while online".to_owned(),
        },
        Step::HarnessFlag => {
            harness_step("Install the harness version the run named, while online")
        }
    }
}

async fn ensure_with(cx: &Context, want: &VmAssets, pins: &VmPins) -> Result<ReadyAssets, OpError> {
    let (found, _) = fetch_with(cx, want, pins, None).await?;
    ready(want, pins, found)
}

/// What `sync` prepares of `want`: every part that no issue blocks is downloaded and verified, as
/// [`ensure_vm_assets`] does, whichever other parts are blocked, so a sync prepares everything
/// it can. Returns whether every part is ready, and the blocking issues with their steps, as
/// [`vm_assets_missing`] gives them.
///
/// # Errors
///
/// The errors of [`ensure_vm_assets`].
pub(crate) async fn prepare_vm_assets(
    cx: &Context,
    want: &VmAssets,
) -> Result<(bool, Vec<(Issue, Vec<Remediation>)>), OpError> {
    prepare_with(cx, want, pandra_vm::pins()).await
}

async fn prepare_with(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
) -> Result<(bool, Vec<(Issue, Vec<Remediation>)>), OpError> {
    let blocking = missing_with(cx, want, pins).blocking;
    if blocking.is_empty() && want.harness_version.is_some() {
        ensure_with(cx, want, pins).await?;
        return Ok((true, blocking));
    }
    let held: Vec<Part> = blocking
        .iter()
        .filter_map(|(issue, _)| issue_part(issue))
        .collect();
    let (_, fresh) = fetch_with(cx, want, pins, Some(&held)).await?;
    let mut blocking = blocking;
    // What broke while this sync waited for another's downloads.
    blocking.extend(fresh.into_iter().map(|(issue, step)| {
        let steps = step.map(|step| remediation(cx, want, step));
        (issue, steps.into_iter().collect())
    }));
    Ok((false, blocking))
}

/// The issues of parts a sync's fetch found broken once it held the lock, with their steps.
type Broken = Vec<(Issue, Option<Step>)>;

/// `found` as a fetch takes it once it holds the lock: a run's (`holding` false) refused when a
/// part blocks it; a sync's (`holding` true) with each newly blocked part held back, and their
/// issues.
///
/// # Errors
///
/// `vm_asset_missing` and the other refusals of [`refuse_blocked`], for a run's fetch.
fn recheck(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
    (found, holding): (Found, bool),
    downloads: HarnessDownloads,
) -> Result<(Found, Broken), OpError> {
    if !holding {
        refuse_blocked(cx, want, pins, &found, downloads)?;
        return Ok((found, Vec::new()));
    }
    let broken = assess(cx, want, pins, &found, downloads).blocking;
    let parts: Vec<Part> = broken
        .iter()
        .filter_map(|(issue, _)| issue_part(issue))
        .collect();
    Ok((hold_back(found, Some(&parts)), broken))
}

/// `found` with each part `held` names left alone, as one that needs nothing.
fn hold_back(mut found: Found, held: Option<&[Part]>) -> Found {
    for part in held.unwrap_or_default() {
        match part {
            Part::Kernel => found.kernel = Find::Skipped,
            Part::Guest => found.guest = Find::Skipped,
            Part::Image => found.image = Find::Skipped,
            Part::Harness => found.harness = Find::Skipped,
        }
    }
    found
}

/// The part an issue of [`assess`] names.
fn issue_part(issue: &Issue) -> Option<Part> {
    let part = issue.details.as_ref()?.get("part")?.as_str()?;
    [Part::Kernel, Part::Guest, Part::Image, Part::Harness]
        .into_iter()
        .find(|known| known.as_str() == part)
}

/// Downloads and verifies what `want` lacks, as [`ensure_vm_assets`] does, and returns the parts
/// as found after. With `held`, the parts it names are left as they are and nothing is refused,
/// as `sync` prepares the rest: a part found blocked once the lock is held is left too, and its
/// issue returned; without it, a part that blocks the run refuses before any download.
async fn fetch_with(
    cx: &Context,
    want: &VmAssets,
    pins: &VmPins,
    held: Option<&[Part]>,
) -> Result<(Found, Broken), OpError> {
    if let Some(image) = &want.image
        && !image.is_pinned()
        && held.is_none_or(|held| !held.contains(&Part::Image))
    {
        return Err(without_tag(&reference_text(image)));
    }
    let pinned = Pinned::of(pins)?;
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    let found = hold_back(
        find(cx, want, pins, (&pinned, &store), GuestKey::Hash),
        held,
    );
    if found.is_complete() {
        return Ok((found, Vec::new()));
    }
    let downloads = downloads_of(load(cx)?.configuration());
    if held.is_none() {
        refuse_blocked(cx, want, pins, &found, downloads)?;
    }
    let fresh;
    let found = {
        let mut locks = LockDir::open(&cx.dirs().data_dir().join(LOCKS_DIR))?;
        let _lock = locks
            .named(VM_ASSETS_LOCK, || {
                cx.emit(Event::LockWait {
                    lock: LockKind::VmAssets,
                });
            })
            .await?;
        // Another process may have done the same work, or broken a part, while this one waited.
        let found = hold_back(
            find(cx, want, pins, (&pinned, &store), GuestKey::Hash),
            held,
        );
        let (found, broken) = recheck(cx, want, pins, (found, held.is_some()), downloads)?;
        fresh = broken;
        let net = Net::new(cx);
        // The image's own checks come before any download.
        let image = match (&found.image, &want.image) {
            (Find::Fetch, Some(image)) => Some(resolve_image(cx, &net, &store, image, pins).await?),
            _ => None,
        };
        if found.kernel.is_fetch() {
            let (reference, digest) = &pinned.kernel;
            cx.emit(Event::Progress {
                phase: Phase::Fetching,
                subject: Some(format!("kernel {}", pins.kernel.version)),
            });
            let staged = store.stage_kernel(pins.kernel.version, digest)?;
            let to = staged.dir().join(KERNEL_FILE);
            fetch_part(cx, &net, &store, reference, Part::Kernel, &to).await?;
            staged.publish()?;
        }
        match &found.guest {
            Find::Fetch => {
                let (reference, digest) =
                    pinned.guest.as_ref().expect("a guest to fetch is pinned");
                cx.emit(Event::Progress {
                    phase: Phase::Fetching,
                    subject: Some(part_name(Part::Guest, want, pins)),
                });
                let staged = store.stage_guest(digest)?;
                let binary = staged.dir().join(GUEST_FILE);
                fetch_part(cx, &net, &store, reference, Part::Guest, &binary).await?;
                write_initrd(&binary, &staged.dir().join("initrd")).await?;
                // It is inside the RAM disk, which is all that is kept of a guest.
                std::fs::remove_file(&binary).map_err(|source| {
                    OpError::from(StoreError::Io {
                        path: binary,
                        source,
                    })
                })?;
                staged.publish()?;
            }
            Find::Write { from, key } => {
                let staged = store.stage_guest(key)?;
                write_initrd(from, &staged.dir().join("initrd")).await?;
                staged.publish()?;
            }
            _ => {}
        }
        if let Some(image) = image {
            fetch_image(cx, &store, image).await?;
        }
        found
    };
    if found.harness.is_fetch() {
        let version = want
            .harness_version
            .as_ref()
            .expect("only a dry run lacks the version, and it never fetches");
        install_version(cx, want.harness, version, Some(Platform::LINUX_ARM64)).await?;
    }
    Ok((
        find(cx, want, pins, (&pinned, &store), GuestKey::Hash),
        fresh,
    ))
}

/// The paths of `found`, every part of which is present.
fn ready(want: &VmAssets, pins: &VmPins, found: Found) -> Result<ReadyAssets, OpError> {
    let still = |part: Part| {
        OpError::new(
            ErrorCode::VmAssetMissing,
            format!(
                "{} is missing after it was fetched",
                part_name(part, want, pins)
            ),
        )
    };
    let Find::Present(kernel) = found.kernel else {
        return Err(still(Part::Kernel));
    };
    let Find::Present(initrd) = found.guest else {
        return Err(still(Part::Guest));
    };
    let image = match found.image {
        Find::Present(image) => Some(image),
        Find::Skipped => None,
        _ => return Err(still(Part::Image)),
    };
    let Find::Present(harness) = found.harness else {
        return Err(still(Part::Harness));
    };
    Ok(ReadyAssets {
        kernel,
        initrd,
        image,
        harness,
    })
}
