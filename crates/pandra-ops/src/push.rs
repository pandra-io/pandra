//! `pandra push`: publishing the current project or a stored package to an OCI registry as its
//! exact bytes. Nothing changes locally: no package, name, reference, or approval is written.

use std::fs;

use pandra_fs::NetworkMode;
use pandra_oci::{RegistryHost, Session};
use pandra_package::{OciArtifact, Untrusted, is_oci_tag, parse_manifest};
use pandra_protocol::{
    CommandLine, ErrorCode, Identity, Issue, PushDocument, PushedPackage, Reference,
    SCHEMA_VERSION, command_reference,
};

use crate::auth::oci_error;
use crate::net::Net;
use crate::project::{LockfileMode, build_project};
use crate::remedy::pandra_command;
use crate::resolve::{not_installed_remote, with_reference_steps};
use crate::unreadable::{Reached, read_artifact, read_manifest};
use crate::{Context, OpError, Remediation, ResolvedAgent, resolve_agent};

/// What `push` is asked for.
#[derive(Debug, Clone)]
pub struct PushRequest {
    /// The OCI reference to push to, with or without a tag, as typed.
    pub destination: String,
    /// What is pushed.
    pub source: PushSource,
}

/// What `push` publishes: the current directory's project, or a package in the store.
#[derive(Debug, Clone)]
pub enum PushSource {
    /// The project in the current directory, built as `pandra build` builds it.
    Project {
        /// Whether the lockfile may be brought up to date first.
        lockfile: LockfileMode,
    },
    /// A package in the store, named by its digest, local name, or reference (`--from`).
    Stored {
        /// The reference as typed.
        reference: String,
    },
}

/// The package a push publishes, before anything is sent.
struct Source {
    artifact: OciArtifact,
    name: String,
    version: Option<String>,
    /// What the document reports the package was pushed from.
    from: String,
    warnings: Vec<Issue>,
}

/// Pushes the current project, built as `pandra build` builds it, or a stored package to an OCI
/// registry. Blobs the registry has are not uploaded again; the manifest is always put.
///
/// # Errors
///
/// `usage_error` for a destination that is not an OCI reference or names a digest, for a stored source
/// that is a local path, a remote reference not in the store, or no reference, and for a package
/// without a usable version; `offline_unavailable` with `--offline`, before anything is built;
/// and the errors of the build and the registry, which name the login that was used.
pub async fn push(cx: &Context, request: PushRequest) -> Result<PushDocument, OpError> {
    let Ok(Reference::Oci(destination)) = Reference::parse(&request.destination) else {
        return Err(OpError::usage(
            "DESTINATION must be an OCI reference such as ghcr.io/acme/reviewer[:tag]",
        ));
    };
    if destination.digest.is_some() {
        return Err(OpError::usage(
            "a push destination names a tag, not a digest; the digest is the result",
        ));
    }
    if let PushSource::Stored { reference } = &request.source {
        refuse_local_path(cx, reference)?;
    }
    if cx.network() == NetworkMode::Offline {
        return Err(OpError::new(
            ErrorCode::OfflineUnavailable,
            "`pandra push` uploads to the registry, which --offline does not allow",
        ));
    }
    let source = source(cx, &request).await?;
    let Some(version) = source.version else {
        return Err(OpError::usage(
            "the package has no version; set `version` in pandra.toml",
        ));
    };
    let tag = match destination.tag.clone() {
        Some(tag) => tag,
        None if !is_oci_tag(&version) => {
            let why = if version.contains('+') {
                " because of its build metadata"
            } else {
                ""
            };
            return Err(OpError::usage(format!(
                "version {} is not a valid OCI tag{why}",
                Untrusted(&version)
            ))
            .with_remediation(Remediation {
                command: push_command(cx, &format!("{}:TAG", request.destination), &request.source),
                needs_user: false,
                description: "push it with a tag you choose".to_owned(),
            }));
        }
        None => version.clone(),
    };
    let host = RegistryHost::of(&destination);
    let to = format!(
        "{}:{tag}",
        command_reference(&Identity::of_oci(&destination))
    );
    let failed = |error| oci_error(cx, error, &host, &to);
    let net = Net::new(cx);
    let client = net.registry()?;
    let mut session = Session::new(host.clone());
    let artifact = &source.artifact;
    // The descriptors come from the manifest as it is, never recomputed from the package.
    let manifest = parse_manifest(artifact.manifest_bytes()).map_err(|error| {
        OpError::new(
            ErrorCode::PackageInvalid,
            format!("the package's manifest does not read: {error}"),
        )
    })?;
    for (descriptor, bytes) in [
        (&manifest.config, artifact.config()),
        (&manifest.layer, artifact.layer()),
    ] {
        client
            .upload_blob(
                &mut session,
                &destination.repository,
                &descriptor.digest,
                bytes,
            )
            .await
            .map_err(failed)?;
    }
    let digest = client
        .put_manifest(
            &mut session,
            &destination.repository,
            &tag,
            artifact.manifest_bytes(),
        )
        .await
        .map_err(failed)?;
    Ok(PushDocument {
        schema_version: SCHEMA_VERSION.to_owned(),
        pushed: PushedPackage {
            name: source.name,
            version,
            from: source.from,
            to,
            package_digest: digest,
        },
        warnings: source.warnings,
    })
}

