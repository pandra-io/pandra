//! Pulling an OCI package: a stored tag is asked for its digest first; otherwise the manifest,
//! then the blobs the store lacks, each checked against its bound before its request, and the
//! whole package verified in memory before anything is written.

use pandra_fs::error_chain;
use pandra_oci::{FetchedManifest, OciClient, OciClientError, RegistryHost, Session};
use pandra_package::{Limits, MAX_JSON_BYTES, Package, Untrusted};
use pandra_protocol::{ErrorCode, Identity, OciReference, Timestamp};
use pandra_state::{FetchHolder, RecordedFetch, RemoteRef, Store};

use super::{
    Before, Fetched, HeldCopy, Recording, admit_held, before_fetching, check_registry_names,
    held_copy, keep_as, readable, store_fetched,
};
use crate::auth::oci_error;
use crate::net::Net;
use crate::{Context, OpError};

/// Fetches the OCI package `reference` names into the store, or finds it there. A package read
/// from the registry or taken from the store is given to `admit` before anything is kept or
/// recorded for it. A stored copy that cannot be read is downloaded again, and refused once
/// verified, since the store keeps its copy. `source`, a base's source as its definition writes
/// it, names the fetch in its progress and offline refusal. A pin of a reference that names a tag
/// and its digest, as a lockfile pins one, is recorded under the tag.
///
/// # Errors
///
/// `offline_unavailable` with `--offline` unless a pinned reference is recorded,
/// `package_invalid` when verification fails, `store_corrupt` when the store's copy of the digest
/// cannot be read, the registry's errors, which name the login that was used, and `admit`'s.
pub(crate) async fn pull_oci(
    cx: &Context,
    net: &Net<'_>,
    reference: &OciReference,
    source: Option<&str>,
    recording: Recording,
    holder: &FetchHolder,
    admit: impl FnOnce(&Package) -> Result<(), OpError>,
) -> Result<Fetched, OpError> {
    let identity = Identity::of_oci(reference);
    let remote = RemoteRef::of_oci(reference);
    let key = match (holder, &reference.tag) {
        (FetchHolder::Pin { .. }, Some(tag)) => RemoteRef::Tag(tag.clone()),
        _ => remote.clone(),
    };
    let host = RegistryHost::of(reference);
    let repository = reference.repository.as_str();
    let text = reference_text(&identity, reference);
    let store = Store::open(cx.dirs())?;
    let known = match before_fetching(cx, &store, &identity, &remote, &text, source, holder)? {
        Before::Done(fetched) => {
            admit_held(&fetched, admit)?;
            return keep_as(cx, &store, fetched, (&remote, &key), recording, holder).await;
        }
        Before::Fetch(known) => known,
    };
    let client = net.registry()?;
    let mut session = Session::new(host.clone());
    let failed = |error| oci_error(cx, error, &host, &text);
    if let (Some(known), RemoteRef::Tag(tag)) = (known, &remote) {
        let head = client
            .head_manifest(&mut session, repository, tag)
            .await
            .map_err(failed)?;
        if head.digest == Some(known.digest)
            && let Some(known) = readable(known)?
        {
            admit_held(&known, admit)?;
            return keep_as(cx, &store, known, (&remote, &key), recording, holder).await;
        }
    }
    let wanted = match (&reference.digest, &reference.tag) {
        (Some(digest), _) => digest.to_string(),
        (None, Some(tag)) => tag.clone(),
        (None, None) => "latest".to_owned(),
    };
    let fetched = client
        .get_manifest(&mut session, repository, &wanted)
        .await
        .map_err(failed)?;
    let held = held_copy(cx, &store, &fetched.digest, &text)?;
    let package = if let HeldCopy::Readable(package) = held {
        // The registry confirmed it holds these bytes; the store already has them.
        *package
    } else {
        let package = download(&client, &mut session, repository, &fetched, &failed, &text).await?;
        if let HeldCopy::Unreadable(error) = held {
            return Err(error);
        }
        package
    };
    admit(&package)?;
    let (registry_names, mut warnings) = check_registry_names(cx, net, &package, &text).await?;
    let name = Some(package.manifest().name.clone());
    let fetched = store_fetched(
        cx,
        package,
        RecordedFetch {
            identity,
            reference: key,
            digest: fetched.digest,
            name,
            commit: None,
            now: Timestamp::from_system_time(cx.clock().now()),
            registry_names,
            holder: holder.clone(),
        },
        recording,
    )
    .await?;
    warnings.extend(fetched.warnings);
    Ok(Fetched {
        warnings,
        ..fetched
    })
}

/// The package `fetched` describes, its blobs downloaded and verified in memory, each checked
/// against its bound before its request.
///
/// # Errors
///
/// The registry's errors through `failed`, and `package_invalid` when verification fails.
async fn download(
    client: &OciClient<'_>,
    session: &mut Session,
    repository: &str,
    fetched: &FetchedManifest,
    failed: &impl Fn(OciClientError) -> OpError,
    text: &str,
) -> Result<Package, OpError> {
    let max_config = u64::try_from(MAX_JSON_BYTES).expect("the JSON limit fits u64");
    let config = client
        .get_blob(session, repository, &fetched.manifest.config, max_config)
        .await
        .map_err(failed)?;
    let limits = Limits::default();
    let layer = client
        .get_blob(
            session,
            repository,
            &fetched.manifest.layer,
            limits.max_bytes,
        )
        .await
        .map_err(failed)?;
    let (_, package) =
        pandra_package::verify(&fetched.bytes, &config, &layer, &limits).map_err(|error| {
            OpError::new(
                ErrorCode::PackageInvalid,
                format!(
                    "{} is not a valid package: {}",
                    Untrusted(text),
                    error_chain(&error)
                ),
            )
        })?;
    Ok(package)
}

/// The reference as the user would type it: the identity, with `oci://` on a Git host, and the
/// tag or digest.
fn reference_text(identity: &Identity, reference: &OciReference) -> String {
    let base = pandra_protocol::command_reference(identity);
    match (&reference.digest, &reference.tag) {
        (Some(digest), _) => format!("{base}@{digest}"),
        (None, Some(tag)) => format!("{base}:{tag}"),
        (None, None) => base,
    }
}
