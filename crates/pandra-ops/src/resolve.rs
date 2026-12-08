//! Routing an agent reference to what it names: a package in the store, a project directory, a
//! package file, or a remote reference the store does not hold yet, which the caller may fetch;
//! nothing is fetched here. A digest
//! whose package has no identity left names the sessions that keep it, which are read under the
//! store-wide lock.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use pandra_fs::{FsError, StoreLock};
use pandra_package::{Digest, Escaped, Untrusted};
use pandra_protocol::{
    CommandLine, ErrorCode, Identity, LocalName, Reference, ReferenceError, command_reference,
};
use pandra_state::{
    FetchedPackage, HeldBy, PackageUsers, ReferenceRecord, RemoteRef, Store, StoreError,
    StoredPackage,
};
use serde_json::json;

use crate::Remediation;
use crate::error::require_utf8;
use crate::pull::{pinned_reference, without_tag};
use crate::remedy::pandra_command;
use crate::store::{lock_store, package_users};
use crate::{Context, OpError};

mod selection;
mod short_names;

use selection::{pinned_elsewhere, select_identity, selects_any};
pub(crate) use short_names::{
    bare_name_not_found, by_short_name, installed_instead, installed_named, installed_reference,
    not_installed, not_installed_remote, pins_of, record_pins, shared_names,
};
use short_names::{held_by, with_installed_steps};

/// What a reference names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedAgent {
    /// A package in the store, with the identity the reference reached it under.
    Stored(StoredAgent),
    /// A project directory.
    Project {
        /// The canonical path of the directory, which is UTF-8.
        dir: PathBuf,
    },
    /// A package file, which is not read here.
    PackageFile {
        /// The canonical path of the file, which is UTF-8.
        path: PathBuf,
    },
    /// An OCI or Git reference with no package recorded under it: fetching it is the caller's
    /// decision.
    Remote {
        /// The reference.
        reference: Reference,
        /// The reference as typed, for the command that pulls it.
        input: String,
    },
}

/// A package in the store and the identity a reference reached it under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAgent {
    /// The identity the configuration matches, such as the local name.
    pub identity: Identity,
    /// The reference that names exactly this package: the identity pinned to the digest, as in
    /// `reviewer@sha256:...`.
    pub reference: String,
    /// The package.
    pub package: StoredPackage,
    /// What holds the package: the installed reference, a local name, or a lockfile's pin.
    pub held_by: HeldBy,
}

