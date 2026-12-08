//! What `--agent` selects for a remote identity: the installed package and the packages the
//! guild found from the current directory pins, never one that another lockfile pins.

use std::collections::BTreeMap;

use pandra_package::{Digest, Untrusted};
use pandra_project::{GUILD_LOCKFILE, Guild, GuildError};
use pandra_protocol::{ErrorCode, Identity, Reference};
use pandra_state::{HeldBy, Pin, ReferenceRecord, RemoteRef, Store};
use serde_json::json;

use super::short_names::{not_installed, record_pins};
use super::{StoredAgent, held_package, missing_package, no_package_of};
use crate::pull::pinned_reference;
use crate::{Context, OpError};

/// The pins of `record` that the guild found from the current directory records under its
/// lockfile; none outside a guild. The guild is looked for only when the record has a pin.
///
/// # Errors
///
/// `guild_invalid` when something other than a file is at a guild file's path, or the current
/// directory cannot be resolved.
fn scope_pins<'r>(cx: &Context, record: &'r ReferenceRecord) -> Result<Vec<&'r Pin>, OpError> {
    if record.pins.is_empty() {
        return Ok(Vec::new());
    }
    let dir = match Guild::locate(cx.current_dir(), cx.env_vars()) {
        Ok(dir) => dir,
        Err(GuildError::NotFound { .. }) => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    // `locate` gives the canonical directory, as a pin records its lockfile's.
    let lockfile = dir.join(GUILD_LOCKFILE);
    Ok(record
        .pins
        .iter()
        .filter(|pin| pin.lockfile == lockfile)
        .collect())
}

/// The package `--agent` selects for the bare remote `identity`, given as `written`: the
/// installed package or a package of [`scope_pins`], when they are one package.
///
/// # Errors
///
/// `agent_ambiguous` listing each package as its pinned reference, in the message and in
/// `details.references`, when they are several; `agent_not_found` when there is none, listing
/// every pin of the identity, or with the step that pulls a version when nothing pins it; and the
/// errors of reading the store and of looking for the guild.
pub(super) fn select_identity(
    cx: &Context,
    identity: &Identity,
    written: &str,
) -> Result<StoredAgent, OpError> {
    let store = Store::read_only(cx.dirs());
    let Some(record) = store.reference_record(identity)? else {
        return Err(no_package_of(identity));
    };
    let mut selected: BTreeMap<Digest, HeldBy> = BTreeMap::new();
    if let Some(held) = &record.installed {
        selected.insert(held.digest, HeldBy::Installed);
    }
    for pin in scope_pins(cx, &record)? {
        selected.entry(pin.digest).or_insert_with(|| HeldBy::Pin {
            lockfile: pin.lockfile.clone(),
        });
    }
    let reference = |digest: &Digest| {
        let commit = record
            .packages
            .get(digest)
            .and_then(|entry| entry.commit.as_deref());
        pinned_reference(identity, digest, commit)
    };
    if selected.len() > 1 {
        let references: Vec<String> = selected.keys().map(reference).collect();
        let shown: Vec<String> = references
            .iter()
            .map(|reference| Untrusted(reference).to_string())
            .collect();
        return Err(OpError::new(
            ErrorCode::AgentAmbiguous,
            format!(
                "{} names several packages here; name one by its pinned reference: {}",
                Untrusted(written),
                shown.join(", ")
            ),
        )
        .with_details(json!({ "references": references })));
    }
    let Some((digest, held_by)) = selected.pop_first() else {
        let pins = record_pins(&record, |_| true);
        return Err(if pins.is_empty() {
            no_package_of(identity)
        } else {
            not_installed(written, &pins)
        });
    };
    let package = store
        .package(&digest)?
        .ok_or_else(|| missing_package(identity, &digest))?;
    Ok(StoredAgent {
        identity: identity.clone(),
        reference: reference(&digest),
        package,
        held_by,
    })
}

/// Whether `--agent`, given as `input` of the remote identity of `record`, selects a package that
/// a write of the identity's settings can take: for a reference with a tag, a ref, a digest, or a
/// commit, the package it names among what the installed reference and the pins hold, as
/// [`held_package`] finds it; for a bare identity, the installed package or a pin of
/// [`scope_pins`].
///
/// # Errors
///
/// The errors of [`scope_pins`].
pub(super) fn selects_any(
    cx: &Context,
    record: &ReferenceRecord,
    input: &str,
) -> Result<bool, OpError> {
    let remote = match Reference::parse(input) {
        Ok(Reference::Oci(oci)) if oci.is_pinned() => RemoteRef::of_oci(&oci),
        Ok(Reference::Git(git)) if git.git_ref.is_some() => RemoteRef::of_git(&git),
        _ => return Ok(record.installed.is_some() || !scope_pins(cx, record)?.is_empty()),
    };
    Ok(held_package(record, &remote).is_some())
}

/// The refusal of a write through `input`, of the remote identity of `record`, that
/// [`selects_any`] found no package for, when pins hold the identity: `agent_not_found` listing
/// every pin; none when nothing pins it.
pub(super) fn pinned_elsewhere(record: &ReferenceRecord, input: &str) -> Option<OpError> {
    let pins = record_pins(record, |_| true);
    (!pins.is_empty()).then(|| not_installed(input, &pins))
}