/// `pandra push DESTINATION`, with `--from REF` for a stored source.
fn push_command(cx: &Context, destination: &str, source: &PushSource) -> CommandLine {
    let mut words = vec!["push", destination];
    if let PushSource::Stored { reference } = source {
        words.extend(["--from", reference.as_str()]);
    }
    pandra_command(cx, words)
}

/// Refuses a `--from` REF that is a local path: only a package in the store is pushed from, so a
/// project is pushed from its own directory and a package file is loaded first. Only the path's
/// metadata is read, to give a file the step that loads it.
fn refuse_local_path(cx: &Context, input: &str) -> Result<(), OpError> {
    let Ok(Reference::LocalPath(path)) = Reference::parse(input) else {
        return Ok(());
    };
    let error = OpError::usage(
        "--from takes only a package in the store: push a project with `pandra push DESTINATION` in its directory, and load a package file with `pandra agent load` first",
    );
    // A directory would need a `cd` before the push, so it gets no step.
    if fs::metadata(cx.current_dir().join(path)).is_ok_and(|metadata| !metadata.is_dir()) {
        return Err(error.with_remediation(Remediation {
            command: pandra_command(cx, ["agent", "load", input]),
            needs_user: false,
            description: "load it first".to_owned(),
        }));
    }
    Err(error)
}

/// The package `request.source` names, with its name, version, and the warnings of a build.
async fn source(cx: &Context, request: &PushRequest) -> Result<Source, OpError> {
    match &request.source {
        PushSource::Project { lockfile } => {
            let built = build_project(cx, cx.current_dir(), *lockfile)
                .await
                .map_err(stored_push_note)?;
            let manifest = built.package.manifest();
            // Push publishes the package for others, so it alone says why it records no source.
            let mut warnings = built.warnings;
            warnings.extend(built.provenance_omitted);
            Ok(Source {
                name: manifest.name.to_string(),
                version: manifest.version.clone(),
                from: built.project_dir.to_string_lossy().into_owned(),
                artifact: built.artifact,
                warnings,
            })
        }
        PushSource::Stored { reference: input } => {
            let step = |reference: &str| {
                push_command(
                    cx,
                    &request.destination,
                    &PushSource::Stored {
                        reference: reference.to_owned(),
                    },
                )
            };
            let resolved = resolve_agent(cx, input)
                .await
                .map_err(|error| with_reference_steps(error, step))?;
            match resolved {
                ResolvedAgent::Stored(agent) => {
                    let reached = || Reached::Agent {
                        identity: &agent.identity,
                        reference: input,
                    };
                    let manifest = read_manifest(cx, &agent.package, reached())?;
                    Ok(Source {
                        artifact: read_artifact(cx, &agent.package, reached())?,
                        name: manifest.name.to_string(),
                        version: manifest.version,
                        from: input.clone(),
                        warnings: Vec::new(),
                    })
                }
                ResolvedAgent::Remote { .. }
                | ResolvedAgent::Project { .. }
                | ResolvedAgent::PackageFile { .. } => {
                    Err(with_reference_steps(not_installed_remote(cx, input), step))
                }
            }
        }
    }
}

/// `error` whose message also names `--from REF` when there is no project in the current
/// directory, for a user who expects `docker push`'s form; any other error as it is. The message
/// names it, not a step: the steps are run in order, and this one would replace them.
fn stored_push_note(error: OpError) -> OpError {
    // A base that is not found is the project's error, which a stored push does not fix.
    if error.is_of_agent() || error.code() != ErrorCode::ProjectNotFound {
        return error;
    }
    let message = format!(
        "{}; `--from AGENT` pushes a package in the store instead",
        error.message()
    );
    error.with_message(message)
}