/// The users of stored packages and the store-wide lock they are read under.
pub(crate) type SessionUsers<'a, 'lock> = (&'a StoreLock<'lock>, &'a dyn PackageUsers);

/// Routes `input` as the command-line specification lists references, and finds what it names.
///
/// A local path is canonicalized: a directory is a project and anything else a package file,
/// which is read only by the command that uses it. A local name, pinned or not, and a digest are
/// looked up in the store; a digest with exactly one local name runs under that name. A digest
/// whose package has no identity left is kept only by sessions, which the error lists; they are
/// read under the store-wide lock, taken only then. A Git or OCI reference resolves to what its
/// reference record holds, and to [`ResolvedAgent::Remote`] when the store does not hold it.
///
/// # Errors
///
/// `usage_error` for text that is not a reference, suggesting `./<input>` when such a path
/// exists; `agent_not_found` for a path, name, or digest that names nothing; `name_moved` for a pinned name that names another digest by now;
/// `ambiguous_digest` for a digest with several names; `package_without_identity` for a digest
/// whose package only sessions keep, listing them in `details` (`{"sessions": [...]}`);
/// `reference_without_tag` for an OCI reference without a tag or a digest; `path_invalid` for a
/// path that is not UTF-8; and the errors of reading the store and the session records.
pub async fn resolve_agent(cx: &Context, input: &str) -> Result<ResolvedAgent, OpError> {
    match resolve_in(cx, input, None) {
        // The reference is resolved again under the lock, since a name may have been bound to
        // the digest meanwhile.
        // A dry run takes no lock, so its error does not list the sessions.
        Err(error) if error.code() == ErrorCode::PackageWithoutIdentity && !cx.is_planning() => {
            let store = Store::open(cx.dirs())?;
            let locks = store.lock_dir()?;
            let lock = lock_store(cx, &locks).await?;
            let users = package_users(cx);
            resolve_in(cx, input, Some((&lock, &*users)))
        }
        result => result,
    }
}

/// The identity of the `[agents."<identity>"]` table that `input` names, without fetching
/// anything: a path by its [local identity](Context::local_identity), a local name without its
/// pin, an OCI reference by its repository, a Git reference by its repository and subdirectory,
/// and a bare digest by the one identity the store records for it.
///
/// # Errors
///
/// `usage_error` for text that is not a reference; for a path, `agent_not_found` when it names
/// nothing and `path_invalid` when it is not UTF-8; for a bare digest, the errors of
/// [`resolve_agent`], `ambiguous_digest` among them.
pub(crate) fn identity_of_reference(cx: &Context, input: &str) -> Result<Identity, OpError> {
    let reference = Reference::parse(input).map_err(|error| not_a_reference(cx, input, error))?;
    Ok(match reference {
        Reference::LocalPath(path) => {
            let (ResolvedAgent::Project { dir: canonical }
            | ResolvedAgent::PackageFile { path: canonical }) = local_path(cx, &path)?
            else {
                unreachable!("a local path resolves to a directory or a file");
            };
            cx.local_identity(&canonical)?
        }
        Reference::LocalName(name) => {
            // Read without creating the store, so a refusal leaves nothing behind.
            let store = Store::read_only(cx.dirs());
            if store.names()?.get(&name).is_some() {
                Identity::LocalName(name)
            } else {
                match by_short_name(&store, name.as_str())? {
                    Some(agent) => agent.identity,
                    None => Identity::LocalName(name),
                }
            }
        }
        Reference::PinnedLocalName { name, .. } => Identity::LocalName(name),
        Reference::Oci(oci) => Identity::of_oci(&oci),
        Reference::Git(git) => Identity::of_git(&git),
        // Read without creating the store, so a refusal leaves nothing behind.
        Reference::Digest(digest) => match by_digest(&Store::read_only(cx.dirs()), digest, None)? {
            ResolvedAgent::Stored(stored) => stored.identity,
            ResolvedAgent::Project { .. }
            | ResolvedAgent::PackageFile { .. }
            | ResolvedAgent::Remote { .. } => {
                unreachable!("a digest names a stored package")
            }
        },
    })
}

/// The identity of the `[agents."<identity>"]` table that `config unset --agent` and
/// `config remove --agent` edit through `input`: as [`identity_of_reference`] finds it, except that an absolute path that names
/// nothing, such as a deleted project's directory, is the identity as written, so the settings of
/// a project that no longer exists can be removed. A link that points nowhere names nothing too.
///
/// # Errors
///
/// The errors of [`identity_of_reference`].
pub(crate) fn identity_to_remove(cx: &Context, input: &str) -> Result<Identity, OpError> {
    if let Ok(Reference::LocalPath(path)) = Reference::parse(input)
        && Path::new(&path).is_absolute()
        && let Err(error) = fs::metadata(&path)
        && matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    {
        return Ok(Identity::LocalPath(path));
    }
    identity_of_reference(cx, input)
}

/// The identity of the `[agents."<identity>"]` table a command writes settings into through
/// `input`, as [`identity_of_reference`] finds it, once `--agent` selects a package under it: a
/// local name's; for a reference with a tag, a ref, a digest, or a commit, the package it names
/// among the installed reference and the pins; for a bare identity, the installed package or a pin
/// of the guild found from the current directory. Any package is enough, since the settings apply
/// to every version; a path is not looked up, since it names its project or package file itself. The store
/// is read without creating anything.
///
/// # Errors
///
/// The errors of [`identity_of_reference`]; `agent_not_found` when `--agent` selects no package,
/// listing every pin of the identity when pins hold it, and otherwise with `pandra pull` as the
/// step for a remote identity and `pandra agent list` for a local name; and the errors of reading
/// the store and of looking for the guild.
pub(crate) fn stored_identity_of_reference(cx: &Context, input: &str) -> Result<Identity, OpError> {
    let identity = identity_of_reference(cx, input)?;
    let store = Store::read_only(cx.dirs());
    let held = match &identity {
        Identity::LocalPath(_) => true,
        Identity::LocalName(name) => store.names()?.get(name).is_some(),
        Identity::Oci(_) | Identity::Git(_) => match store.reference_record(&identity)? {
            Some(record) if selects_any(cx, &record, input)? => true,
            Some(record) => match pinned_elsewhere(&record, input) {
                Some(error) => return Err(error),
                None => false,
            },
            None => false,
        },
    };
    if held {
        return Ok(identity);
    }
    Err(match (&identity, Reference::parse(input)) {
        (Identity::LocalName(name), _) => OpError::new(
            ErrorCode::AgentNotFound,
            format!(
                "the store has no package named {name}; `pandra build` and `pandra agent load` \
                 store a package under a local name"
            ),
        )
        .with_remediation(Remediation {
            command: pandra_command(cx, ["agent", "list"]),
            needs_user: false,
            description: "list the agents in the store".to_owned(),
        }),
        // `pandra pull` takes no OCI reference without a tag, which the user then chooses.
        (_, Ok(Reference::Oci(oci))) if !oci.is_pinned() => no_package_of(&identity),
        _ => not_in_store(input),
    })
}

/// The stored package a configuration command reads for `reference`, without fetching: a bare
/// identity selects as [`select_identity`] does, and a pinned reference, a tag, or a name selects
/// the package a run of it takes. A project directory or a package file is not a stored package;
/// those commands build a project themselves.
///
/// # Errors
///
/// The errors of [`resolve_agent`] and of [`select_identity`], and `not_a_stored_agent` for a
/// project or a package file.
pub(crate) fn select_agent_package(cx: &Context, reference: &str) -> Result<StoredAgent, OpError> {
    match Reference::parse(reference) {
        Ok(Reference::Oci(oci)) if !oci.is_pinned() => {
            return select_identity(cx, &Identity::of_oci(&oci), reference);
        }
        Ok(Reference::Git(git)) if git.git_ref.is_none() => {
            return select_identity(cx, &Identity::of_git(&git), reference);
        }
        _ => {}
    }
    match resolve_in(cx, reference, None)? {
        ResolvedAgent::Stored(agent) => Ok(agent),
        ResolvedAgent::Remote { input, .. } => Err(not_installed_remote(cx, &input)),
        ResolvedAgent::Project { .. } | ResolvedAgent::PackageFile { .. } => Err(OpError::new(
            ErrorCode::NotAStoredAgent,
            format!("{} is not a stored agent", Untrusted(reference)),
        )),
    }
}

/// The digest of the stored package a configuration command reads for `reference`, selected
/// without fetching as `--agent` selects it, which a frontend selects when a link names the agent
/// by its identity.
///
/// # Errors
///
/// The errors of [`resolve_agent`], `not_a_stored_agent` for a project or a package file, and
/// `agent_ambiguous` for an identity whose installed package and the current guild's pins are
/// several packages.
pub fn selected_package_digest(cx: &Context, reference: &str) -> Result<Digest, OpError> {
    Ok(*select_agent_package(cx, reference)?.package.digest())
}

/// The failure of a remote reference that is not in the store, with the command that pulls it.
pub(crate) fn not_in_store(input: &str) -> OpError {
    OpError::new(
        ErrorCode::AgentNotFound,
        format!("{} is not in the store", Untrusted(input)),
    )
    .with_remediation(Remediation {
        command: CommandLine::new(["pandra", "pull", input]),
        needs_user: false,
        description: "fetch the agent into the store".to_owned(),
    })
}

/// The failure of a remote `identity` under which the store holds no package, with the command
/// that pulls one.
pub(super) fn no_package_of(identity: &Identity) -> OpError {
    OpError::new(
        ErrorCode::AgentNotFound,
        format!(
            "no package of {} is in the store",
            Untrusted(identity.to_string())
        ),
    )
    .with_remediation(Remediation {
        // A Git identity alone pulls its default branch; an OCI one needs a tag.
        command: CommandLine::new([
            "pandra".to_owned(),
            "pull".to_owned(),
            match identity {
                Identity::Git(_) => command_reference(identity),
                _ => format!("{}:TAG", command_reference(identity)),
            },
        ]),
        needs_user: false,
        description: "fetch a version of the agent into the store".to_owned(),
    })
}

/// Resolves `input` as [`resolve_agent`] does, for a caller that may hold the store-wide lock.
///
/// With `session_users`, the sessions that keep a package without identity are listed from it;
/// without, that package is still `package_without_identity`, but nothing lists its sessions.
pub(crate) fn resolve_in(
    cx: &Context,
    input: &str,
    session_users: Option<SessionUsers<'_, '_>>,
) -> Result<ResolvedAgent, OpError> {
    let reference = Reference::parse(input).map_err(|error| not_a_reference(cx, input, error))?;
    match reference {
        Reference::LocalPath(path) => local_path(cx, &path),
        Reference::LocalName(name) => by_bare_name(cx, &cx.store()?, name),
        Reference::PinnedLocalName { name, digest } => {
            by_name(&cx.store()?, name, Some(digest)).map_err(|error| with_list_step(cx, error))
        }
        Reference::Digest(digest) => by_digest(&cx.store()?, digest, session_users),
        Reference::Oci(oci) if !oci.is_pinned() => Err(without_tag(input)),
        reference @ (Reference::Git(_) | Reference::Oci(_)) => {
            by_record(&cx.store()?, reference, input)
        }
    }
}

/// The package `record` holds for `remote`, with its commit: a tag, ref, or default branch by its
/// key, a digest or commit among the record's packages, so a printed pin resolves without a key
/// of its own. Resolving and pulling both look it up here.
pub(crate) fn recorded_package(
    record: &ReferenceRecord,
    remote: &RemoteRef,
) -> Option<(Digest, Option<String>)> {
    let packages = &record.packages;
    match remote {
        RemoteRef::PinnedDigest(digest) => packages
            .get(digest)
            .map(|fetched| (*digest, fetched.commit.clone())),
        RemoteRef::PinnedCommit(commit) => packages
            .iter()
            .find(|(_, fetched)| fetched.commit.as_deref() == Some(commit.as_str()))
            .map(|(digest, fetched)| (*digest, fetched.commit.clone())),
        remote => {
            let key = remote.key();
            let installed = record
                .installed
                .as_ref()
                .filter(|held| held.key == key)
                .map(|held| held.digest);
            let pinned = || {
                record
                    .pins
                    .iter()
                    .find(|pin| pin.key == key)
                    .map(|pin| pin.digest)
            };
            installed.or_else(pinned).map(|digest| {
                (
                    digest,
                    packages
                        .get(&digest)
                        .and_then(|fetched| fetched.commit.clone()),
                )
            })
        }
    }
}

/// The package recorded under a remote reference: a tag, ref, or default branch by its key, a
/// digest or commit among the record's packages; `Remote` when none is recorded.
fn by_record(store: &Store, reference: Reference, input: &str) -> Result<ResolvedAgent, OpError> {
    let (identity, remote) = match &reference {
        Reference::Oci(oci) => (Identity::of_oci(oci), RemoteRef::of_oci(oci)),
        Reference::Git(git) => (Identity::of_git(git), RemoteRef::of_git(git)),
        _ => unreachable!("only remote references have records"),
    };
    let found = store
        .reference_record(&identity)?
        .and_then(|record| held_package(&record, &remote));
    let Some((digest, commit, held_by)) = found else {
        return Ok(ResolvedAgent::Remote {
            reference,
            input: input.to_owned(),
        });
    };
    let Some(package) = store.package(&digest)? else {
        return Err(missing_package(&identity, &digest));
    };

    Ok(ResolvedAgent::Stored(StoredAgent {
        reference: pinned_reference(&identity, &digest, commit.as_deref()),
        identity,
        package,
        held_by,
    }))
}

/// The package `remote` names among what `record` holds: a tag, ref, or default branch only as
/// the installed reference, a digest or commit as the installed package or a pinned one. A fetch
/// entry alone resolves nothing.
pub(super) fn held_package(
    record: &ReferenceRecord,
    remote: &RemoteRef,
) -> Option<(Digest, Option<String>, HeldBy)> {
    let (digest, commit) = recorded_package(record, remote)?;
    let held_by = match remote {
        RemoteRef::PinnedDigest(_) | RemoteRef::PinnedCommit(_) => held_by(record, &digest)?,
        _ => {
            let installed = record.installed.as_ref()?;
            if installed.key != remote.key() || installed.digest != digest {
                return None;
            }
            HeldBy::Installed
        }
    };
    Some((digest, commit, held_by))
}

/// The package the bare name `name` names: its local name, else the one installed agent whose
/// short name it is.
///
/// # Errors
///
/// `agent_ambiguous` for a short name several installed agents have; `agent_not_found` listing
/// the pins of an agent with that short name that nothing installed, and otherwise naming the
/// name, with the step `pandra agent list`; and the errors of reading the store.
fn by_bare_name(cx: &Context, store: &Store, name: LocalName) -> Result<ResolvedAgent, OpError> {
    if store.names()?.get(&name).is_some() {
        return by_name(store, name, None).map_err(|error| with_list_step(cx, error));
    }
    if let Some(agent) = by_short_name(store, name.as_str())? {
        return Ok(ResolvedAgent::Stored(agent));
    }
    Err(bare_name_not_found(cx, store, name))
}

/// The usage error for text that is not a reference; when the text is a path that exists, the
/// message says how to write it as one.
pub(crate) fn not_a_reference(cx: &Context, input: &str, error: ReferenceError) -> OpError {
    let is_path = matches!(error, ReferenceError::NotALocalName { .. })
        && !input.is_empty()
        && cx.current_dir().join(input).symlink_metadata().is_ok();
    let error = OpError::from(error);
    if is_path {
        OpError::new(
            ErrorCode::UsageError,
            format!("{error}; to use the path, write `./{}`", Untrusted(input)),
        )
    } else {
        error
    }
}

/// A project directory or package file, by its canonical path.
pub(crate) fn local_path(cx: &Context, input: &str) -> Result<ResolvedAgent, OpError> {
    let path = cx.current_dir().join(input);
    let canonical = match fs::canonicalize(&path) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(OpError::new(
                ErrorCode::AgentNotFound,
                format!(
                    "{}: there is no project directory or package file",
                    Escaped(path.display())
                ),
            ));
        }
        Err(source) => {
            return Err(FsError::Io {
                operation: "resolve the path",
                path,
                source,
            }
            .into());
        }
    };
    require_utf8(&canonical)?;
    let is_dir = fs::metadata(&canonical)
        .map_err(|source| FsError::Io {
            operation: "read the metadata",
            path: canonical.clone(),
            source,
        })?
        .is_dir();
    Ok(if is_dir {
        ResolvedAgent::Project { dir: canonical }
    } else {
        ResolvedAgent::PackageFile { path: canonical }
    })
}

