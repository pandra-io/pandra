//! Where a registry's credentials come from: Pandra's own login file, Docker's configuration and
//! its credential helpers, or nowhere, which means anonymous access.

pub(crate) mod chain;
pub(crate) mod docker;
pub(crate) mod helper;
pub(crate) mod own;

use std::fmt;
use std::path::PathBuf;

use pandra_secrets::SecretValue;

/// The user name Docker and its helpers write beside an identity token.
const TOKEN_USER: &str = "<token>";

/// What the secret of a [`Credential`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// A password or access token sent with the user name.
    Password,
    /// An identity token, exchanged at the token realm for a registry token.
    IdentityToken,
}

/// Where a credential came from, named in messages about a refused login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialSource {
    /// Pandra's own login file.
    PandraFile,
    /// A Docker credential helper.
    DockerHelper {
        /// The program, such as `docker-credential-desktop`.
        helper: String,
        /// Docker's configuration file that names it.
        file: PathBuf,
        /// The setting that names it: the `credHelpers` key, or `credsStore`.
        key: String,
    },
    /// An `auths` entry of Docker's configuration.
    DockerAuths {
        /// Docker's configuration file.
        file: PathBuf,
    },
    /// No credential: the request goes without one.
    Anonymous,
}

impl fmt::Display for CredentialSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PandraFile => f.write_str("Pandra's file"),
            Self::DockerHelper { helper, .. } => write!(f, "Docker credential helper {helper}"),
            Self::DockerAuths { .. } => f.write_str("Docker's auths"),
            Self::Anonymous => f.write_str("anonymous access"),
        }
    }
}

/// A registry credential.
#[derive(Debug)]
pub struct Credential {
    /// The user name; `<token>` for an identity token.
    pub username: String,
    /// The password, access token, or identity token.
    pub secret: SecretValue,
    /// What the secret is.
    pub kind: CredentialKind,
    /// Where it came from.
    pub source: CredentialSource,
}
