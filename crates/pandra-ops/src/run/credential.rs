//! A target's credential as its harness's method describes it: which method a credential
//! variable is, and where the credential goes.

use pandra_fs::EnvVars;
use pandra_harness::Adapter;
use pandra_protocol::CredentialMethod;

/// The method of `adapter` whose credential is held in `variable`.
pub(crate) fn method_of(
    adapter: &dyn Adapter,
    variable: &str,
) -> Option<&'static CredentialMethod> {
    adapter
        .rules()
        .credential_methods
        .iter()
        .find(|method| method.variable == variable)
}

/// Where a credential of `method` goes: the value of its base URL variable in `origin_env`, else
/// its default origin.
pub(crate) fn origin_url(method: &CredentialMethod, origin_env: &EnvVars) -> String {
    // A changed base URL moves the provider's origin; the value is the user's own text, so a URL
    // that does not parse is left to the proxy's origin check, which reports it.
    method
        .base_url_variable
        .and_then(|variable| origin_env.get_str(variable))
        .filter(|url| !url.is_empty())
        .unwrap_or(method.default_origin)
        .to_owned()
}
