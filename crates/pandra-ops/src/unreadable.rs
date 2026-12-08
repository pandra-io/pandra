//! The error of a stored package that cannot be read: it names the reference the command reached
//! the package by and gives the steps that bring that reference back, so a user who ran a remote
//! reference can tell that the problem is the local store's copy.

use std::fs;
use std::path::Path;

use pandra_package::{Digest, Manifest, OciArtifact, Package, Untrusted};
use pandra_protocol::{ErrorCode, Identity, Issue, IssueCode, LocalName};
use pandra_state::{HeldBy, LocalNames, NameOrigin, Store, StoreError, StoredPackage};

use crate::pull::pinned_reference;
use crate::remedy::pandra_command_elsewhere;
use crate::{Context, OpError, Remediation, StoredAgent};

/// How a command reached a stored package.
pub(crate) enum Reached<'a> {
    /// Under `identity`, by `reference`, the text the command was given, such as
    /// `ghcr.io/acme/reviewer:1.2.0` for a run of that tag, or a guild member's pinned reference.
    Agent {
        identity: &'a Identity,
        reference: &'a str,
    },
    /// By its digest alone.
    Digest,
    /// As the package of a session of `identity`, whose `new_session` step starts a new session.
    Resumed {
        identity: &'a Identity,
        new_session: Remediation,
    },
    /// By a fetch of `reference` that has just downloaded or built the package; no step, since
    /// the fetch already ran and a pull of another reference fetches the same digest.
    Fetched { reference: &'a str },
}

/// Reads `package` whole, checked against its digest.
///
/// # Errors
///
/// As [`unreadable_error`] maps the errors of [`StoredPackage::read`].
pub(crate) fn read_package(
    cx: &Context,
    package: &StoredPackage,
    reached: Reached<'_>,
) -> Result<Package, OpError> {
    package
        .read()
        .map_err(|error| unreadable_error(cx, package, reached, error))
}

/// Reads `package` as its OCI artifact, checked against its digest.
///
/// # Errors
///
/// As [`unreadable_error`] maps the errors of [`StoredPackage::artifact`].
pub(crate) fn read_artifact(
    cx: &Context,
    package: &StoredPackage,
    reached: Reached<'_>,
) -> Result<OciArtifact, OpError> {
    package
        .artifact()
        .map_err(|error| unreadable_error(cx, package, reached, error))
}

/// Reads the manifest of `package` alone.
///
/// # Errors
///
/// As [`unreadable_error`] maps the errors of [`StoredPackage::manifest`].
pub(crate) fn read_manifest(
    cx: &Context,
    package: &StoredPackage,
    reached: Reached<'_>,
) -> Result<Manifest, OpError> {
    package
        .manifest()
        .map_err(|error| unreadable_error(cx, package, reached, error))
}

/// The error of `error`, met reading `package`: [`StoreError::Corrupt`] is `store_corrupt` naming
/// how the command reached the package, with the steps that bring it back; any other error is
/// converted as usual, so a failure to read the files stays `io_error` without steps.
pub(crate) fn unreadable_error(
    cx: &Context,
    package: &StoredPackage,
    reached: Reached<'_>,
    error: StoreError,
) -> OpError {
    let StoreError::Corrupt { reason, .. } = error else {
        return error.into();
    };
    let digest = package.digest();
    let store = Store::read_only(cx.dirs());
    let (package_text, steps) = match reached {
        Reached::Agent {
            identity,
            reference,
        } => (
            format!("{} ({digest})", Untrusted(reference)),
            identity_steps(cx, &store, identity, digest),
        ),
        Reached::Digest => (
            format!("the package {digest}"),
            digest_steps(cx, &store, digest),
        ),
        Reached::Fetched { reference } => (
            format!("{} ({digest})", Untrusted(reference)),
            Ok(Vec::new()),
        ),
        Reached::Resumed {
            identity,
            new_session,
        } => (
            format!("{} ({digest})", Untrusted(identity.to_string())),
            identity_steps(cx, &store, identity, digest).map(|mut steps| {
                steps.push(new_session);
                steps
            }),
        ),
    };
    let message = format!("the local store's copy of {package_text} cannot be read: {reason}");
    match steps {
        Ok(steps) => OpError::new(ErrorCode::StoreCorrupt, message).with_remediations(steps),
        // A record the steps need that cannot be read is a refusal of its own.
        Err(error) => error,
    }
}

