//! The VM backend's parts as operations use them.

mod assets;

pub(crate) use assets::{
    HarnessVersionBy, MAX_GUEST_BYTES, ReadyAssets, VmAssets, ensure_vm_assets,
    listed_assets_missing, prepare_vm_assets, release_guest_key, vm_assets_missing,
};

use pandra_package::Digest;
use pandra_protocol::{OciReference, Reference};

use crate::config::load::load;
use crate::{Context, OpError};

/// The named lock held while the VM backend's parts are downloaded and unpacked.
pub(crate) const VM_ASSETS_LOCK: &str = "vm-assets";

/// The references whose unpacked images `system prune` keeps while no session uses them: the
/// base image this build pins, and every `image` of `[vm]` and of the agents' `vm` tables, each
/// as a run records it.
///
/// # Errors
///
/// The errors of reading the configuration: a configuration that cannot be read keeps every
/// image it might name.
pub(crate) fn kept_image_references(cx: &Context) -> Result<Vec<String>, OpError> {
    let mut written = vec![pandra_vm::pins().base_image.to_owned()];
    if let Some(config) = load(cx)?.configuration() {
        let agents = config.agents.values().map(|agent| &agent.value.vm);
        for table in std::iter::once(&config.vm).chain(agents) {
            written.extend(table.image.as_ref().map(|image| image.value.clone()));
        }
    }
    let mut kept = Vec::new();
    for image in written {
        // A reference a run cannot use names no record either.
        let recorded = match Reference::parse(&image) {
            Ok(Reference::Oci(oci)) => assets::reference_text(&oci),
            _ => image,
        };
        if !kept.contains(&recorded) {
            kept.push(recorded);
        }
    }
    Ok(kept)
}

/// How a run shows the image `reference`: the pinned base image by its name alone, as the
/// configuration would write it, and any other image as it is named.
pub(crate) fn shown_image(reference: &str) -> &str {
    if reference == pandra_vm::pins().base_image {
        reference
            .split_once('@')
            .map_or(reference, |(name, _)| name)
    } else {
        reference
    }
}

/// The reference by digest `reference` names, and its digest; `None` for one that does not parse
/// or has no digest, which the pins' own test rules out.
pub(crate) fn pinned(reference: &str) -> Option<(OciReference, Digest)> {
    match Reference::parse(reference) {
        Ok(Reference::Oci(oci)) => oci.digest.map(|digest| (oci, digest)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::shown_image;

    #[test]
    fn only_the_pinned_base_image_is_shown_by_its_name() {
        let other = "ghcr.io/acme/dev@sha256:0000000000000000000000000000000000000000000000000000000000000000";
        let pinned = pandra_vm::pins().base_image;
        assert_eq!(
            (shown_image(pinned), shown_image(other)),
            ("ghcr.io/pandra-io/vm-base", other)
        );
    }
}
