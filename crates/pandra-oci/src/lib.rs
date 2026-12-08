//! Pandra's own OCI registry client: registry hosts, the credential chain (Pandra's own login
//! file, Docker's configuration and credential helpers, anonymous access), the token flow, and
//! manifests and blobs moved as exact bytes.

mod auth;
mod client;
mod credentials;
mod error;
mod host;
mod image;

#[expect(
    clippy::pub_use,
    clippy::useless_attribute,
    reason = "the crate's one list of public items, each named by its defining module"
)]
pub use {
    client::{FetchedManifest, MAX_ERROR_BODY, ManifestHead, OciClient, Registry, Session},
    credentials::chain::{CredentialChain, Described, DescribedLogin},
    credentials::docker::{CREDS_STORE_KEY, ConfigEntry, DockerConfig},
    credentials::helper::run_helper,
    credentials::own::{CREDENTIAL_LOCK, OwnCredentials},
    credentials::{Credential, CredentialKind, CredentialSource},
    error::{CredentialError, HostError, OciClientError},
    host::{RegistryHost, Scheme},
    image::{
        ImageConfig, ImageManifest, ImageProblem, LayerCompression, LayerDescriptor,
        MAX_IMAGE_ENV_BYTES, MAX_IMAGE_ENV_VARIABLES,
    },
};