/// The package a local name names, which must be `pinned` when it is given.
pub(crate) fn by_name(
    store: &Store,
    name: LocalName,
    pinned: Option<Digest>,
) -> Result<ResolvedAgent, OpError> {
    let names = store.names()?;
    let Some(record) = names.get(&name) else {
        return Err(StoreError::NameNotFound { name }.into());
    };
    if pinned.is_some_and(|pinned| pinned != record.digest) {
        return Err(StoreError::NameMoved {
            name,
            now: record.digest,
        }
        .into());
    }
    stored(store, name, record.digest)
}

/// The package with `digest`, under its one identity: a remote identity or a local name.
fn by_digest(
    store: &Store,
    digest: Digest,
    session_users: Option<SessionUsers<'_, '_>>,
) -> Result<ResolvedAgent, OpError> {
    match digest_identity(store, &digest)? {
        None => Err(without_identity(store, &digest, session_users)?),
        Some(Identity::LocalName(name)) => stored(store, name, digest),
        Some(identity) => {
            let Some(package) = store.package(&digest)? else {
                return Err(missing_package(&identity, &digest));
            };
            let held_by = store
                .reference_record(&identity)?
                .and_then(|record| held_by(&record, &digest))
                .unwrap_or(HeldBy::Installed);
            Ok(ResolvedAgent::Stored(StoredAgent {
                reference: pinned_of(store, &identity, &digest)?,
                identity,
                package,
                held_by,
            }))
        }
    }
}