/// The blocker of `agent list` for `agent`'s package when it cannot be read: the error a run of
/// its row gives, as an issue, naming a local name by itself and a remote package by the row's
/// reference; `None` when it reads.
///
/// # Errors
///
/// The errors of reading the package other than `store_corrupt`.
pub(crate) fn listed_blocker(cx: &Context, agent: &StoredAgent) -> Result<Option<Issue>, OpError> {
    let reference = match &agent.identity {
        Identity::LocalName(name) => name.to_string(),
        _ => agent.reference.clone(),
    };
    let reached = Reached::Agent {
        identity: &agent.identity,
        reference: &reference,
    };
    match read_package(cx, &agent.package, reached) {
        Ok(_) => Ok(None),
        Err(error) if error.code() == ErrorCode::StoreCorrupt => Ok(Some(Issue {
            code: IssueCode::StoreCorrupt,
            message: error.to_error_object().message,
            details: None,
        })),
        Err(error) => Err(error),
    }
}

/// The steps of each identity that holds `digest`, remote identities first, as
/// [`Store::identities`] orders them; none for a digest only sessions keep. The name list is read
/// once for every name.
fn digest_steps(cx: &Context, store: &Store, digest: &Digest) -> Result<Vec<Remediation>, OpError> {
    let mut steps = Vec::new();
    for identity in store.remote_identities(digest)? {
        steps.extend(pull_steps(cx, store, &identity, digest)?);
    }
    let names = store.names()?;
    steps.extend(
        names
            .names_for(digest)
            .into_iter()
            .filter_map(|name| name_step(cx, &names, name, digest)),
    );
    Ok(steps)
}

/// The steps that bring `identity` back to a readable package: a local name's build or load
/// again, while its project or file is there, and a pull of each reference of a remote identity
/// that holds `digest`. None when `identity` no longer names `digest`.
fn identity_steps(
    cx: &Context,
    store: &Store,
    identity: &Identity,
    digest: &Digest,
) -> Result<Vec<Remediation>, OpError> {
    match identity {
        Identity::LocalName(name) => Ok(name_step(cx, &store.names()?, name, digest)
            .into_iter()
            .collect()),
        Identity::Oci(_) | Identity::Git(_) => pull_steps(cx, store, identity, digest),
        Identity::LocalPath(_) => Ok(Vec::new()),
    }
}

/// The step that stores `name` again: its project built again while `pandra.toml` is there, or
/// its package file loaded again while the file is there; none when `name` no longer names
/// `digest`.
fn name_step(
    cx: &Context,
    names: &LocalNames,
    name: &LocalName,
    digest: &Digest,
) -> Option<Remediation> {
    let record = names.get(name).filter(|record| record.digest == *digest)?;
    match &record.origin {
        NameOrigin::Build { project_dir }
            if is_file(&Path::new(project_dir).join("pandra.toml")) =>
        {
            Some(Remediation {
                command: pandra_command_elsewhere(
                    cx,
                    ["build", project_dir.as_str(), "--name", name.as_str()],
                ),
                needs_user: false,
                description: "build the project again under its local name".to_owned(),
            })
        }
        NameOrigin::Load { file } if is_file(Path::new(file)) => Some(Remediation {
            command: pandra_command_elsewhere(
                cx,
                ["agent", "load", file.as_str(), "--name", name.as_str()],
            ),
            needs_user: false,
            description: "load the package file again under its local name".to_owned(),
        }),
        NameOrigin::Build { .. } | NameOrigin::Load { .. } => None,
    }
}

/// A pull that brings `digest` of the remote `identity` back: of its installed reference when
/// that holds it, else of its pinned reference when a pin holds it.
fn pull_steps(
    cx: &Context,
    store: &Store,
    identity: &Identity,
    digest: &Digest,
) -> Result<Vec<Remediation>, OpError> {
    let Some(record) = store.reference_record(identity)? else {
        return Ok(Vec::new());
    };
    // Every pin of one digest has the same pinned reference.
    let reference = match record.holders(digest).first() {
        Some(holder) if holder.held_by == HeldBy::Installed => holder.command_text(),
        Some(_) => {
            let commit = record
                .packages
                .get(digest)
                .and_then(|entry| entry.commit.as_deref());
            pinned_reference(identity, digest, commit)
        }
        None => return Ok(Vec::new()),
    };
    Ok(vec![Remediation {
        command: pandra_command_elsewhere(cx, ["pull".to_owned(), reference]),
        needs_user: false,
        description: "fetch the agent again into the store".to_owned(),
    }])
}

/// Whether `path` is a file, following links as the step's command will.
fn is_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}
