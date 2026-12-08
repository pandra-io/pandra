//! The run's credential: a target's, or a key the harness keeps, bound to the proxy as a
//! placeholder or handed to the harness as its value.

use std::collections::BTreeMap;

use pandra_config::RunSettings;
use pandra_fs::EnvVars;
use pandra_harness::StoredKeyLookup;
use pandra_package::Untrusted;
use pandra_protocol::{CredentialMethod, ErrorCode, Issue, IssueCode, LoginMethod, SecretName};
use pandra_proxy::{Binding, Origin, ProxyError, ProxyPlan};
use pandra_secrets::SecretValue;
use serde_json::json;

use super::{LaunchCredential, shown_url};
use crate::remedy::config_command;
use crate::run::plan::RunPlan;
use crate::{Context, OpError, Remediation};

/// Refuses a gateway's credential whose URL resolved empty: the token goes only to the gateway,
/// never to the provider's API, which the harness would also fall back to without the proxy.
fn refuse_empty_gateway(
    cx: &Context,
    settings: &RunSettings,
    method: &CredentialMethod,
    origin_env: &EnvVars,
) -> Result<(), OpError> {
    let Some(variable) = method
        .base_url_variable
        .filter(|_| method.method == LoginMethod::Gateway)
    else {
        return Ok(());
    };
    if origin_env
        .get_str(variable)
        .is_some_and(|url| !url.is_empty())
    {
        return Ok(());
    }
    Err(OpError::new(
        ErrorCode::ConfigurationInvalid,
        format!("the target's gateway URL in {variable} is empty, so its token has nowhere to go"),
    )
    .with_remediation(target_url_step(
        cx,
        settings,
        variable,
        "set the gateway's URL on the target",
    )))
}

/// The step that sets `variable` of the run's target, or of a target the user names, to a URL
/// the user chooses.
fn target_url_step(
    cx: &Context,
    settings: &RunSettings,
    variable: &str,
    description: &str,
) -> Remediation {
    Remediation {
        command: config_command(
            cx,
            [
                "set".to_owned(),
                "--target".to_owned(),
                settings
                    .target
                    .as_ref()
                    .map_or_else(|| "NAME".to_owned(), |target| target.value.clone()),
                format!("env.{variable}"),
                "URL".to_owned(),
            ],
        ),
        needs_user: true,
        description: description.to_owned(),
    }
}

/// A credential the run hands the harness: the target's, or a key the harness keeps.
pub(super) struct RunCredential {
    method: &'static CredentialMethod,
    value: SecretValue,
    /// Whether the credential reaches the harness only as the proxy's placeholder: a target's
    /// with `secret-proxy` on, and a kept key always, since Claude Code's TUI records the last
    /// characters of the key it approves.
    proxied: bool,
}

/// The target's credential, or else the key the harness keeps in the user's files, which the
/// run uses in its place; a kept key that cannot reach the run is a `harness_login_unused`
/// warning, and the run goes on without it.
///
/// # Errors
///
/// `not_supported_yet` when the harness has no credential in the target's variable, and the
/// errors of [`stored_key`](crate::run::stored_key::stored_key).
pub(super) fn run_credential(
    cx: &Context,
    plan: &RunPlan,
    values: &BTreeMap<SecretName, SecretValue>,
    merged: &EnvVars,
) -> Result<Option<RunCredential>, OpError> {
    let adapter = plan.harness.adapter;
    if let Some(credential) = &plan.settings.credential {
        let method =
            crate::run::credential::method_of(adapter, &credential.variable).ok_or_else(|| {
                OpError::new(
                    ErrorCode::NotSupportedYet,
                    format!(
                        "{} has no credential in {}",
                        adapter.kind(),
                        credential.variable
                    ),
                )
            })?;
        let value = values
            .get(&credential.secret)
            .expect("every needed secret was read")
            .duplicate();
        return Ok(Some(RunCredential {
            method,
            value,
            proxied: plan.settings.secret_proxy.value,
        }));
    }
    match crate::run::stored_key::stored_key(cx, plan, merged)? {
        StoredKeyLookup::Key(key) => Ok(Some(RunCredential {
            method: key.method,
            value: SecretValue::new(key.value),
            proxied: true,
        })),
        StoredKeyLookup::None => Ok(None),
        StoredKeyLookup::Unusable(unusable) => {
            let steps =
                plan.login_steps
                    .unusable_key_steps(cx, unusable.fix, &plan.pinned.after_start());
            plan.login_steps
                .warn(cx, IssueCode::HarnessLoginUnused, unusable.message, &steps);
            Ok(None)
        }
    }
}

/// Binds the run's credential, when it has one: to the proxy as a placeholder, or, when it is not
/// `proxied`, as the real value in the variable. `origin_env` is the environment the origin is
/// read from: for a target's credential
/// [`credential_origin_env`](crate::run::env::credential_origin_env), which only the target may
/// change, and for a key the harness keeps
/// [`kept_key_origin_env`](crate::run::env::kept_key_origin_env).
///
/// # Errors
///
/// `configuration_invalid` for a gateway without a URL, and for a base URL that is no usable
/// origin.
pub(super) fn bind_credential(
    cx: &Context,
    plan: &RunPlan,
    credential: Option<RunCredential>,
    origin_env: &EnvVars,
) -> Result<(ProxyPlan, Option<LaunchCredential>), OpError> {
    let settings = &plan.settings;
    let mut proxy_plan = ProxyPlan::new();
    let Some(RunCredential {
        method,
        value,
        proxied,
    }) = credential
    else {
        return Ok((proxy_plan, None));
    };
    let adapter = plan.harness.adapter;
    refuse_empty_gateway(cx, settings, method, origin_env)?;
    let origin_url = crate::run::credential::origin_url(method, origin_env);
    if !proxied {
        let credential = LaunchCredential {
            variable: method.variable,
            text: value,
        };
        return Ok((proxy_plan, Some(credential)));
    }
    let shown = shown_url(&origin_url);
    // A default origin is valid, so an invalid one came from the base URL variable.
    let origin_variable = method.base_url_variable.unwrap_or("BASE_URL");
    let named = match &shown {
        Some(shown) => format!("{origin_variable} ({})", Untrusted(shown)),
        None => origin_variable.to_owned(),
    };
    let invalid = |error: ProxyError| match error {
        ProxyError::InvalidOrigin { reason, .. } => OpError::new(
            ErrorCode::ConfigurationInvalid,
            format!("the target's credential cannot go to the URL in {named}: {reason}"),
        )
        .with_issue(Issue {
            code: IssueCode::ConfigurationInvalid,
            message: format!("{named} is not an origin the proxy can send the credential to"),
            details: Some(json!({ "variable": origin_variable, "origin": shown })),
        })
        // Only the target moves where its credential goes.
        .with_remediation(target_url_step(
            cx,
            settings,
            origin_variable,
            "set the base URL on the target",
        )),
        // A value a header cannot carry, or no randomness: not the base URL's fault.
        other => OpError::from(other),
    };
    let origin = Origin::from_url(&origin_url).map_err(invalid)?;
    let placeholder = proxy_plan
        .add_prefixed(
            Binding {
                origin,
                header: method.header.to_owned(),
                form: method.form,
                value,
            },
            adapter.credential_placeholder_prefix(method.variable),
        )
        .map_err(invalid)?;
    let credential = LaunchCredential {
        variable: method.variable,
        text: SecretValue::new(placeholder.as_str().to_owned()),
    };
    Ok((proxy_plan, Some(credential)))
}
