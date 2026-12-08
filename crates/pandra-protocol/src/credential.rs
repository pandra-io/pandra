//! How a credential travels to its origin: the vocabulary shared by the adapters that write
//! placeholders into a harness's configuration and the proxy that replaces them. It carries no
//! value.

use std::fmt;
use std::str::FromStr;

use pandra_package::Untrusted;
use serde::{Deserialize, Serialize};

/// How a header carries a credential: the placeholder alone, `Bearer ` and the placeholder, or
/// any of the `Authorization` schemes a token for a named host comes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeaderForm {
    /// The header's whole value is the credential.
    Whole,
    /// The header's value is `Bearer ` followed by the credential.
    Bearer,
    /// The `authorization` header's value is `Bearer ` or `token ` followed by the credential, or
    /// `Basic ` and the base64 of a user, a colon, and the credential as the whole password.
    Authorization,
}

/// A token endpoint Pandra answers itself for a guest, never the provider: a `POST` to `path` on
/// `origin_url`'s origin gets `body_template` filled with [`fill_template`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpoint {
    /// The endpoint's origin, as an `https` URL.
    pub origin_url: String,
    /// The path, matched exactly, without the query.
    pub path: &'static str,
    /// The answer's JSON, with the texts [`fill_template`] replaces.
    pub body_template: &'static str,
}

/// The expiry a guest's login gets, 2100-01-01T00:00:00Z, so nothing reads a clock.
pub const FAR_EXPIRY_UNIX_SECONDS: u64 = 4_102_444_800;

/// The lifetime a guest's token request is answered with: ten years.
pub const FAR_EXPIRES_IN_SECONDS: u64 = 315_360_000;

/// `template` with `@placeholder@` replaced by `placeholder`, `@expires_in@` by
/// [`FAR_EXPIRES_IN_SECONDS`], and `@expires_at_ms@` by [`FAR_EXPIRY_UNIX_SECONDS`] in
/// milliseconds, each as text: the one filler of a local endpoint's answer and of a guest's home
/// file.
#[must_use]
pub fn fill_template(template: &str, placeholder: &str) -> String {
    template
        .replace("@expires_in@", &FAR_EXPIRES_IN_SECONDS.to_string())
        .replace(
            "@expires_at_ms@",
            &(FAR_EXPIRY_UNIX_SECONDS * 1000).to_string(),
        )
        .replace("@placeholder@", placeholder)
}

/// One way a target's credential logs a harness in to a provider: the variable the target's
/// `env` holds it in, and how the harness sends it. Nonsecret facts; the adapter never holds the
/// value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialMethod {
    /// The provider, such as `anthropic`.
    pub provider: &'static str,
    /// The login method.
    pub method: LoginMethod,
    /// The variable the target's `env` holds the credential in, such as `ANTHROPIC_API_KEY`.
    pub variable: &'static str,
    /// The variable that moves where the credential goes, such as a gateway's base URL; `None`
    /// when nothing moves it.
    pub base_url_variable: Option<&'static str>,
    /// The header the harness sends the credential in.
    pub header: &'static str,
    /// How the header carries it.
    pub form: HeaderForm,
    /// The provider's API origin when no base URL moves it.
    pub default_origin: &'static str,
}

/// How a target's credential logs in to its provider, as `config target set --login` names it:
/// the same words on every harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum LoginMethod {
    /// An API key.
    ApiKey,
    /// A subscription's token, such as one `claude setup-token` makes.
    Subscription,
    /// A gateway's token, with the gateway's base URL.
    Gateway,
}

impl LoginMethod {
    /// Every method, in the order a list shows them.
    pub const ALL: [Self; 3] = [Self::ApiKey, Self::Subscription, Self::Gateway];

    /// The name `--login` takes and the documents write.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::Subscription => "subscription",
            Self::Gateway => "gateway",
        }
    }
}

impl fmt::Display for LoginMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not a login method.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "\"{}\" is not a login method; use api-key, subscription, or gateway",
    Untrusted(.text)
)]
pub struct LoginMethodError {
    /// The text.
    pub text: String,
}

impl FromStr for LoginMethod {
    type Err = LoginMethodError;

    fn from_str(text: &str) -> Result<Self, LoginMethodError> {
        Self::ALL
            .into_iter()
            .find(|method| method.as_str() == text)
            .ok_or_else(|| LoginMethodError {
                text: text.to_owned(),
            })
    }
}