/// The stored package a bare digest names when no identity holds it any more and only sessions
/// keep it, which `agent inspect` and `agent trust` take by its digest, so the steps a resume of
/// such a session prints work as given.
///
/// # Errors
///
/// The errors of reading the records and the store.
pub(crate) fn session_only_digest(
    cx: &Context,
    input: &str,
) -> Result<Option<(Digest, StoredPackage)>, OpError> {
    let Ok(Reference::Digest(digest)) = Reference::parse(input) else {
        return Ok(None);
    };
    let store = cx.store()?;
    if digest_identity(&store, &digest)?.is_some() {
        return Ok(None);
    }
    Ok(store.package(&digest)?.map(|package| (digest, package)))
}

/// The failure of a reference record that names a package the store does not hold.
pub(super) fn missing_package(identity: &Identity, digest: &Digest) -> OpError {
    OpError::new(
        ErrorCode::StoreCorrupt,
        format!(
            "the record of {} names {digest}, which is not in the store",
            Untrusted(identity.to_string())
        ),
    )
}

/// `error` with the step `pandra agent list` when it is a name that names nothing.
pub(crate) fn with_list_step(cx: &Context, error: OpError) -> OpError {
    if error.code() != ErrorCode::AgentNotFound {
        return error;
    }
    error.with_remediation(Remediation {
        command: pandra_command(cx, ["agent", "list"]),
        needs_user: false,
        description: "list the agents in the store".to_owned(),
    })
}

