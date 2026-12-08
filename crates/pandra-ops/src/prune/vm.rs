//! Prune's VM step: disks no session's record names, images no record and no kept reference
//! names, and kernels and RAM disks the running Pandra does not pin. A disk or an image younger
//! than a day stays, since a run may have made it a moment before its session's record names it.

use std::collections::{BTreeMap, BTreeSet};

use pandra_fs::StoreLock;
use pandra_package::Digest;
use pandra_state::{DiskId, Listed, PendingDelete, Sessions, StoredPart, VmStore};

use super::Pruned;
use super::leftovers::is_old;
use crate::vm::{kept_image_references, pinned};
use crate::{Context, OpError};

/// What the session records name: their disks and their images' manifests.
struct Named {
    disks: BTreeSet<DiskId>,
    images: BTreeSet<Digest>,
}

/// Takes out every VM part that nothing uses, under the store-wide `lock`, and removes the
/// reference records whose image is gone; the caller finishes what it returns once the lock is
/// released.
pub(super) fn take_vm_parts(
    cx: &Context,
    lock: &StoreLock<'_>,
    pruned: &mut Pruned,
) -> Vec<PendingDelete> {
    let store = VmStore::new(cx.dirs(), pandra_image::WRITER_VERSION);
    let parts = match store.parts() {
        Ok(parts) => parts,
        Err(error) => {
            pruned.failures.push(error.into());
            return Vec::new();
        }
    };
    // Only disks and images depend on what the records name.
    let (named, kept) = if parts
        .iter()
        .any(|part| matches!(part, StoredPart::Disk(_) | StoredPart::Image { .. }))
    {
        (named(cx, pruned), kept_images(cx, &store, pruned))
    } else {
        (None, None)
    };
    let pins = pandra_vm::pins();
    let kernel = pinned(pins.kernel.reference)
        .map(|(_, digest)| StoredPart::kernel(pins.kernel.version, &digest));
    let guest = pins
        .guest
        .map(|guest| pinned(guest.reference).map(|(_, digest)| StoredPart::guest(&digest)));
    let now = cx.clock().now();
    let mut taken = Vec::new();
    for part in &parts {
        let unused = match part {
            StoredPart::Disk(id) => named
                .as_ref()
                .is_some_and(|named| !named.disks.contains(id) && is_old(&store.dir(part), now)),
            // What a kept reference names is unknown when its record cannot be read: images
            // stay.
            StoredPart::Image { manifest, writer } => named
                .as_ref()
                .zip(kept.as_ref())
                .is_some_and(|(named, kept)| {
                    is_old(&store.dir(part), now)
                        && (*writer != pandra_image::WRITER_VERSION
                            || !(named.images.contains(manifest) || kept.contains(manifest)))
                }),
            // A pin that does not parse keeps every kernel.
            StoredPart::Kernel(_) => kernel.as_ref().is_some_and(|pinned| pinned != part),
            // A build without a pinned guest keeps none; one whose pin does not parse keeps all.
            StoredPart::Guest(_) => match &guest {
                None => true,
                Some(pinned) => pinned.as_ref().is_some_and(|pinned| pinned != part),
            },
        };
        if unused {
            match store.take(lock, part) {
                Ok(pending) => taken.extend(pending),
                Err(error) => pruned.failures.push(error.into()),
            }
        }
    }
    remove_stale_references(&store, pruned);
    taken
}

/// The disks and images the session records name; `None` while one cannot be read, since what
/// it names is unknown.
fn named(cx: &Context, pruned: &mut Pruned) -> Option<Named> {
    let listed = match Sessions::open(cx.dirs()).and_then(|sessions| sessions.list()) {
        Ok(listed) => listed,
        Err(error) => {
            pruned.failures.push(error.into());
            return None;
        }
    };
    let mut named = Named {
        disks: BTreeSet::new(),
        images: BTreeSet::new(),
    };
    for listed in listed {
        let Listed::Record(record) = listed else {
            return None;
        };
        if let Some(vm) = record.vm {
            named.disks.insert(vm.disk);
            named.images.insert(vm.image_digest);
        }
    }
    Some(named)
}

/// The manifests of the stored images the kept references name, each read through its own
/// reference record; `None` when the configuration, one of those records, or its image cannot be
/// read.
fn kept_images(cx: &Context, store: &VmStore, pruned: &mut Pruned) -> Option<BTreeSet<Digest>> {
    let references = match kept_image_references(cx) {
        Ok(references) => references,
        Err(error) => {
            pruned.failures.push(error);
            return None;
        }
    };
    let mut kept = BTreeSet::new();
    for reference in references {
        match store.image_for(&reference) {
            Ok(image) => kept.extend(image.map(|image| image.manifest)),
            Err(error) => {
                pruned.failures.push(error.into());
                return None;
            }
        }
    }
    Some(kept)
}

/// Removes every reference record whose image is no longer stored.
fn remove_stale_references(store: &VmStore, pruned: &mut Pruned) {
    let references = match store.references() {
        Ok(references) => references,
        Err(error) => {
            pruned.failures.push(error.into());
            return;
        }
    };
    // Whether each manifest's image is gone, read once however many references name it; a record
    // whose image cannot be checked stays.
    let mut gone = BTreeMap::new();
    for (path, record) in references {
        let is_gone = *gone.entry(record.manifest).or_insert_with(|| {
            store.image(&record.manifest).map_or_else(
                |error| {
                    pruned.failures.push(error.into());
                    false
                },
                |image| image.is_none(),
            )
        });
        if is_gone && let Err(error) = store.remove_reference(&path) {
            pruned.failures.push(OpError::from(error));
        }
    }
}
