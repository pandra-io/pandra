//! Errors of registry hosts and credentials.

use std::path::PathBuf;

use pandra_http::HttpError;
use pandra_package::{Digest, OciError};
use thiserror::Error;

use crate::CredentialSource;
use crate::image::ImageProblem;

/// Why a registry host typed by the user is refused.
#[derive(Debug, Error)]
pub enum HostError {
    /// Not a registry host: a scheme other than `oci://`, a path, user information, or a host or
    /// port that references do not accept.
    #[error("not a registry host")]
    NotAHost {
        /// What was typed.
        input: String,
    },
    /// A recognized Git host given without `oci://`.
    #[error("a Git host")]
    GitHost {
        /// The host.
        host: String,
    },
}

/// Why a credential cannot be found or used.
///
/// Messages never contain a credential, a path, or text a helper printed: those are carried in
/// fields, and the layer that shows the error escapes them.
#[derive(Debug, Error)]
pub enum CredentialError {
    /// Docker's configuration names a credential helper that is not on `PATH`.
    #[error("credential helper is not installed")]
    HelperMissing {
        /// The program, such as `docker-credential-desktop`.
        helper: String,
        /// Docker's configuration file that names it.
        file: PathBuf,
        /// The setting that names it: the `credHelpers` key, or `credsStore`.
        key: String,
    },
    /// The credential helper failed.
    #[error("credential helper failed")]
    HelperFailed {
        /// The program.
        helper: String,
        /// Its exit status, `None` when a signal ended it or it could not run.
        status: Option<i32>,
        /// The end of its standard error, or what went wrong.
        stderr_tail: String,
    },
    /// The credential helper did not finish in time.
    #[error("credential helper did not answer in time")]
    HelperTimeout {
        /// The program.
        helper: String,
    },
    /// Docker's configuration file cannot be used.
    #[error("credential file is invalid")]
    ConfigInvalid {
        /// The file.
        file: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// Pandra's own credential file cannot be read or written.
    #[error("cannot use pandra's own credentials")]
    Own {
        /// The operation and the file, and what went wrong.
        reason: String,
    },
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}

/// Why a registry request failed.
///
/// Messages never contain a URL, a credential, or text a registry sent: those are carried in
/// fields, and the layer that shows the error escapes them.
#[derive(Debug, Error)]
pub enum OciClientError {
    /// The registry refused the login, or there was none and it needs one (401).
    #[error("the registry refused the credentials")]
    Unauthorized {
        /// The login that was refused.
        credential_source: CredentialSource,
    },
    /// The login is valid but may not do this (403).
    #[error("the registry denied access")]
    Denied {
        /// The login that was used.
        credential_source: CredentialSource,
    },
    /// The registry has no such manifest or blob, or hides it from this login (404).
    #[error("not found")]
    NotFound {
        /// The login that was used.
        credential_source: CredentialSource,
    },
    /// The registry or its token service kept failing (429 or 5xx after the retries).
    #[error("the registry cannot be reached")]
    Unreachable {
        /// What it answered.
        reason: String,
    },
    /// The registry answered with another status.
    #[error("the registry rejected the request")]
    Rejected {
        /// The status.
        status: u16,
        /// The start of its answer, at most [`MAX_ERROR_BODY`](crate::MAX_ERROR_BODY) bytes.
        message: String,
    },
    /// The manifest is an index or another kind of artifact.
    #[error("not an agent package")]
    NotAnAgentPackage {
        /// The media type the registry gave.
        media_type: String,
    },
    /// A manifest or blob is larger than its bound.
    #[error("{what} is too large")]
    TooLarge {
        /// `manifest`, `blob`, `layer`, or `token`.
        what: &'static str,
        /// Its size, or a size past the bound when only that is known.
        size: u64,
        /// The bound.
        max: u64,
    },
    /// Bytes do not hash to the digest they were asked for or announced with.
    #[error("digest mismatch")]
    DigestMismatch {
        /// The digest expected.
        expected: Digest,
        /// The digest of the bytes.
        actual: Digest,
    },
    /// A blob or a layer is shorter than its descriptor says.
    #[error("the {what} is shorter than its descriptor")]
    SizeMismatch {
        /// `blob` or `layer`.
        what: &'static str,
    },
    /// A manifest or its configuration is not an image Pandra can use.
    #[error("not an image pandra can use")]
    ImageUnsupported(ImageProblem),
    /// The manifest is not a package manifest.
    #[error(transparent)]
    Manifest(OciError),
    /// The token realm the registry named is not HTTPS, or not a URL.
    #[error("the token realm is not https")]
    RealmInsecure {
        /// The realm as the registry named it.
        realm: String,
    },
    /// The credential could not be found.
    #[error(transparent)]
    Credential(#[from] CredentialError),
    /// The request failed below HTTP, or its answer broke a bound.
    #[error(transparent)]
    Http(#[from] HttpError),
    /// Network access is off.
    #[error("offline")]
    Offline,
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
}