/// The one identity a bare digest names, from the reference records and the local names, or
/// `None` when it has none. Every command that takes a bare digest selects by it.
///
/// # Errors
///
/// `ambiguous_digest` listing a pinned reference per identity when there are several, in the
/// message and in `details.references`, and the errors of reading the records.
pub(crate) fn digest_identity(store: &Store, digest: &Digest) -> Result<Option<Identity>, OpError> {
    let mut identities = store.identities(digest)?;
    if identities.len() <= 1 {
        return Ok(identities.pop());
    }
    let references = identities
        .iter()
        .map(|identity| pinned_of(store, identity, digest))
        .collect::<Result<Vec<_>, _>>()?;
    let shown: Vec<String> = references
        .iter()
        .map(|reference| Untrusted(reference).to_string())
        .collect();
    Err(OpError::new(
        ErrorCode::AmbiguousDigest,
        format!(
            "{digest} is stored under several identities; name one of them: {}",
            shown.join(", ")
        ),
    )
    .with_details(json!({ "references": references })))
}

/// The placeholder a step writes for the reference the user chooses among an ambiguous digest's
/// `details.references`.
pub(crate) const REFERENCE_PLACEHOLDER: &str = "AGENT";

/// Who may take a step that runs a command with the reference to use instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepTaker {
    /// Anyone, an AI agent included.
    Anyone,
    /// The user only, as for a command that approves a package.
    User,
}

