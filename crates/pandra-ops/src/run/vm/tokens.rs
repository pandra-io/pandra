//! The tokens for named hosts of a VM run: each bound in the run's proxy to its hosts, with a
//! placeholder the guest holds.

use std::collections::BTreeMap;
use std::ffi::OsString;

use pandra_config::TokenSettings;
use pandra_harness::LaunchArg;
use pandra_protocol::{HeaderForm, SecretName};
use pandra_proxy::{Binding, Origin, Placeholder, ProxyPlan, Scheme};
use pandra_secrets::SecretValue;

use crate::OpError;

/// A token of the run as the guest gets it: its hosts, the variable that holds its placeholder,
/// and the placeholder, which the run's proxy replaces on those hosts.
#[derive(Debug, Clone)]
pub(crate) struct GuestToken {
    /// The token's name in the configuration.
    pub name: String,
    /// The host names it goes to, on port 443, in the configuration's order.
    pub hosts: Vec<String>,
    /// The guest's variable that holds the placeholder.
    pub env: Option<String>,
    pub placeholder: Placeholder,
}

/// Binds each of `tokens`, in name order, in `plan`: its secret's value of `values` in the
/// `Authorization` header sent to each of its hosts on port 443, behind one placeholder.
///
/// # Errors
///
/// The proxy's refusal of a host or of a value a header cannot carry.
pub(crate) fn bind_tokens(
    plan: &mut ProxyPlan,
    tokens: &BTreeMap<String, TokenSettings>,
    values: &BTreeMap<SecretName, SecretValue>,
) -> Result<Vec<GuestToken>, OpError> {
    let mut bound = Vec::with_capacity(tokens.len());
    for (name, token) in tokens {
        let value = values
            .get(&token.secret.value)
            .expect("every needed secret was read");
        let origins = token
            .hosts
            .iter()
            .map(|host| Origin::new(Scheme::Https, &host.value, 443))
            .collect::<Result<Vec<Origin>, _>>()?;
        let (first, rest) = origins
            .split_first()
            .expect("the configuration refuses a token without hosts");
        let placeholder = plan.add(Binding {
            origin: first.clone(),
            header: "authorization".to_owned(),
            form: HeaderForm::Authorization,
            value: value.duplicate(),
        })?;
        for origin in rest {
            plan.add_origin(&placeholder, origin.clone())?;
        }
        bound.push(GuestToken {
            name: name.clone(),
            hosts: origins
                .iter()
                .map(|origin| origin.host().to_owned())
                .collect(),
            env: token.env.as_ref().map(|env| env.value.clone()),
            placeholder,
        });
    }
    Ok(bound)
}

/// The guest's variables that hold a token's placeholder, for each token that names one.
pub(crate) fn token_env(tokens: &[GuestToken]) -> Vec<(OsString, LaunchArg)> {
    tokens
        .iter()
        .filter_map(|token| {
            let env = token.env.as_ref()?;
            Some((
                OsString::from(env),
                LaunchArg::Text(token.placeholder.as_str().into()),
            ))
        })
        .collect()
}