/// `error` with the steps that run the command `step` builds with the reference to use instead,
/// which anyone may take: for an ambiguous digest or short name, whose message and
/// `details.references` name the candidates, one step with [`REFERENCE_PLACEHOLDER`] in the
/// reference's place; for a reference the store has not installed, the steps of
/// [`with_installed_steps`]; any other error as it is.
pub(crate) fn with_reference_steps(
    error: OpError,
    step: impl FnOnce(&str) -> CommandLine,
) -> OpError {
    with_reference_steps_for(error, step, StepTaker::Anyone)
}

/// As [`with_reference_steps`], with steps that `taker` may take.
pub(crate) fn with_reference_steps_for(
    error: OpError,
    step: impl FnOnce(&str) -> CommandLine,
    taker: StepTaker,
) -> OpError {
    match error.code() {
        ErrorCode::AmbiguousDigest | ErrorCode::AgentAmbiguous => {
            let needs_user = error.code() == ErrorCode::AgentAmbiguous || taker == StepTaker::User;
            error.with_remediation(Remediation {
                command: step(REFERENCE_PLACEHOLDER),
                needs_user,
                description: "use the reference you choose".to_owned(),
            })
        }
        ErrorCode::AgentNotFound if error.remediation().is_empty() => {
            with_installed_steps(error, step, taker)
        }
        _ => error,
    }
}

/// The references an ambiguous digest's refusal lists in `details.references`; none for another
/// error.
pub(crate) fn ambiguous_references(error: &OpError) -> Vec<String> {
    error
        .details()
        .and_then(|details| details.get("references"))
        .and_then(serde_json::Value::as_array)
        .map_or_default(|references| {
            references
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

/// The stored package of a bare digest that several identities hold, which the commands that act
/// on its bytes alone (`agent save` and `agent inspect`) take by its digest; `None` for any
/// other reference.
///
/// # Errors
///
/// The errors of reading the records and the store.
pub(crate) fn held_by_several(
    cx: &Context,
    input: &str,
) -> Result<Option<(Digest, StoredPackage)>, OpError> {
    let Ok(Reference::Digest(digest)) = Reference::parse(input) else {
        return Ok(None);
    };
    let store = cx.store()?;
    if store.identities(&digest)?.len() <= 1 {
        return Ok(None);
    }
    Ok(store.package(&digest)?.map(|package| (digest, package)))
}

/// What the record of the remote `identity` says about fetching `digest`, if it holds it.
///
/// # Errors
///
/// The store's errors.
pub(crate) fn fetched_package(
    store: &Store,
    identity: &Identity,
    digest: &Digest,
) -> Result<Option<FetchedPackage>, OpError> {
    Ok(store
        .reference_record(identity)?
        .and_then(|mut record| record.packages.remove(digest)))
}

/// The reference that names exactly `digest` under `identity`: by its recorded commit for Git.
pub(crate) fn pinned_of(
    store: &Store,
    identity: &Identity,
    digest: &Digest,
) -> Result<String, OpError> {
    let commit = match identity {
        Identity::Git(_) => fetched_package(store, identity, digest)?.and_then(|f| f.commit),
        _ => None,
    };
    Ok(pinned_reference(identity, digest, commit.as_deref()))
}

/// The error for a digest that no identity names, or the error of reading what decides it: a
/// package that only sessions keep, listed from `session_users` when given, or nothing at all.
fn without_identity(
    store: &Store,
    digest: &Digest,
    session_users: Option<SessionUsers<'_, '_>>,
) -> Result<OpError, OpError> {
    let not_found = || {
        OpError::new(
            ErrorCode::AgentNotFound,
            format!("no stored agent has the digest {digest}"),
        )
    };
    if store.package(digest)?.is_none() {
        return Ok(not_found());
    }
    let kept =
        format!("{digest} has no identity left and is kept only for the sessions that use it");
    let Some((lock, users)) = session_users else {
        return Ok(OpError::new(ErrorCode::PackageWithoutIdentity, kept));
    };
    let sessions: Vec<String> = users
        .users_of(lock, digest)?
        .into_iter()
        .map(|user| user.session_id)
        .collect();
    if sessions.is_empty() {
        // Left behind by an interrupted release, the package names no agent.
        return Ok(not_found());
    }
    Ok(OpError::new(
        ErrorCode::PackageWithoutIdentity,
        format!(
            "{kept}; resume one of them by its session ID instead: {}",
            sessions.join(", ")
        ),
    )
    .with_details(json!({ "sessions": sessions })))
}

/// The stored package `name` names, which is `digest`.
fn stored(store: &Store, name: LocalName, digest: Digest) -> Result<ResolvedAgent, OpError> {
    let Some(package) = store.package(&digest)? else {
        return Err(OpError::new(
            ErrorCode::AgentNotFound,
            format!("the local name {name} names {digest}, which is not in the store"),
        ));
    };
    Ok(ResolvedAgent::Stored(StoredAgent {
        reference: format!("{name}@{digest}"),
        identity: Identity::LocalName(name),
        package,
        held_by: HeldBy::LocalName,
    }))
}

impl Context {
    /// The identity of the project directory or package file at the canonical path `canonical`:
    /// the same path in the repository's main worktree when it lies in a linked worktree, as
    /// [`pandra_git::main_worktree_path`] finds it with the context's environment, else
    /// `canonical` itself.
    ///
    /// # Errors
    ///
    /// `path_invalid` when the path is not UTF-8.
    pub(crate) fn local_identity(&self, canonical: &Path) -> Result<Identity, OpError> {
        let identity = pandra_git::main_worktree_path(canonical, self.env_vars());
        let path = identity.as_deref().unwrap_or(canonical);
        Ok(Identity::LocalPath(require_utf8(path)?.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use pandra_protocol::LocalName;
    use pandra_test_support::{TempDir, hermetic_env};

    use super::*;
    use crate::testing::ContextBuilder;
    use crate::{BuildOutput, BuildRequest, LockfileMode, build};

    fn context(temp: &TempDir, dir: &Path) -> Context {
        ContextBuilder::new(dir)
            .vars(hermetic_env(temp.path()))
            .build()
            .expect("HOME is set")
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(future)
    }

    /// A project made by `pandra init` in `temp/reviewer`.
    fn project(temp: &TempDir) -> PathBuf {
        let dir = temp.path().join("reviewer");
        fs::create_dir(&dir).expect("create the project directory");
        block_on(crate::init(
            &context(temp, &dir),
            crate::InitRequest::default(),
        ))
        .expect("init");
        dir
    }

    /// Builds the project into the store under `name` and returns the digest's reference.
    fn store_as(cx: &Context, name: &str) -> String {
        let document = block_on(build(
            cx,
            BuildRequest {
                project: None,
                output: BuildOutput::Store {
                    name: Some(LocalName::try_new(name).expect("a name")),
                },
                lockfile: LockfileMode::Frozen,
            },
        ))
        .expect("build");
        document.package.package_digest.to_string()
    }

    #[test]
    fn identity_rows() {
        let temp = TempDir::new();
        let dir = project(&temp);
        let cx = context(&temp, temp.path());
        let canonical = fs::canonicalize(&dir).expect("canonical");
        let digest = "0".repeat(64);
        let name = |text: &str| Identity::LocalName(LocalName::try_new(text).expect("a name"));
        let rows = [
            (
                "./reviewer".to_owned(),
                Identity::LocalPath(canonical.to_str().expect("UTF-8").to_owned()),
            ),
            ("reviewer".to_owned(), name("reviewer")),
            (format!("reviewer@sha256:{digest}"), name("reviewer")),
            (
                "ghcr.io/acme/notifier".to_owned(),
                Identity::Oci("ghcr.io/acme/notifier".to_owned()),
            ),
            (
                "ghcr.io/acme/notifier:1.0.0".to_owned(),
                Identity::Oci("ghcr.io/acme/notifier".to_owned()),
            ),
            (
                "github.com/acme/agents//reviewer".to_owned(),
                Identity::Git("github.com/acme/agents//reviewer".to_owned()),
            ),
        ];
        for (input, expected) in rows {
            assert_eq!(
                identity_of_reference(&cx, &input).expect("an identity"),
                expected,
                "{input}"
            );
        }

        let cx = context(&temp, &dir);
        let stored = store_as(&cx, "first");
        assert_eq!(
            identity_of_reference(&cx, &stored).expect("one identity"),
            name("first")
        );
        // A copy of the project in another directory builds the same package.
        let copy = temp.path().join("copy");
        fs::create_dir(&copy).expect("create the copy");
        for file in ["pandra.toml", "instructions.md"] {
            fs::copy(dir.join(file), copy.join(file)).expect("copy the project");
        }
        store_as(&context(&temp, &copy), "second");
        let error = identity_of_reference(&cx, &stored).expect_err("two identities");
        assert_eq!(error.code(), ErrorCode::AmbiguousDigest);
    }

    /// A bare identity that nothing holds gives the step that pulls a version: the default branch
    /// of a Git identity. The lookup creates no store directory.
    #[test]
    fn a_bare_identity_nothing_holds_pulls_a_version() {
        let temp = TempDir::new();
        let cx = context(&temp, temp.path());

        let empty = select_agent_package(&cx, "https://git.example.com/acme/agents.git//r")
            .expect_err("nothing pulled");

        assert_eq!(
            empty.to_error_object().remediation[0].command.as_deref(),
            Some("pandra pull https://git.example.com/acme/agents.git//r")
        );
        assert!(
            !cx.dirs().data_dir().exists(),
            "the lookup created the store"
        );
    }
}
